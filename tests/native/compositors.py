#!/usr/bin/env python3
"""Qualify Rolling Pin in private Wayland compositor sessions.

Nested compositors run inside an owned headless Sway, whose virtual input and
screencopy let us test compositors without requiring those testing protocols
from the compositor under test. GNOME Shell runs headlessly. No host display,
session bus, system bus, configuration or installed daemon is used.
"""
import argparse
from contextlib import suppress
from datetime import datetime, timezone
import json
import os
from pathlib import Path
import select
import shutil
import signal
import socket
import subprocess
import tempfile
import time
import traceback

from session_bus import start_logind
from standalone import decoded, png
from pin_menu import menu_background, action_y, menu_position


PROJECT = Path(__file__).resolve().parents[2]
WIDTH, HEIGHT = 800, 600
COMPOSITORS = ("sway", "niri", "plasma", "mangowc", "labwc", "wayfire", "gnome")


class Session:
    root_request = ".get_layer_surface("
    def __init__(self, root, report, binaries):
        self.root, self.report, self.binaries = root, report, binaries
        self.processes, self.logs, self.critical = [], [], []
        self.env = os.environ.copy()
        for key in tuple(self.env):
            if key.startswith(("DBUS_", "WLR_", "HYPRLAND_", "SWAY", "NIRI_", "QT_",
                               "MANGO_", "LABWC_", "WAYFIRE_")) or key in (
                "DISPLAY", "WAYLAND_DISPLAY", "WAYLAND_SOCKET", "XAUTHORITY",
                "XDG_SESSION_ID", "XDG_SEAT", "XDG_VTNR", "XDG_ACTIVATION_TOKEN",
                "SESSION_MANAGER", "NOTIFY_SOCKET", "AT_SPI_BUS_ADDRESS", "GBM_BACKEND",
                "DESKTOP_SESSION", "GDK_BACKEND", "GDK_SCALE", "GDK_DPI_SCALE",
            ):
                self.env.pop(key, None)
        self.env.update(
            HOME=str(root), XDG_RUNTIME_DIR=str(root),
            XDG_CONFIG_HOME=str(root / "config"), XDG_CONFIG_DIRS=str(root / "system-config"),
            XDG_CACHE_HOME=str(root / "cache"), XDG_DATA_HOME=str(root / "data"),
            XDG_STATE_HOME=str(root / "state"), XDG_SESSION_TYPE="wayland",
            XDG_CURRENT_DESKTOP="", GSETTINGS_BACKEND="memory", GTK_USE_PORTAL="0",
            GIO_USE_VFS="local", GIO_USE_VOLUME_MONITOR="unix",
            QT_QPA_PLATFORM="wayland", QT_FORCE_STDERR_LOGGING="1",
            LIBGL_ALWAYS_SOFTWARE="1", GALLIUM_DRIVER="llvmpipe",
            LIBSEAT_BACKEND="none", ROLLING_PIN_PRIVATE_COMPOSITOR_TEST="1",
        )
        mesa = Path(self.env["ROLLING_PIN_TEST_MESA"])
        self.env["__EGL_VENDOR_LIBRARY_FILENAMES"] = str(mesa / "share/glvnd/egl_vendor.d/50_mesa.json")
        self.env["LIBGL_DRIVERS_PATH"] = str(mesa / "lib/dri")
        config = root / "config/ing.ovenl.rolling_pin/config.toml"
        config.parent.mkdir(parents=True)
        config.write_text("schema_version = 1\n[save]\ndirectory = 'xdg-pictures:saved'\nfilename = 'pin.png'\n")

    def launch(self, command, tag, **kwargs):
        log = (self.report / (tag + ".log")).open("wb")
        self.logs.append(log)
        process = subprocess.Popen(command, env=kwargs.pop("env", self.env),
                                   stdout=kwargs.pop("stdout", log), stderr=log,
                                   start_new_session=True, **kwargs)
        self.processes.append(process)
        return process

    def line(self, stream):
        assert select.select([stream], [], [], 10)[0], "test helper response timed out"
        return stream.readline().strip()

    def wait(self, predicate, message, timeout=15):
        deadline = time.monotonic() + timeout
        while time.monotonic() < deadline:
            for process in self.critical:
                assert process.poll() is None, f"compositor exited ({process.returncode}): {message}"
            value = predicate()
            if value:
                return value
            time.sleep(0.05)
        raise AssertionError(message)

    def run(self, command, **kwargs):
        return subprocess.run(command, env=kwargs.pop("env", self.env),
                              capture_output=True, timeout=15, **kwargs)

    def cli(self, *command, input=None, success=True):
        result = self.run([str(self.binaries / "rolling-pin"), "--json", *command], input=input)
        assert (result.returncode == 0) == success, (command, result.stdout, result.stderr)
        return json.loads(result.stdout) if success else result

    def clipboard(self):
        copied = self.run(["wl-paste", "--no-newline", "--type", "image/png"])
        assert copied.returncode == 0, copied.stderr.decode()
        return copied.stdout

    def input(self, text):
        self.inputs.stdin.write(text + "\n")
        self.inputs.stdin.flush()
        assert self.line(self.inputs.stdout) == "ok", text
        time.sleep(0.1)

    def point(self, action, x, y):
        self.input(f"{action} {x} {y} {WIDTH} {HEIGHT}")

    def pixels(self):
        result = self.run(["grim", "-s", "1", "-t", "ppm", "-"], env=self.parent_env, check=True)
        header, pixels = result.stdout.split(b"\n255\n", 1)
        assert header.split() == [b"P6", str(WIDTH).encode(), str(HEIGHT).encode()], header
        return pixels

    def native_pixels(self, label):
        """Capture the compositor under test, before any parent presentation delay."""
        captured = self.run(["grim", "-s", "1", "-t", "ppm", "-"], check=True).stdout
        header, pixels = captured.split(b"\n255\n", 1)
        assert header.split() == [b"P6", str(WIDTH).encode(), str(HEIGHT).encode()], header
        assert len(pixels) == WIDTH * HEIGHT * 3
        (self.report / (label + ".ppm")).write_bytes(captured)
        return pixels

    def bounds(self):
        pixels = self.pixels()
        points = []
        for offset in range(0, len(pixels), 3):
            # Plasma's default wallpaper also contains red gradients. Count
            # only the fixture's exact opaque source colour.
            if pixels[offset:offset + 3] == bytes((220, 30, 40)):
                points.append((offset // 3 % WIDTH, offset // 3 // WIDTH))
        if not points:
            return None
        return (min(x for x, y in points), min(y for x, y in points),
                max(x for x, y in points) + 1, max(y for x, y in points) + 1)

    def screenshot(self, name):
        self.run(["grim", "-s", "1", str(self.report / (name + ".png"))],
                 env=self.parent_env, check=True)

    def start(self, name, *, render_node=None):
        if name not in COMPOSITORS:
            raise ValueError(f"unknown compositor: {name}")
        # No service directories: nothing may auto-start session services that
        # outlive this fixture (or ask the real user manager to start them).
        bus_config = self.root / "session-bus.conf"
        bus_config.write_text('<busconfig><type>session</type><listen>unix:path=' +
                              str(self.root / "session-bus") + '</listen><auth>EXTERNAL</auth>'
                              '<policy context="default"><allow send_destination="*"/>'
                              '<allow receive_sender="*"/><allow own="*"/></policy></busconfig>')
        bus = self.launch(["dbus-daemon", "--config-file=" + str(bus_config), "--nofork", "--print-address=1"],
                          "session-bus", stdout=subprocess.PIPE, text=True)
        address = self.line(bus.stdout)
        assert address.startswith("unix:path="), address
        self.env["DBUS_SESSION_BUS_ADDRESS"] = address
        self.logind = start_logind(self.root, self.env, self.launch)
        if name == "gnome":
            self.env["XDG_CURRENT_DESKTOP"] = "GNOME"
            # Mutter chooses a physical render node even in headless mode.
            # Give it a private /dev so it uses its surfaceless Mesa renderer.
            compositor = self.launch(["bwrap", "--die-with-parent", "--unshare-pid",
                                      "--ro-bind", "/", "/", "--dev", "/dev", "--proc", "/proc",
                                      "--bind", str(self.root), str(self.root),
                                      "gnome-shell", "--headless", "--wayland", "--no-x11",
                                      "--virtual-monitor=800x600", "--wayland-display=rp-gnome"], "gnome-shell")
            self.critical.append(compositor)
            self.wait(lambda: (self.root / "rp-gnome").is_socket(), "GNOME Wayland socket missing")
            self.env["WAYLAND_DISPLAY"] = "rp-gnome"
            return

        config = self.root / "sway.conf"
        config.write_text(
            "xwayland disable\nseat seat0 fallback true\ndefault_border none\n"
            "output HEADLESS-1 mode 800x600 position 0 0 bg #285078 solid_color\n"
            + ("for_window [app_id=\".*\"] fullscreen enable\n" if name != "sway" else "")
        )
        parent_env = self.env | {"WLR_BACKENDS": "headless", "WLR_HEADLESS_OUTPUTS": "1",
                                 "WLR_RENDERER": "pixman", "WLR_LIBINPUT_NO_DEVICES": "1"}
        if render_node:
            for key in ("__EGL_VENDOR_LIBRARY_FILENAMES", "LIBGL_DRIVERS_PATH",
                        "GALLIUM_DRIVER", "LIBGL_ALWAYS_SOFTWARE"):
                parent_env.pop(key, None)
            parent_env.update(WLR_RENDERER="gles2", WLR_RENDER_DRM_DEVICE=render_node)
        parent = self.launch(["sway", "--unsupported-gpu", "--config", str(config)],
                             "sway", env=parent_env)
        self.critical.append(parent)
        display = self.wait(lambda: next(self.root.glob("wayland-*.lock"), None), "Sway socket missing")
        self.env["WAYLAND_DISPLAY"] = display.name.removesuffix(".lock")
        self.parent_env = self.env.copy()
        self.inputs = self.launch([str(PROJECT / "target/native-input/native-input")], "input",
                                  stdin=subprocess.PIPE, stdout=subprocess.PIPE, text=True)
        assert self.line(self.inputs.stdout) == "ready", "virtual input did not start"
        if name == "sway":
            return

        before = set(self.root.glob("wayland-*.lock"))
        if name == "niri":
            self.env["XDG_CURRENT_DESKTOP"] = "niri"
            config = self.root / "niri.kdl"
            config.write_text('animations { off; }\nhotkey-overlay { skip-at-startup; }\n'
                              'output "winit" { scale 1; }\n')
            compositor = self.launch(["niri", "--config", str(config)], "niri")
            self.critical.append(compositor)
            display = self.wait(lambda: next(iter(set(self.root.glob("wayland-*.lock")) - before), None),
                                "Niri socket missing")
            self.env["WAYLAND_DISPLAY"] = display.name.removesuffix(".lock")
        elif name in ("mangowc", "labwc", "wayfire"):
            self.env.update(WLR_BACKENDS="wayland", WLR_WL_OUTPUTS="1",
                            WLR_RENDERER_FORCE_SOFTWARE="1",
                            WLR_RENDERER="gles2" if name == "mangowc" else "pixman")
            if name == "mangowc":
                self.env["XDG_CURRENT_DESKTOP"] = "mango"
                config = self.root / "mango.conf"
                config.write_text("animations=1\nlayer_animations=1\nblur=0\nblur_layer=0\n"
                                  "shadows=0\nlayer_shadows=0\nborder_radius=0\n"
                                  "layerrule=noanim:1,noblur:1,noshadow:1,layer_name:^ing[.]ovenl[.]rolling_pin[.]pin$\n"
                                  "layerrule=noanim:1,noblur:1,noshadow:1,layer_name:^ing[.]ovenl[.]rolling_pin[.]pin_menu$\n")
                command = ["mango", "-c", str(config)]
            elif name == "labwc":
                self.env.update(XDG_CURRENT_DESKTOP="labwc", LABWC_UPDATE_ACTIVATION_ENV="0")
                config = self.root / "config/labwc"
                config.mkdir()
                (config / "rc.xml").write_text("<labwc_config><core><decoration>client</decoration></core></labwc_config>\n")
                # Explicit empty scripts prevent fallback desktop autostart.
                for script in ("autostart", "shutdown", "environment"):
                    (config / script).write_text("")
                command = ["labwc", "--config-dir", str(config)]
            else:
                self.env["XDG_CURRENT_DESKTOP"] = "Wayfire"
                config = self.root / "wayfire.ini"
                config.write_text("[core]\nplugins = place\nxwayland = false\nvwidth = 1\nvheight = 1\n"
                                  "[autostart]\nautostart_wf_shell = false\n")
                command = ["wayfire", "--config", str(config)]
            compositor = self.launch(command, name)
            self.critical.append(compositor)
            display = self.wait(lambda: next(iter(set(self.root.glob("wayland-*.lock")) - before), None),
                                name + " socket missing")
            self.env["WAYLAND_DISPLAY"] = display.name.removesuffix(".lock")
            self.run(["wayland-info"], check=True)
        elif name == "plasma":
            self.env["XDG_CURRENT_DESKTOP"] = "KDE"
            desktop = Path(self.env["ROLLING_PIN_TEST_PLASMA_DESKTOP"])
            self.env["XDG_DATA_DIRS"] = str(desktop / "share") + ":" + self.env.get("XDG_DATA_DIRS", "/usr/local/share:/usr/share")
            self.env["QML_IMPORT_PATH"] = str(desktop / "lib/qt-6/qml")
            (self.root / "config/kwinrc").write_text("[Compositing]\nAnimationSpeed=0\n")
            compositor = self.launch(["kwin_wayland", "--wayland-display", self.env["WAYLAND_DISPLAY"],
                                      "--socket", "rp-plasma", "--width", str(WIDTH), "--height", str(HEIGHT),
                                      "--no-lockscreen", "--no-global-shortcuts", "--no-kactivities"], "kwin")
            self.critical.append(compositor)
            self.wait(lambda: (self.root / "rp-plasma").is_socket(), "KWin socket missing")
            self.env["WAYLAND_DISPLAY"] = "rp-plasma"
            self.run(["wayland-info"], check=True)  # Wait until KWin dispatches clients.
            self.env.update(KDE_FULL_SESSION="true", KDE_SESSION_VERSION="6")
            activity = self.launch([self.env["ROLLING_PIN_TEST_KACTIVITYMANAGERD"]], "kactivitymanagerd")
            self.critical.append(activity)
            plasma = self.launch(["plasmashell", "--no-respawn"], "plasmashell")
            self.critical.append(plasma)

    def close(self):
        for process in reversed(self.processes):
            # Descendants can outlive the tracked leader. Always signal the
            # owned group, tolerate an already-gone group, then enforce KILL
            # even if wait() returns immediately for an exited leader.
            with suppress(ProcessLookupError):
                os.killpg(process.pid, signal.SIGTERM)
            try:
                process.wait(timeout=4)
            except subprocess.TimeoutExpired:
                pass
            with suppress(ProcessLookupError):
                os.killpg(process.pid, signal.SIGKILL)
            process.wait(timeout=4)
        for log in self.logs:
            log.close()


def qualify(name, report, binaries, session_class=Session, native_gnome=False):
    result = {"compositor": name, "status": "failed", "checks": []}
    report.mkdir()
    with tempfile.TemporaryDirectory(prefix="rpcomp-") as temporary:
        session = session_class(Path(temporary), report, binaries)
        try:
            session.start(name)
            info = session.run(["wayland-info"], check=True).stdout.decode()
            (report / "wayland-info.txt").write_text(info)
            result["layer_shell"] = "zwlr_layer_shell_v1" in info
            daemon = session.launch([str(binaries / "rolling-pind")], "daemon",
                                    env=session.env | {"WAYLAND_DEBUG": "client"})
            if not result["layer_shell"] and not native_gnome:
                daemon.wait(timeout=15)
                error = (report / "daemon.log").read_text()
                assert daemon.returncode != 0 and "wlr layer shell is unavailable" in error, error[-2000:]
                assert not (session.root / "ing.ovenl.rolling_pin/control.sock").exists()
                result.update(status="unsupported", reason="compositor does not advertise zwlr_layer_shell_v1")
                result["checks"].append("missing_layer_shell_rejected_cleanly")
                return result

            def ready():
                assert daemon.poll() is None, (report / "daemon.log").read_text()[-2000:]
                response = session.run([str(binaries / "rolling-pin"), "--json", "status"])
                return response.returncode == 0 and json.loads(response.stdout)["state"] == "idle"

            session.wait(ready, "Rolling Pin daemon not ready")
            result["checks"].append("daemon_ready")
            native_capture = name in ("mangowc", "labwc", "wayfire")
            if native_capture:
                clean_background = session.native_pixels("capture-background")
            source = png(160, 100)
            image = session.root / "image with spaces.png"
            image.write_bytes(source)
            pin = session.cli(str(image), "--x", "260", "--y", "190")["pin_id"]
            initial = session.wait(session.bounds, "pin not visible")
            assert abs(initial[0] - 260) <= 2 and abs(initial[1] - 190) <= 2, initial
            # The two-pixel blue border replaces the image's outside rows.
            assert abs(initial[2] - initial[0] - 156) <= 2, initial
            session.screenshot("initial")
            result["checks"].append("file_import_rendered_at_requested_geometry")
            session.cli("hide")
            session.wait(lambda: session.bounds() is None, "hide left pin pixels visible")
            session.cli("show")
            session.wait(session.bounds, "show did not restore pin")
            result["checks"].append("hide_show_rendered")
            protocol = (report / "daemon.log").read_text()
            roots_before = protocol.count(session.root_request)
            subsurfaces_before = protocol.count(".get_subsurface(")
            assert roots_before > 0 and subsurfaces_before > 0, "surface-reuse trace is empty"

            x, y = (initial[0] + initial[2]) // 2, (initial[1] + initial[3]) // 2
            # A nested backend may update its cursor only on motion, not on
            # the parent's initial enter event. Establish motion before clicks.
            session.point("move", x - 2, y)
            session.point("move", x, y)
            session.point("click", x, y)
            assert session.bounds() == initial, "plain click moved the pin"
            session.input("button 1")
            session.point("move", x + 40, y)
            session.wait(lambda: (b := session.bounds()) and b[0] == initial[0] + 40,
                         "held drag did not move the pin")
            session.point("move", x + 80, y)
            session.wait(lambda: (b := session.bounds()) and b[0] == initial[0] + 80,
                         "held drag stopped following the pointer")
            session.input("button 0")
            moved = session.bounds()
            result["initial_bounds"] = initial
            result["dragged_bounds"] = moved
            result["checks"].append("plain_click_and_continuous_drag")

            # Nested backends need actual Ctrl key transitions, not just a
            # virtual-keyboard modifiers event on their parent's seat.
            session.input("down 29 4")
            session.input("scroll -15")
            session.input("up 29")
            session.wait(lambda: (b := session.bounds()) and b[2] - b[0] > moved[2] - moved[0],
                         "Ctrl+wheel did not enlarge the pin after dragging")
            session.input("down 29 4")
            session.input("key 11 4")  # Ctrl+0 resets the opening size.
            session.input("up 29")
            session.wait(lambda: session.bounds() == moved, "Ctrl+0 did not restore the opening size")
            result["checks"].append("resize_and_keyboard_reset_after_drag")
            protocol = (report / "daemon.log").read_text()
            assert protocol.count(session.root_request) == roots_before, "interaction replaced the shared output root"
            assert protocol.count(".get_subsurface(") == subsurfaces_before, "interaction replaced the image subsurface"
            result["checks"].append("shared_root_and_subsurface_reused")

            x, y = (moved[0] + moved[2]) // 2, (moved[1] + moved[3]) // 2
            # The nested compositor draws its own cursor into the parent
            # framebuffer; sample away from the pointer hotspot.
            sample = ((y - 20) * WIDTH + x - 20) * 3
            before = session.pixels()[sample:sample + 3]
            result["opacity_sample"] = {"position": [x - 20, y - 20], "before": list(before)}
            session.input("scroll 15")
            result["opacity_sample"]["after"] = list(session.pixels()[sample:sample + 3])
            session.wait(lambda: session.pixels()[sample:sample + 3] != before,
                         "wheel did not change rendered opacity")
            session.input("key 11 0")  # 0 resets opacity.
            session.wait(lambda: session.pixels()[sample:sample + 3] == before,
                         "0 did not reset opacity")
            result["checks"].append("opacity_and_keyboard_reset")

            def menu(action):
                menu_x, menu_y = menu_position(x, y, WIDTH, HEIGHT)
                offset = ((menu_y + 58) * WIDTH + menu_x + 190) * 3
                background = session.pixels()[offset:offset + 3]
                session.point("rightclick", x, y)
                def menu_visible():
                    pixel = session.pixels()[offset:offset + 3]
                    return pixel != background and menu_background(pixel)
                session.wait(menu_visible, "context menu did not render")
                session.point("click", menu_x + 20, menu_y + action_y(action, HEIGHT))

            menu("copy")
            clipboard = session.clipboard()
            assert decoded(clipboard) == decoded(source), "Copy changed source pixels"
            result["checks"].append("menu_copy_pixel_exact")
            menu("save")
            saved = session.wait(lambda: list((session.root / "Pictures/saved").glob("*.png")),
                                 "Save did not publish a PNG")
            assert decoded(saved[0].read_bytes()) == decoded(source)
            assert saved[0].stat().st_mode & 0o777 == 0o600
            menu("save")
            session.wait(lambda: len(list((session.root / "Pictures/saved").glob("*.png"))) == 2,
                         "Save overwrote the previous image")
            result["checks"].append("menu_save_pixel_exact_private_nonoverwriting")

            menu("click-through")
            session.point("move", x, y)
            session.input("button 1")
            session.point("move", x + 30, y)
            session.input("button 0")
            assert session.bounds() == moved, "click-through pin still intercepted dragging"
            if name == "labwc":
                # Correct pass-through reaches LabWC's desktop Left/Press
                # binding, which opens its root menu and grabs the pointer.
                session.input("key 1 0")  # Escape dismisses that desktop menu.
            assert session.cli("pins", "interactive")["restored"] == 1
            session.point("move", x, y)
            session.input("button 1")
            session.point("move", x - 20, y)
            session.input("button 0")
            session.wait(lambda: (b := session.bounds()) and b[0] == moved[0] - 20,
                         "interactive recovery did not restore dragging")
            result["checks"].append("clickthrough_and_interactive_recovery")

            if native_capture:
                # Deliberately leave the pin translucent: an opaque-colour
                # detector would incorrectly call this visible frame hidden.
                sample = ((y - 20) * WIDTH + x - 40) * 3
                opaque = session.pixels()[sample:sample + 3]
                session.input("scroll 15")
                session.wait(lambda: session.pixels()[sample:sample + 3] != opaque, "capture positive control did not become translucent")
                visible = session.native_pixels("capture-visible")
                assert visible != clean_background, "native capture did not see the visible pin"
                assert not any(visible[i:i + 3] == bytes((220, 30, 40)) for i in range(0, len(visible), 3)), "capture positive control still has opaque pin pixels"
                result["capture_hold_translucent_positive_control"] = True
                session.input("key 11 0")
                session.wait(session.bounds, "capture positive control did not reset opacity")
            with socket.socket(socket.AF_UNIX) as held:
                held.settimeout(10)
                held.connect(str(session.root / "ing.ovenl.rolling_pin/control.sock"))
                held.sendall(b'{"command":"capture-hold"}\n')
                data = b""
                while not data.endswith(b"\n"):
                    block = held.recv(65536)
                    assert block, "hold closed without acknowledgement"
                    data += block
                response = json.loads(data)
                assert response["ok"] and response["result"]["hidden"] is True, response
                if native_gnome:
                    assert session.bounds() is None, "GNOME capture acknowledgement preceded hiding"
                if native_capture:
                    # A fading or translated pin may have no exact source-red
                    # pixels left. Compare the entire frame to a pin-free
                    # baseline instead, including borders and animation copies.
                    assert session.native_pixels("capture-held") == clean_background, "capture acknowledgement preceded native pixel hiding"
                    result["capture_hold_native_fence"] = True
                session.wait(lambda: session.bounds() is None, "capture hold did not hide rendered pins")
                session.cli(str(image), success=False)
                assert session.cli("show")["hidden"] is True
            session.wait(lambda: not session.cli("status")["hidden"], "hold drop did not restore visibility")
            session.wait(session.bounds, "hold drop did not restore rendered pin")
            result["checks"].append("capture_hold_and_disconnect_restore")

            for action, hidden in (("lock", True), ("unlock", False), ("sleep", True), ("resume", False)):
                session.logind.stdin.write(action + "\n")
                session.logind.stdin.flush()
                assert session.line(session.logind.stdout) == "ok"
                session.wait(lambda: session.cli("status")["hidden"] == hidden, action + " state missing")
                session.wait(lambda: (session.bounds() is None) == hidden, action + " rendering incorrect")
                if hidden:
                    session.cli(str(image), success=False)
            result["checks"].append("fixture_lock_suspend_hide_restore")
            session.screenshot("after-interaction")
            session.cli("close", pin)
            session.wait(lambda: session.bounds() is None, "close left pin pixels visible")
            stdin_pin = session.cli("--width", "80", "--x", "40", "--y", "60", input=source)["pin_id"]
            session.wait(lambda: session.bounds() == (42, 62, 118, 108), "stdin geometry did not render")
            session.cli("close", stdin_pin)
            result["checks"].append("stdin_import_and_initial_size")
            session.cli("quit")
            daemon.wait(timeout=10)
            assert daemon.returncode == 0
            result["checks"].append("close_and_quit")
            result["status"] = "passed"
        except Exception as error:
            result["error"] = str(error)
            (report / "failure.txt").write_text(traceback.format_exc())
            if hasattr(session, "parent_env"):
                try:
                    session.screenshot("failure")
                except Exception:
                    pass
        finally:
            session.close()
            (report / "result.json").write_text(json.dumps(result, indent=2) + "\n")
    return result


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--compositor", choices=COMPOSITORS, nargs="+", default=list(COMPOSITORS))
    parser.add_argument("--bin-dir", default="target/debug")
    parser.add_argument("--output", default="target/compositors-" + datetime.now(timezone.utc).strftime("%Y%m%dT%H%M%SZ"))
    args = parser.parse_args()
    report = Path(args.output).resolve()
    report.mkdir(parents=True, exist_ok=False)
    binaries = Path(args.bin_dir).resolve()
    results = []
    for name in args.compositor:
        print(f"Testing {name}...", flush=True)
        if name == "mangowc":
            from compositor_vm import qualify_mangowc_vm
            result = qualify_mangowc_vm(report / name, binaries)
        else:
            result = qualify(name, report / name, binaries)
        results.append(result)
        print(json.dumps(result), flush=True)
    (report / "results.json").write_text(json.dumps(results, indent=2) + "\n")
    raise SystemExit(0 if all(result["status"] == "passed" for result in results) else 1)


if __name__ == "__main__":
    main()
