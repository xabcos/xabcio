"""Ephemeral Linux worker for rollout. Secrets and configuration stay on the host."""
import fcntl
import gzip
import hashlib
import http.client
import json
import os
import signal
import socket
import struct
import subprocess
import sys
import tempfile
import time
from pathlib import Path

LIVE = Path("xabcio")
NEXT = Path("xabcio.next")
PREVIOUS = Path("xabcio.previous")
SNAPSHOT = "rollout-%Y%m%d-%H%M%S"
NODE = "xabcio-node.service"
CONTROL = "xabcio-control.service"


class Rejected(Exception):
    pass


def require(ok, message):
    if not ok:
        raise Rejected(message)


def run(*args, timeout=20, env=None):
    try:
        return subprocess.check_output(args, timeout=timeout, env=env, stderr=subprocess.DEVNULL,
                                       stdin=subprocess.DEVNULL, text=True).strip()
    except (subprocess.SubprocessError, OSError) as error:
        raise Rejected(f"{Path(args[0]).name} failed at {args[1]}") from error


def system(*args, timeout=15):
    return run("systemctl", "--user", *args, timeout=timeout)


def pid(unit):
    value = int(system("show", unit, "-p", "MainPID", "--value"))
    require(value > 1 and system("is-active", unit) == "active", "service is not active")
    return value


def digest(path):
    return hashlib.sha256(path.read_bytes()).hexdigest()


def private(path):
    meta = path.lstat()
    return not path.is_symlink() and meta.st_uid == os.getuid() and not meta.st_mode & 0o077


def check_installation(control):
    root = Path.cwd()
    for path in (root, Path("run"), Path("admin.env")):
        require(private(path), f"expected a private {path.name} owned by the service user")
    for path in (LIVE, Path("reload")):
        require(not path.is_symlink() and path.is_file() and os.access(path, os.X_OK)
                and not path.stat().st_mode & 0o022, f"unsafe executable: {path}")
    if control:
        for directory in (Path("data"), Path("backup")):
            if os.path.lexists(directory):
                require(private(directory) and directory.is_dir(), "unsafe Control directory")
    # Check the loaded units, including drop-ins. Deployment copies can be stale.
    for unit in (NODE, CONTROL) if control else (NODE,):
        role = "node" if unit == NODE else "control"
        fields = "WorkingDirectory,ExecStart,ExecReload,EnvironmentFiles,NeedDaemonReload,KillMode,NotifyAccess"
        info = dict(row.split("=", 1) for row in system("show", unit, "-p", fields).splitlines())
        require(info["WorkingDirectory"] == str(root)
                and f"argv[]={root}/xabcio {role} {role}.toml ;" in info["ExecStart"]
                and info["EnvironmentFiles"].startswith(f"{root}/admin.env ")
                and info["NeedDaemonReload"] == "no", f"unexpected {role} service settings")
        if unit == NODE:
            require(f"argv[]={root}/reload --node {NODE} ;" in info.get("ExecReload", "")
                    and info["KillMode"] == "mixed" and info["NotifyAccess"] == "exec",
                    "systemd Node does not support listener handoff")


def capability(path):
    if "security.capability" in os.listxattr(path):
        return os.getxattr(path, "security.capability")


def running_image_matches(data):
    if "executable" in data:
        installed = LIVE.stat()
        return data["executable"] == dict(dev=installed.st_dev, ino=installed.st_ino)
    try:
        return os.path.samefile(f"/proc/{data['pid']}/exe", LIVE)
    except PermissionError:
        # Older Nodes with file capabilities cannot report their inode.
        version = tuple(map(int, data["build"].split(".")))
        return (version < (0, 2, 7) and bool(capability(LIVE))
                and run(str(LIVE.resolve()), "--version") == f"xabcio {data['build']}")


def prepare_capability(path, method):
    if capability(LIVE):
        if method == "docker":
            # This opt-in helper runs only on the production Linux host.
            run("docker", "run", "--rm", "--pull=never", "--network=none", "--read-only",
                "--cap-drop=ALL", "--cap-add=SETFCAP", "--security-opt=no-new-privileges",
                "--mount", f"type=bind,src={path.resolve()},dst=/candidate",
                "xabcio-setcap:1")
        else:
            run("sudo", "-n", "/usr/sbin/setcap", "cap_net_bind_service=ep", str(path.resolve()))
    require(capability(path) == capability(LIVE), "file capabilities do not match")


def restart_control():
    # Snapshot closed redb. Complete this unit even if the SSH client disconnects.
    backup = Path("backup") / time.strftime(SNAPSHOT)
    backup.mkdir(mode=0o700, parents=True)
    run("systemd-run", "--user", "--wait", "--collect", "--quiet",
        "--working-directory=" + str(Path.cwd()), "/bin/sh", "-eu", "-c", """
        umask 077
        trap 'systemctl --user start "$2"' EXIT
        systemctl --user stop "$2"
        cp data/xabcio.redb "$1/xabcio.redb"
        cmp data/xabcio.redb "$1/xabcio.redb"
        """, "snapshot", str(backup), CONTROL, timeout=120)
    require(os.path.samefile(f"/proc/{pid(CONTROL)}/exe", LIVE), "Control did not switch")
    return backup


def rotate_snapshots(latest):
    # Only the exact layout created by restart_control is eligible. Never recurse.
    root = latest.parent
    require(private(root), "unsafe backup directory")
    snapshots = []
    for folder in sorted(root.iterdir()):
        try:
            stamp = time.strptime(folder.name, SNAPSHOT)
        except ValueError:
            continue
        if time.strftime(SNAPSHOT, stamp) != folder.name:
            continue
        db = folder / "xabcio.redb"
        if (private(folder) and folder.is_dir() and list(folder.iterdir()) == [db]
                and private(db) and db.is_file() and db.stat().st_nlink == 1 and db.stat().st_size):
            snapshots.append(folder)
    require(snapshots and snapshots[-1] == latest, "cannot confirm latest Control snapshot")
    for folder in snapshots[:-2]:
        (folder / "xabcio.redb").unlink()
        folder.rmdir()


class Worker:
    def __init__(self):
        env = dict(line.split("=", 1) for line in Path("admin.env").read_text().splitlines()
                   if line.startswith(("XABCIO_ADMIN_TOKEN=", "XABCIO_ADMIN_PORT=")))
        self.token = env["XABCIO_ADMIN_TOKEN"].strip()
        self.port = int(env.get("XABCIO_ADMIN_PORT", "9080"))
        self.control = Path("run/control.sock").is_socket()
        self.promoted = False
        self.previous = None
        self.backup = None
        self.candidate = None
        self.lock = None

    def fleet(self):
        body = json.dumps(dict(method="GET", path="/api/nodes", query="", auth=self.token,
                               client="127.0.0.1", body=None)).encode()
        with socket.socket(socket.AF_UNIX) as conn:
            conn.settimeout(5)
            # Type=exec can be active before Control recreates its local socket.
            try:
                conn.connect("run/control.sock")
            except (FileNotFoundError, ConnectionRefusedError):
                return {}
            conn.sendall(struct.pack("!I", len(body)) + body)
            with conn.makefile("rb") as stream:
                length, = struct.unpack("!I", stream.read(4))
                require(length <= 4 * 1024 * 1024, "invalid Control message")
                reply = json.loads(stream.read(length))
        require(reply["code"] == 200, "Control refused the health check")
        return {n["id"]: n["revision"] for n in reply["data"] if n["online"]}

    def snapshot(self):
        conn = http.client.HTTPConnection("127.0.0.1", self.port, timeout=5)
        try:
            conn.request("GET", "/api/state", headers={"X-Xabcio": "1",
                         "Authorization": "Bearer " + self.token})
            response = conn.getresponse()
            require(response.status == 200, "local admin check failed")
            return json.loads(response.read())
        finally:
            conn.close()

    def state(self, wait_tcp=False):
        data = self.snapshot()
        # The installed reload helper waits for HTTP probes. A newly promoted
        # process may still be finishing its first TCP checks.
        if wait_tcp:
            deadline = time.monotonic() + 5
            while any(t["health"] == "pending"
                      for r in data.get("streams", []) for t in r["targets"]):
                if time.monotonic() >= deadline:
                    break
                time.sleep(0.1)
                data = self.snapshot()
        require(data["pid"] == pid(NODE), "systemd and admin PID differ")
        require(running_image_matches(data),
                "running Node differs from the installed binary")
        require(data["source"].encode() == Path("xabcio.toml").read_bytes(),
                "disk configuration differs from the running snapshot")
        targets = set()
        streams = data.get("streams", [])
        for route in data["routes"] + streams:
            for target in route["targets"]:
                require(target["health"] == "up", "unhealthy upstream")
                targets.add(target["addr"])
        if self.promoted:
            for route in data["routes"]:
                counts = route["diagnostics"]
                require(counts["gateway_5xx"] == counts.get("configured_5xx", 0),
                        "new Node reported unexpected gateway 5xx")
        return dict(pid=data["pid"], build=data["build"], revision=data["revision"],
                    routes=len(data["routes"]) + len(streams), targets=len(targets), digest=digest(LIVE))

    def inspect(self, control, lock):
        require(self.control == control, "unexpected Control host")
        check_installation(control)
        if control:
            pid(CONTROL)
        if lock:
            self.lock = open("run/upgrade.lock", "a")
            fcntl.flock(self.lock, fcntl.LOCK_EX | fcntl.LOCK_NB)
        self.before = self.state()
        return self.before

    def unchanged(self):
        require(self.lock and self.before == self.state(), "Node changed during preparation")
        require(not any(os.path.lexists(p) for p in [NEXT, "run/xabcio", "run/upgrade.sock"]),
                "another upgrade is pending")
        require(digest(Path("reload")) == self.reload_hash, "unexpected reload helper")
        require(all(digest(path) == value for path, value in self.files.items()),
                "node settings changed during preparation")

    def stage(self, payload, binary_sha, capability, reload):
        self.reload_hash = reload
        files = [Path("node.toml"), Path("admin.env")]
        if self.control:
            files.append(Path("control.toml"))
        self.files = {p: digest(p) for p in files}
        self.unchanged()
        if binary_sha != self.before["digest"]:
            group = system("show", NODE, "-p", "ControlGroup", "--value")
            procs = Path("/sys/fs/cgroup") / group.lstrip("/") / "cgroup.procs"
            if group and procs.exists():
                require(procs.read_text().split() == [str(self.before["pid"])],
                        "wait for the previous Node to finish draining before another handoff")
        if self.control:
            require(Path("data/xabcio.redb").is_file(), "expected default Control database")
        self.tmp = tempfile.TemporaryDirectory(dir="run", prefix="rollout-")
        path = Path(self.tmp.name) / "candidate"
        data = gzip.decompress(payload)
        require(hashlib.sha256(data).hexdigest() == binary_sha, "artifact digest mismatch")
        path.write_bytes(data)
        path.chmod(0o700)
        prepare_capability(path, capability)
        require(digest(path) == binary_sha, "staged binary changed")
        version = run(str(path), "--version").split()
        require(len(version) == 2 and version[0] == "xabcio", "unexpected candidate")
        run(str(path), "check", "xabcio.toml", env=dict(os.environ, XABCIO_ADMIN_TOKEN=self.token))
        self.expected = binary_sha
        self.version = version[1]
        self.candidate = path
        same = binary_sha == self.before["digest"]
        return dict(version=self.version, operation="skip" if same else "reload")

    def apply(self):
        require(self.candidate, "candidate missing")
        self.unchanged()
        require(digest(self.candidate) == self.expected, "candidate changed")
        if self.expected != self.before["digest"]:
            old = LIVE.stat()
            os.link(self.candidate, NEXT)
            try:
                system("reload", NODE, timeout=90)
            finally:
                if NEXT.exists() and NEXT.samefile(self.candidate):
                    NEXT.unlink()
            require(pid(NODE) != self.before["pid"], "Node handoff not confirmed")
            self.previous = (self.before["pid"], self.before["digest"], old)
            self.promoted = True
        current = self.state(wait_tcp=self.promoted)
        require(current["digest"] == self.expected and current["build"] == self.version,
                "incorrect Node build")
        if self.control and not os.path.samefile(f"/proc/{pid(CONTROL)}/exe", LIVE):
            self.backup = restart_control()
        self.installed = current
        return current

    def drained(self):
        if self.previous is None:
            return True
        try:
            os.kill(self.previous[0], 0)
        except ProcessLookupError:
            return True
        return False

    def finish(self):
        if not self.previous and not self.backup:
            return
        require(self.drained() and self.before == self.installed, "handoff still pending")
        check_installation(self.control)
        self.unchanged()
        if self.control:
            require(os.path.samefile(f"/proc/{pid(CONTROL)}/exe", LIVE), "Control changed")
        if self.previous:
            _, checksum, old = self.previous
            require(os.path.samestat(PREVIOUS.lstat(), old) and digest(PREVIOUS) == checksum,
                    "rollback binary changed")
        if self.backup:
            rotate_snapshots(self.backup)
            self.backup = None
        if self.previous:
            PREVIOUS.unlink()
            self.previous = None


def main():
    os.umask(0o077)
    signal.signal(signal.SIGHUP, signal.SIG_IGN)
    worker = Worker()
    methods = {"inspect": worker.inspect, "stage": worker.stage, "apply": worker.apply,
               "fleet": worker.fleet, "drained": worker.drained, "finish": worker.finish}
    stream = sys.stdin.buffer
    for line in stream:
        signal.alarm(300)
        request = json.loads(line)
        method = methods[request.pop("command")]
        size = request.pop("size")
        if size:
            request["payload"] = stream.read(size)
        print(json.dumps(method(**request)), flush=True)
        signal.alarm(0)


if __name__ == "__main__":
    try:
        main()
    except Exception as error:
        # Remote commands may include paths or credentials. Return only safe diagnostics.
        message = str(error) if isinstance(error, Rejected) else type(error).__name__
        print(json.dumps({"error": message}), flush=True)
        sys.exit(1)
