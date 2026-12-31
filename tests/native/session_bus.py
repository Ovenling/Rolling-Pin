"""Owned D-Bus/logind fixture, independent of the real desktop lock state."""
from pathlib import Path
import shutil
import subprocess


def start_logind(root, env, launch):
    bus = launch([shutil.which("dbus-daemon"), "--session", "--nofork", "--print-address=1",
                  "--address=unix:path=" + str(root / "test-system-bus")],
                 "test-bus", stdout=subprocess.PIPE, text=True)
    address = bus.stdout.readline().strip()
    assert address.startswith("unix:path="), "private D-Bus did not start"
    env["DBUS_SYSTEM_BUS_ADDRESS"] = address
    env["ROLLING_PIN_TEST_BUS"] = address
    project = Path(__file__).resolve().parents[2]
    logind = launch([str(project / "target/debug/examples/test-logind")], "test-logind",
                    stdin=subprocess.PIPE, stdout=subprocess.PIPE, text=True)
    assert logind.stdout.readline().strip() == "ready", "private logind did not start"
    return logind
