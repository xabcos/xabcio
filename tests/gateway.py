"""Native end-to-end checks, using only loopback and temporary certificates."""

import base64
import hashlib
import http.client as http
import json
import os
import re
import secrets
import signal
import socket
import ssl
import subprocess
import sys
import tempfile
import threading
import time
from collections import Counter
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path


class Upstream(BaseHTTPRequestHandler):
    protocol_version = "HTTP/1.1"

    def log_message(self, *_):
        pass

    def do_GET(self):
        if self.path == "/ws":
            nonce = self.headers["Sec-WebSocket-Key"]
            digest = hashlib.sha1(
                (nonce + "258EAFA5-E914-47DA-95CA-C5AB0DC85B11").encode()
            ).digest()
            self.send_response(101)
            self.send_header("Upgrade", "websocket")
            self.send_header("Connection", "Upgrade")
            self.send_header("Sec-WebSocket-Accept", base64.b64encode(digest).decode())
            self.end_headers()
            frame = self.rfile.read(8)
            if len(frame) == 8:
                self.wfile.write(
                    bytes(
                        [
                            0x81,
                            2,
                            frame[6] ^ frame[2],
                            frame[7] ^ frame[3],
                            0x88,
                            2,
                            3,
                            245,
                        ]
                    )
                )
            self.close_connection = True
            return
        if self.path == "/pending":
            waiting.set()
            self.close_connection = True
            self.connection.settimeout(3)
            if not self.connection.recv(1):
                abandoned.set()
            return
        if self.path == "/sse":
            self.send_response(200)
            self.send_header("Content-Type", "text/event-stream")
            self.send_header("Connection", "close")
            self.end_headers()
            self.wfile.write(b"data: first\n\n")
            self.wfile.flush()
            self.close_connection = True
            self.connection.settimeout(3)
            if self.connection.recv(32) == b"":
                cancelled.set()
            return
        if self.path == "/keep":
            self.send_response(200)
            self.send_header("Content-Length", "2")
            self.send_header("Content-Type", "Text/Event-Stream; charset=utf-8")
            self.end_headers()
            self.wfile.write(b"A")
            proceed.wait(5)
            self.wfile.write(b"B")
            return
        if self.path == "/chunked":
            # An oversize chunk may be rejected after some bytes have streamed upstream.
            self.rfile.read(1024 * 1024 + 1024)
            self.close_connection = True
            return
        body = self.rfile.read(int(self.headers.get("Content-Length", "0")))
        hits.append((self.server.server_port, self.path))
        self.send_response({"/limit": 429, "/busy": 503}.get(self.path, 200))
        data = json.dumps(
            {
                "port": self.server.server_port,
                "path": self.path,
                "headers": {k.lower(): v for k, v in self.headers.items()},
                "bytes": len(body),
            }
        ).encode()
        self.send_header("Content-Type", "application/json")
        if self.path == "/public/large":
            data = bytes(range(256)) * 4096
        if self.path.startswith("/public"):
            self.send_header("Cache-Control", "public, max-age=10")
        self.send_header("Content-Length", str(len(data)))
        self.end_headers()
        self.wfile.write(data)

    do_POST = do_GET


def port():
    with socket.socket() as sock:
        sock.bind(("127.0.0.1", 0))
        return sock.getsockname()[1]


def call(
    addr, path="/", method="GET", host="test.local", headers=None, body=None, raw=False
):
    conn = http.HTTPConnection("127.0.0.1", addr, timeout=3)
    conn.request(method, path, body=body, headers={"Host": host, **(headers or {})})
    resp = conn.getresponse()
    if raw:
        return conn, resp
    data = resp.read()
    conn.close()
    return resp.status, data, resp.headers


def manage(op="state", **params):
    status, data, _ = call(
        admin,
        "/api/" + op,
        "GET" if not params else "PUT" if op == "config" else "POST",
        host=f"127.0.0.1:{admin}",
        headers={"X-Xabcio": "1", "Authorization": "Bearer " + token},
        body=json.dumps(params).encode() if params else None,
    )
    return status, json.loads(data)


def certs():
    for name in ["public", "private", "client", "console"]:
        # Each short-lived test identity is its own trust anchor. Make its
        # constraints explicit for both LibreSSL and strict OpenSSL clients.
        Path("test.cnf").write_text(f"""[req]
distinguished_name=dn
x509_extensions=identity
[dn]
[identity]
basicConstraints=critical,CA:TRUE,pathlen:0
keyUsage=critical,digitalSignature,keyEncipherment,keyCertSign,cRLSign
subjectAltName=DNS:{name}.local
subjectKeyIdentifier=hash
""")
        subprocess.run(
            [
                "openssl",
                "req",
                "-x509",
                "-newkey",
                "rsa:2048",
                "-config", "test.cnf",
                "-nodes",
                "-days",
                "1",
                "-keyout",
                name + ".key",
                "-out",
                name + ".crt",
                "-subj",
                "/CN=" + name + ".local",
            ],
            stderr=subprocess.DEVNULL,
            check=True,
        )


def tls_get(name, path="/", auth=False, host=None, headers=""):
    ctx = ssl.SSLContext(ssl.PROTOCOL_TLS_CLIENT)
    for server in ["public", "private", "console"]:
        ctx.load_verify_locations(cafile=server + ".crt")
    if auth:
        ctx.load_cert_chain("client.crt", "client.key")
    raw = socket.create_connection(("127.0.0.1", https), timeout=4)
    with raw, ctx.wrap_socket(raw, server_hostname=name) as conn:
        conn.sendall(
            (
                f"GET {path} HTTP/1.1\r\nHost: {host or name}\r\n"
                f"{headers}Connection: close\r\n\r\n"
            ).encode()
        )
        resp = http.HTTPResponse(conn)
        resp.begin()
        return resp.status, resp.read(), resp.headers


def tls(name, auth=False, host=None):
    try:
        return tls_get(name, auth=auth, host=host)[0]
    except (ssl.SSLError, ConnectionError, http.RemoteDisconnected):
        return 0


def console(path, auth="", origin="https://console.local"):
    headers = f"Origin: {origin}\r\nX-Xabcio: 1\r\nAuthorization: Bearer {auth}\r\n"
    return tls_get("console.local", path, headers=headers)


def h2_errors():
    # The expected response must be complete, even when it has no body.
    for host, expected in [("private.local", 421), ("public.local", 403)]:
        result = subprocess.run(
            [
                "curl",
                "--noproxy",
                "*",
                "-sS",
                "--max-time",
                "5",
                "--http2",
                "--cacert",
                "public.crt",
                "--resolve",
                f"public.local:{https}:127.0.0.1",
                "-o",
                os.devnull,
                "-w",
                "%{http_version} %{http_code}",
                "-H",
                f"Host: {host}",
                "-X",
                "OPTIONS",
                "-H",
                "Origin: https://other.local",
                f"https://public.local:{https}/",
            ],
            capture_output=True,
            text=True,
            check=False,
        )
        assert result.stdout == f"2 {expected}" and result.returncode == 0, (
            result.stdout,
            result.stderr,
        )


def stats(name="test"):
    return next(r for r in manage("stats")[1]["routes"] if r["name"] == name)


def file_downloads():
    print("local file ranges and stalled downstream writes", flush=True)
    code, body, _ = call(edge, "/download", headers={"Range": "bytes=1-131074"})
    assert code == 206 and body == (bytes(range(256)) * 513)[1:131075]
    with socket.socket() as client:
        client.settimeout(3)
        client.setsockopt(socket.SOL_SOCKET, socket.SO_RCVBUF, 4096)
        client.connect(("127.0.0.1", edge))
        client.sendall(b"GET /download HTTP/1.1\r\nHost: test.local\r\n\r\n")
        assert b"200" in client.recv(256)
        deadline = time.monotonic() + 4
        while stats("download")["active"]:
            assert time.monotonic() < deadline, "stalled download exceeded write timeout"
            time.sleep(0.05)


def checks():
    for _ in range(100):
        try:
            status, state = manage()
            if status == 200:
                break
        except OSError:
            time.sleep(0.04)
    else:
        raise RuntimeError("admin not ready")
    rev = state["revision"]
    assert state["gateway"]["access_log"] == "errors"
    print("admin isolation and TLS", flush=True)
    assert call(admin, "/api/state", host="other.local")[0] == 403
    assert (
        call(admin, "/api/state", host=f"127.0.0.1:{admin}", headers={"X-Xabcio": "1"})[
            0
        ]
        == 401
    )
    assert call(edge, host="unknown.local")[0] == 404
    assert call(edge, host="private.local")[0] == 404
    assert call(edge, host="console.local")[2]["location"] == "https://console.local/"
    assert call(edge, "/api/state", "POST", host="console.local")[0] == 403
    assert (
        call(edge, host="console.local", headers={"X-Forwarded-Proto": "https"})[0]
        == 403
    )
    assert tls("public.local", host="console.local") == 421
    assert tls("console.local", host="public.local") == 421
    assert console("/")[0] == 200
    for path in ("/llms.txt", "/openapi.json"):
        assert console(path, token)[0] == 404
    assert console("/api/state")[0] == 401
    assert console("/api/state", token, "https://other.local")[0] == 403
    code, data, h = console("/api/state", token)
    assert (
        code == 200
        and json.loads(data)["revision"] == rev
        and h["cache-control"] == "no-store"
    )
    assert token.encode() not in data and h["strict-transport-security"]
    h2_errors()
    assert tls("unknown.local") == 0
    assert tls("public.local") == 200
    assert tls("private.local") == 0
    assert tls("private.local", True) == 200
    assert tls("public.local", host="private.local") == 421
    print("route precedence, headers, CORS, body limit", flush=True)
    assert call(edge, "/special/a?private=" + token)[0] == 204
    assert call(edge, "/special", headers={"User-Agent": "Crawler"})[0] == 403
    assert call(edge, "/special", headers={"User-Agent": "Trusted Crawler"})[0] == 204
    assert call(edge, "/specialty")[0] == 200
    spoofed = {"CF-Connecting-IP": "192.0.2.1", "X-Forwarded-For": "192.0.2.1"}
    assert call(edge, "/internal", headers=spoofed)[0] == 403
    h = {
        "Origin": "https://console.example",
        "Access-Control-Request-Method": "POST",
        "Access-Control-Request-Headers": "Session_Id",
    }
    status, _, headers = call(edge, "/limit", "OPTIONS", headers=h)
    assert status == 204 and headers["Access-Control-Allow-Headers"] == "Session_Id"
    assert (
        call(
            edge, "/limit", "OPTIONS", headers={"Origin": "https://untrusted.example"}
        )[0]
        == 403
    )
    n = len(hits)
    status, data, headers = call(
        edge,
        "/limit",
        "POST",
        "Test.Local:80",
        {
            "Authorization": "Bearer test",
            "session_id": "A",
            "conversation_id": "B",
            "X-Forwarded-For": "192.0.2.1",
            "CF-Connecting-IP": "192.0.2.1",
            "Origin": "https://console.example",
        },
        b"{}",
    )
    assert (
        status == 429
        and len(hits) == n + 1
        and headers["Access-Control-Allow-Origin"] == "https://console.example"
    )
    h = json.loads(data)["headers"]
    assert (
        h["session_id"] == "A"
        and h["conversation_id"] == "B"
        and h["authorization"] == "Bearer test"
    )
    assert h["x-forwarded-for"] == "127.0.0.1" and "cf-connecting-ip" not in h
    assert h["x-real-ip"] == "127.0.0.1" and h["x-forwarded-proto"] == "http"
    code, tls_body, _ = tls_get("public.local")
    assert code == 200 and json.loads(tls_body)["headers"]["x-forwarded-proto"] == "https"
    print("origin and gateway 429/503, no replay", flush=True)
    n = len(hits)
    assert call(edge, "/busy")[0] == 503 and len(hits) == n + 1
    assert call(edge, "/maintenance")[0] == 503
    assert call(edge, "/throttle")[0] == 429
    row = stats()
    assert row["failures"] == 1
    assert row["diagnostics"] == dict(
        upstream_429=1,
        gateway_429=0,
        upstream_5xx=1,
        gateway_5xx=0,
        streams=0,
        no_response=0,
    )
    assert stats("maintenance")["diagnostics"]["gateway_5xx"] == 1
    maintenance = next(r for r in manage()[1]["routes"] if r["name"] == "maintenance")
    assert maintenance["diagnostics"]["configured_5xx"] == 1
    assert stats("throttle")["diagnostics"]["gateway_429"] == 1
    assert (
        call(edge, "/limit", "POST", headers={"Content-Length": str(2**20 + 1)})[0]
        == 413
    )
    conn = http.HTTPConnection("127.0.0.1", edge, timeout=4)
    conn.request(
        "POST",
        "/chunked",
        body=iter([b"x" * 16384] * 65),
        headers={"Host": "test.local"},
        encode_chunked=True,
    )
    assert conn.getresponse().status == 413
    conn.close()
    print("balanced targets and public cache", flush=True)
    assert {json.loads(call(edge)[1])["port"] for _ in range(4)} == {a, b}
    # A held SSE request must stay on its origin while short calls prefer the other.
    conn, resp = call(edge, "/keep", host="least.local", raw=True)
    assert resp.read(1) == b"A"
    assert [t["active"] for t in stats("least")["targets"]] == [1, 0]
    for _ in range(4):
        assert json.loads(call(edge, host="least.local")[1])["port"] == b
        deadline = time.monotonic() + 3
        while stats("least")["targets"][1]["active"]:
            assert time.monotonic() < deadline
            time.sleep(0.01)
    proceed.set()
    assert resp.read() == b"B"
    conn.close()
    proceed.clear()
    deadline = time.monotonic() + 3
    while any(t["active"] for t in stats("least")["targets"]):
        assert time.monotonic() < deadline
        time.sleep(0.02)
    assert {json.loads(call(edge, host="least.local")[1])["port"] for _ in range(4)} == {a, b}
    assert all("active" not in t for t in stats()["targets"])
    print("least_active · SSE isolation, release and fair ties OK", flush=True)
    # Stop the idle origin between scheduled checks. The initial POST must fail
    # exactly once, subsequent calls must prefer the busy but reachable origin.
    assert all(t["health"] == "up" for t in stats("outage")["targets"])
    conn, resp = call(edge, "/keep", host="outage.local", raw=True)
    assert resp.read(1) == b"A"
    spare.close()
    sent = len(hits)
    assert call(edge, "/once", "POST", "outage.local", body=b"one")[0] == 502
    assert len(hits) == sent
    for _ in range(4):
        assert call(edge, "/after", host="outage.local")[0] == 200
    assert hits[sent:] == [(a, "/after")] * 4
    proceed.set()
    assert resp.read() == b"B"
    conn.close()
    proceed.clear()
    print("least_active · connection failure de-prioritized without replay OK", flush=True)
    assert call(edge, "/public")[2]["x-cache-status"] == "MISS"
    assert call(edge, "/public")[2]["x-cache-status"] == "HIT"
    for expected in ("MISS", "HIT"):
        code, data, headers = call(edge, "/public/large")
        assert code == 200 and headers["x-cache-status"] == expected
        assert data == bytes(range(256)) * 4096
    file_downloads()
    assert (
        call(edge, "/public", headers={"Authorization": "Bearer private"})[2].get(
            "x-cache-status"
        )
        != "HIT"
    )
    print("SSE, cancellation and WebSocket", flush=True)
    with socket.create_connection(("127.0.0.1", edge), timeout=3) as pending:
        pending.sendall(b"GET /pending HTTP/1.1\r\nHost: test.local\r\n\r\n")
        assert waiting.wait(2)
        assert stats()["diagnostics"]["streams"] == 0
    assert abandoned.wait(2)
    assert stats()["diagnostics"]["no_response"] == 1
    conn, resp = call(edge, "/sse", raw=True)
    assert resp.readline() == b"data: first\n"
    assert stats()["diagnostics"]["streams"] == 1
    resp.close()
    conn.close()
    assert cancelled.wait(2)
    assert stats()["diagnostics"]["streams"] == 0
    with socket.create_connection(("127.0.0.1", edge), timeout=3) as ws:
        nonce = base64.b64encode(os.urandom(16)).decode()
        ws.sendall(
            (
                "GET /ws HTTP/1.1\r\nHost: test.local\r\nConnection: Upgrade\r\nUpgrade: websocket\r\n"
                f"Sec-WebSocket-Key: {nonce}\r\nSec-WebSocket-Version: 13\r\n\r\n"
            ).encode()
        )
        fp = ws.makefile("rb")
        assert b" 101 " in fp.readline()
        while fp.readline() not in (b"", b"\r\n"):
            pass
        assert stats()["diagnostics"]["streams"] == 1
        ws.sendall(bytes([0x81, 130, 1, 2, 3, 4, ord("o") ^ 1, ord("k") ^ 2]))
        assert fp.read(8) == b"\x81\x02ok\x88\x02\x03\xf5"
        fp.close()
    print("live reload, stale edits, in-flight traffic and rollback", flush=True)
    conn, resp = call(edge, "/keep", raw=True)
    assert resp.read(1) == b"A"
    assert manage("config", source=source + "\n[[routes]]", revision=rev)[0] == 422
    assert (
        manage("config", source=source.replace("threads=1", "threads=3"), revision=rev)[
            0
        ]
        == 422
    )
    changed = source.replace("test.local", "new.local").replace(
        'access_log="errors"', "access_log=true"
    )
    for invalid in ('"typo"', "1", '"true"'):
        bad = source.replace('"errors"', invalid)
        assert manage("validate", source=bad, revision=rev)[0] == 422
    mixed = changed.replace("threads=1", "threads=2")
    assert manage("validate", source=mixed, revision=rev)[0] == 422
    assert manage("validate", source=changed, revision=rev)[0] == 200
    assert Path("test.toml").read_text() == source
    code, published = manage("config", source=changed, revision=rev)
    assert code == 200 and Path("test.toml").read_text() == changed
    assert published["gateway"]["access_log"] is True
    assert published["routes"][0]["diagnostics"]["streams"] == 1
    assert stats()["diagnostics"]["streams"] == 1
    assert call(edge)[0] == 404 and call(edge, host="new.local")[0] == 200
    proceed.set()
    assert resp.read() == b"B"
    conn.close()
    assert manage("config", source=source, revision=rev)[0] == 409
    # Reloading unchanged content must retain the previous rollback target.
    code, reloaded = manage("reload", revision=published["revision"])
    assert code == 200 and reloaded["rollback"]
    assert manage("rollback", revision=published["revision"])[0] == 409
    code, restored = manage("rollback", revision=reloaded["revision"])
    assert code == 200 and restored["gateway"]["access_log"] == "errors"
    assert stats()["diagnostics"]["streams"] == 0
    assert stats()["diagnostics"]["upstream_429"] == 1
    assert Path("test.toml").read_text() == source
    Path("test.toml").write_text(changed)
    rev = manage()[1]["revision"]
    assert manage("config", source=source, revision=rev)[0] == 409
    assert manage("reload", revision=rev)[0] == 200
    assert call(edge, host="new.local")[0] == 200
    print("access logging modes and counters across reloads", flush=True)
    current = manage()[1]
    before = stats("throttle")["diagnostics"]["gateway_429"]
    for mode in ("off", False, "all"):
        candidate = changed.replace("access_log=true", "access_log=" + json.dumps(mode))
        code, current = manage("config", source=candidate, revision=current["revision"])
        assert code == 200 and current["pid"] == state["pid"]
        assert current["gateway"]["access_log"] == mode
        assert call(edge, "/special?private=" + token, host="new.local")[0] == 204
        assert call(edge, "/throttle", host="new.local")[0] == 429
    assert stats("throttle")["diagnostics"]["gateway_429"] == before + 3
    print("SIGTERM stops accepting and lets the current SSE finish", flush=True)
    proceed.clear()
    conn, resp = call(edge, "/keep", host="new.local", raw=True)
    assert resp.read(1) == b"A"
    start = time.monotonic()
    process.terminate()
    for _ in range(100):
        try:
            socket.create_connection(("127.0.0.1", edge), timeout=0.2).close()
        except ConnectionRefusedError:
            break
        except ConnectionResetError:
            # A connection queued at shutdown may reset before the port closes.
            pass
        time.sleep(0.01)
    else:
        raise AssertionError("listener remained open after SIGTERM")
    proceed.set()
    assert resp.read() == b"B"
    conn.close()
    assert process.wait(timeout=9) == 0
    assert time.monotonic() - start >= 1.9


if __name__ == "__main__":
    binary = Path(sys.argv[1] if len(sys.argv) > 1 else "target/debug/xabcio").resolve()
    with tempfile.TemporaryDirectory() as directory:
        os.chdir(directory)
        hits = []
        proceed = threading.Event()
        cancelled = threading.Event()
        waiting = threading.Event()
        abandoned = threading.Event()
        token = secrets.token_hex(24)
        servers = [ThreadingHTTPServer(("127.0.0.1", 0), Upstream) for _ in range(2)]
        for srv in servers:
            threading.Thread(target=srv.serve_forever, daemon=True).start()
        a, b = [s.server_port for s in servers]
        spare = socket.socket()
        spare.bind(("127.0.0.1", 0))
        spare.listen(4)
        edge, admin, https = port(), port(), port()
        certs()
        Path("download.bin").write_bytes(bytes(range(256)) * 65536)
        source = f"""[gateway]
listen="127.0.0.1:{edge}"
admin="127.0.0.1:{admin}"
https="127.0.0.1:{https}"
threads=1
access_log="errors"
files={{download="download.bin"}}
[[gateway.tls]]
host="public.local"
cert="public.crt"
key="public.key"
[[gateway.tls]]
host="private.local"
cert="private.crt"
key="private.key"
client_ca="client.crt"
https_only=true
[[gateway.tls]]
host="console.local"
cert="console.crt"
key="console.key"
admin=true
[[routes]]
name="test"
id="test"
host="test.local"
aliases=["private.local","public.local"]
path="/"
cors=["https://console.example"]
max_body_mib=1
targets=["127.0.0.1:{a}","127.0.0.1:{b}"]
[[routes]]
name="least"
host="least.local"
path="/"
targets=["127.0.0.1:{a}","127.0.0.1:{b}"]
policy.balance="least_active"
[[routes]]
name="outage"
host="outage.local"
path="/"
targets=["127.0.0.1:{a}","127.0.0.1:{spare.getsockname()[1]}"]
policy.balance="least_active"
[[routes]]
name="special"
host="test.local"
path="/special"
policy.status=204
policy.deny_ua="crawler"
policy.allow_ua="trusted crawler"
[[routes]]
name="maintenance"
host="test.local"
path="/maintenance"
policy.status=503
[[routes]]
name="throttle"
host="test.local"
path="/throttle"
policy.status=429
[[routes]]
name="cache"
host="test.local"
path="/public"
targets=["127.0.0.1:{a}"]
policy.public_cache=true
[[routes]]
name="download"
host="test.local"
path="/download"
policy.file="download"
policy.exact=true
timeout_secs=1
[[routes]]
name="internal"
host="test.local"
path="/internal"
policy.status=204
policy.allow_clients=["192.0.2.1"]
"""
        Path("test.toml").write_text(source)
        no_token = os.environ.copy()
        no_token.pop("XABCIO_ADMIN_TOKEN", None)
        result = subprocess.run(
            [binary, "check", "test.toml"],
            env=no_token,
            capture_output=True,
            check=False,
        )
        assert result.returncode != 0 and b"XABCIO_ADMIN_TOKEN" in result.stderr
        env = dict(os.environ, XABCIO_ADMIN_TOKEN=token)
        env.pop("XABCIO_GRACE_SECONDS", None)
        for seconds in (None, "600", "0", "86401", "bad"):
            result = subprocess.run(
                [binary, "check", "test.toml"],
                env=env if seconds is None else dict(env, XABCIO_GRACE_SECONDS=seconds),
                text=True,
                capture_output=True,
            )
            if seconds in (None, "600"):
                assert result.returncode == 0 and f"grace {seconds or 30}s" in result.stderr
            else:
                assert result.returncode != 0 and "XABCIO_GRACE_SECONDS" in result.stderr
        with open("access.log", "w") as log:
            process = subprocess.Popen(
                [binary, "run", "test.toml"],
                env=dict(env, XABCIO_GRACE_SECONDS="2"),
                stdout=log,
            )
        try:
            checks()
        finally:
            if process.poll() is None:
                process.send_signal(signal.SIGINT)
            try:
                process.wait(4)
            except subprocess.TimeoutExpired:
                process.kill()
                process.wait()
            spare.close()
            for srv in servers:
                srv.shutdown()
                srv.server_close()
        lines = Path("access.log").read_text().splitlines()
        # The stream opened in errors mode finishes after switching to true.
        # Only the two subsequent GETs and the shutdown stream log a 200.
        assert Counter(" ".join(line.split()[:3]) for line in lines) == {
            "test POST 429": 1,
            "outage POST 502": 1,
            "test GET 503": 1,
            "test GET 0": 1,
            "maintenance GET 503": 1,
            "throttle GET 429": 2,
            "special GET 204": 1,
            "test GET 200": 3,
        }
        assert all(re.fullmatch(r"\w+ [A-Z]+ \d+ \d+B \d+ms", line) for line in lines)
        assert token not in "\n".join(lines)
        print("all gateway checks passed", flush=True)
