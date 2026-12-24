"""Native end-to-end test. No external network, production credentials or containers."""

from concurrent.futures import ThreadPoolExecutor
import http.client
import json
import os
import secrets
import socket
import ssl
import subprocess
import sys
import tempfile
import threading
import time
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
BIN = Path(sys.argv[1]).resolve()
TOKEN = secrets.token_urlsafe(32)
DOMAIN = "control.xabcio.internal"
PEERS = ("alpha", "beta", "gamma")
WEB = {"Origin": "https://" + DOMAIN, "X-Xabcio": "1"}
ports = set()


def port():
    while True:
        with socket.socket() as s:
            s.bind(("127.0.0.1", 0))
            p = s.getsockname()[1]
            if p not in ports:
                ports.add(p)
                return p


def eventually(test, timeout=18):
    end = time.monotonic() + timeout
    while time.monotonic() < end:
        try:
            if test():
                return
        except (OSError, http.client.HTTPException):
            pass
        time.sleep(0.15)
    raise AssertionError("condition timed out: " + str(test))


class Upstream(BaseHTTPRequestHandler):
    def log_message(self, *args):
        pass

    def do_GET(self):
        self.send_response(429 if self.path == "/busy" else 200)
        self.end_headers()
        self.wfile.write(b"alive")


class Fleet:
    def __init__(self, root):
        self.root = root
        self.procs = {}
        self.log = open(root / "test.log", "w")
        self.up = ThreadingHTTPServer(("127.0.0.1", 0), Upstream)
        threading.Thread(target=self.up.serve_forever, daemon=True).start()
        self.tls, self.control = port(), port()
        self.private = None if os.getenv("SINGLE_LISTENER") else port()
        self.ports = {}
        self.tcp = {}
        for name in ["ca", "control", *["node-" + k for k in (*PEERS, "unknown")]]:
            subprocess.run(
                [sys.executable, str(ROOT / "deploy/identity"), "pki", name],
                cwd=root,
                check=True,
                stderr=self.log,
            )
        self.context = ssl.create_default_context(cafile=str(root / "pki/ca.pem"))
        desc = (
            (ROOT / "deploy/control.example.toml")
            .read_text()
            .split("[[nodes]]")[0]
            .replace("9447", str(self.control))
        )
        (root / "run").mkdir()
        (root / "data").mkdir()
        if self.private:
            desc += f'private_listen="127.0.0.1:{self.private}"\n'
        for name in PEERS:
            desc += f'[[nodes]]\nid="{name}"\nname="{name.capitalize()}"\ncert="pki/node-{name}.pem"\n'
            remote = self.private and name != "alpha"
            if remote:
                desc += 'source="127.0.0.1"\n'
            self.ports[name] = port()
            tls = (
                f'https="127.0.0.1:{self.tls}"\n[[gateway.tls]]\nhost="{DOMAIN}"\nadmin=true\ncert="pki/control.pem"\nkey="pki/control.key"'
                if name == "alpha"
                else ""
            )
            stream = ""
            if name != "gamma":
                self.tcp[name] = port()
                stream = f"""[[streams]]
name="{name} TCP"
listen="127.0.0.1:{self.tcp[name]}"
balance="least_active"
targets=["127.0.0.1:{self.up.server_port}"]
timeout_secs=31
"""
            (root / (name + ".toml")).write_text(f'''[gateway]
listen="127.0.0.1:{self.ports[name]}"
admin="127.0.0.1:{port()}"
threads=1
{tls}
{stream}[[routes]]
name="{name} API"
host="api.{name}.example"
path="/"
targets=["127.0.0.1:{self.up.server_port}"]
timeout_secs=33 # keep comment across edits and allow horizontal scrolling on a small screen
[[routes]]
name="public"
host="outside.test"
path="/ping"
policy.status=204
''')
            agent = (
                (ROOT / "deploy/node.example.toml")
                .read_text()
                .replace("9447", str(self.private if remote else self.control))
                .replace("xabcio.toml", name + ".toml")
                .replace("node-control", "node-" + name)
            )
            if name != "alpha":
                agent = agent.split("console =")[0]
            (root / ("node-" + name + ".toml")).write_text(agent)
        (root / "control.toml").write_text(desc)

    def start(self, name, token=TOKEN):
        args = ["control"] if name == "control" else ["node", "node-" + name + ".toml"]
        self.procs[name] = subprocess.Popen(
            [BIN, *args],
            cwd=self.root,
            env=dict(os.environ, XABCIO_ADMIN_TOKEN=token),
            stdout=self.log,
            stderr=self.log,
        )

    def stop(self, name):
        p = self.procs.pop(name)
        if name == "control":
            p.terminate()
        else:
            p.kill()
        p.wait(timeout=7)

    def api(
        self,
        path,
        body=None,
        method=None,
        key=TOKEN,
        status=200,
        headers=None,
        response_headers=None,
    ):
        conn = http.client.HTTPSConnection(DOMAIN, timeout=10, context=self.context)
        conn.sock = self.context.wrap_socket(
            socket.create_connection(("127.0.0.1", self.tls), timeout=8),
            server_hostname=DOMAIN,
        )
        request_headers = dict(headers or {})
        if key:
            request_headers["Authorization"] = "Bearer " + key
        if body is not None:
            request_headers["Content-Type"] = "application/json"
        conn.request(
            method or ("GET" if body is None else "POST"),
            path,
            body=None if body is None else json.dumps(body).encode(),
            headers=request_headers,
        )
        res = conn.getresponse()
        if response_headers is not None:
            response_headers.update({k.lower(): v for k, v in res.getheaders()})
        data = res.read()
        conn.close()
        if status and res.status != status:
            raise AssertionError(
                (
                    path,
                    status,
                    res.status,
                    data[:180] if res.status >= 400 else "unexpected success",
                )
            )
        if not status:
            return res.status
        return json.loads(data) if "json" in res.getheader("content-type", "") else data

    def login(self, key, expires=None):
        headers = {}
        res = self.api(
            "/api/session",
            method="POST",
            key=key,
            headers=WEB,
            response_headers=headers,
        )
        raw = headers["set-cookie"]
        cookie, *flags = raw.split("; ")
        assert cookie.startswith("__Host-xabcio=") and key not in cookie
        assert set(flags) == {
            "Path=/",
            "Secure",
            "HttpOnly",
            "SameSite=Strict",
            "Max-Age=" + str(res["max_age"]),
        }
        if expires:
            assert 0 < res["max_age"] <= expires
        else:
            assert res == {"max_age": 400 * 86400}
        return {**WEB, "Cookie": cookie}

    def wait(self, n=3):
        eventually(lambda: self.api("/api/nodes", status=None) == 200)
        eventually(lambda: sum(r["online"] for r in self.api("/api/nodes")) == n)

    def traffic(self, n, path="/", status=200):
        c = http.client.HTTPConnection("127.0.0.1", self.ports[n], timeout=3)
        c.request("GET", path, headers={"Host": f"api.{n}.example"})
        resp = c.getresponse()
        assert resp.status == status and resp.read() == b"alive"
        c.close()

    def test(self):
        api = self.api
        self.start("control")
        for name in PEERS:
            self.start(name)
        self.wait()
        print("mTLS · 3 distinct nodes", flush=True)
        # Browsers fetch site icons before sign-in, without an API token.
        page = api("/", key="").decode()
        for path, mime in (
            ("/favicon.ico", "image/vnd.microsoft.icon"),
            ("/mark.svg", "image/svg+xml"),
            ("/apple-touch-icon.png", "image/png"),
        ):
            rel = "apple-touch-icon" if path.endswith(".png") else "icon"
            assert f'rel="{rel}" href="{path}"' in page
            headers = {}
            icon = api(path, key="", response_headers=headers)
            assert headers["content-type"] == mime
            assert "max-age=" in headers["cache-control"]
            assert icon == (ROOT / "web" / path[1:]).read_bytes()
            headers.clear()
            assert api(path, method="HEAD", key="", response_headers=headers) == b""
            assert int(headers["content-length"]) == len(icon)
        for n in PEERS:
            self.traffic(n)
            self.traffic(n, "/busy", 429)
        api("/api/nodes", key="", status=401)
        api("/api/v1/nodes", status=404)
        assert api("/api/me")["role"] == "owner"
        assert len(api("/api/certificates?node=alpha")) == 1
        assert api("/api/certificates?node=beta") == []
        assert len(api("/api/metrics?node=gamma")["routes"]) == 2
        eventually(
            lambda: api("/api/metrics?node=gamma")["routes"][0].get("hours"),
            8,
        )
        for n in PEERS:
            endpoint = "/api/stats?node=" + n
            eventually(
                lambda: api(endpoint)["routes"][0].get("diagnostics", {}).get("upstream_429") == 1
            )
            row = api(endpoint)["routes"][0]
            assert row["failures"] == 0
            assert "rule" not in row
        (self.root / "services").mkdir()
        if os.environ.get("BROWSER_TEST"):
            (self.root / "services/alpha.toml").write_text(
                '[services.web]\ndomains=["api.alpha.example"]\n'
                f'targets=["127.0.0.1:{self.up.server_port}"]\n'
            )
            # Keep a loopback port reserved without listening for the health checks.
            with socket.socket() as offline:
                offline.bind(("127.0.0.1", 0))
                subprocess.run(
                    [
                        "node",
                        os.environ["BROWSER_TEST"],
                        str(self.tls),
                        str(self.root / "profile"),
                        str(offline.getsockname()[1]),
                        str(port()),
                    ],
                    input=TOKEN,
                    text=True,
                    check=True,
                    timeout=75,
                )
        if os.environ.get("CHECK_DOCS"):
            guide = api("/llms.txt", key="").decode()
            assert "XABCIO" in guide and "/api/services" in guide and "requires_owner" in guide
            assert "PATCH /api/keys/{id}" in guide and "confirm=true" in guide
            spec = api("/openapi.json", key="")
            assert "ip_access" in guide and "sync_site" in guide
            schemas = spec["components"]["schemas"]
            assert schemas["IpAccess"]["required"] == ["allow_clients", "deny"]
            assert "deny" in schemas["TcpRule"]["properties"]
            assert spec["paths"]["/api/keys/{id}"]["patch"]["operationId"] == "updateKey"
            assert {"/api/me", "/api/services"} <= spec["paths"].keys() and not any(
                "/v1/" in p for p in spec["paths"]
            )
        # A valid CA alone must not admit an unregistered client.
        with ssl.create_default_context(
            cafile=str(self.root / "pki/ca.pem")
        ).wrap_socket(socket.socket(), server_hostname=DOMAIN) as untrusted:
            untrusted.settimeout(3)
            try:
                untrusted.connect(("127.0.0.1", self.control))
                assert not untrusted.recv(1)
            except ssl.SSLError:
                pass
        ctx = ssl.create_default_context(cafile=str(self.root / "pki/ca.pem"))
        ctx.load_cert_chain(
            self.root / "pki/node-unknown.pem", self.root / "pki/node-unknown.key"
        )
        try:
            with ctx.wrap_socket(
                socket.create_connection(("127.0.0.1", self.control), timeout=3),
                server_hostname=DOMAIN,
            ) as sock:
                assert not sock.recv(1)
        except ssl.SSLError:
            pass
        clone = (
            (self.root / "gamma.toml")
            .read_text()
            .replace(f":{self.ports['gamma']}", f":{port()}")
        )
        import re

        (self.root / "unknown.toml").write_text(
            re.sub(r'admin="[^"]+"', f'admin="127.0.0.1:{port()}"', clone)
        )
        (self.root / "node-unknown.toml").write_text(
            (self.root / "node-gamma.toml").read_text().replace("gamma", "unknown")
        )
        self.start("unknown")
        eventually(
            lambda: "unregistered certificate" in (self.root / "test.log").read_text(),
            6,
        )
        self.stop("unknown")
        if self.private:
            # Use the native TLS 1.3 client on both sides, including on macOS
            # systems where the Python runtime only negotiates TLS 1.2.
            for peer, endpoint in (("alpha", self.private), ("beta", self.control)):
                reason = "node source does not match its certificate"
                log = self.root / "test.log"
                previous = log.read_text().count(reason)
                cfg = (self.root / "node-gamma.toml").read_text()
                cfg = cfg.replace("gamma.toml", "unknown.toml")
                cfg = cfg.replace("node-gamma.", "node-" + peer + ".")
                cfg = cfg.replace(f":{self.private}", f":{endpoint}")
                (self.root / "node-unknown.toml").write_text(cfg)
                self.start("unknown")
                eventually(lambda: log.read_text().count(reason) > previous, 6)
                self.stop("unknown")
            self.wait()
            print("private link · identity and listener binding · OK", flush=True)
        grant = dict(
            name="test editor",
            role="editor",
            nodes=["beta"],
            domains=["*.beta.example"],
        )
        api("/api/keys", {**grant, "role": "owner"}, status=400)

        def mint(role, **extra):
            return api("/api/keys", {**grant, "name": role + "-" + secrets.token_hex(4), "role": role, **extra})

        k = mint("editor")
        editor = k["token"]
        viewer = mint("viewer")["token"]
        limited = mint("viewer", ips=["192.0.2.0/24"])["token"]
        api("/api/me", key=limited, status=403)
        api("/api/session", method="POST", key=limited, headers=WEB, status=403)
        api("/api/session", method="POST", status=403)
        api("/api/session?node=alpha", method="POST", headers=WEB, status=400)
        owner_web = self.login(TOKEN)
        editor_web = self.login(editor)
        assert api("/api/me", key="", headers=editor_web)["role"] == "editor"
        api("/api/keys", key="", headers=editor_web, status=403)
        api("/api/me", key="invalid", headers=owner_web, status=401)
        api("/api/me", key="", headers={"Cookie": owner_web["Cookie"]}, status=403)
        api("/api/session", method="POST", key="", headers=owner_web, status=401)
        for origin in (None, "https://other.example"):
            h = dict(owner_web)
            if not origin:
                del h["Origin"]
            else:
                h["Origin"] = origin
            api("/api/session", method="DELETE", key="", headers=h, status=403)
        assert api("/api/me", key="", headers=owner_web)["role"] == "owner"
        temporary = mint("viewer", name="Reusable", expires_at=int(time.time()) + 3)
        short = temporary["token"]
        brief = self.login(short, expires=3)
        assert api("/api/me", key="", headers=brief)["role"] == "viewer"
        eventually(lambda: api("/api/me", key="", headers=brief, status=None) == 401, 6)
        listed = {row["id"] for row in api("/api/keys")}
        assert temporary["key"]["id"] not in listed and k["key"]["id"] in listed
        mint("viewer", name="reusable")
        api("/api/keys/" + temporary["key"]["id"], {"revision": 1, "expires_at": None},
            method="PATCH", status=404)
        print("session scope · same-origin checks · expiry", flush=True)
        api("/api/keys", key=editor, status=403)
        api("/api/events", key=editor, status=403)
        api("/api/state?node=alpha", key=editor, status=403)
        assert [r["id"] for r in api("/api/nodes", key=editor)] == ["beta"]
        assert editor not in json.dumps(api("/api/keys"))
        assert "source" not in api("/api/state?node=beta", key=editor)
        for view in ("state", "stats", "metrics", "routes"):
            assert "streams" not in api(f"/api/{view}?node=beta", key=editor)
        assert "streams" not in api("/api/state?node=gamma")
        tcp = http.client.HTTPConnection("127.0.0.1", self.tcp["beta"], timeout=3)
        try:
            tcp.request("GET", "/tcp")
            assert tcp.getresponse().read() == b"alive"
        finally:
            tcp.close()
        def tcp_idle():
            stream = api("/api/stats?node=beta")["streams"][0]
            return stream["connections"] >= 1 and stream["active"] == 0

        eventually(tcp_idle)
        stream = api("/api/stats?node=beta")["streams"][0]
        assert stream["name"] == "beta TCP" and "rule" not in stream
        assert stream["targets"][0]["health"] == "up"
        assert stream["failovers"] == 0 and stream["targets"][0]["active"] == 0
        state = api("/api/routes?node=beta", key=editor)
        assert len(state["routes"]) == 1
        visible = api("/api/metrics?node=beta", key=editor)["routes"]
        assert len(visible) == 1 and visible[0]["diagnostics"]["upstream_429"] == 1
        rid = state["routes"][0]["id"]
        req = dict(
            node="beta",
            revision=state["revision"],
            route_id=rid,
            patch={"timeout_secs": 90},
        )
        api("/api/changes", req, key=viewer, status=403)
        api(
            "/api/changes",
            {**req, "patch": {"access_log": "all"}},
            key=editor,
            status=400,
        )
        api(
            "/api/changes",
            {**req, "patch": {"host": "outside.test"}},
            key=editor,
            status=403,
        )
        api(
            "/api/changes",
            {**req, "patch": {"targets": ["127.0.0.1:12345"]}},
            key=editor,
            status=403,
        )
        api(
            "/api/changes",
            {**req, "patch": {"timeout_secs": 0}},
            key=editor,
            status=422,
        )
        api(
            "/api/changes",
            dict(node="beta", revision=state["revision"], source=""),
            key=editor,
            status=403,
        )
        prev = api("/api/changes", {**req, "dry_run": True}, key=editor)
        assert prev["id"] is None and prev["diff"][0]["after"]["timeout_secs"] == 90
        assert not api("/api/changes", key=editor)
        # A scoped publication must not expose errors from other snapshot fields.
        alpha_key = mint("operator", nodes=["alpha"], domains=["api.alpha.example"])["token"]
        alpha = api("/api/routes?node=alpha", key=alpha_key)
        proposal = dict(node="alpha", revision=alpha["revision"],
                        route_id=alpha["routes"][0]["id"], patch={"timeout_secs": 81})
        change = api("/api/changes", proposal, key=alpha_key)
        cert = self.root / "pki/control.pem"
        saved = cert.rename(cert.with_suffix(".saved"))
        try:
            result = api("/api/changes/" + change["id"] + "/apply", {}, key=alpha_key, status=422)
            assert result["error"] == "节点拒绝配置"
        finally:
            saved.rename(cert)
        assert api("/api/routes?node=alpha")["revision"] == alpha["revision"]
        print("role, node, domain, IP, target scope · dry run", flush=True)
        stale = api("/api/changes", req, key=editor)
        d = api("/api/changes", req, key=editor)
        path = "/api/changes/" + d["id"] + "/apply"
        api(path, {}, key=editor, status=403)
        assert api(path, {})["status"] == "applied"
        assert api(path, {})["status"] == "applied"
        api("/api/changes/" + stale["id"] + "/apply", {}, status=409)
        assert (
            api("/api/changes/" + stale["id"], method="DELETE")["status"] == "cancelled"
        )
        api("/api/changes", req, key=editor, status=409)
        assert "# keep comment" in (self.root / "beta.toml").read_text()
        assert api("/api/state?node=beta")["routes"][0]["rule"]["timeout_secs"] == 90
        assert api("/api/state?node=alpha")["routes"][0]["rule"]["timeout_secs"] == 33
        self.stop("control")
        for n in PEERS:
            self.traffic(n)
        api("/api/nodes", status=503)
        self.stop("beta")
        self.start("beta")
        eventually(lambda: self.traffic("beta") or True)
        self.start("control")
        self.wait()
        assert api("/api/me", key="", headers=editor_web)["role"] == "editor"
        assert api("/api/me", key="", headers=owner_web)["role"] == "owner"
        latest = api("/api/routes?node=beta", key=editor)
        assert latest["routes"][0]["id"] == rid
        assert latest["routes"][0]["rule"]["timeout_secs"] == 90
        rollback = "/api/deployments/" + d["id"] + "/rollback"
        api(rollback, {"revision": "stale"}, status=409)
        assert api(rollback, {"revision": latest["revision"]})["status"] == "applied"
        assert api("/api/routes?node=beta")["routes"][0]["rule"]["timeout_secs"] == 33
        assert len(api("/api/deployments?node=beta")) == 2
        print("durable rollback · standalone restart · reconnect", flush=True)
        op = mint("operator", targets=[f"127.0.0.1:{self.up.server_port}"])["token"]

        def operator_edit(**kw):
            state = api("/api/routes?node=beta", key=op)
            change = api(
                "/api/changes",
                dict(node="beta", revision=state["revision"], **kw),
                key=op,
            )
            applied = api("/api/changes/" + change["id"] + "/apply", {}, key=op)
            assert applied["status"] == "applied"
            return api("/api/routes?node=beta", key=op)["routes"]

        rows = operator_edit(
            rule=dict(
                name="temp",
                host="temp.beta.example",
                path="/",
                targets=[f"127.0.0.1:{self.up.server_port}"],
            )
        )
        assert len(rows) == 2
        assert len(operator_edit(route_id=rows[1]["id"], delete=True)) == 1
        # Exercise structured TCP edits on a Node that started without TCP.
        start = api("/api/state?node=gamma")
        hot, other = port(), port()
        rule = dict(name="internal", listen=f"127.0.0.1:{hot}",
                    targets=[f"127.0.0.1:{self.up.server_port}"],
                    allow_clients=["127.0.0.1/32"], balance="least_active")
        def tcp_change(snapshot, **edit):
            return dict(node="gamma", revision=snapshot["revision"], stream=edit)

        def publish_stream(body):
            preview = api("/api/changes", dict(body, dry_run=True))
            assert preview["diff"][0]["stream"] == "internal"
            draft = api("/api/changes", body)
            result = api("/api/changes/" + draft["id"] + "/apply", {})
            assert result["status"] == "applied"
            return api("/api/state?node=gamma")

        create = tcp_change(start, rule=dict(rule, deny=["192.0.2.8"]))
        api("/api/changes", dict(create, source=start["source"]), status=400)
        api("/api/changes", dict(create, route_id="bogus"), status=400)
        api("/api/changes", tcp_change(start, name="internal"), status=400)
        for key in (op, editor):
            api("/api/changes", dict(create, node="beta", revision=api("/api/state?node=beta")["revision"]), key=key, status=403)
        with socket.socket() as occupied:
            occupied.bind(("127.0.0.1", hot))
            occupied.listen()
            api("/api/changes", dict(create, dry_run=True), status=422)
        created = publish_stream(create)
        assert created["streams"][0]["rule"]["balance"] == "least_active"
        api("/api/changes", create, status=409)
        conn = http.client.HTTPConnection("127.0.0.1", hot, timeout=3)
        conn.request("GET", "/")
        assert conn.getresponse().read() == b"alive"
        conn.close()
        moved = publish_stream(tcp_change(created, name="internal", rule=dict(
            rule, listen=f"127.0.0.1:{other}", balance="round_robin", sni="test.local")))
        assert moved["streams"][0]["sni"] == "test.local"
        assert moved["streams"][0]["rule"]["deny"] == ["192.0.2.8/32"]  # legacy form omitted deny
        assert "least_active" not in moved["source"]
        plain = publish_stream(tcp_change(moved, name="internal", rule=dict(rule, deny=[])))
        assert "deny" not in plain["source"]
        assert not plain["streams"][0]["sni"]
        removed = publish_stream(tcp_change(plain, name="internal", delete=True))
        assert "streams" not in removed and start["source"] == removed["source"]
        print("TCP · structured owner edits, first and last listener, move, validation & stale revision OK", flush=True)
        self.ip_access(op, editor)
        before = api("/api/state?node=beta")
        assert before["streams"][0]["rule"]["timeout_secs"] == 31
        change = dict(node="beta", revision=before["revision"],
                      source=before["source"].replace("timeout_secs=31", "timeout_secs=42"))
        api("/api/changes", change, key=op, status=403)
        preview = api("/api/changes", {**change, "dry_run": True})
        assert preview["stream_count"] == 1 and len(preview["diff"]) == 1
        assert preview["diff"][0]["stream"] == "beta TCP"
        assert preview["diff"][0]["after"]["timeout_secs"] == 42
        draft = api("/api/changes", change)
        path = "/api/changes/" + draft["id"]
        api(path, key=op, status=404)
        assert api(path + "/apply", {})["status"] == "applied"
        current = api("/api/state?node=beta")
        assert current["streams"][0]["rule"]["timeout_secs"] == 42
        revert = "/api/deployments/" + draft["id"] + "/rollback"
        api(revert, {"revision": current["revision"]}, key=op, status=404)
        api(revert, {"revision": current["revision"]})
        assert api("/api/state?node=beta")["source"] == before["source"]
        print("TCP · heartbeat, owner-only visibility, preview, apply & rollback OK", flush=True)
        key_id = k["key"]["id"]
        removed = api("/api/keys/" + key_id, method="DELETE")
        assert removed["id"] == key_id and removed["revoked_at"] and "digest" not in removed
        assert key_id not in {row["id"] for row in api("/api/keys")}
        api("/api/keys/" + key_id, method="DELETE", status=404)
        api("/api/me", key=editor, status=401)
        api("/api/me", key="", headers=editor_web, status=401)
        assert api("/api/me", key="", headers=owner_web)["role"] == "owner"
        assert sum(e["action"] == "key.revoked" and e["id"] == key_id for e in api("/api/events")) == 1
        print("operator lifecycle · revocation and audit · OK", flush=True)
        # An Owner can change just the log mode, with a visible diff and rollback.
        src = api("/api/state?node=gamma")
        assert src["gateway"]["access_log"] is False
        gateway, first, second = src["source"].split("[[routes]]")
        order = [dict(id=r["id"], name=r["name"]) for r in src["routes"]]

        def preview(*rules):
            proposal = "[[routes]]".join([gateway, *rules])
            return api("/api/changes", dict(node="gamma", revision=src["revision"],
                                             source=proposal, dry_run=True))["diff"]

        assert preview(second, first) == [
            {"before": {"route_order": order}, "after": {"route_order": order[::-1]}}
        ]
        assert preview(first, second + "# note\n") == []
        removed = preview(second)
        assert len(removed) == 1 and removed[0]["route_id"] == order[0]["id"]
        added = '\nid="new"\nname="New"\nhost="outside.test"\npath="/new"\npolicy.status=204\n'
        assert len(preview(first, second, added)) == 1
        inserted = preview(first, added, second)
        assert inserted[0]["after"]["route_order"] == [order[0], dict(id="new", name="New"), order[1]]
        candidate = src["source"].replace("[gateway]", '[gateway]\naccess_log="errors"')
        change = dict(node="gamma", revision=src["revision"], source=candidate)
        mixed = candidate.replace("threads=1", "threads=2")
        api("/api/changes", {**change, "source": mixed}, status=400)
        draft = api("/api/changes", change)
        assert draft["diff"] == [
            {"before": {"access_log": False}, "after": {"access_log": "errors"}}
        ]
        assert api("/api/changes/" + draft["id"] + "/apply", {})["status"] == "applied"
        active = api("/api/state?node=gamma")
        assert active["gateway"]["access_log"] == "errors"
        self.traffic("gamma")
        self.traffic("gamma", "/busy", 429)
        eventually(
            lambda: api("/api/stats?node=gamma")["routes"][0]
            .get("diagnostics", {})
            .get("upstream_429") == 2
        )
        rollback = "/api/deployments/" + draft["id"] + "/rollback"
        api(rollback, {"revision": active["revision"]})
        assert api("/api/state?node=gamma")["source"] == src["source"]
        print("hot access log change · scope · preview · rollback · OK", flush=True)
        # Concurrent applications never clobber a newer revision.
        src = api("/api/state?node=gamma")
        a, b = [
            api(
                "/api/changes",
                dict(
                    node="gamma",
                    revision=src["revision"],
                    route_id=src["routes"][0]["id"],
                    patch={"timeout_secs": secs},
                ),
            )
            for secs in (50, 60)
        ]

        def commit(d):
            return api("/api/changes/" + d["id"] + "/apply", {}, status=None)

        with ThreadPoolExecutor(max_workers=2) as pool:
            assert sorted(pool.map(commit, [a, b])) == [200, 409]
        # Delegated identity can't retrieve a raw source or take over an unrelated node.
        assert api("/api/nodes", key=viewer)[0]["routes"] == 1
        api("/api/changes/" + a["id"], key=viewer, status=404)
        api("/api/changes/" + a["id"] + "/apply", {}, key=op, status=404)
        self.key_edits(grant)
        self.upstreams(grant, viewer, op)
        current = api("/api/state?node=gamma")
        reload = "/api/reload?node=gamma"
        api(reload, {"revision": current["revision"]}, key=op, status=403)
        reloaded = api(reload, {"revision": current["revision"]})
        assert reloaded["revision"] != current["revision"]
        api(reload, {"revision": current["revision"]}, status=409)
        events = [e for e in api("/api/events?node=gamma") if e["action"] == "node.reload"]
        assert len(events) == 1 and events[0]["actor"] == "owner" and events[0]["id"] == "gamma"
        self.stop("gamma")
        self.wait(2)
        offline = next(n for n in api("/api/nodes") if n["id"] == "gamma")
        assert offline["last_report"]["revision"] == reloaded["revision"]
        assert offline["last_report"]["build"] == reloaded["build"]
        print("reload · audit · offline node version · OK", flush=True)
        api("/api/state?node=gamma", status=503)
        for n in ("alpha", "beta"):
            self.traffic(n)
        self.stop("control")
        rotated = secrets.token_urlsafe(32)
        self.start("control", rotated)
        eventually(lambda: api("/api/me", key=rotated, status=None) == 200)
        api("/api/me", key="", headers=owner_web, status=401)
        fresh = self.login(rotated)
        api("/api/session", method="DELETE", key="", headers=fresh)
        api("/api/me", key="", headers=fresh, status=401)
        print("session persistence · key rotation · logout · OK", flush=True)
        sessions = [
            h["Cookie"].split("=", 1)[1] for h in (owner_web, editor_web, brief, fresh)
        ]
        database = (self.root / "data/xabcio.redb").read_bytes()
        logs = (self.root / "test.log").read_text()
        assert "beta API GET " not in logs  # access_log defaults to off
        assert logs.count("gamma API GET ") == logs.count("gamma API GET 429 ") == 1
        for secret in (TOKEN, rotated, editor, viewer, limited, op, short, *sessions):
            assert secret.encode() not in database
            assert secret not in logs
        print("concurrent edits · offline isolation · secret hygiene · OK", flush=True)

    def ip_access(self, op, editor):
        api = self.api
        before = api("/api/state?node=beta")
        target = before["routes"][0]
        access = dict(allow_clients=["127.0.0.1", "2001:db8::/48"], deny=["192.0.2.8"])
        body = dict(node="beta", revision=before["revision"], route_id=target["id"], ip_access=access)
        for key in (op, editor):
            api("/api/changes", body, key=key, status=403)
            api("/api/changes", dict(body, patch={"timeout_secs": 23}), key=key, status=403)
        for fields in (dict(delete=True), dict(source=before["source"]), dict(stream={"delete": True, "name": "beta TCP"}),
                       dict(ip_access=None), dict(ip_access={"deny": []}), dict(ip_access=dict(access, deny=["invalid"]))):
            api("/api/changes", dict(body, **fields), status=400)
        preview = api("/api/changes", dict(body, dry_run=True))
        assert len(preview["diff"]) == 1 and preview["diff"][0]["after"]["policy"]["deny"] == ["192.0.2.8/32"]
        assert api("/api/state?node=beta")["source"] == before["source"]
        draft = api("/api/changes", body)
        api("/api/changes/" + draft["id"] + "/apply", {})
        live = api("/api/state?node=beta")
        assert live["routes"][0]["id"] == target["id"] and "keep comment" in live["source"]
        assert "192.0.2.8" not in json.dumps(api("/api/state?node=beta", key=op))
        # Ordinary changes still work. A scoped operator cannot remove a protected
        # match or take precedence over it via a new route, including an alias.
        base = dict(node="beta", revision=live["revision"])
        update = dict(base, route_id=target["id"])
        check = api("/api/changes", dict(update, patch={"timeout_secs": 62}, dry_run=True), key=op)
        assert not check["requires_owner"] and "192.0.2.8" not in json.dumps(check)
        other = dict(name="overlap", host="new.beta.example", path="/private", targets=target["rule"]["targets"])
        assert not api("/api/changes", dict(base, rule=other, dry_run=True), key=op)["requires_owner"]
        for item in (dict(update, delete=True), dict(update, patch={"path": "/moved"}),
                     dict(base, rule=dict(other, aliases=[target["host"]]))):
            pending = api("/api/changes", item, key=op)
            assert pending["status"] == "review" and pending["requires_owner"] and "192.0.2.8" not in json.dumps(pending)
            change = "/api/changes/" + pending["id"]
            api(change + "/apply", {}, key=op, status=403)
            api(change, method="DELETE", key=op)
        api("/api/changes", body, status=409)
        api("/api/deployments/" + draft["id"] + "/rollback", {"revision": live["revision"]})
        assert api("/api/state?node=beta")["source"] == before["source"]

        before = api("/api/state?node=gamma")
        sibling = dict(name="sibling", host="API.gamma.example", aliases=["canary.example"],
                       path="/preview", targets=target["rule"]["targets"])
        body = dict(node="gamma", revision=before["revision"], rule=sibling, ip_access=dict(access, sync_site=True))
        preview = api("/api/changes", dict(body, dry_run=True))
        assert {d["after"]["path"] for d in preview["diff"]} == {"/", "/preview"}
        draft = api("/api/changes", body)
        api("/api/changes/" + draft["id"] + "/apply", {})
        live = api("/api/state?node=gamma")
        assert "sync_site" not in live["source"] and live["source"].count("allow_clients") == 2
        assert live["routes"][1]["rule"]["policy"]["status"] == 204
        assert live["routes"][2]["aliases"] == ["canary.example"]
        change = dict(node="gamma", revision=live["revision"], route_id=live["routes"][2]["id"],
                      patch={"host": "outside.test"}, ip_access=dict(allow_clients=[], deny=["127.0.0.1"], sync_site=True))
        moved = api("/api/changes", dict(change, dry_run=True))
        assert {d["after"]["path"] for d in moved["diff"]} == {"/ping", "/preview"}
        api("/api/deployments/" + draft["id"] + "/rollback", {"revision": live["revision"]})
        assert api("/api/state?node=gamma")["source"] == before["source"]
        print("IP access · owner scope, atomic edits, host changes, preview, redaction and rollback OK", flush=True)

    def key_edits(self, grant):
        api = self.api
        keys = "/api/keys"

        def create(name):
            return api(keys, dict(grant, name=name), status=None)

        with ThreadPoolExecutor(max_workers=2) as pool:
            assert sorted(pool.map(create, ["Unique", " unique "])) == [200, 409]
        expires = int(time.time()) + 7200
        target = f"127.0.0.1:{self.up.server_port}"
        issued = api(keys, dict(grant, name="  Agent  ", role="operator", targets=[target],
                                ips=["127.0.0.0/8"], expires_at=expires))
        key, token = issued["key"], issued["token"]
        assert key["name"] == "Agent"
        path = keys + "/" + key["id"]
        web = self.login(token, expires=7200)

        def patch(status=200, **changes):
            return api(path, {"revision": key["revision"], **changes}, method="PATCH", status=status)

        api(path, {"name": "other"}, method="PATCH", status=400)
        api(path, {"name": "other"}, method="PATCH", key=token, status=403)
        api(keys + "/owner", {"revision": 0, "name": "other"}, method="PATCH", status=404)
        for invalid in ({"role": "owner"}, {"id": "owner"}, {"digest": "x"},
                        {"name": "  "}, {"expires_at": 1}, {"ips": ["invalid"]},
                        {"nodes": ["unknown"]}, {"domains": []}, {"confirm": "yes"}):
            patch(400, **invalid)
        assert "expanded" not in patch(409, name="UNIQUE")
        expanded = dict(nodes=["alpha", "beta"], domains=["*"], ips=[], expires_at=None,
                        upstream_policy="smart")
        assert set(patch(409, **expanded)["expanded"]) == set(expanded)
        assert api("/api/me", key=token)["revision"] == key["revision"]

        def rename(name):
            return patch(None, name=name)

        with ThreadPoolExecutor(max_workers=2) as pool:
            assert sorted(pool.map(rename, ["Renamed", "Updated"])) == [200, 409]
        patch(409, confirm=True, **expanded)
        key = next(k for k in api(keys) if k["id"] == key["id"])
        assert key["expires_at"] == expires and key["created_at"] == issued["key"]["created_at"]
        assert "digest" not in key and "token" not in key
        response = {}
        assert api("/api/me", key="", headers=web, response_headers=response)["name"] == key["name"]
        assert "set-cookie" not in response
        # Extending a short-lived key also extends an active browser session.
        key = patch(confirm=True, expires_at=None)
        api("/api/me", key="", headers=web, response_headers=response)
        assert response["set-cookie"].startswith(web["Cookie"] + ";")
        assert f"Max-Age={400 * 86400};" in response["set-cookie"]
        response.clear()
        api("/api/me", key="", headers=web, response_headers=response)
        assert "set-cookie" not in response


        # A stale grant must not authorize even the old side of an edit or a deletion.
        state = api("/api/routes?node=beta", key=token)
        route = state["routes"][0]
        req = dict(node="beta", revision=state["revision"], route_id=route["id"])
        drafts = []
        for change in (dict(delete=True), dict(patch={"timeout_secs": 91}),
                       dict(patch={"host": "new.beta.example"}),
                       dict(patch={"aliases": ["new.beta.example"]})):
            draft = api("/api/changes", {**req, **change}, key=token)
            drafts.append("/api/changes/" + draft["id"])
        key = patch(domains=["new.beta.example"], ips=["127.0.0.1/32"])
        assert "token" not in key and "digest" not in key
        assert not api("/api/routes?node=beta", key="", headers=web)["routes"]
        for draft in drafts:
            api(draft, key=token, status=403)
            api(draft + "/apply", {}, key=token, status=403)
            api(draft, method="DELETE", key=token, status=403)
        key = patch(confirm=True, domains=[route["host"]])
        api(drafts[-1] + "/apply", {}, key=token, status=403)
        assert api(drafts[1], key=token)["status"] == "draft"
        key = patch(role="viewer")
        assert key["upstream_policy"] == "existing" and not key["targets"]
        api(drafts[1], method="DELETE", key=token, status=403)
        api(drafts[1] + "/apply", {}, key="", headers=web, status=403)
        assert patch(409, role="operator")["expanded"] == ["role"]
        key = patch(role="operator", confirm=True)
        assert api(drafts[1] + "/apply", {}, key="", headers=web)["status"] == "applied"
        undo = drafts[1].replace("/changes/", "/deployments/") + "/rollback"
        rev = {"revision": api("/api/routes?node=beta", key=token)["revision"]}
        key = patch(confirm=True, domains=["new.beta.example"])
        api(undo, rev, key=token, status=403)
        assert api(undo, rev)["status"] == "applied"
        key = patch(confirm=True, ips=["192.0.2.0/24"])
        api("/api/me", key=token, status=403)
        api("/api/me", key="", headers=web, status=401)
        events = [e for e in api("/api/events") if e["id"] == key["id"] and e["action"] == "key.updated"]
        assert len(events) == key["revision"] - 1 and all(e["actor"] == "owner" for e in events)
        api(path, method="DELETE")
        patch(404, name="gone")
        assert create(key["name"]) == 200
        print("key edits · concurrent writes, sessions, scope, rollback & audit · OK", flush=True)

    def upstreams(self, grant, viewer, legacy):
        api = self.api
        target = f"127.0.0.1:{self.up.server_port}"
        catalog = self.root / "services/beta.toml"
        services = "/api/services?node=beta"
        grant = dict(grant, role="operator", upstream_policy="smart")
        for invalid in (
            {"role": "viewer"},
            {"targets": [target]},
            {"upstream_policy": "any"},
            {"upstream_policy": "exact"},
            {"upstream_policy": "exact", "targets": ["localhost"]},
            {"upstream_policy": "existing", "targets": [target]},
            {"smart": True},
        ):
            api("/api/keys", {**grant, **invalid}, status=400)
        smart = api("/api/keys", grant)["token"]
        editor = api("/api/keys", dict(grant, name="smart editor", role="editor"))["token"]
        exact = api(
            "/api/keys", dict(grant, name="exact", upstream_policy="exact", targets=[target])
        )["token"]
        existing = api("/api/keys", dict(grant, name="existing", upstream_policy="existing"))["token"]
        assert api("/api/me", key=viewer)["upstream_policy"] == "existing"
        assert api("/api/me", key=legacy)["upstream_policy"] == "exact"
        assert "services.read" in api("/api/me", key=smart)["permissions"]
        for key in (viewer, legacy, existing, exact):
            api(services, key=key, status=403)
        api("/api/services?node=alpha", key=smart, status=403)
        assert api(services, key=smart) == {"node": "beta", "services": {}}

        def state():
            return api("/api/routes?node=beta", key=smart)

        rev = state()["revision"]
        rule = {
            "name": "agent",
            "host": "agent.beta.example",
            "path": "/",
            "targets": [target],
        }

        def propose(key=smart, status=200, dry_run=False, **changes):
            body = {
                "node": "beta",
                "revision": rev,
                "rule": {**rule, **changes},
                "dry_run": dry_run,
            }
            return api("/api/changes", body, key=key, status=status)

        propose(existing, 403)
        propose(exact, 403, targets=["127.0.0.1:1"])
        assert propose(exact, dry_run=True)["validation"] == "node"
        # Node validation checks the whole snapshot. Only owners get its raw errors.
        loop = f"127.0.0.1:{self.tcp['beta']}"
        scoped = api("/api/keys", dict(grant, name="scoped", upstream_policy="exact", targets=[loop]))["token"]
        assert propose(scoped, 422, dry_run=True, targets=[loop])["error"] == "节点拒绝配置"
        assert loop in propose(TOKEN, 422, dry_run=True, targets=[loop])["error"]
        propose(status=403, aliases=["outside.test"])
        propose(status=422, targets=["missing-port"])
        catalog.write_text("# No services registered yet\n")
        assert api(services, key=smart)["services"] == {}
        # Static validation must work without resolving an unknown address.
        preview = propose(dry_run=True, targets=["unregistered.invalid:8080"])
        assert (
            preview["id"] is None
            and preview["validation"] == "static"
            and preview["requires_owner"]
        )
        assert not api("/api/changes", key=smart)
        # Approval must still run Node checks, including its own listener ports.
        blocked = propose(editor, targets=[f"127.0.0.1:{self.ports['beta']}"])
        blocked_path = "/api/changes/" + blocked["id"]
        api(blocked_path + "/apply", {}, status=422)
        assert api(blocked_path)["status"] == "failed" and state()["revision"] == rev
        pending = propose()
        change = "/api/changes/" + pending["id"]
        assert pending["status"] == "review" and api(change)["requires_owner"]
        assert api(change)["diff"][0]["after"]["targets"] == [target]
        assert not api("/api/deployments", key=smart)
        api(change + "/apply", {}, key=smart, status=403)
        assert state()["revision"] == rev
        catalog.write_text("incorrect = true")
        api(services, key=smart, status=503)
        assert "第 1 行" in api(services, status=503)["error"]
        propose(status=503)
        catalog.write_text(
            '[services.internal]\ndomains=["private.example"]\ntargets=["bad"]'
        )
        assert "internal" not in api(services, key=smart, status=503)["error"]
        assert "internal" in api(services, status=503)["error"]
        manifest = f'''[services.worker]
domains=["AGENT.beta.example", "*.jobs.beta.example", "private.example"]
targets=["{target}"]
[services.hidden]
domains=["beta.example", "notbeta.example"]
targets=["127.0.0.1:1"]
[services.shared]
domains=["*.example"]
targets=["127.0.0.1:2"]
'''
        catalog.write_text(manifest)
        visible = api(services, key=editor)["services"]
        assert set(visible) == {"worker", "shared"}
        assert visible["worker"]["domains"] == [
            "*.jobs.beta.example",
            "agent.beta.example",
        ]
        assert visible["shared"]["domains"] == ["*.beta.example"]
        assert len(api(services)["services"]) == 3
        assert propose(dry_run=True, aliases=["other.beta.example"])["requires_owner"]
        assert not propose(dry_run=True, aliases=["a.jobs.beta.example"])[
            "requires_owner"
        ]
        assert propose(dry_run=True, targets=[target, "127.0.0.1:1"])["requires_owner"]
        assert propose(dry_run=True, targets=["http://" + target])["requires_owner"]
        draft = propose(editor)
        assert draft["status"] == "draft" and draft["requires_owner"]
        api("/api/changes/" + draft["id"] + "/apply", {}, key=editor, status=403)
        api("/api/changes/" + draft["id"], method="DELETE", key=editor)
        # Previously queued reviews never become self-approvable.
        self.stop("control")
        self.start("control")
        self.wait()
        api(change + "/apply", {}, key=smart, status=403)
        assert api(change, method="DELETE", key=smart)["status"] == "cancelled"
        draft = propose()
        assert draft["status"] == "draft" and not draft["requires_owner"]
        apply = "/api/changes/" + draft["id"] + "/apply"
        catalog.write_text(manifest.replace(target, "127.0.0.1:3"))
        api(apply, {}, key=smart, status=409)
        assert state()["revision"] == rev
        assert not propose(dry_run=True, targets=["127.0.0.1:3"])["requires_owner"]
        catalog.write_text(manifest)
        assert api(apply, {}, key=smart)["status"] == "applied"
        routes = state()
        rid = routes["routes"][-1]["id"]
        catalog.unlink()
        body = {"node": "beta", "revision": routes["revision"], "route_id": rid}
        edit = api(
            "/api/changes",
            dict(body, patch={"timeout_secs": 99}, dry_run=True),
            key=smart,
        )
        assert not edit["requires_owner"]
        edit = api("/api/changes", dict(body, patch={"path": "/v2"}), key=smart)
        assert edit["status"] == "review"
        assert api("/api/changes/" + edit["id"] + "/apply", {})["status"] == "applied"
        rollback = "/api/deployments/" + edit["id"] + "/rollback"
        undo = {"revision": state()["revision"]}
        assert "Owner 执行回滚" in api(rollback, undo, key=smart, status=409)["error"]
        catalog.write_text(manifest)
        assert api(rollback, undo, key=smart)["status"] == "applied"
        assert state()["routes"][-1]["rule"]["path"] == "/"
        # Deletion is allowed, but restoring an unauthorized target requires Owner.
        other = dict(grant, name="other", upstream_policy="exact", targets=["http://" + target])
        for key in (existing, api("/api/keys", other)["token"]):
            remove = dict(body, revision=state()["revision"], delete=True)
            change_id = api("/api/changes", remove, key=key)["id"]
            api("/api/changes/" + change_id + "/apply", {}, key=key)
            rollback = "/api/deployments/" + change_id + "/rollback"
            undo = {"revision": state()["revision"]}
            api(rollback, undo, key=key, status=403)
            assert api(rollback, undo)["status"] == "applied"
        assert any(e["action"] == "change.review" for e in api("/api/events"))
        print(
            "service scope · static review · approval · recheck & rollback · OK",
            flush=True,
        )

    def close(self):
        for n in list(self.procs):
            self.stop(n)
        self.up.shutdown()
        self.up.server_close()
        self.log.close()


if __name__ == "__main__":
    with tempfile.TemporaryDirectory(prefix="xabcio-fleet-") as d:
        f = Fleet(Path(d))
        try:
            f.test()
        except BaseException:
            print((f.root / "test.log").read_text()[-2100:])
            raise
        finally:
            f.close()
