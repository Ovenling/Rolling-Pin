#!/usr/bin/env python3
"""Check pin clicks and grabs in a short-lived nested Hyprland window.

The parent Wayland compositor must support Aquamarine's nested backend. This
opens a test window but uses its own runtime, configuration, daemon and input
devices; physical-seat access and session-environment updates are disabled.
"""
from session_bus import start_logind
import argparse
import json
import os
from pathlib import Path
import shutil
import signal
import struct
import subprocess
import tempfile
import time
import zlib


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    for name in ("hyprland", "hyprctl", "daemon", "cli", "input", "grim", "output"):
        parser.add_argument("--" + name, required=True)
    parser.add_argument("--two-outputs", action="store_true")
    args = parser.parse_args()
    report = Path(args.output).resolve()
    report.mkdir(parents=True, exist_ok=True)
    # Hyprland's instance signature must still fit in a Unix socket path.
    runtime = Path(tempfile.mkdtemp(prefix="ccph-", dir="/tmp"))
    parent_display = Path(os.environ["WAYLAND_DISPLAY"])
    if not parent_display.is_absolute():
        parent_display = Path(os.environ["XDG_RUNTIME_DIR"]) / parent_display
    env = os.environ.copy()
    for key in ("DISPLAY", "WAYLAND_SOCKET", "SWAYSOCK", "HYPRLAND_INSTANCE_SIGNATURE",
                "XDG_SESSION_ID", "NOTIFY_SOCKET", "WLR_BACKENDS", "WLR_RENDERER"):
        env.pop(key, None)
    env.update(HOME=str(runtime), XDG_RUNTIME_DIR=str(runtime),
               XDG_CONFIG_HOME=str(runtime / "config"), XDG_CACHE_HOME=str(runtime / "cache"),
               XDG_CONFIG_DIRS=str(runtime / "system-config"), WAYLAND_DISPLAY=str(parent_display),
               DBUS_SESSION_BUS_ADDRESS="unix:path=" + str(runtime / "unused-bus"),
               LIBSEAT_BACKEND="none", HYPRLAND_NO_SD_VARS="1", HYPRLAND_NO_RT="1",
               HYPRLAND_NO_CRASHREPORTER="1", ROLLING_PIN_PRIVATE_COMPOSITOR_TEST="1")
    config = runtime / "hyprland.lua"
    config.write_text(
        'hl.monitor({output="",mode="640x480@60",position="auto",scale="1"})\n'
        'hl.config({animations={enabled=true},debug={disable_logs=false}})\n'
        'hl.device({name="wl_pointer",enabled=false})\n'
        'hl.device({name="wl_keyboard",enabled=false})\n'
        'hl.layer_rule({name="pin-test-no-animation",match={namespace="^ing[.]ovenl[.]rolling_pin[.]pin$"},no_anim=true})\n'
    )
    (runtime / "config/rolling-pin").mkdir(parents=True)
    (runtime / "config/ing.ovenl.rolling_pin/config.toml").write_text("schema_version = 1\n")
    def chunk(kind, data):
        return struct.pack("!I", len(data)) + kind + data + struct.pack("!I", zlib.crc32(kind + data))
    pin_image = runtime / "pin.png"
    raw = (b"\0" + bytes((220, 30, 40, 255)) * 160) * 100
    pin_image.write_bytes(b"\x89PNG\r\n\x1a\n" + chunk(b"IHDR", struct.pack("!2I5B", 160, 100, 8, 6, 0, 0, 0))
                          + chunk(b"IDAT", zlib.compress(raw)) + chunk(b"IEND", b""))
    processes, logs = [], []

    def launch(command, name, **kwargs):
        log = (report / (name + ".log")).open("wb")
        logs.append(log)
        process = subprocess.Popen(command, env=kwargs.pop("env", env),
                                   stdout=kwargs.pop("stdout", log), stderr=log,
                                   start_new_session=True, **kwargs)
        processes.append(process)
        return process

    def wait(predicate, message, process, timeout=10):
        deadline = time.monotonic() + timeout
        while time.monotonic() < deadline:
            assert process.poll() is None, message + ": process exited"
            value = predicate()
            if value:
                return value
            time.sleep(0.02)
        raise AssertionError(message)

    def ctl(*command):
        return subprocess.check_output([args.hyprctl, *command], env=env, timeout=5).decode()

    def layers():
        return [layer for monitor in json.loads(ctl("-j", "layers")).values()
                for level in monitor["levels"].values() for layer in level
                if layer["namespace"] == "ing.ovenl.rolling_pin.pin"]

    def visible_pin():
        ppm = subprocess.check_output([args.grim, "-s", "1", "-t", "ppm", "-"], env=env, timeout=5)
        header, pixels = ppm.split(b"\n255\n", 1)
        width, height = map(int, header.split()[1:3])
        assert len(pixels) == width * height * 3
        xs, ys = [], []
        offset = pixels.find(bytes((220, 30, 40)))
        while offset >= 0:
            if offset % 3 == 0:
                pixel = offset // 3
                xs.append(pixel % width)
                ys.append(pixel // width)
            offset = pixels.find(bytes((220, 30, 40)), offset + 3)
        if not xs:
            return None
        return {"x": min(xs), "y": min(ys), "w": max(xs) - min(xs) + 1,
                "h": max(ys) - min(ys) + 1, "red_pixels": len(xs)}

    def surface_ids():
        return {layer["address"] for layer in layers()}

    def cli(*command):
        return subprocess.check_output([args.cli, "--json", *command], env=env, stderr=subprocess.PIPE, timeout=15).decode()

    try:
        hyprland = launch([args.hyprland, "-c", str(config)], "hyprland")
        lock = wait(lambda: next(runtime.glob("hypr/*/hyprland.lock"), None),
                    "nested Hyprland did not start", hyprland)
        env["HYPRLAND_INSTANCE_SIGNATURE"] = lock.parent.name
        env["WAYLAND_DISPLAY"] = lock.read_text().splitlines()[1]
        assert not ctl("configerrors").strip(), "private Hyprland configuration was rejected"
        if args.two_outputs:
            # Create both before waiting: the nested backend can leave its
            # initial output announcement queued until another parent event.
            assert ctl("output", "create", "wayland").strip() == "ok"
        monitor = wait(lambda: next((m for m in json.loads(ctl("-j", "monitors")) if m["width"] > 0), None),
                       "nested output did not become ready", hyprland)
        if args.two_outputs:
            wait(lambda: len([m for m in json.loads(ctl("-j", "monitors")) if m["width"] > 0]) == 2,
                 "second nested output did not become ready", hyprland)
            # The parent tiles the two nested windows after their initial
            # modes. Aquamarine does not reposition auto outputs on resize.
            time.sleep(0.3)
            monitors = sorted(json.loads(ctl("-j", "monitors")), key=lambda m: m["name"])
            left = 0
            rules = []
            for m in monitors:
                rules.append(f'hl.monitor({{output="{m["name"]}",mode="{m["width"]}x{m["height"]}@60",position="{left}x0",scale="1"}})')
                left += m["width"]
            ctl("eval", ";".join(rules))
            time.sleep(0.1)
        inputs = launch([args.input], "input", stdin=subprocess.PIPE, stdout=subprocess.PIPE, text=True)
        assert inputs.stdout.readline().strip() == "ready"
        start_logind(runtime, env, launch)
        daemon = launch([args.daemon], "daemon", env=env | {"WAYLAND_DEBUG": "1"})
        def ready():
            try:
                return json.loads(cli("status", "--json"))["state"] == "idle"
            except subprocess.CalledProcessError:
                return False
        wait(ready, "private daemon did not become ready", daemon)
        assert "pin_id" in cli(str(pin_image))
        candidate, stable_frames = None, 0
        def stable_initial_pin():
            nonlocal candidate, stable_frames
            pin = visible_pin()
            stable_frames = stable_frames + 1 if pin and pin == candidate else 1
            candidate = pin
            return pin if pin and stable_frames >= 3 else None
        initial = wait(stable_initial_pin, "pin did not settle after nested output setup", daemon)
        subprocess.run([args.grim, "-s", "1", str(report / "initial.png")], env=env, check=True)
        initial_surfaces = surface_ids()
        x, y = initial["x"] + initial["w"] // 2, initial["y"] + initial["h"] // 2

        def command(text, pause=0.06):
            inputs.stdin.write(text + "\n")
            inputs.stdin.flush()
            assert inputs.stdout.readline().strip() == "ok"
            time.sleep(pause)

        def point(action, px, py, pause=0.06):
            monitors = json.loads(ctl("-j", "monitors"))
            width = max(m["x"] + m["width"] for m in monitors)
            height = max(m["y"] + m["height"] for m in monitors)
            command(f"{action} {px} {py} {width} {height}", pause)

        def move(px, py, pause=0.06):
            point("move", px, py, pause)

        for _ in range(3):
            point("click", x, y)
            time.sleep(0.1)
            current = visible_pin()
            assert surface_ids() == initial_surfaces, \
                "a plain click replaced the pin layer"
            # Center is invariant even when compositor filtering rounds the
            # two border edges inward by a pixel. Protocol positions are also
            # retained in daemon.log for diagnosing a failed assertion.
            def center(pin):
                return (2 * pin["x"] + pin["w"], 2 * pin["y"] + pin["h"])
            if not current or center(current) != center(initial):
                subprocess.run([args.grim, "-s", "1", str(report / "click-failure.png")], env=env, check=True)
                raise AssertionError(f"a plain click moved the pin: {initial} -> {current}")

        def at_left(left):
            pin = visible_pin()
            return pin if pin and abs(pin["x"] - left) <= 2 else None

        move(x, y)
        command("button 1")
        move(x + 80, y)
        wait(lambda: at_left(initial["x"] + 80), "pin stopped following the held pointer", daemon)
        move(x + 120, y)
        wait(lambda: at_left(initial["x"] + 120), "mapping a replacement ended the drag", daemon)
        command("button 0")
        assert surface_ids() == initial_surfaces, "drag created or replaced a pin layer"
        assert at_left(initial["x"] + 120), "release moved the pin"

        # Keyboard focus must be usable immediately after replacing the grab
        # layer, without an extra click or motion to activate the new surface.
        command("mods 4")
        command("scroll -15")
        command("mods 0")
        wait(lambda: (pin := visible_pin()) and pin["w"] > initial["w"],
             "Ctrl+scroll lost keyboard focus after dragging", daemon)
        command("mods 4")
        command("scroll 15")
        command("mods 0")
        wait(lambda: (pin := visible_pin()) and abs(pin["w"] - initial["w"]) <= 2,
             "pin did not return to its original size", daemon)

        # Release immediately after the first movement, then begin another
        # drag. No delayed replacement may steal this next button press.
        before = visible_pin()
        x, y = before["x"] + before["w"] // 2, before["y"] + before["h"] // 2
        move(x, y)
        command("button 1", 0)
        move(x + 25, y, 0)
        command("button 0", 0)
        assert surface_ids() == initial_surfaces, "quick drag changed the pin layers"
        before = wait(visible_pin, "quick drag hid the pin", daemon)
        x, y = before["x"] + before["w"] // 2, before["y"] + before["h"] // 2
        move(x, y)
        command("button 1")
        move(x - 50, y)
        wait(lambda: at_left(before["x"] - 50), "pin could not be dragged again after quick release", daemon)
        command("button 0")
        assert surface_ids() == initial_surfaces, "repeated drag changed the pin layers"
        if args.two_outputs:
            monitors = sorted(json.loads(ctl("-j", "monitors")), key=lambda m: m["x"])
            seam = monitors[1]["x"]
            before = visible_pin()
            x, y = before["x"] + before["w"] // 2, before["y"] + before["h"] // 2
            direction = 1 if x < seam else -1
            move(x, y)
            command("button 1")
            move(seam, y)
            def spanning():
                pin = visible_pin()
                return pin and pin["x"] < seam - 20 and pin["x"] + pin["w"] > seam + 20
            wait(spanning, "pin did not span both Hyprland outputs", daemon)
            command("button 0")
            assert surface_ids() == initial_surfaces, "crossing created or replaced a pin layer"
            # Start on a spanning pin, where the already-visible other slice
            # must not make us hide the pressed slice before its replacement.
            x = seam - direction * 20
            move(x, y)
            command("button 1")
            destination = seam + direction * 180
            move(destination, y)
            grab_offset = x - (seam - before["w"] // 2)
            expected_left = destination - grab_offset
            wait(lambda: at_left(expected_left), "held drag stopped at the monitor boundary", daemon)
            move(destination + direction * 30, y)
            first_crossing = wait(lambda: at_left(expected_left + direction * 30),
                                  "drag did not continue on the destination output", daemon)
            move(x, y)
            wait(spanning, "pin did not span both outputs on the way back", daemon)
            opposite = seam - direction * 180
            move(opposite, y)
            wait(lambda: at_left(opposite - grab_offset),
                 "held drag did not return to the starting output", daemon)
            command("button 0")
            second_crossing = wait(lambda: at_left(opposite - grab_offset),
                                   "releasing the drag moved the pin", daemon)
            assert surface_ids() == initial_surfaces, "cross-output release changed the pin layers"
            # Movement can preserve the position even if Hyprland retains the
            # old viewport size or paints the border color over the image.
            # Compare both destinations before any interaction can repaint it.
            crossings = f"{before} -> {first_crossing}, {second_crossing}"
            for crossed in (first_crossing, second_crossing):
                assert abs(crossed["w"] - before["w"]) <= 2 and abs(crossed["h"] - before["h"]) <= 2, \
                    f"crossing changed the pin size: {crossings}"
                # A couple of filtered edge pixels may differ on each axis.
                assert abs(crossed["red_pixels"] - before["red_pixels"]) <= 2 * (before["w"] + before["h"]), \
                    f"crossing changed the pin image: {crossings}"
        result = {"click_kept_surface": True, "held_drag_continued": True,
                  "keyboard_focus_preserved": True, "quick_release_recovered": True,
                  "two_outputs": args.two_outputs}
        if args.two_outputs:
            result["cross_output_pixels_preserved"] = True
        (report / "result.json").write_text(json.dumps(result, indent=2) + "\n")
        print(json.dumps(result))
    finally:
        for process in reversed(processes):
            if process.poll() is None:
                os.killpg(process.pid, signal.SIGTERM)
                try:
                    process.wait(timeout=3)
                except subprocess.TimeoutExpired:
                    os.killpg(process.pid, signal.SIGKILL)
                    process.wait(timeout=3)
        for log in logs:
            log.close()
        for log in runtime.glob("hypr/*/hyprland.log"):
            shutil.copyfile(log, report / "hyprland-debug.log")
        shutil.rmtree(runtime)


if __name__ == "__main__":
    main()
