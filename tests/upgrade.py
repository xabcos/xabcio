"""Loopback-only Node drain checks. --systemd exercises real Pingora FD transfer on Linux."""

import base64
import fcntl
import os
import secrets
import shutil
import signal
import socket
import subprocess
import sys
import tempfile
import threading
import time
from http.server import ThreadingHTTPServer
from pathlib import Path

import gateway as g

root = Path(__file__).resolve().parents[1]
binary = Path(sys.argv[1]).resolve()
supervised = "--systemd" in sys.argv
unit = f"xabcio-test-{secrets.token_hex(5)}.service"


def system(*args, check=True):
    return subprocess.run(
        ["systemctl", "--user", *args], timeout=30, check=check
    ).returncode


def setup():
    Path("run").mkdir(mode=0o700)
    for name in ("ca", "node-control"):
        subprocess.run(
            [sys.executable, root / "deploy/identity", "pki", name],
            check=True, stderr=subprocess.DEVNULL,
        )
    g.token = secrets.token_urlsafe(32)
    g.hits, g.proceed = [], threading.Event()
    g.certs()
    ports = set()
    while len(ports) < 5:
        ports.add(g.port())
    g.admin, g.edge, g.https, control, g.tcp = ports
    node = (root / "deploy/node.example.toml").read_text().split("console =")[0]
    Path("node.toml").write_text(node.replace("9447", str(control)))
    Path("xabcio.toml").write_text(f'''[gateway]
listen="127.0.0.1:{g.edge}"
admin="127.0.0.1:{g.admin}"
https="127.0.0.1:{g.https}"
threads=1
[[gateway.tls]]
host="public.local"
cert="public.crt"
key="public.key"
[[streams]]
name="tcp"
listen="127.0.0.1:{g.tcp}"
targets=["127.0.0.1:{up.server_port}"]
[[routes]]
name="test"
host="test.local"
aliases=["public.local"]
path="/"
targets=["127.0.0.1:{up.server_port}"]
''')
    Path("admin.env").write_text(
        f"XABCIO_ADMIN_TOKEN={g.token}\nXABCIO_ADMIN_PORT={g.admin}\nXABCIO_GRACE_SECONDS=6\n"
    )
    shutil.copy2(root / "deploy/reload", "reload")
    shutil.copy2(binary, "xabcio")


def state():
    return g.manage()[1]


def ready():
    for _ in range(100):
        try:
            return state()["pid"]
        except OSError:
            time.sleep(0.05)
    raise AssertionError("node did not start")


def move_tcp(pid):
    # Make the descriptor set differ from the one registered at boot.
    # Both the original process and an upgraded successor must be able to do this.
    old, new = g.tcp, g.port()
    path = Path("xabcio.toml")
    path.write_text(path.read_text().replace(f'listen="127.0.0.1:{old}"', f'listen="127.0.0.1:{new}"'))
    assert g.manage("reload", revision=state()["revision"])[0] == 200
    assert state()["pid"] == pid and g.call(new, "/hot")[0] == 200
    with socket.socket() as probe:
        probe.settimeout(1)
        assert probe.connect_ex(("127.0.0.1", old)) != 0
    g.tcp = new


def run():
    old = ready()
    directory = os.open(".", os.O_RDONLY)
    fcntl.flock(directory, fcntl.LOCK_EX)
    assert g.manage("reload", revision=state()["revision"])[0] == 409
    os.close(directory)
    subprocess.run(["./reload"], check=True, env=dict(os.environ, XABCIO_ADMIN_PORT=str(g.admin)))
    if supervised:
        system("reload", unit)
        assert state()["pid"] == old
        Path("xabcio.next").write_text("#!/bin/sh\nexit 1\n")
        Path("xabcio.next").chmod(0o700)
        assert system("reload", unit, check=False)
        assert state()["pid"] == old and g.call(g.edge)[0] == 200
        assert Path("xabcio.failed").is_file() and not Path("run/xabcio").exists()
        print("candidate rejected, old Node intact", flush=True)
    else:
        result = subprocess.run(
            ["./xabcio", "node", "--upgrade"],
            env=dict(os.environ, XABCIO_ADMIN_TOKEN=g.token),
            timeout=10, capture_output=True,
        )
        assert result.returncode and state()["pid"] == old
    print("write lock, config reload, failed start OK", flush=True)

    move_tcp(old)
    # Keep one SSE, one upgraded WebSocket and a TLS H2 stream on the old worker.
    with socket.create_connection(("127.0.0.1", g.edge), 12) as ws, ws.makefile("rb") as fp:
        nonce = base64.b64encode(os.urandom(16)).decode()
        ws.sendall((
            "GET /ws HTTP/1.1\r\nHost: test.local\r\nConnection: Upgrade\r\nUpgrade: websocket\r\n"
            f"Sec-WebSocket-Key: {nonce}\r\nSec-WebSocket-Version: 13\r\n\r\n"
        ).encode())
        assert b" 101 " in fp.readline()
        while fp.readline() not in (b"", b"\r\n"):
            pass
        tcp, tunnel = g.call(g.tcp, "/keep", raw=True)
        assert tunnel.read(1) == b"A"
        conn, resp = g.call(g.edge, "/keep", raw=True)
        assert resp.read(1) == b"A"
        with subprocess.Popen([
            "curl", "-q", "--noproxy", "*", "--http2", "--no-buffer", "-fsS",
            "--max-time", "14", "--cacert", "public.crt", "--resolve",
            f"public.local:{g.https}:127.0.0.1", "-w", "%{http_version}",
            f"https://public.local:{g.https}/keep",
        ], stdout=subprocess.PIPE) as curl:
            assert curl.stdout.read(1) == b"A"
            if supervised:
                # Force distinct connections and check every result through the handoff.
                shutil.copy2(binary, "xabcio.next")
                with subprocess.Popen(["systemctl", "--user", "reload", unit]) as job:
                    requests = 0
                    while job.poll() is None:
                        assert g.call(g.edge, f"/r{requests}", "POST")[0] == 200
                        requests += 1
                        time.sleep(0.004)
                    assert job.returncode == 0 and requests
                assert state()["pid"] != old and Path("xabcio.previous").is_file()
                assert g.call(g.tcp, "/tcp")[0] == 200
                assert sum(p.startswith("/r") for _, p in g.hits) == requests
                print(f"Node replaced, {requests} POST, no failure or duplicate", flush=True)
            else:
                os.kill(old, signal.SIGTERM)
            time.sleep(0.25)
            ws.sendall(bytes([129, 130, 1, 2, 3, 4, ord("o") ^ 1, ord("k") ^ 2]))
            assert fp.read(8) == b"\x81\x02ok\x88\x02\x03\xf5"
            g.proceed.set()
            assert tunnel.read() == b"B"
            tcp.close()
            assert resp.read() == b"B"
            conn.close()
            assert curl.stdout.read() == b"B2" and curl.wait(3) == 0
    print("existing TCP, HTTP/1 SSE, HTTP/2 TLS SSE and WebSocket frame complete", flush=True)
    if supervised:
        pid = state()["pid"]
        move_tcp(pid)
        shutil.copy2(binary, "xabcio.next")
        system("reload", unit)
        assert state()["pid"] != pid
        assert g.call(g.edge)[0] == 200
        assert g.call(g.tcp, "/after-second-transfer")[0] == 200
        time.sleep(7)
        assert not any(Path(f"/proc/{p}").exists() for p in (old, pid))
        system("is-active", unit)
        assert g.call(g.edge)[0] == 200
        print("second handoff, old processes exited, successor healthy", flush=True)
        stable = state()["pid"]
        system("kill", "--kill-who=main", "--signal=SIGKILL", unit)
        for _ in range(120):
            time.sleep(0.1)
            try:
                if state()["pid"] != stable and g.call(g.edge)[0] == 200:
                    break
            except OSError:
                pass
        else:
            raise AssertionError("systemd did not restart the new generation")
        print("supervised recovery OK", flush=True)
        shutil.copy2(binary, "xabcio.next")
        system("reload", unit)
        started = time.monotonic()
        system("stop", unit)
        assert time.monotonic() - started >= 5.9, "manager skipped Node grace"
        print("systemd stop honored the full grace period", flush=True)


with tempfile.TemporaryDirectory(prefix="xabcio-upgrade-") as temp:
    os.chdir(temp)
    up = ThreadingHTTPServer(("127.0.0.1", 0), g.Upstream)
    threading.Thread(target=up.serve_forever, daemon=True).start()
    setup()
    try:
        if supervised:
            path = Path(os.environ["XDG_RUNTIME_DIR"]) / "systemd/user" / unit
            path.parent.mkdir(parents=True, exist_ok=True)
            path.write_text((root / "deploy/xabcio-node.service").read_text().replace("%h/0/xabcio", temp))
            system("daemon-reload")
            system("start", unit)
        else:
            worker = subprocess.Popen(
                ["./xabcio", "node"],
                env=dict(os.environ, XABCIO_ADMIN_TOKEN=g.token, XABCIO_GRACE_SECONDS="2"),
            )
        run()
    finally:
        if supervised:
            system("stop", unit, check=False)
            path.unlink(missing_ok=True)
            system("daemon-reload")
        elif worker.poll() is None:
            worker.send_signal(signal.SIGINT)
            worker.wait(6)
        up.shutdown()
        up.server_close()
