"""Native tests for fleet ordering, release checks and fail-stop behavior. No SSH."""
import argparse
import contextlib
import hashlib
import importlib.machinery
import importlib.util
import io
import json
import os
import tempfile
import unittest
from pathlib import Path
from unittest.mock import Mock, patch

source = Path(__file__).resolve().parents[1] / "deploy/rollout"
loader = importlib.machinery.SourceFileLoader("rollout", str(source))
rollout = importlib.util.module_from_spec(importlib.util.spec_from_loader("rollout", loader))
loader.exec_module(rollout)
spec = importlib.util.spec_from_file_location("remote", source.with_name("remote.py"))
remote = importlib.util.module_from_spec(spec)
spec.loader.exec_module(remote)


class NodeHealthTest(unittest.TestCase):
    def state(self, *health, same_binary=True, tcp=None, wait_tcp=False, **counts):
        worker = remote.Worker.__new__(remote.Worker)
        worker.port, worker.token, worker.promoted = 9080, "test", True
        response = Mock(status=200)
        routes = [dict(targets=[dict(addr="shared", health=h)], diagnostics=dict(gateway_5xx=0))
                  for h in health]
        routes.append(dict(targets=[], diagnostics=counts or dict(gateway_5xx=0)))
        state = dict(pid=42, build="test", revision="1", source="config", routes=routes)
        def report(status):
            if status:
                state["streams"] = [dict(targets=[dict(addr="tcp", health=status)])]
            return json.dumps(state)
        response.read.side_effect = [report(t) for t in (tcp if isinstance(tcp, list) else [tcp])]
        with patch.object(remote.http.client, "HTTPConnection") as client, \
                patch.object(remote, "pid", return_value=42), \
                patch.object(remote.os.path, "samefile", return_value=same_binary), \
                patch.object(Path, "read_bytes", return_value=b"config"):
            client.return_value.getresponse.return_value = response
            return worker.state(wait_tcp=wait_tcp)

    def test_shared_target_checked_before_counting(self):
        self.assertEqual(self.state("up", "up")["targets"], 1)
        for bad in ("pending", "down"):
            for targets in (("up", bad), (bad, "up")):
                with self.assertRaisesRegex(remote.Rejected, "unhealthy upstream"):
                    self.state(*targets)

    def test_tcp_upstreams_count_and_gate_rollout(self):
        self.assertEqual(self.state("up", tcp="up")["targets"], 2)
        for bad in ("pending", "down"):
            with self.assertRaisesRegex(remote.Rejected, "unhealthy upstream"):
                self.state("up", tcp=bad)

    def test_tcp_startup_wait_is_bounded_and_does_not_accept_failure(self):
        with patch.object(remote.time, "sleep"):
            self.assertEqual(self.state("up", tcp=["pending", "up"], wait_tcp=True)["targets"], 2)
            with self.assertRaisesRegex(remote.Rejected, "unhealthy upstream"):
                self.state("up", tcp=["pending", "down"], wait_tcp=True)
            with patch.object(remote.time, "monotonic", side_effect=[10, 16]):
                with self.assertRaisesRegex(remote.Rejected, "unhealthy upstream"):
                    self.state("up", tcp="pending", wait_tcp=True)

    def test_only_configured_responses_are_expected(self):
        self.state(gateway_5xx=3, configured_5xx=3)
        for counts in [dict(gateway_5xx=1), dict(gateway_5xx=4, configured_5xx=3)]:
            with self.assertRaisesRegex(remote.Rejected, "unexpected gateway 5xx"):
                self.state(**counts)

    def test_mismatched_running_image(self):
        with self.assertRaisesRegex(remote.Rejected, "installed binary"):
            self.state(same_binary=False)

    def test_node_reports_its_own_executable(self):
        installed = source.stat()
        identity = dict(dev=installed.st_dev, ino=installed.st_ino)
        with patch.object(remote, "LIVE", source):
            self.assertTrue(remote.running_image_matches(dict(executable=identity)))
            identity["ino"] += 1
            self.assertFalse(remote.running_image_matches(dict(executable=identity)))

    def test_legacy_image_fallback_is_limited_to_restricted_capable_nodes(self):
        with patch.object(remote.os.path, "samefile", side_effect=PermissionError), \
                patch.object(remote, "capability", return_value=b"cap") as capability, \
                patch.object(remote, "run", return_value="xabcio 0.2.6") as version:
            self.assertTrue(remote.running_image_matches(dict(pid=42, build="0.2.6")))
            self.assertFalse(remote.running_image_matches(dict(pid=42, build="0.2.5")))
            version.return_value = "xabcio 0.2.7"
            self.assertFalse(remote.running_image_matches(dict(pid=42, build="0.2.7")))
            capability.return_value = None
            version.return_value = "xabcio 0.2.6"
            self.assertFalse(remote.running_image_matches(dict(pid=42, build="0.2.6")))


class CleanupTest(unittest.TestCase):
    def setUp(self):
        folder = tempfile.TemporaryDirectory()
        self.addCleanup(folder.cleanup)
        self.root = Path(folder.name)

    def snapshot(self, seq):
        p = self.root / f"rollout-20261224-0000{seq:02}"
        p.mkdir(mode=0o700)
        db = p / "xabcio.redb"
        db.write_bytes(b"closed snapshot")
        db.chmod(0o600)
        return p

    def test_effective_service_and_private_files(self):
        old = Path.cwd()
        os.chdir(self.root)
        self.addCleanup(os.chdir, old)
        Path("run").mkdir(mode=0o700)
        Path("admin.env").touch(mode=0o600)
        for p in (remote.LIVE, Path("reload")):
            p.touch(mode=0o700)
        root = Path.cwd()
        settings = (
            f"WorkingDirectory={root}\n"
            f"ExecStart={{ argv[]={root}/xabcio node node.toml ; }}\n"
            f"ExecReload={{ argv[]={root}/reload --node {remote.NODE} ; }}\n"
            f"EnvironmentFiles={root}/admin.env (ignore_errors=no)\n"
            "KillMode=mixed\nNotifyAccess=exec\nNeedDaemonReload=no"
        )
        with patch.object(remote, "system", return_value=settings) as show:
            remote.check_installation(False)
            for field, other in (("--node", "--old"), ("=mixed", "=control-group"),
                                 ("Reload=no", "Reload=yes"), ("node.toml", "other.toml")):
                show.return_value = settings.replace(field, other)
                with self.assertRaises(remote.Rejected):
                    remote.check_installation(False)
            show.return_value = settings
            Path("admin.env").chmod(0o644)
            with self.assertRaisesRegex(remote.Rejected, "admin.env"):
                remote.check_installation(False)

    def test_only_complete_rollout_snapshots_count(self):
        old, keep, latest = map(self.snapshot, (1, 6, 7))
        mixed, empty, linked, replaced = map(self.snapshot, (2, 3, 4, 5))
        (mixed / "notes").touch()
        (empty / "xabcio.redb").write_bytes(b"")
        (linked / "xabcio.redb").unlink()
        (linked / "xabcio.redb").symlink_to(keep / "xabcio.redb")
        replaced.rename(self.root / "manual")
        replaced.symlink_to(self.root / "manual", target_is_directory=True)
        invalid = self.snapshot(0).rename(self.root / "rollout-20009999-000000")
        alias = self.snapshot(8)
        os.link(alias / "xabcio.redb", self.root / "shared")
        remote.rotate_snapshots(latest)
        self.assertFalse(old.exists())
        for p in (mixed, empty, linked, replaced, invalid, alias, keep, latest):
            self.assertTrue((p / "xabcio.redb").exists())

    def test_snapshot_order_must_be_confirmed_before_removal(self):
        old, previous, latest = map(self.snapshot, (1, 2, 3))
        with self.assertRaises(remote.Rejected):
            remote.rotate_snapshots(previous)
        self.assertTrue(all(p.is_dir() for p in (old, previous, latest)))

    def test_only_the_retired_file_can_be_removed(self):
        worker = remote.Worker.__new__(remote.Worker)
        worker.control = False
        worker.previous = worker.backup = None
        worker.installed = worker.before = {"pid": 2}
        worker.unchanged = Mock()
        old = self.root / "previous"
        old.write_bytes(b"original")
        with patch.object(remote, "PREVIOUS", old), patch.object(remote, "check_installation"):
            worker.finish()  # No-op deployment.
            worker.previous = (1, remote.digest(old), old.stat())
            with patch.object(worker, "drained", return_value=False), self.assertRaises(remote.Rejected):
                worker.finish()
            with patch.object(worker, "drained", return_value=True):
                saved = old.rename(self.root / "saved")
                old.write_bytes(saved.read_bytes())
                with self.assertRaises(remote.Rejected):
                    worker.finish()
                self.assertTrue(old.exists())
                saved.replace(old)
                worker.finish()
                self.assertFalse(old.exists())


class RolloutTest(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory()
        self.addCleanup(self.tmp.cleanup)
        root = Path(self.tmp.name)
        self.hosts = root / "hosts"
        self.hosts.write_text("a ops@alpha.test\nb ops@beta.test\nc ops@gamma.test docker\n")
        data = b"\x7fELF\x02\x01" + bytes(12) + b"\x3e\x00"
        self.digest = hashlib.sha256(data).hexdigest()
        (root / "xabcio").write_bytes(data)
        (root / "SHA256SUMS").write_text(self.digest + "  xabcio\n")
        self.options = argparse.Namespace(inventory=self.hosts, mode="apply", target="all",
                                          scope="all", dist=root)
        self.events = []
        self.fail = None
        self.revisions = {n: "old-" + n for n in "abc"}

    @contextlib.contextmanager
    def connect(self, name, host, options):
        def call(command, *args, **kwargs):
            self.events.append((name, command))
            phase = "verify" if command == "inspect" and not kwargs["lock"] else command
            if self.fail == (name, phase):
                raise RuntimeError(f"deliberate failure on {host}")
            if command == "fleet":
                return self.revisions.copy()
            if command == "stage":
                return dict(version="next", operation="reload")
            if command == "apply":
                self.revisions[name] = "new-" + name
            if command == "drained":
                return True
            if command == "finish":
                return None
            new = self.revisions[name].startswith("new-")
            return dict(pid=2 if new else 1, revision=self.revisions[name], build="test",
                        routes=2, targets=1, digest=self.digest if new else "old")
        yield call

    def deploy(self):
        with patch.object(rollout, "connect", self.connect), patch.object(rollout.time, "sleep"), \
                contextlib.redirect_stdout(io.StringIO()):
            rollout.run(self.options, rollout.Progress())

    def cli(self, *args, actions=True):
        self.log = io.StringIO()
        with patch.dict(os.environ, GITHUB_ACTIONS=str(actions).lower()), \
                patch.object(rollout, "connect", self.connect), patch.object(rollout.time, "sleep"), \
                contextlib.redirect_stdout(self.log), contextlib.redirect_stderr(self.log):
            rollout.main([*args, "--inventory", str(self.hosts), "--dist", str(self.options.dist)])
        return self.log.getvalue()

    def calls(self, command):
        return [name for name, op in self.events if command == op]

    def test_order_and_preflight_barrier(self):
        self.deploy()
        self.assertEqual(self.calls("apply"), list("abc"))
        self.assertEqual(self.calls("finish"), list("abc"))
        self.assertLess(self.events.index(("c", "drained")), self.events.index(("a", "finish")))
        self.assertEqual(sorted(self.calls("stage")), list("abc"))
        self.assertLess(max(i for i, (_, op) in enumerate(self.events) if op == "stage"),
                        self.events.index(("a", "apply")))

    def test_failed_stage_switches_nothing(self):
        self.fail = ("c", "stage")
        with self.assertRaises(RuntimeError):
            self.deploy()
        self.assertFalse(self.calls("apply"))

    def test_failure_stops_next_host(self):
        self.fail = ("b", "apply")
        with self.assertRaises(RuntimeError):
            self.deploy()
        self.assertEqual(self.calls("apply"), ["a", "b"])
        self.assertFalse(self.calls("finish"))

    def test_timeout_or_changed_configuration_retains_every_rollback(self):
        a = Mock(return_value=True)
        b = Mock(return_value=False)
        with self.assertRaisesRegex(RuntimeError, "still draining"):
            rollout.finish({"a": a, "b": b}, ["a", "b"], a, {}, "a", seconds=0)
        a.assert_called_once_with("drained")
        b.assert_called_once_with("drained")
        a.side_effect = [True, {"pid": 1}]
        b.side_effect = [True, {"pid": 3}]
        with self.assertRaisesRegex(RuntimeError, "state changed"):
            rollout.finish({"a": a, "b": b}, ["a", "b"], a,
                           {"a": {"pid": 1}, "b": {"pid": 2}}, "a")
        self.assertFalse(any(c.args[0] == "finish" for c in a.call_args_list + b.call_args_list))

    def test_preview_and_single_target(self):
        self.options.mode = "plan"
        self.deploy()
        self.assertFalse(self.calls("apply"))
        self.assertFalse(self.calls("finish"))
        self.options.mode = "apply"
        self.options.target = "c"
        self.deploy()
        self.assertEqual(self.calls("apply"), ["c"])

    def test_control_must_acknowledge_exact_revision(self):
        with self.assertRaises(RuntimeError):
            rollout.confirm(lambda _: {"a": "old"}, {"a": {"revision": "new"}}, seconds=0)

    def test_actions_log_is_independent_of_node_count(self):
        first = self.cli("apply", "--scope", "first")
        self.assertEqual(self.calls("apply"), ["a"])
        self.events.clear()
        self.assertEqual(self.cli("apply", "--scope", "all"), first)
        self.assertEqual(self.calls("apply"), list("abc"))
        self.assertEqual(first.splitlines(), [
            f"local build  binary {self.digest}",
            "Preflight passed.",
            "Verifying the fleet and waiting for previous processes to exit.",
            "Rolling upgrade and health checks passed.",
        ])
        self.assertEqual(self.cli("status"), "Health checks passed.\n")
        self.assertEqual(self.cli("plan").splitlines(), [
            f"local build  binary {self.digest}", "Preflight passed. No service changed.",
        ])

    def test_actions_failure_shows_only_the_phase(self):
        for command, phase in (("stage", "Preflight"), ("apply", "Handoff"), ("verify", "Health check")):
            self.fail = ("b", command)
            with self.assertRaises(SystemExit) as stopped:
                self.cli("apply")
            self.assertEqual(str(stopped.exception),
                             f"{phase} failed. Check deployment status from a trusted terminal.")
            self.assertNotIn("deliberate failure", self.log.getvalue())
            self.assertNotIn("beta.test", self.log.getvalue())
        self.hosts.unlink()
        with self.assertRaises(SystemExit) as stopped:
            self.cli("plan")
        self.assertTrue(str(stopped.exception).startswith("Setup failed."))
        self.assertNotIn(str(self.hosts), self.log.getvalue() + str(stopped.exception))

    def test_ambiguous_or_unknown_scope_cannot_select_all(self):
        for args in (("--scope", "first", "--target", "a"), ("--scope", "unknown")):
            with self.assertRaises(SystemExit):
                self.cli("apply", *args)
            self.assertFalse(self.events)

    def test_local_output_and_target_selection(self):
        out = self.cli("apply", "--target", "b", actions=False)
        self.assertIn("b: test  PID 1  2 routes  1 healthy targets", out)
        self.assertEqual(self.calls("apply"), ["b"])
        self.fail = ("b", "stage")
        with self.assertRaisesRegex(SystemExit, "deliberate failure"):
            self.cli("plan", actions=False)

    def test_reject_bad_manifest_or_target_before_connecting(self):
        self.options.target = "missing"
        with self.assertRaises(ValueError):
            self.deploy()
        self.options.target = "all"
        (self.options.dist / "xabcio").write_bytes(b"not the release")
        with self.assertRaises(ValueError):
            self.deploy()
        self.assertEqual(self.events, [])

    def test_reject_duplicate_and_option_injection(self):
        for line in ("a ops@delta.test", "d ops@alpha.test", "d -oProxyCommand=oops"):
            with self.subTest(line=line), self.assertRaises(ValueError):
                pristine = self.hosts.read_text().splitlines()[:3]
                self.hosts.write_text("\n".join(pristine + [line]))
                rollout.inventory(self.hosts)


if __name__ == "__main__":
    unittest.main()
