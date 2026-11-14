# SPDX-License-Identifier: Apache-2.0
"""Focused process cleanup checks; no provider or external conformance runs."""

import errno
import importlib.util
import os
from pathlib import Path
import signal
import subprocess
import sys
import tempfile
import time
import types
import unittest
from unittest import mock

spec = importlib.util.spec_from_file_location(
    "external_cleanup", Path(__file__).with_name("run.py")
)
a = importlib.util.module_from_spec(spec)
spec.loader.exec_module(a)


def child(pid=123, result=0):
    return types.SimpleNamespace(pid=pid, poll=lambda: result)


def states(group):
    table = subprocess.check_output(
        ["/bin/ps", "-axo", "pgid=,stat="], text=True, timeout=2
    )
    return [
        row.split()[1]
        for row in table.splitlines()
        if row.split() and int(row.split()[0]) == group
    ]


class Cleanup(unittest.TestCase):
    def test_denied_signal_requires_exact_group_without_live_members(self):
        with mock.patch.object(a.sys, "platform", "darwin"):
            with mock.patch.object(
                a.os, "killpg", side_effect=PermissionError(errno.EPERM, "denied")
            ):
                for table in ("1 Ss\n123 Z\n", "1 Ss\n"):
                    with (
                        self.subTest(table=table),
                        mock.patch.object(
                            a.subprocess, "check_output", return_value=table
                        ) as ps,
                    ):
                        a.signal_owned_group(child(), signal.SIGKILL)
                        ps.assert_called_once_with(
                            ["/bin/ps", "-axo", "pgid=,stat="], text=True, timeout=1
                        )
                for table in ("123 S\n", "123 Z\n123 R+\n"):
                    with (
                        self.subTest(table=table),
                        mock.patch.object(
                            a.subprocess, "check_output", return_value=table
                        ),
                    ):
                        with self.assertRaises(PermissionError):
                            a.signal_owned_group(child(), signal.SIGKILL)

    def test_unknown_enumeration_never_hides_denied_cleanup(self):
        with mock.patch.object(a.sys, "platform", "darwin"):
            with mock.patch.object(
                a.os, "killpg", side_effect=PermissionError(errno.EPERM, "denied")
            ):
                for table in ("", "not-a-pgid Z\n", "123\n", "123 Z extra\n"):
                    with (
                        self.subTest(table=table),
                        mock.patch.object(
                            a.subprocess, "check_output", return_value=table
                        ),
                    ):
                        with self.assertRaises(RuntimeError):
                            a.signal_owned_group(child(), signal.SIGTERM)
                for error in (
                    subprocess.CalledProcessError(1, "ps"),
                    subprocess.TimeoutExpired("ps", 1),
                ):
                    with (
                        self.subTest(error=error),
                        mock.patch.object(
                            a.subprocess, "check_output", side_effect=error
                        ),
                    ):
                        with self.assertRaises(type(error)):
                            a.signal_owned_group(child(), signal.SIGTERM)

    def test_live_leader_other_platform_and_errno_are_not_suppressed(self):
        for platform, result, error in [
            ("darwin", None, errno.EPERM),
            ("linux", 0, errno.EPERM),
            ("darwin", 0, errno.EACCES),
        ]:
            with self.subTest(platform=platform, result=result, error=error):
                with (
                    mock.patch.object(a.sys, "platform", platform),
                    mock.patch.object(
                        a.os, "killpg", side_effect=PermissionError(error, "denied")
                    ),
                ):
                    with mock.patch.object(a.subprocess, "check_output") as ps:
                        with self.assertRaises(PermissionError):
                            a.signal_owned_group(child(result=result), signal.SIGTERM)
                        ps.assert_not_called()

    def test_actual_live_group_with_denied_signal_remains_failure(self):
        process = subprocess.Popen(
            [sys.executable, "-c", "import time;time.sleep(60)"], start_new_session=True
        )
        try:
            with (
                mock.patch.object(a.sys, "platform", "darwin"),
                mock.patch.object(
                    a.os, "killpg", side_effect=PermissionError(errno.EPERM, "denied")
                ),
            ):
                with self.assertRaises(PermissionError):
                    a.signal_owned_group(child(pid=process.pid), signal.SIGKILL)
        finally:
            process.kill()
            process.wait(timeout=2)

    @unittest.skipUnless(
        sys.platform == "darwin", "actual XNU zombie-group EPERM behavior"
    )
    def test_actual_zombie_kill_race_allows_context_to_finalize(self):
        pid = os.fork()
        if pid == 0:
            os.setpgid(0, 0)
            os._exit(0)
        try:
            deadline = time.monotonic() + 2
            while states(pid) != ["Z"]:
                if time.monotonic() >= deadline:
                    self.fail("owned zombie group unavailable")
                time.sleep(0.01)
            with self.assertRaises(PermissionError) as denied:
                os.killpg(pid, signal.SIGKILL)
            self.assertEqual(denied.exception.errno, errno.EPERM)
            # Model the observed ten-second graceful timeout followed by an
            # already-exited leader. SIGKILL reaches a real zombie-only group.
            process = types.SimpleNamespace(
                pid=pid,
                poll=mock.Mock(side_effect=[None, 0]),
                wait=mock.Mock(
                    side_effect=[subprocess.TimeoutExpired("fixture", 10), 0]
                ),
            )
            real_popen, real_killpg = subprocess.Popen, os.killpg

            def popen(argv, **kwargs):
                return process if argv == ["fixture"] else real_popen(argv, **kwargs)

            def killpg(group, sig):
                if sig == signal.SIGTERM:
                    return  # The observed earlier TERM succeeded.
                return real_killpg(group, sig)

            with tempfile.TemporaryDirectory() as tmp:
                with (
                    mock.patch.object(a.subprocess, "Popen", side_effect=popen),
                    mock.patch.object(a.os, "killpg", side_effect=killpg) as signals,
                ):
                    with a.process(["fixture"], Path(tmp) / "fixture.log", os.environ):
                        pass
                    finalized = True
                self.assertTrue(finalized)
                self.assertEqual(
                    [c.args[1] for c in signals.call_args_list],
                    [signal.SIGTERM, signal.SIGKILL],
                )
                self.assertEqual(
                    process.wait.call_args_list,
                    [mock.call(timeout=10), mock.call(timeout=5)],
                )
        finally:
            os.waitpid(pid, 0)

    def test_term_ignoring_actual_process_is_killed_and_reaped(self):
        with tempfile.TemporaryDirectory() as tmp:
            log = Path(tmp) / "fixture.log"
            manager = a.process(
                [
                    sys.executable,
                    "-u",
                    "-c",
                    "import signal,time;signal.signal(signal.SIGTERM,signal.SIG_IGN);"
                    'print("ready",flush=True);time.sleep(60)',
                ],
                log,
                os.environ,
            )
            process = manager.__enter__()
            try:
                deadline = time.monotonic() + 2
                while "ready" not in log.read_text():
                    if time.monotonic() >= deadline:
                        self.fail("owned process did not become ready")
                    time.sleep(0.01)
                original_wait = process.wait

                def bounded_wait(timeout=None):
                    return original_wait(timeout=0.05 if timeout == 10 else timeout)

                with mock.patch.object(process, "wait", side_effect=bounded_wait):
                    manager.__exit__(None, None, None)
                self.assertEqual(process.returncode, -signal.SIGKILL)
                with self.assertRaises(ChildProcessError):
                    os.waitpid(process.pid, os.WNOHANG)
            finally:
                if process.poll() is None:
                    process.kill()
                process.wait(timeout=2)


if __name__ == "__main__":
    unittest.main()
