"""Native loopback TCP, TLS passthrough and SNI integration checks."""
import os
import secrets
import signal
import socket
import socketserver
import ssl
import subprocess
import sys
import tempfile
import threading
import time
from contextlib import ExitStack, contextmanager
from pathlib import Path

import gateway as g


class Origin(socketserver.BaseRequestHandler):
    def handle(self):
        sock = self.request
        sock.settimeout(6)
        try:
            if self.server.context:
                sock = self.server.context.wrap_socket(sock, server_side=True)
            with sock:
                sock.sendall(self.server.label)
                while data := sock.recv(65536):
                    sock.sendall(data)
                if not self.server.context:
                    sock.sendall(b"end")
        except OSError:
            pass  # Includes empty TCP health probes.


@contextmanager
def origin(label, cert=None):
    with socketserver.ThreadingTCPServer(("127.0.0.1", 0), Origin) as server:
        server.daemon_threads = True
        server.label, server.context = label, None
        if cert:
            server.context = ssl.SSLContext(ssl.PROTOCOL_TLS_SERVER)
            server.context.load_cert_chain(cert + ".crt", cert + ".key")
        threading.Thread(target=server.serve_forever, daemon=True).start()
        try:
            yield server.server_address[1]
        finally:
            server.shutdown()


def connect(port):
    return socket.create_connection(("127.0.0.1", port), timeout=4)


def receive(sock, size):
    buf = bytearray()
    while len(buf) < size:
        chunk = sock.recv(size - len(buf))
        assert chunk, (len(buf), size)
        buf.extend(chunk)
    return bytes(buf)


def closed(sock):
    try:
        assert sock.recv(1) == b""
    except ConnectionResetError:
        pass


def hello(name):
    ctx = ssl.create_default_context()
    if name is None:
        ctx.check_hostname = False  # Generate only a ClientHello without SNI.
    output = ssl.MemoryBIO()
    client = ctx.wrap_bio(ssl.MemoryBIO(), output, server_hostname=name)
    try:
        client.do_handshake()
    except ssl.SSLWantReadError:
        pass
    return output.read()


def wait(check):
    end = time.monotonic() + 5
    while time.monotonic() < end:
        try:
            if check():
                return
        except ConnectionError:
            pass
        time.sleep(0.04)
    raise AssertionError("timed out")


def run(binary):
    with tempfile.TemporaryDirectory() as folder, ExitStack() as stack:
        cwd = Path.cwd()
        stack.callback(os.chdir, cwd)
        os.chdir(folder)
        g.certs()
        g.token = secrets.token_urlsafe(32)
        a, b = (stack.enter_context(origin(label)) for label in [b"A", b"B"])
        public = stack.enter_context(origin(b"P", "public"))
        private = stack.enter_context(origin(b"S", "private"))
        ports = set()
        while len(ports) < 11:
            ports.add(g.port())
        g.admin, edge, tcp, tls, rr, idle, deny, raw_tls, limit, least, extra = ports
        unavailable = stack.enter_context(socket.socket())
        unavailable.bind(("127.0.0.1", 0))
        dead = unavailable.getsockname()[1]
        source = f'[gateway]\nlisten="127.0.0.1:{edge}"\nadmin="127.0.0.1:{g.admin}"\nthreads=1\n'

        def rule(name, listen, *targets, **opts):
            text = f'\n[[streams]]\nname="{name}"\nlisten="127.0.0.1:{listen}"\n'
            text += 'targets=[' + ','.join(f'"127.0.0.1:{p}"' for p in targets) + ']\n'
            return text + ''.join(f'{k}={v!r}\n' for k, v in opts.items())

        source += 'trusted_proxies=["127.0.0.1/32"]\n'
        source += rule("plain", tcp, a, allow_clients=["127.0.0.0/8"])
        source += rule("rr", rr, a, dead, b)
        source += rule("least", least, a, b, balance="least_active").rstrip() + " # hand-written policy\n"
        source += rule("idle", idle, a, timeout_secs=1)
        source += rule("blocked", deny, b, allow_clients=["192.0.2.0/24"])
        source += rule("limited", limit, b, max_connections=1)
        source += rule("raw_tls", raw_tls, public)
        source += rule("one", tls, public, sni="Public.Local")
        source += rule("two", tls, private, sni="private.local")
        source += rule("replay", tls, b, sni="echo.local")
        source += rule("dead", tls, dead, sni="offline.local")
        source += '\n[[routes]]\nname="ok"\nhost="*"\npath="/"\npolicy.status=204\n'
        config = Path("xabcio.toml")
        config.write_text(source)
        env = dict(os.environ, XABCIO_ADMIN_TOKEN=g.token, XABCIO_GRACE_SECONDS="2")
        with socket.socket() as occupied:
            occupied.bind(("127.0.0.1", tcp))
            occupied.listen(1)
            subprocess.run([binary, "check"], check=True, env=env)
            result = subprocess.run([binary, "run"], env=env, capture_output=True, timeout=4)
            assert result.returncode != 0 and str(tcp).encode() in result.stderr
        process = subprocess.Popen([binary, "run"], env=env)
        try:
            def stats():
                return {r["name"]: r for r in g.manage("stats")[1]["streams"]}

            wait(lambda: [t["health"] for t in stats()["rr"]["targets"]] == ["up", "down", "up"])
            assert g.call(edge)[0] == 204
            state = g.manage()[1]
            assert len(state["streams"]) == 11 and "rule" not in stats()["plain"]
            rev = state["revision"]
            assert g.manage("me")[1] == {"mode": "standalone", "role": "owner"}
            # Preview a rename and reset to the default balance without dropping
            # the operator's comment, touching other rules or writing the file.
            edit = dict(name="least", rule=dict(name="renamed", listen=f"127.0.0.1:{least}",
                        targets=[f"127.0.0.1:{b}"]))
            code, preview = g.manage("validate", revision=rev, stream=edit)
            assert code == 200 and "round_robin" in preview["source"]
            assert "# hand-written policy" in preview["source"] and "renamed" in preview["source"]
            assert "max_connections=1" in preview["source"] and "connect_secs" not in preview["source"]
            if sys.platform == "linux":
                wider = source.replace(f'listen="127.0.0.1:{tcp}"', f'listen="0.0.0.0:{tcp}"')
                assert g.manage("validate", revision=rev, source=wider)[0] == 422
            for bad in (
                rule("other", tcp, a),
                rule("conflict", edge, b),
                rule("conflict", g.admin, b),
                rule("mix", tls, a),
                rule("duplicate", tls, a, sni="public.LOCAL"),
                rule("bad", tls, b, sni="*.local"),
                rule("new", tls, g.admin, sni="bad.local"),
                rule("new", tls, tcp, sni="loop.local"),
                rule("new", tls, a, sni="bad.local", timeout_secs=0),
                rule("new", tls, a, sni="bad.local", connect_secs=301),
                rule("new", tls, a, sni="bad.local").replace('targets=["', 'targets=["tcp://'),
                rule("new", tls, a, sni="bad.local").replace('targets=["', 'targets=["https://'),
            ):
                assert g.manage("config", revision=rev, source=source+bad)[0] == 422, bad
            assert config.read_text() == source and g.manage()[1]["revision"] == rev
            def unbound(port):
                with socket.socket() as probe:
                    probe.settimeout(1)
                    assert probe.connect_ex(("127.0.0.1", port)) != 0, port

            # Previews and rejected batches never open a new port.
            add = source + rule("hot", extra, a)
            assert g.manage("validate", revision=rev, source=add)[0] == 200
            unbound(extra)
            with socket.socket() as busy:
                busy.bind(("127.0.0.1", extra))
                busy.listen()
                for op in ("validate", "config"):
                    assert g.manage(op, revision=rev, source=add)[0] == 422
                spare = g.port()
                assert g.manage("config", revision=rev, source=add + rule("more", spare, b))[0] == 422
                unbound(spare)
            config.write_text(source + "# concurrent edit\n")
            assert g.manage("config", revision=rev, source=add)[0] == 409
            unbound(extra)
            config.write_text(source)
            assert g.manage()[1]["revision"] == rev
            code, live = g.manage("config", revision=rev, source=add)
            assert code == 200 and live["pid"] == state["pid"]
            with connect(extra) as held:
                assert held.recv(1) == b"A"
                code, removed = g.manage("rollback", revision=live["revision"])
                assert code == 200
                unbound(extra)
                held.sendall(b"active")
                assert receive(held, 6) == b"active"
                code, again = g.manage("rollback", revision=removed["revision"])
                assert code == 200
                with connect(extra) as fresh:
                    assert fresh.recv(1) == b"A"
                code, back = g.manage("rollback", revision=again["revision"])
                assert code == 200
                rev = back["revision"]
                unbound(extra)
            assert config.read_text() == source and g.call(edge)[0] == 204
            print("TCP · hot add, occupied port, disk conflict, removal, active tunnel & rollback OK", flush=True)
            # HTTP uses the trusted forwarded client for allow and both IPs for deny.
            access = dict(allow_clients=["192.0.2.0/24", "2001:db8::1"], deny=["192.0.2.8"])
            for malformed in (None, {}, dict(access, deny=["::/129"])):
                assert g.manage("config", revision=rev, edit=dict(index=0, ip_access=malformed))[0] == 400
            code, live = g.manage("config", revision=rev, edit=dict(index=0, ip_access=access))
            assert code == 200 and g.call(edge)[0] == 403
            for addr, expected in [("192.0.2.4", 204), ("::ffff:192.0.2.8", 403),
                                   ("2001:db8::1", 204), ("2001:db8::2", 403)]:
                assert g.call(edge, headers={"CF-Connecting-IP": addr})[0] == expected
            code, back = g.manage("rollback", revision=live["revision"])
            assert code == 200 and config.read_text() == source
            rev = back["revision"]
            # Reject new raw and SNI connections while keeping a live tunnel.
            blocked = source.replace("allow_clients=['127.0.0.0/8']", "allow_clients=['127.0.0.0/8']\ndeny=['127.0.0.1']")
            blocked = blocked.replace("sni='echo.local'", "sni='echo.local'\ndeny=['127.0.0.0/8']")
            with connect(tcp) as held:
                assert held.recv(1) == b"A"
                code, live = g.manage("config", revision=rev, source=blocked)
                assert code == 200
                with connect(tcp) as fresh:
                    closed(fresh)
                with connect(tls) as fresh:
                    fresh.sendall(hello("echo.local"))
                    closed(fresh)
                assert stats()["plain"]["denied"] == stats()["replay"]["denied"] == 1
                held.sendall(b"existing")
                assert receive(held, 8) == b"existing"
                code, back = g.manage("rollback", revision=live["revision"])
                assert code == 200 and config.read_text() == source
                rev = back["revision"]
            print("IP access · trusted client, raw TCP, SNI, deny priority and established tunnels OK", flush=True)
            with connect(tcp) as sock:
                assert sock.recv(1) == b"A"  # server-first protocol
                data = os.urandom(384 * 1024)
                sender = threading.Thread(target=sock.sendall, args=(data,))
                sender.start()
                assert receive(sock, len(data)) == data
                sender.join()
                sock.shutdown(socket.SHUT_WR)
                assert receive(sock, 3) == b"end"
                closed(sock)
            for label in b"ABAB":
                with connect(rr) as sock:
                    assert sock.recv(1) == bytes([label])
            with connect(least) as held:
                assert held.recv(1) == b"A"
                for _ in range(4):
                    with connect(least) as new:
                        assert new.recv(1) == b"B"
                    wait(lambda: stats()["least"]["active"] == 1)
                assert [t["active"] for t in stats()["least"]["targets"]] == [1, 0]
            wait(lambda: stats()["least"]["active"] == 0)
            assert stats()["least"]["failovers"] == 0
            print("TCP · least_active selects the idle upstream, releases load OK", flush=True)
            with connect(deny) as sock:
                closed(sock)
            with connect(limit) as first:
                assert first.recv(1) == b"B"
                with connect(limit) as second:
                    closed(second)
                assert stats()["limited"]["active"] == 1
            wait(lambda: stats()["limited"]["active"] == 0)
            with connect(limit) as sock:
                assert sock.recv(1) == b"B"
            assert stats()["limited"]["denied"] == stats()["blocked"]["denied"] == 1
            print("TCP · byte relay, half-close, ACL, connection cap, round robin & down peer OK", flush=True)

            for port, name, label in [(raw_tls, "public", b"P"), (tls, "public", b"P"), (tls, "private", b"S")]:
                ctx = ssl.create_default_context(cafile=name+".crt")
                with ctx.wrap_socket(connect(port), server_hostname=name+".local") as sock:
                    assert sock.recv(1) == label
                    sock.sendall(b"payload")
                    assert receive(sock, 7) == b"payload"
            # Split the actual ClientHello across TLS records and TCP reads.
            msg = hello("ECHO.local")
            size = int.from_bytes(msg[3:5], "big")
            assert size == len(msg)-5 and size > 40
            msg = msg[:3]+(32).to_bytes(2, "big")+msg[5:37]+msg[:3]+(size-32).to_bytes(2, "big")+msg[37:]
            msg += b"coalesced bytes"
            with connect(tls) as sock:
                for part in [msg[:2], msg[2:37], msg[37:48], msg[48:]]:
                    sock.sendall(part)
                    time.sleep(0.015)
                assert receive(sock, len(msg)+1) == b"B"+msg
            for bad in [hello(None), hello("unknown.local"), b"GET / HTTP/1.0\r\n\r\n"]:
                with connect(tls) as sock:
                    sock.sendall(bad)
                    closed(sock)
            with connect(tls) as sock:
                sock.sendall(hello("offline.local"))
                closed(sock)
            wait(lambda: stats()["dead"]["failures"] == 1)
            with connect(tls) as slow:
                slow.settimeout(7)
                slow.sendall(b"\x16")
                started = time.monotonic()
                closed(slow)
                assert 4.5 <= time.monotonic()-started < 6.8
            print("TLS · backend certificates, SNI, fragmented ClientHello, exact replay & rejection OK", flush=True)

            with connect(idle) as sock:
                assert sock.recv(1) == b"A"
                for _ in range(4):
                    time.sleep(0.38)
                    sock.sendall(b"x")
                    assert sock.recv(1) == b"x"
                closed(sock)
            wait(lambda: stats()["idle"]["active"] == 0)
            assert stats()["idle"]["failures"] == 0
            with connect(tcp) as current:
                assert current.recv(1) == b"A"
                next_src = source.replace(f':{a}"', f':{b}"', 1) + rule("added", tls, a, sni="add.local")
                next_src = next_src.replace("max_connections=1", "max_connections=1\ntimeout_secs=20")
                code, data = g.manage("validate", revision=rev, source=next_src)
                assert code == 200 and data["stream_count"] == 12
                with connect(limit) as busy:
                    assert busy.recv(1) == b"B"
                    code, new = g.manage("config", revision=rev, source=next_src)
                    assert code == 200 and new["streams"][0]["active"] == 1
                    with connect(limit) as extra_conn:
                        closed(extra_conn)
                    assert stats()["limited"]["denied"] == 2
                with connect(tcp) as fresh:
                    assert fresh.recv(1) == b"B"
                with connect(tls) as fresh:
                    fresh.sendall(hello("add.local"))
                    assert fresh.recv(1) == b"A"
                assert g.manage("rollback", revision=new["revision"])[0] == 200
                assert config.read_text() == source
                with connect(tcp) as fresh:
                    assert fresh.recv(1) == b"A"
                process.send_signal(signal.SIGTERM)
                time.sleep(0.18)
                current.sendall(b"still here")
                assert receive(current, 10) == b"still here"
            assert process.wait(timeout=6) == 0
            print("TCP · idle timeout, live update, rollback and drain OK", flush=True)
        finally:
            if process.poll() is None:
                process.send_signal(signal.SIGINT)
                process.wait(timeout=6)


if __name__ == "__main__":
    run(Path(sys.argv[1]).resolve())
