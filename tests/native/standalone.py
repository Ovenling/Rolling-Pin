#!/usr/bin/env python3
"""File/stdin, IPC, reload, clipboard and save checks in owned headless Sway."""
from session_bus import start_logind
from pin_menu import action_y, menu_position
import argparse
import json
import os
from pathlib import Path
import shutil
import signal
import socket
import struct
import subprocess
import tempfile
import time
import zlib
import uuid


def png(width, height):
    def chunk(kind, data):
        return struct.pack("!I", len(data)) + kind + data + struct.pack("!I", zlib.crc32(kind + data))
    raw = (b"\0" + bytes((220, 30, 40, 255)) * width) * height
    return (b"\x89PNG\r\n\x1a\n" + chunk(b"IHDR", struct.pack("!2I5B", width, height, 8, 6, 0, 0, 0))
            + chunk(b"IDAT", zlib.compress(raw)) + chunk(b"IEND", b""))


def decoded(data):
    chunks, offset = {}, 8
    while offset < len(data):
        size, = struct.unpack("!I", data[offset:offset + 4])
        kind = data[offset + 4:offset + 8]
        chunks[kind] = chunks.get(kind, b"") + data[offset + 8:offset + 8 + size]
        offset += size + 12
    return chunks[b"IHDR"], zlib.decompress(chunks[b"IDAT"])


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--output", required=True)
    parser.add_argument("--bin-dir")
    parser.add_argument("--image-formats", action="store_true")
    args = parser.parse_args()
    project = Path(__file__).resolve().parents[2]
    binaries = Path(args.bin_dir).resolve() if args.bin_dir else project / "target/debug"
    report = Path(args.output).resolve()
    report.mkdir(parents=True, exist_ok=True)
    processes, logs = [], []
    formats_tested = []
    with tempfile.TemporaryDirectory(prefix="rp-standalone-") as temporary:
        root = Path(temporary)
        env = os.environ.copy()
        for key in ("DISPLAY", "WAYLAND_DISPLAY", "WAYLAND_SOCKET", "SWAYSOCK", "DBUS_SESSION_BUS_ADDRESS", "NOTIFY_SOCKET"):
            env.pop(key, None)
        env.update(HOME=str(root), XDG_RUNTIME_DIR=str(root), XDG_CONFIG_HOME=str(root / "config"),
                   XDG_CONFIG_DIRS=str(root / "system"), WLR_BACKENDS="headless", WLR_HEADLESS_OUTPUTS="1",
                   WLR_RENDERER="pixman", WLR_LIBINPUT_NO_DEVICES="1")
        config = root / "config/ing.ovenl.rolling_pin/config.toml"
        config.parent.mkdir(parents=True)
        config.write_text("schema_version = 1\n[save]\ndirectory = 'xdg-pictures:saved'\nfilename = 'pin.png'\n[limits]\nmaximum_image_memory_mib = 1\n")
        sway_config = root / "sway.conf"
        sway_config.write_text("xwayland disable\nseat seat0 fallback true\noutput HEADLESS-1 mode 640x480 position 0 0 bg #285078 solid_color\n")

        def launch(command, tag, **kwargs):
            log = (report / (tag + ".log")).open("wb")
            logs.append(log)
            process = subprocess.Popen(command, env=env, stderr=log, start_new_session=True, **kwargs)
            processes.append(process)
            return process

        def wait(predicate, message, timeout=10):
            deadline = time.monotonic() + timeout
            while time.monotonic() < deadline:
                value = predicate()
                if value:
                    return value
                time.sleep(0.03)
            raise AssertionError(message)

        def cli(*args, input=None, success=True, json_output=True):
            flags = ["--json"] if json_output else []
            result = subprocess.run([str(binaries / "rolling-pin"), *flags, *args], env=env,
                                    input=input, capture_output=True, timeout=20)
            assert (result.returncode == 0) == success, (args, result.stdout, result.stderr)
            return (json.loads(result.stdout) if json_output else result.stdout.decode()) if success else result

        try:
            compositor = launch([shutil.which("sway"), "--unsupported-gpu", "--config", str(sway_config)], "sway", stdout=subprocess.DEVNULL)
            env["WAYLAND_DISPLAY"] = wait(lambda: next(root.glob("wayland-*.lock"), None), "Sway socket missing").name.removesuffix(".lock")
            inputs = launch([str(project / "target/native-input/native-input")], "input", stdin=subprocess.PIPE, stdout=subprocess.PIPE, text=True)
            assert inputs.stdout.readline().strip() == "ready"

            def command(value):
                inputs.stdin.write(value + "\n")
                inputs.stdin.flush()
                assert inputs.stdout.readline().strip() == "ok"
                time.sleep(0.08)

            def menu(action):
                x, y = menu_position(320, 240, 640, 480)
                command("rightclick 320 240 640 480")
                command(f"click {x + 20} {y + action_y(action, 480)} 640 480")

            logind = start_logind(root, env, launch)
            source = png(160, 100)
            pin_id = cli(input=source, json_output=False).strip()
            assert str(uuid.UUID(pin_id)) == pin_id  # Exercises auto-start and private stdin staging.
            assert cli("status")["pin_count"] == 1
            runtime = root / "ing.ovenl.rolling_pin"
            assert runtime.stat().st_mode & 0o777 == 0o700
            assert (runtime / "control.sock").stat().st_mode & 0o777 == 0o600
            assert not list(runtime.glob("stdin-*"))
            duplicate = subprocess.run([str(binaries / "rolling-pind")], env=env, capture_output=True, timeout=10)
            assert duplicate.returncode != 0 and cli("status")["pin_count"] == 1
            # Decode fits the 1 MiB budget, but adding its presentation buffers
            # beside the first pin does not. That failed add must not poison reload.
            cli(input=png(300, 250), success=False)
            cli("reload")
            assert cli("status")["pin_count"] == 1
            cli(input=b"bad image", success=False)
            assert not list(runtime.glob("stdin-*"))
            fifo = root / "fifo"
            os.mkfifo(fifo)
            cli(str(fifo), success=False)
            # Invalid and oversized IPC must not wedge the singleton.
            with socket.socket(socket.AF_UNIX) as client:
                client.settimeout(3)
                client.connect(str(runtime / "control.sock"))
                client.sendall(b'{"command":"status","unknown":true}\n')
                assert not json.loads(client.recv(65536))["ok"]
            assert cli("status")["pin_count"] == 1

            config.write_text("schema_version = 1\n[pin]\nmaximum_count = 0\n")
            cli("reload", success=False)
            assert cli("status")["pin_count"] == 1
            config.write_text("schema_version = 1\n[pin]\nmaximum_count = 1\n[save]\ndirectory = 'xdg-pictures:saved'\nfilename = 'pin.png'\n")
            cli("reload")
            cli(input=source, success=False)
            assert cli("status")["pin_count"] == 1
            cli("hide")
            assert cli("status")["hidden"]
            cli("show")
            assert not cli("status")["hidden"]

            def lifecycle(action):
                logind.stdin.write(action + "\n")
                logind.stdin.flush()
                assert logind.stdout.readline().strip() == "ok"
            config.write_text("schema_version = 1\n[pin]\nmaximum_count = 2\n[save]\ndirectory = 'xdg-pictures:saved'\nfilename = 'pin.png'\n")
            cli("reload")

            def socket_request(command):
                client = socket.socket(socket.AF_UNIX)
                client.settimeout(5)
                client.connect(str(runtime / "control.sock"))
                client.sendall(json.dumps({"command": command}).encode() + b"\n")
                return client

            def socket_response(client):
                data = b""
                while not data.endswith(b"\n"):
                    block = client.recv(65536)
                    assert block, "capture hold closed before acknowledgement"
                    data += block
                return json.loads(data)

            def capture_hold():
                client = socket_request("capture-hold")
                response = socket_response(client)
                assert response["ok"] and response["result"]["hidden"] is True, response
                return client

            def center_pixel():
                ppm = subprocess.check_output([shutil.which("grim"), "-s", "1", "-t", "ppm", "-"], env=env, timeout=5)
                pixels = ppm.split(b"\n255\n", 1)[1]
                return pixels[(240 * 640 + 320) * 3:][:3]

            assert center_pixel() == bytes((220, 30, 40))
            first = capture_hold()
            # The response fences compositor unmapping, rather than just a queued hide.
            assert center_pixel() == bytes((40, 80, 120))
            second = capture_hold()
            cli(input=source, success=False)
            assert cli("show")["hidden"] is True
            assert center_pixel() == bytes((40, 80, 120))
            first.close()
            assert cli("status")["hidden"]
            second.close()
            wait(lambda: not cli("status")["hidden"], "last hold drop did not restore pins")
            wait(lambda: center_pixel() == bytes((220, 30, 40)), "restored pin did not remap")

            cli("hide")
            held = capture_hold()
            held.close()
            assert cli("status")["hidden"], "hold drop overwrote manual hide"
            cli("show")
            held = capture_hold()
            cli("hide")
            held.close()
            assert cli("status")["hidden"], "manual hide during hold was lost"
            cli("show")

            held = capture_hold()
            lifecycle("lock")
            held.close()
            wait(lambda: cli("status")["inactive"], "lock did not arrive during hold")
            assert cli("status")["hidden"]
            lifecycle("unlock")
            wait(lambda: not cli("status")["hidden"], "unlock did not restore after hold drop")
            held = capture_hold()
            lifecycle("sleep")
            lifecycle("resume")
            wait(lambda: not cli("status")["inactive"], "resume did not arrive during hold")
            assert cli("status")["hidden"], "resume exposed a live hold"
            held.close()
            wait(lambda: not cli("status")["hidden"], "post-resume hold did not release")

            holds = [capture_hold() for _ in range(16)]
            with socket.socket(socket.AF_UNIX) as overflow:
                overflow.settimeout(3)
                overflow.connect(str(runtime / "control.sock"))
                overflow.sendall(b'{"command":"capture-hold"}\n')
                assert not json.loads(overflow.recv(65536))["ok"], "hold sockets must be bounded"
            for held in holds:
                held.close()
            wait(lambda: not cli("status")["hidden"], "bounded holds did not release")

            # Sharing a pending hide must not strand its ordinary control ack.
            os.killpg(compositor.pid, signal.SIGSTOP)
            pending_hide = socket_request("hide")
            cli("status")  # Fence acceptance of the first request on the owner.
            held = socket_request("capture-hold")
            cli("status")
            os.killpg(compositor.pid, signal.SIGCONT)
            assert socket_response(pending_hide)["result"]["hidden"] is True
            assert socket_response(held)["result"]["hidden"] is True
            pending_hide.close()
            held.close()
            cli("show")

            # A hold supersedes a pending Show before its compositor ack.
            cli("hide")
            os.killpg(compositor.pid, signal.SIGSTOP)
            pending_show = socket_request("show")
            cli("status")
            held = socket_request("capture-hold")
            cli("status")
            os.killpg(compositor.pid, signal.SIGCONT)
            show_response = socket_response(pending_show)
            assert not show_response["ok"], show_response
            assert socket_response(held)["result"]["hidden"] is True
            pending_show.close()
            held.close()
            wait(lambda: not cli("status")["hidden"], "superseded Show stranded hold visibility")

            # A queued hide is insufficient: the compositor must acknowledge it.
            os.killpg(compositor.pid, signal.SIGSTOP)
            abandoned = socket.socket(socket.AF_UNIX)
            abandoned.settimeout(0.2)
            abandoned.connect(str(runtime / "control.sock"))
            abandoned.sendall(b'{"command":"capture-hold"}\n')
            try:
                early = abandoned.recv(65536)
                raise AssertionError(("hold acknowledged while compositor stopped", early))
            except socket.timeout:
                pass
            abandoned.close()
            os.killpg(compositor.pid, signal.SIGCONT)
            wait(lambda: not cli("status")["hidden"], "pre-ack disconnect left pins hidden")

            # Abrupt disconnect before a hide acknowledgement must also release.
            for _ in range(8):
                with socket.socket(socket.AF_UNIX) as abandoned:
                    abandoned.connect(str(runtime / "control.sock"))
                    abandoned.sendall(b'{"command":"capture-hold"}\n')
            wait(lambda: not cli("status")["hidden"], "abandoned hold left pins hidden")
            lifecycle("lock")
            wait(lambda: cli("status")["hidden"], "lock did not hide pins")
            cli(input=source, success=False)
            cli("show", success=False)
            lifecycle("unlock")
            wait(lambda: not cli("status")["hidden"], "unlock did not restore pins")
            lifecycle("sleep")
            wait(lambda: cli("status")["hidden"], "sleep did not hide pins")
            lifecycle("resume")
            wait(lambda: not cli("status")["hidden"], "resume did not restore pins")
            menu("copy")  # Copy immutable source, without the pin border or opacity.
            clipboard = subprocess.check_output([shutil.which("wl-paste"), "--no-newline", "--type", "image/png"], env=env, timeout=5)
            assert decoded(clipboard) == decoded(source)
            menu("save")
            saved = wait(lambda: list((root / "Pictures/saved").glob("*.png")), "Save did not publish a PNG")
            assert decoded(saved[0].read_bytes()) == decoded(source)
            assert saved[0].stat().st_mode & 0o777 == 0o600
            menu("save")
            wait(lambda: len(list((root / "Pictures/saved").glob("*.png"))) == 2, "Save overwrote an existing image")
            menu("click-through")
            assert cli("pins", "interactive")["restored"] == 1
            cli("close", pin_id)
            assert cli("status")["pin_count"] == 0
            image_path = root / "image with spaces.png"
            image_path.write_bytes(source)
            plain = cli(str(image_path), "--output", "HEADLESS-1", json_output=False)
            positional_id = str(uuid.UUID(plain.strip()))
            assert plain == positional_id + "\n"
            assert positional_id in cli("status")["pins"]
            cli("close", positional_id)
            structured = cli(str(image_path))
            assert set(structured) == {"pin_id"}
            cli("close", structured["pin_id"])

            def pin_bounds():
                ppm = subprocess.check_output([shutil.which("grim"), "-s", "1", "-t", "ppm", "-"], env=env, timeout=5)
                header, pixels = ppm.split(b"\n255\n", 1)
                assert header.split() == [b"P6", b"640", b"480"]
                points = [(i % 640, i // 640) for i in range(640 * 480)
                          if (pixels[i * 3] > 180 and pixels[i * 3 + 1] < 70 and pixels[i * 3 + 2] < 80)
                          or pixels[i * 3:i * 3 + 3] == bytes((112, 158, 230))]
                assert points, "pin image pixels are missing"
                return (min(x for x, y in points), min(y for x, y in points),
                        max(x for x, y in points) + 1, max(y for x, y in points) + 1)

            geometry_cases = [
                (["--width", "80", "--x", "40", "--y", "60"], (40, 60, 120, 110)),
                (["--height", "50", "--x", "90"], (90, 215, 170, 265)),
                (["--width", "120", "--height", "50", "--y", "30"], (280, 30, 360, 80)),
                (["--x", "-20", "--y", "10"], (0, 10, 140, 110)),
                (["--width", "320", "--x", "20", "--y", "20"], (20, 20, 340, 220)),
            ]
            for flags, expected in geometry_cases:
                geometry_pin = cli(str(image_path), "--output", "HEADLESS-1", *flags)["pin_id"]
                assert pin_bounds() == expected, (flags, pin_bounds(), expected)
                cli("close", geometry_pin)
            stdin_pin = cli("--width", "80", "--x", "40", "--y", "60", input=source)["pin_id"]
            assert pin_bounds() == (40, 60, 120, 110)
            cli("close", stdin_pin)
            for field, value in (("width", 0), ("height", -1)):
                with socket.socket(socket.AF_UNIX) as client:
                    client.settimeout(3)
                    client.connect(str(runtime / "control.sock"))
                    client.sendall(json.dumps({"command": "pin", "path": "/nonexistent.png", field: value}).encode() + b"\n")
                    response = json.loads(client.makefile("rb").readline())
                    assert not response["ok"] and field in response["error"], response
            assert cli("status")["pin_count"] == 0
            if args.image_formats:
                fixtures = project / "crates/rolling-pin/tests/fixtures/image-formats"
                for name in ("red.webp", "red.svg", "red.avif", "alpha-10bit.avif", "red.jxl", "red-container.jxl"):
                    data = (fixtures / name).read_bytes()
                    image_path = root / f"format image {name}"
                    image_path.write_bytes(data)
                    for from_stdin in (False, True):
                        pin = (cli(input=data, json_output=False) if from_stdin
                               else cli(str(image_path), json_output=False))
                        image_id = str(uuid.UUID(pin.strip()))
                        assert pin == image_id + "\n"
                        assert image_id in cli("status")["pins"]
                        ppm = subprocess.check_output([shutil.which("grim"), "-s", "1", "-t", "ppm", "-"], env=env, timeout=5)
                        header, pixels = ppm.split(b"\n255\n", 1)
                        assert header.split() == [b"P6", b"640", b"480"]
                        if name == "alpha-10bit.avif":
                            # Half-transparent blue over the #285078 desktop, then opaque orange.
                            for x, expected in ((304, (40, 91, 175)), (336, (230, 98, 37))):
                                sample = pixels[(240 * 640 + x) * 3:][:3]
                                assert all(abs(a - b) <= 6 for a, b in zip(sample, expected, strict=True)), (name, x, sample)
                        else:
                            center = pixels[(240 * 640 + 320) * 3:][:3]
                            assert center[0] > 200 and center[1] < 40 and center[2] < 40, (name, center)
                        cli("close", image_id)
                    formats_tested.append(name)
                unsupported = fixtures / "red.heic"
                cli(str(unsupported), success=False)
                cli(input=unsupported.read_bytes(), success=False)
                assert cli("status")["pin_count"] == 0
                assert not list(runtime.glob("stdin-*"))
            # Raising the shared budget must also allow clipboard payloads larger
            # than the budget used at process startup (formerly a stale ceiling).
            config.write_text("schema_version = 1\n[limits]\nmaximum_image_memory_mib = 8\n")
            cli("reload")
            large_source = png(600, 450)
            cli(input=large_source)
            menu("copy")
            expected = decoded(large_source)

            def large_copy_is_published():
                data = subprocess.check_output([shutil.which("wl-paste"), "--no-newline", "--type", "image/png"], env=env, timeout=5)
                return decoded(data) == expected

            wait(large_copy_is_published, "large Copy did not publish the expected PNG")
            cli("close-all")
            cli("quit")
            wait(lambda: not (runtime / "control.sock").exists(), "Quit did not release the socket")
            # A compositor that cannot confirm exclusion must never get an ok.
            cli(input=source)
            os.killpg(compositor.pid, signal.SIGSTOP)
            failed_hold = socket_request("capture-hold")
            data = failed_hold.recv(65536)
            assert not data or not json.loads(data)["ok"], data
            failed_hold.close()
            os.killpg(compositor.pid, signal.SIGCONT)
            wait(lambda: not (runtime / "control.sock").exists(), "failed hide did not terminate unsafe owner")
            result = {key: True for key in ("stdin_autostart", "positional_image_plain_id", "json_output_opt_in", "private_runtime", "staging_cleanup", "duplicate_daemon", "failed_add_then_reload", "invalid_input", "strict_ipc", "reload_atomicity", "pin_count_limit", "hide_show", "clipboard_pixel_exact", "save_pixel_exact_private_nonoverwriting", "clickthrough_recovery", "close_quit", "clipboard_limit_reload", "lock_suspend_hide_restore", "capture_hold_compositor_fence", "capture_hold_nested_drop", "capture_hold_manual_visibility", "capture_hold_lifecycle_overlap", "capture_hold_bounded", "capture_hold_abandoned", "capture_hold_pending_controls", "capture_hold_failed_hide")}
            if args.image_formats:
                result["image_formats_file_and_stdin"] = formats_tested
            result["initial_geometry_file_and_stdin"] = True
            (report / "result.json").write_text(json.dumps(result, indent=2) + "\n")
            print(json.dumps(result))
        finally:
            try:
                cli("quit")
            except Exception:
                pass
            for process in reversed(processes):
                if process.poll() is None:
                    os.killpg(process.pid, signal.SIGCONT)
                    os.killpg(process.pid, signal.SIGTERM)
                    try:
                        process.wait(timeout=4)
                    except subprocess.TimeoutExpired:
                        os.killpg(process.pid, signal.SIGKILL)
                        process.wait()
            for log in logs:
                log.close()


if __name__ == "__main__":
    main()
