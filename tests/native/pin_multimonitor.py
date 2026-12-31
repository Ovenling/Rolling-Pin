#!/usr/bin/env python3
"""Exercise continuous pin dragging on two owned headless Sway outputs."""
from session_bus import start_logind
from pin_menu import menu_background, action_y, menu_position as layout_menu_position
import argparse
import json
import os
import random
import re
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
    for name in ("daemon", "cli", "sway", "input", "grim", "output"):
        parser.add_argument("--" + name, required=True)
    parser.add_argument("--right-scale", type=float, default=1.0, choices=(1.0, 1.5, 2.0))
    parser.add_argument("--vertical", action="store_true")
    parser.add_argument("--start-second", action="store_true")
    parser.add_argument("--limited-memory", action="store_true")
    parser.add_argument("--zoom-pressure", action="store_true")
    parser.add_argument("--overlap", action="store_true")
    parser.add_argument("--visibility-cycle", action="store_true")
    parser.add_argument("--default-cursor", action="store_true")
    parser.add_argument("--remove-output", action="store_true")
    parser.add_argument("--remove-contained", action="store_true")
    parser.add_argument("--swaymsg")
    args = parser.parse_args()
    report = Path(args.output).resolve()
    report.mkdir(parents=True, exist_ok=True)
    root = Path(tempfile.mkdtemp(prefix="cc-pin-monitors-"))
    root.chmod(0o700)
    env = os.environ.copy()
    for key in ("DISPLAY", "WAYLAND_DISPLAY", "WAYLAND_SOCKET", "SWAYSOCK", "DBUS_SESSION_BUS_ADDRESS", "NOTIFY_SOCKET"):
        env.pop(key, None)
    env.update(HOME=str(root), XDG_RUNTIME_DIR=str(root), XDG_CONFIG_HOME=str(root / "config"),
               XDG_CACHE_HOME=str(root / "cache"), XDG_CONFIG_DIRS=str(root / "system-config"),
               WLR_BACKENDS="headless", WLR_HEADLESS_OUTPUTS="2", WLR_RENDERER="pixman",
               WLR_LIBINPUT_NO_DEVICES="1", LIBGL_ALWAYS_SOFTWARE="1", GALLIUM_DRIVER="llvmpipe",
               ROLLING_PIN_PRIVATE_COMPOSITOR_TEST="1")
    width, height, seam = 1280, 480, 640
    physical_width, physical_height = (height, width) if args.vertical else (width, height)
    output_width, output_height = (480, 640) if args.vertical else (640, 480)
    second_position = "0 640" if args.vertical else "640 0"
    (root / "sway.conf").write_text(
        "xwayland disable\nseat seat0 fallback true\n"
        f"output HEADLESS-1 mode {output_width}x{output_height} position 0 0 scale 1 bg #285078 solid_color\n"
        f"output HEADLESS-2 mode {round(output_width * args.right_scale)}x{round(output_height * args.right_scale)} "
        f"position {second_position} scale {args.right_scale} bg #285078 solid_color\n"
    )
    config = root / "config/ing.ovenl.rolling_pin/config.toml"
    config.parent.mkdir(parents=True)
    memory_limit = 1 if args.zoom_pressure else 2 if args.limited_memory else None
    config.write_text("schema_version = 1\n" + (f"[limits]\nmaximum_image_memory_mib = {memory_limit}\n" if memory_limit else ""))
    def chunk(kind, data):
        return struct.pack("!I", len(data)) + kind + data + struct.pack("!I", zlib.crc32(kind + data))
    pin_width, pin_height = (220, 160) if args.zoom_pressure else (480, 300) if args.limited_memory else (160, 100)
    if args.zoom_pressure:
        rng = random.Random(827)
        raw = b"".join(b"\0" + b"".join(bytes((rng.randrange(181, 256), rng.randrange(0, 70),
                                                rng.randrange(0, 80), 255))
                                        for _ in range(pin_width)) for _ in range(pin_height))
    else:
        raw = (b"\0" + bytes((220, 30, 40, 255)) * pin_width) * pin_height
    pin_image = root / "pin.png"
    pin_image.write_bytes(b"\x89PNG\r\n\x1a\n" + chunk(b"IHDR", struct.pack("!2I5B", pin_width, pin_height, 8, 6, 0, 0, 0)) + chunk(b"IDAT", zlib.compress(raw)) + chunk(b"IEND", b""))
    processes, logs = [], []

    def launch(command, tag, **kwargs):
        log = (report / f"{tag}.stderr").open("wb")
        logs.append(log)
        process = subprocess.Popen(command, env=kwargs.pop("env", env), stderr=log, start_new_session=True, **kwargs)
        processes.append(process)
        return process

    def wait(predicate, message, timeout=10):
        deadline = time.monotonic() + timeout
        while time.monotonic() < deadline:
            value = predicate()
            if value:
                return value
            time.sleep(0.05)
        if "WAYLAND_DISPLAY" in env:
            subprocess.run([args.grim, "-s", "1", str(report / "failure.png")], env=env, check=False)
            print("Last visible pin bounds:", red_bounds(image_pixels()), flush=True)
        raise AssertionError(message)

    def cli(*command):
        return subprocess.check_output([args.cli, "--json", *command], env=env, stderr=subprocess.PIPE, timeout=15).decode()

    def image_pixels():
        ppm = subprocess.check_output([args.grim, "-s", "1", "-t", "ppm", "-"], env=env, timeout=5)
        header, pixels = ppm.split(b"\n255\n", 1)
        assert header.split() == [b"P6", str(physical_width).encode(), str(physical_height).encode()], header
        assert len(pixels) == physical_width * physical_height * 3
        return pixels

    def physical(x, y):
        return (y, x) if args.vertical else (x, y)

    def pixel_offset(x, y):
        x, y = physical(x, y)
        return (y * physical_width + x) * 3

    def red_bounds(pixels):
        xs, ys = [], []
        for index in range(0, len(pixels), 3):
            r, g, b = pixels[index:index + 3]
            if r > 180 and g < 70 and b < 80:
                pixel = index // 3
                physical_x = pixel % physical_width
                physical_y = pixel // physical_width
                x, y = (physical_y, physical_x) if args.vertical else (physical_x, physical_y)
                xs.append(x)
                ys.append(y)
        return (min(xs), min(ys), max(xs), max(ys)) if xs else None

    try:
        sway = launch([args.sway, "--unsupported-gpu", "--config", str(root / "sway.conf")], "sway", stdout=subprocess.DEVNULL)
        def display():
            assert sway.poll() is None, (report / "sway.stderr").read_text()
            return next(root.glob("wayland-*.lock"), None)
        env["WAYLAND_DISPLAY"] = wait(display, "private compositor did not start").name.removesuffix(".lock")
        if args.remove_output or args.remove_contained:
            assert args.swaymsg, "output removal requires --swaymsg"
            env["SWAYSOCK"] = str(wait(lambda: next(root.glob("sway-ipc.*.sock"), None),
                                       "private compositor IPC socket did not appear"))
        inputs = launch([args.input], "input", stdin=subprocess.PIPE, stdout=subprocess.PIPE, text=True)
        assert inputs.stdout.readline().strip() == "ready"
        start_logind(root, env, launch)
        daemon_env = env | {"WAYLAND_DEBUG": "client"} if args.default_cursor else env
        daemon = launch([args.daemon], "daemon", env=daemon_env, stdout=subprocess.DEVNULL)
        def ready():
            assert daemon.poll() is None, (report / "daemon.stderr").read_text()
            try:
                return json.loads(cli("status", "--json"))["state"] == "idle"
            except subprocess.CalledProcessError:
                return False
        wait(ready, "daemon did not become ready")

        def move(x, y):
            point_command("move", x, y)

        def point_command(action, x, y):
            x, y = physical(x, y)
            command(f"{action} {x} {y} {physical_width} {physical_height}")

        def menu_position(x, y):
            x, y = physical(x, y)
            output_x = 640 if not args.vertical and x >= 640 else 0
            output_y = 640 if args.vertical and y >= 640 else 0
            return layout_menu_position(x, y, output_width, output_height, output_x, output_y)

        def await_menu(left, top, nested=False):
            def ready():
                pixels = image_pixels()
                def on_surface(y):
                    offset = pixel_offset(*canonical(left + 110, top + y))
                    return menu_background(pixels[offset:offset + 3])
                return on_surface(16 if nested else 58) and on_surface(186) != nested
            wait(ready, "expected menu surface did not appear")

        def canonical(x, y):
            return (y, x) if args.vertical else (x, y)

        def command(text):
            inputs.stdin.write(text + "\n")
            inputs.stdin.flush()
            assert inputs.stdout.readline().strip() == "ok"
            time.sleep(0.06)

        assert "pin_id" in cli(str(pin_image))
        initial = wait(lambda: red_bounds(image_pixels()), "pin did not appear")
        center_x = (initial[0] + initial[2]) // 2
        center_y = (initial[1] + initial[3]) // 2
        if args.default_cursor:
            def assert_default_cursor_after(action):
                trace = report / "daemon.stderr"
                offset = trace.stat().st_size
                action()
                def requested_default():
                    text = trace.read_bytes()[offset:].decode("utf-8", errors="replace")
                    entries = re.findall(r"wl_pointer[@#]\d+\.enter(?:, )?\((\d+),", text)
                    defaults = re.findall(r"wp_cursor_shape_device_v1[@#]\d+\.set_shape\((\d+), 1\)", text)
                    return bool(entries) and entries[-1] in defaults
                wait(requested_default, "pin entry did not explicitly request the default cursor")
            assert_default_cursor_after(lambda: move(center_x, center_y))
            move(10, 10)
            assert_default_cursor_after(lambda: move(center_x, center_y))
            assert_default_cursor_after(lambda: point_command("rightclick", center_x, center_y))
            result = {"pin_entry_default_cursor": True, "pin_reentry_default_cursor": True,
                      "menu_entry_default_cursor": True}
            (report / "result.json").write_text(json.dumps(result, indent=2) + "\n")
            print(json.dumps(result))
            return
        if args.overlap:
            top_image = root / "top.png"
            top_raw = (b"\0" + bytes((30, 210, 50, 255)) * 100) * 80
            top_image.write_bytes(b"\x89PNG\r\n\x1a\n" + chunk(b"IHDR", struct.pack("!2I5B", 100, 80, 8, 6, 0, 0, 0))
                                  + chunk(b"IDAT", zlib.compress(top_raw)) + chunk(b"IEND", b""))
            assert "pin_id" in cli(str(top_image))
            def pixel(x, y):
                pixels = image_pixels()
                offset = pixel_offset(x, y)
                return tuple(pixels[offset:offset + 3])
            wait(lambda: pixel(center_x, center_y) == (30, 210, 50), "newer pin did not cover the older pin")
            press_x = initial[0] + 10
            move(press_x, center_y)
            command("button 1")
            move(press_x + 100, center_y)
            wait(lambda: (bounds := red_bounds(image_pixels())) and abs(bounds[0] - (initial[0] + 100)) <= 2,
                 "older pin did not follow its exposed drag target")
            # Sample away from the cursor, which grim includes in this fixture.
            overlap_pixel = pixel(press_x + 100, center_y - 20)
            subprocess.run([args.grim, "-s", "1", str(report / "overlap.png")], env=env, check=True)
            assert overlap_pixel == (220, 30, 40), f"dragged older pin stayed underneath the newer pin: {overlap_pixel}"
            command("button 0")
            # The shared root must route through a click-through upper pin
            # to the interactive sibling underneath it.
            point_command("rightclick", center_x + 100, center_y)
            menu_left, menu_top = menu_position(center_x + 100, center_y)
            await_menu(menu_left, menu_top)
            point_command("click", *canonical(menu_left + 10, menu_top + action_y("click-through", output_height)))
            move(press_x + 100, center_y - 20)
            command("button 1")
            move(press_x, center_y - 20)
            command("button 0")
            wait(lambda: pixel(press_x, center_y - 30) == (30, 210, 50),
                 "click-through upper pin blocked the sibling underneath")
            assert abs(red_bounds(image_pixels())[0] - (initial[0] + 100)) <= 2
            # The small lock is the only active part of the red pin.
            lock_x = initial[2] + 100 - 9
            lock_y = initial[1] + 9
            wait(lambda: pixel(lock_x - 6, lock_y) == (101, 229, 228),
                 "restore button was not rendered")
            point_command("click", lock_x, lock_y)
            move(center_x + 100, center_y)
            wait(lambda: pixel(lock_x, lock_y) == (220, 30, 40),
                 "restore button did not disappear")
            command("button 1")
            move(center_x + 130, center_y)
            command("button 0")
            wait(lambda: abs(red_bounds(image_pixels())[0] - (initial[0] + 130)) <= 2,
                 "restored upper pin could not be dragged")
            point_command("rightclick", center_x + 130, center_y)
            menu_left, menu_top = menu_position(center_x + 130, center_y)
            await_menu(menu_left, menu_top)
            point_command("click", *canonical(menu_left + 10, menu_top + action_y("opacity", output_height)))
            await_menu(menu_left, menu_top, nested=True)
            point_command("click", *canonical(menu_left + 10, menu_top + action_y("opacity-down", output_height)))
            await_menu(menu_left, menu_top, nested=True)
            command("key 1 0")
            command("key 1 0")
            wait(lambda: pixel(center_x + 150, center_y - 20) != (220, 30, 40),
                 "menu opacity action did not take effect")
            # Sway returns keyboard focus after pointer motion when an
            # on-demand menu unmaps. No additional pin click is needed.
            move(center_x + 131, center_y)
            command("key 11 0")
            wait(lambda: pixel(center_x + 150, center_y - 20) == (220, 30, 40),
                 "keyboard reset lost its pin after closing the menu")
            result = {"drag_raised_older_pin": True, "clickthrough_reached_sibling": True,
                      "interaction_restored": True, "keyboard_reset_after_menu": True}
            if args.visibility_cycle:
                before_capture = red_bounds(image_pixels())
                cli("hide")
                cli("show")
                wait(lambda: json.loads(cli("status", "--json"))["state"] == "idle",
                     "capture did not return to idle")
                wait(lambda: red_bounds(image_pixels()) == before_capture,
                     "pins did not restore their positions after capture")
                move(center_x + 130, center_y)
                command("button 1")
                move(center_x + 150, center_y)
                command("button 0")
                wait(lambda: abs(red_bounds(image_pixels())[0] - (initial[0] + 150)) <= 2,
                     "restored pin did not remain interactive")
                result["explicit_hide_restore"] = True
            (report / "result.json").write_text(json.dumps(result, indent=2) + "\n")
            print(json.dumps(result))
            return
        if args.start_second and center_x < seam:
            move(center_x, center_y)
            command("button 1")
            move(seam + 220, center_y)
            command("button 0")
            def initial_on_second():
                bounds = red_bounds(image_pixels())
                return bounds if bounds and abs((bounds[0] + bounds[2]) / 2 - (seam + 220)) < 5 else None
            initial = wait(initial_on_second, "pin did not move to the second output")
            center_x = (initial[0] + initial[2]) // 2
        direction = 1 if center_x < seam else -1
        def remove_starting_output():
            removed = "HEADLESS-1" if center_x < seam else "HEADLESS-2"
            remaining = "HEADLESS-2" if removed == "HEADLESS-1" else "HEADLESS-1"
            subprocess.run([args.swaymsg, "output", removed, "disable"], env=env, check=True,
                           stdout=subprocess.DEVNULL)
            if args.remove_output:
                command("button 0")
            time.sleep(0.5)
            assert daemon.poll() is None and json.loads(cli("status", "--json"))["pin_count"] == 1, \
                "removing one output closed the entire pin"
            def visible_on_remaining_output():
                ppm = subprocess.check_output([args.grim, "-o", remaining, "-t", "ppm", "-"], env=env, timeout=5)
                pixels = ppm.split(b"\n255\n", 1)[1]
                return any(pixels[index] > 180 and pixels[index + 1] < 70 and pixels[index + 2] < 80
                           for index in range(0, len(pixels), 3))
            wait(visible_on_remaining_output, "pin did not remain visible on the surviving output")
            result = {"removed_output": removed, "pin_survived": True, "surviving_output_visible": True}
            (report / "result.json").write_text(json.dumps(result, indent=2) + "\n")
            print(json.dumps(result))
        if args.remove_contained:
            remove_starting_output()
            return
        if args.zoom_pressure:
            # Retain the encoded file-drag payload and menu pool, then attempt
            # to resize with the shared budget nearly full.
            move(center_x, center_y)
            command("mods 4")
            command("button 1")
            command("button 0")
            command("mods 0")
            assert red_bounds(image_pixels())
            point_command("rightclick", center_x, center_y)
            move(center_x - 75, center_y - 50)
            command("mods 4")
            command("scroll -90")
            command("mods 0")
            time.sleep(0.5)
            assert red_bounds(image_pixels()), "pin vanished after a memory-limited zoom in"
            command("mods 4")
            command("scroll 15")
            command("mods 0")
            time.sleep(0.5)
            status = json.loads(cli("status", "--json"))
            assert status["pin_service"]["usable"] and status["pin_count"] == 1
            assert red_bounds(image_pixels()), "pin vanished after a memory-limited zoom out"
            result = {"zoom_pressure_preserved_pin": True}
            (report / "result.json").write_text(json.dumps(result, indent=2) + "\n")
            print(json.dumps(result))
            return
        move(center_x, center_y)
        command("button 1")
        if args.limited_memory:
            move(center_x + direction * 80, center_y)
            wait(lambda: (bounds := red_bounds(image_pixels())) and
                 abs((bounds[0] + bounds[2]) / 2 - (center_x + direction * 80)) < 5,
                 "in-output drag unnecessarily required another image buffer")
            # Crossing would add another output's image buffers and exceed
            # this limit, although moving within the starting output fits.
            move(seam, center_y)
            command("button 0")
            final = wait(lambda: red_bounds(image_pixels()), "pin disappeared after memory-limited drag")
            center_x += direction * 80
            assert abs((final[0] + final[2]) / 2 - center_x) < 5, "drag exceeded its presentation budget"
            assert daemon.poll() is None and json.loads(cli("status", "--json"))["pin_count"] == 1
            # A single motion can leave one output completely. Reuse its
            # released buffers in either output-enumeration direction.
            for destination_x in (960, 320):
                move(center_x, center_y)
                command("button 1")
                move(destination_x, center_y)
                command("button 0")
                wait(lambda: (bounds := red_bounds(image_pixels())) and
                     abs((bounds[0] + bounds[2]) / 2 - destination_x) < 5,
                     "constrained-budget jump failed in one direction")
                center_x = destination_x
            point_command("rightclick", center_x, center_y)
            menu_left, menu_top = menu_position(center_x, center_y)
            def limited_menu_visible():
                pixels = image_pixels()
                offset = pixel_offset(*canonical(menu_left + 110, menu_top + 58))
                r, g, b = pixels[offset:offset + 3]
                return menu_background((r,g,b))
            wait(limited_menu_visible, "menu did not reopen after a memory-limited drag")
            await_menu(menu_left, menu_top)
            point_command("click", *canonical(menu_left + 10, menu_top + action_y("close", output_height)))
            wait(lambda: json.loads(cli("status", "--json"))["pin_count"] == 0, "pin became unusable after a rejected drag")
            wait(lambda: json.loads(cli("status", "--json"))["image_memory"]["in_use_bytes"] == 0,
                 "released pin buffers stayed reserved")
            result = {"memory_limit_preserved_pin": True, "pin_remained_interactive": True,
                      "constrained_jumps_both_directions": True}
            (report / "result.json").write_text(json.dumps(result, indent=2) + "\n")
            print(json.dumps(result))
            return
        move(seam, center_y)
        def straddles():
            bounds = red_bounds(image_pixels())
            return bounds if bounds and bounds[0] < seam - 30 and bounds[2] > seam + 30 else None
        across = wait(straddles, "pin was not visible on both outputs during the drag", timeout=4)
        if args.remove_output:
            remove_starting_output()
            return
        pixels = image_pixels()
        for x in (seam - 1, seam):
            offset = pixel_offset(x, center_y - 20)
            r, g, b = pixels[offset:offset + 3]
            assert r > 180 and g < 70 and b < 80, "a border or gap appeared at the monitor seam"
        subprocess.run([args.grim, "-s", "1", str(report / "straddling.png")], env=env, check=True)

        destination = seam + direction * 220
        move(destination, center_y)
        def centered(expected):
            bounds = red_bounds(image_pixels())
            return bounds if bounds and abs((bounds[0] + bounds[2]) / 2 - expected) < 5 else None
        wait(lambda: centered(destination), "pin stopped following the pointer after leaving its starting output")
        destination += direction * 50
        move(destination, center_y)
        wait(lambda: centered(destination), "pointer grab ended before the drag was released")
        opposite = seam - direction * 180
        move(opposite, center_y)
        wait(lambda: centered(opposite), "pin failed to follow the pointer back across the seam")
        move(destination, center_y)
        wait(lambda: centered(destination), "pin failed to cross the seam a second time")
        command("button 0")
        wait(lambda: centered(destination), "pin jumped when the drag was released")
        subprocess.run([args.grim, "-s", "1", str(report / "destination.png")], env=env, check=True)

        # Reopen a pin spanning the seam and right-click its left slice. Its
        # center belongs to the right output, but the menu should open where
        # the click occurred on the left output.
        move(destination, center_y)
        command("button 1")
        move(seam, center_y)
        wait(straddles, "pin did not straddle the seam during the second drag")
        command("button 0")
        wait(lambda: centered(seam), "pin jumped after releasing on the seam")
        point_command("click", seam + 20, center_y)
        move(seam + 20, center_y)
        before_zoom = red_bounds(image_pixels())
        initial_span = before_zoom[2] - before_zoom[0]
        command("mods 4")
        command("scroll -15")
        command("mods 0")
        wait(lambda: (bounds := red_bounds(image_pixels())) and bounds[2] - bounds[0] > initial_span + 5,
             "pin did not zoom across the seam")
        command("mods 4")
        command("scroll 15")
        command("mods 0")
        wait(lambda: (bounds := red_bounds(image_pixels())) and abs(bounds[2] - bounds[0] - initial_span) <= 2,
             "pin did not return to its original size after zooming")
        point_command("rightclick", seam - 30, center_y)
        menu_left, menu_top = menu_position(seam - 30, center_y)
        def menu_on_left():
            pixels = image_pixels()
            offset = pixel_offset(*canonical(menu_left + 110, menu_top + 58))
            r, g, b = pixels[offset:offset + 3]
            return menu_background((r,g,b))
        wait(menu_on_left, "context menu did not open on the clicked output")
        point_command("click", seam + 40, center_y)
        move(seam + 40, center_y)
        command("button 1")
        move(destination, center_y)
        # The second drag starts 40 pixels right of the pin's center.
        final_center = destination - 40
        wait(lambda: centered(final_center), "pin did not move after dismissing the seam menu")
        command("button 0")
        wait(lambda: centered(final_center), "pin jumped after the final drag")

        move(final_center, center_y)
        sample_x, sample_y = final_center + 20, center_y - 20
        def color_at_sample():
            pixels = image_pixels()
            offset = pixel_offset(sample_x, sample_y)
            return tuple(pixels[offset:offset + 3])
        original_color = color_at_sample()
        command("scroll 15")
        wait(lambda: color_at_sample() != original_color, "pin opacity did not repaint after scrolling")
        command("scroll -15")
        wait(lambda: color_at_sample() == original_color, "pin opacity did not return after scrolling back")

        point_command("rightclick", final_center, center_y)
        menu_left, menu_top = menu_position(final_center, center_y)
        await_menu(menu_left, menu_top)
        point_command("click", *canonical(menu_left + 10, menu_top + action_y("close", output_height)))
        wait(lambda: json.loads(cli("status", "--json"))["pin_count"] == 0, "menu on the destination output did not close the pin")
        wait(lambda: json.loads(cli("status", "--json"))["image_memory"]["in_use_bytes"] == 0,
             "released pin buffers stayed reserved after crossing")
        result = {"right_scale": args.right_scale, "vertical": args.vertical, "straddled": across, "destination": destination,
                  "grab_survived_crossing": True, "reverse_drag_worked": True,
                  "release_kept_position": True, "seam_menu_worked": True,
                  "seam_zoom_worked": True, "opacity_repainted": True,
                  "destination_menu_worked": True}
        (report / "result.json").write_text(json.dumps(result, indent=2) + "\n")
        print(json.dumps(result))
    finally:
        for process in reversed(processes):
            try:
                os.killpg(process.pid, signal.SIGTERM)
            except ProcessLookupError:
                pass
            try:
                process.wait(timeout=3)
            except subprocess.TimeoutExpired:
                os.killpg(process.pid, signal.SIGKILL)
                process.wait(timeout=3)
        for log in logs:
            log.close()
        shutil.rmtree(root)


if __name__ == "__main__":
    main()
