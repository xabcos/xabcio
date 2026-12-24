"""Exercise a real release on disposable user services and loopback ports (Linux)."""
import gzip
import hashlib
import os
import secrets
import shutil
import subprocess
import sys
import tempfile
import time
from pathlib import Path

import gateway as g

root = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(root / "deploy"))
import remote

binary = Path(sys.argv[1]).resolve()
previous = Path(sys.argv[2]).resolve() if len(sys.argv) > 2 else None
prefix = "xabcio-ci-" + secrets.token_hex(6)
remote.NODE = prefix + "-node.service"
remote.CONTROL = prefix + "-control.service"
units = Path(os.environ["XDG_RUNTIME_DIR"]) / "systemd/user"


def wait_until(probe):
    for _ in range(100):
        try:
            if probe():
                return
        except (OSError, remote.Rejected):
            pass
        time.sleep(0.2)
    raise TimeoutError("test services did not become ready")


def setup():
    os.umask(0o077)
    Path("run").mkdir(mode=0o700)
    Path("data").mkdir(mode=0o700)
    for name in ("ca", "control", "node-control"):
        subprocess.run([sys.executable, root / "deploy/identity", "pki", name],
                       check=True, stderr=subprocess.DEVNULL)
    ports = set()
    while len(ports) < 4:
        ports.add(g.port())
    admin, edge, https, link = ports
    for name in ("control", "node"):
        template = (root / f"deploy/{name}.example.toml").read_text()
        Path(name + ".toml").write_text(template.replace("9447", str(link)))
    Path("admin.env").write_text(
        f"XABCIO_ADMIN_TOKEN={secrets.token_hex(32)}\nXABCIO_ADMIN_PORT={admin}\n"
        "XABCIO_GRACE_SECONDS=3\n"
    )
    Path("xabcio.toml").write_text(f'''[gateway]
listen="127.0.0.1:{edge}"
admin="127.0.0.1:{admin}"
https="127.0.0.1:{https}"
threads=1
[[gateway.tls]]
host="control.xabcio.internal"
cert="pki/control.pem"
key="pki/control.key"
admin=true
[[routes]]
name="health"
host="test.local"
path="/"
policy.status=204
[[routes]]
name="maintenance"
host="test.local"
path="/maintenance"
policy.status=503
''')
    shutil.copy2(root / "deploy/reload", "reload")
    shutil.copyfile(previous or binary, "xabcio")
    if not previous:
        # Give the old test fixture a distinct digest without rebuilding the application.
        with open("xabcio", "ab") as f:
            f.write(b"previous test build\n")
    Path("xabcio").chmod(0o700)
    if os.environ.get("XABCIO_TEST_SETCAP") == "1":
        subprocess.run(["sudo", "-n", "/usr/sbin/setcap", "cap_net_bind_service=ep",
                        str(remote.LIVE.resolve())], check=True)
        assert remote.capability(remote.LIVE)
    units.mkdir(exist_ok=True, parents=True)
    for name, unit in (("control", remote.CONTROL), ("node", remote.NODE)):
        text = (root / f"deploy/xabcio-{name}.service").read_text()
        (units / unit).write_text(text.replace("%h/0/xabcio", str(Path.cwd())))
    remote.system("daemon-reload")
    remote.system("start", remote.CONTROL, remote.NODE)
    return edge


def test(edge):
    wait_until(Path("run/control.sock").is_socket)
    worker = remote.Worker()
    wait_until(lambda: worker.fleet().get("control"))
    before = worker.inspect(control=True, lock=True)
    for year in (2000, 2001):
        snapshot = Path(f"backup/rollout-{year}0101-000000")
        snapshot.mkdir(parents=True)
        (snapshot / "xabcio.redb").write_bytes(b"old snapshot")
    assert g.call(edge)[0] == 204
    old = remote.pid(remote.CONTROL)
    data = binary.read_bytes()
    params = dict(payload=gzip.compress(data, compresslevel=1),
                  binary_sha=hashlib.sha256(data).hexdigest(), capability="sudo",
                  reload=remote.digest(Path("reload")))
    assert worker.stage(**params)["operation"] == "reload"
    assert worker.state() == before and not remote.NEXT.exists()
    after = worker.apply()
    wait_until(lambda: worker.fleet().get("control") == after["revision"])
    assert before["pid"] != after["pid"] and remote.pid(remote.CONTROL) != old
    assert after["digest"] == params["binary_sha"] and g.call(edge)[0] == 204
    assert g.call(edge, "/maintenance")[0] == 503
    assert remote.digest(Path("xabcio.previous")) == before["digest"]
    assert len(list(Path("backup").glob("*/xabcio.redb"))) == 3
    wait_until(worker.drained)
    assert worker.inspect(control=True, lock=False) == after
    worker.finish()
    assert not remote.PREVIOUS.exists()
    remaining = sorted(Path("backup").glob("*/xabcio.redb"))
    assert len(remaining) == 2 and remaining[0].parent.name == "rollout-20010101-000000"
    assert remaining[1].stat().st_size
    assert worker.stage(**params)["operation"] == "skip"
    assert worker.apply() == after
    worker.finish()
    assert sorted(Path("backup").glob("*/xabcio.redb")) == remaining
    print("Node handoff, drain, snapshot rotation, reconnect and repeat deployment OK")


with tempfile.TemporaryDirectory(prefix="xio-ci-", dir=Path.home()) as work:
    os.chdir(work)
    try:
        test(setup())
    finally:
        subprocess.run(["systemctl", "--user", "stop", remote.NODE, remote.CONTROL], check=False)
        for unit in (remote.NODE, remote.CONTROL):
            (units / unit).unlink(missing_ok=True)
        remote.system("daemon-reload")
        os.chdir(root)
