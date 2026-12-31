"""Check native-harness cleanup with real, owned subprocess groups."""
import os
import select
import signal
import subprocess
import sys
import unittest

from compositors import Session


class CleanupTests(unittest.TestCase):
    def test_exited_leader_does_not_leave_descendants(self):
        # The descendant deliberately ignores TERM. Cleanup must reach its
        # group even after the recorded group leader exits, then enforce KILL.
        leader = subprocess.Popen([sys.executable, "-c", """
import os, signal, time
child = os.fork()
if child == 0:
    signal.signal(signal.SIGTERM, signal.SIG_IGN)
    print(os.getpid(), flush=True)
    while True:
        time.sleep(1)
os._exit(0)
"""], start_new_session=True, stdout=subprocess.PIPE, text=True)
        child_fd = None
        try:
            self.assertTrue(select.select([leader.stdout], [], [], 5)[0])
            child = int(leader.stdout.readline())
            child_fd = os.pidfd_open(child)
            leader.wait(timeout=5)
            session = Session.__new__(Session)
            session.processes, session.logs = [leader], []
            session.close()
            self.assertTrue(select.select([child_fd], [], [], 2)[0],
                            "compositor descendant survived cleanup after its leader exited")
        finally:
            try:
                os.killpg(leader.pid, signal.SIGKILL)
            except ProcessLookupError:
                pass
            leader.wait(timeout=5)
            leader.stdout.close()
            if child_fd is not None:
                os.close(child_fd)

    def test_missing_group_does_not_skip_remaining_cleanup(self):
        running = subprocess.Popen([sys.executable, "-c", "import time; time.sleep(60)"],
                                   start_new_session=True)
        exited = subprocess.Popen([sys.executable, "-c", "pass"], start_new_session=True)
        try:
            exited.wait(timeout=5)
            session = Session.__new__(Session)
            session.processes, session.logs = [running, exited], []
            session.close()
            self.assertIsNotNone(running.poll(), "a missing group interrupted cleanup of other groups")
        finally:
            for process in (running, exited):
                try:
                    os.killpg(process.pid, signal.SIGKILL)
                except ProcessLookupError:
                    pass
                process.wait(timeout=5)


if __name__ == "__main__":
    unittest.main()
