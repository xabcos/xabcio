"""Native tests for fleet ordering, release checks and fail-stop behavior. No SSH."""
import argparse
import contextlib
import hashlib
import importlib.machinery
import importlib.util
import io
import os
import tempfile
import unittest
from pathlib import Path
from unittest.mock import patch

source = Path(__file__).resolve().parents[1] / "deploy/rollout"
loader = importlib.machinery.SourceFileLoader("rollout", str(source))
rollout = importlib.util.module_from_spec(importlib.util.spec_from_loader("rollout", loader))
loader.exec_module(rollout)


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

    def test_preview_and_single_target(self):
        self.options.mode = "plan"
        self.deploy()
        self.assertFalse(self.calls("apply"))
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
