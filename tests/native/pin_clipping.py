#!/usr/bin/env python3
"""Measure enlarged-pin clipping on owned outputs and reject repainting on drag."""
import argparse
import json
import os
from pathlib import Path
import re
import select
import shutil
import signal
import struct
import subprocess
import tempfile
import time
import zlib

from pin_memory import cpu_time, smaps
from session_bus import start_logind


WIDTH, HEIGHT = 5120, 1440
RED = bytes((220, 30, 40))


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--bin-dir", default="target/debug")
    parser.add_argument("--output", required=True)
    parser.add_argument("--measure-only", action="store_true")
    parser.add_argument("--render-node", help="use hardware Sway and require Vulkan presentation")
    args = parser.parse_args()
    project = Path(__file__).resolve().parents[2]
    binaries = Path(args.bin_dir).resolve()
    report = Path(args.output).resolve()
    report.mkdir(parents=True, exist_ok=False)
    runtime = Path(tempfile.mkdtemp(prefix="rolling-pin-clipping-"))
    env = os.environ.copy()
    for key in ("DISPLAY", "WAYLAND_DISPLAY", "WAYLAND_SOCKET", "SWAYSOCK",
                "DBUS_SESSION_BUS_ADDRESS", "NOTIFY_SOCKET", "WAYLAND_DEBUG"):
        env.pop(key, None)
    env.update(HOME=str(runtime), XDG_RUNTIME_DIR=str(runtime),
               XDG_CONFIG_HOME=str(runtime / "config"), XDG_CONFIG_DIRS=str(runtime / "system"),
               XDG_CACHE_HOME=str(runtime / "cache"), WLR_BACKENDS="headless",
               WLR_HEADLESS_OUTPUTS="2", WLR_RENDERER="pixman",
               WLR_LIBINPUT_NO_DEVICES="1", LIBGL_ALWAYS_SOFTWARE="1",
               GALLIUM_DRIVER="llvmpipe", ROLLING_PIN_PRIVATE_COMPOSITOR_TEST="1")
    if args.render_node:
        env.pop("LIBGL_ALWAYS_SOFTWARE")
        env.pop("GALLIUM_DRIVER")
        env.update(WLR_RENDERER="gles2", WLR_RENDER_DRM_DEVICE=args.render_node,
                   ROLLING_PIN_RENDERER="vulkan")
    (runtime / "sway.conf").write_text(
        "xwayland disable\nseat seat0 fallback true\n"
        "output HEADLESS-1 mode 2560x1440 position 0 0 scale 1 bg #285078 solid_color\n"
        "output HEADLESS-2 mode 2560x1440 position 2560 0 scale 1 bg #285078 solid_color\n")
    config = runtime / "config/ing.ovenl.rolling_pin/config.toml"
    config.parent.mkdir(parents=True)
    config.write_text("schema_version = 1\n[pin]\nwheel_factor = 2.0\nmaximum_scale = 16.0\n")

    def chunk(kind, data):
        return struct.pack("!I", len(data)) + kind + data + struct.pack("!I", zlib.crc32(kind + data))

    fixture = runtime / "small.png"
    green, blue = bytes((30, 220, 70)), bytes((30, 70, 220))
    raw = bytearray()
    for y in range(140):
        raw.append(0)
        for x in range(200):
            color = green if 40 <= x < 60 and 25 <= y < 45 else \
                    blue if 140 <= x < 160 and 95 <= y < 115 else RED
            raw.extend(color + b"\xff")
    fixture.write_bytes(b"\x89PNG\r\n\x1a\n"
                        + chunk(b"IHDR", struct.pack("!2I5B", 200, 140, 8, 6, 0, 0, 0))
                        + chunk(b"IDAT", zlib.compress(raw))
                        + chunk(b"IEND", b""))
    processes, logs = [], []
    result = {"source_size": [200, 140], "presentation_size": [1600, 1120],
              "scope": "daemon process CPU; owned software Sway; not hardware frame latency",
              "phases": {}}
    presentation_width, presentation_height = 1600, 1120

    def launch(command, tag, **kwargs):
        log = (report / (tag + ".log")).open("wb")
        logs.append(log)
        child = subprocess.Popen(command, env=kwargs.pop("env", env), stderr=log,
                                 start_new_session=True, **kwargs)
        processes.append(child)
        return child

    def wait(predicate, message, timeout=20):
        deadline = time.monotonic() + timeout
        while time.monotonic() < deadline:
            value = predicate()
            if value:
                return value
            time.sleep(0.04)
        raise AssertionError(message)

    def cli(*command):
        return json.loads(subprocess.check_output([str(binaries / "rolling-pin"), "--json", *command],
                          env=env, stderr=subprocess.PIPE, timeout=20))

    try:
        sway = launch([shutil.which("sway"), "--unsupported-gpu", "--config", str(runtime / "sway.conf")],
                      "sway", stdout=subprocess.DEVNULL)

        def display():
            assert sway.poll() is None, (report / "sway.log").read_text()
            return next(runtime.glob("wayland-*.lock"), None)

        env["WAYLAND_DISPLAY"] = wait(display, "private compositor failed").name.removesuffix(".lock")
        inputs = launch([str(project / "target/native-input/native-input")], "input",
                        stdin=subprocess.PIPE, stdout=subprocess.PIPE, text=True)
        assert select.select([inputs.stdout], [], [], 15)[0]
        assert inputs.stdout.readline().strip() == "ready"
        start_logind(runtime, env, launch)
        daemon = launch([str(binaries / "rolling-pind")], "daemon",
                        env=env | {"WAYLAND_DEBUG": "client"}, stdout=subprocess.DEVNULL)
        trace = report / "daemon.log"

        def ready():
            assert daemon.poll() is None, trace.read_text()
            try:
                return cli("status")["state"] == "idle"
            except subprocess.CalledProcessError:
                return False

        wait(ready, "daemon failed to become ready")

        def command(text, settle=0.12):
            inputs.stdin.write(text + "\n")
            inputs.stdin.flush()
            assert select.select([inputs.stdout], [], [], 15)[0], "input helper timed out"
            assert inputs.stdout.readline().strip() == "ok", text
            time.sleep(settle)

        def move(x, y):
            command(f"move {x} {y} {WIDTH} {HEIGHT}")

        def capture_bounds(center):
            ppm = subprocess.check_output([shutil.which("grim"), "-s", "1", "-t", "ppm", "-"],
                                          env=env, timeout=20)
            header, pixels = ppm.split(b"\n255\n", 1)
            assert header.split() == [b"P6", str(WIDTH).encode(), str(HEIGHT).encode()]
            # Distinct source landmarks catch stretching or cropping the wrong
            # part of the cached image, which a solid-color fixture would miss.
            for dx, dy, color in [(-presentation_width // 4, -presentation_height // 4, green),
                                  (presentation_width // 4, presentation_height // 4, blue)]:
                x, y = center[0] + dx, center[1] + dy
                if 0 <= x < WIDTH and 0 <= y < HEIGHT:
                    offset = (y * WIDTH + x) * 3
                    if pixels[offset:offset + 3] != color:
                        return None
            xs, ys = [], []
            for y in range(HEIGHT):
                row = pixels[y * WIDTH * 3:(y + 1) * WIDTH * 3]
                first, last = row.find(RED), row.rfind(RED)
                if first >= 0:
                    xs.extend((first // 3, last // 3))
                    ys.append(y)
            return [min(xs), min(ys), max(xs), max(ys)] if ys else None

        def follows(x, y):
            bounds = capture_bounds((x, y))
            half_width, half_height = presentation_width // 2, presentation_height // 2
            expected = [max(0, x - half_width + 1), max(0, y - half_height + 1),
                        min(WIDTH - 1, x + half_width - 2), min(HEIGHT - 1, y + half_height - 2)]
            return bounds if bounds and all(abs(a - b) <= 2 for a, b in zip(bounds, expected)) else None

        def image_activity(start):
            workload = trace.read_bytes()[start:].decode(errors="replace")
            image_ids = set(re.findall(r"get_subsurface\((?:new id )?wl_subsurface[@#]\d+, wl_surface[@#](\d+),", trace.read_text()))
            assert image_ids, "Wayland trace lacks pin image surfaces"
            damages = sum(len(re.findall(r"wl_surface[@#]" + image + r"\.damage_buffer\(", workload)) for image in image_ids)
            buffers = len(re.findall(r"wl_shm_pool[@#]\d+\.create_buffer\(", workload))
            return damages, buffers

        pin_id = cli(str(fixture), "--output", "HEADLESS-1")["pin_id"]
        # Presentation acknowledges the passive first frame before the layer
        # becomes keyboard-interactive. Match the resize harness's focus fence
        # instead of racing that promotion with the first Ctrl+wheel event.
        def keyboard_ready():
            command(f"click 1280 720 {WIDTH} {HEIGHT}", settle=0.05)
            changes = re.findall(r"wl_keyboard[@#]\d+\.(enter|leave)", trace.read_text())
            return changes and changes[-1] == "enter"
        wait(keyboard_ready, "pin's passive first frame did not become keyboard-interactive")
        command("mods 4")
        command("scroll -45", settle=0.6)
        command("mods 0")
        wait(lambda: follows(1280, 720), "small pin did not enlarge to 1600x1120")
        command("button 1")
        phases = [("interior", 1280, 720), ("monitor_seam", 2560, 720),
                  ("outer_left", 300, 720), ("outer_top", 1280, 200),
                  ("outer_corner", 300, 200), ("outer_bottom_right", 4820, 1240)]
        for name, x, y in phases:
            move(x, y)
            wait(lambda: follows(x, y), name + ": pin stopped following the pointer")
            move(x + 8, y + 8)
            move(x, y)
            time.sleep(0.5)
            start = trace.stat().st_size
            cpu_before = cpu_time(daemon.pid)["total_seconds"]
            started = time.monotonic()
            for dx, dy in [(20, 12), (40, 24), (60, 36), (40, 24), (20, 12), (0, 0)] * 2:
                move(x + dx, y + dy)
            bounds = wait(lambda: follows(x, y), name + ": final clipped pixels are wrong")
            time.sleep(0.5)
            elapsed = time.monotonic() - started
            cpu = cpu_time(daemon.pid)["total_seconds"] - cpu_before
            damages, buffers = image_activity(start)
            idle_before = cpu_time(daemon.pid)["total_seconds"]
            time.sleep(0.5)
            result["phases"][name] = {"drag_cpu_seconds": cpu, "elapsed_seconds": elapsed,
                "idle_cpu_seconds": cpu_time(daemon.pid)["total_seconds"] - idle_before,
                "image_repaints": damages, "buffers_created": buffers, "bounds": bounds,
                "image_memory": cli("status")["image_memory"], "daemon_memory": smaps(daemon.pid)}
            print(json.dumps({name: result["phases"][name]}), flush=True)
        move(1280, 720)
        wait(lambda: follows(1280, 720), "pin did not return from the outer corner")
        command("button 0")
        command(f"click 1280 720 {WIDTH} {HEIGHT}")
        start = trace.stat().st_size
        command("mods 4")
        command("scroll -15", settle=0.6)
        command("mods 0")
        presentation_width, presentation_height = 3200, 2240
        wait(lambda: follows(1280, 720), "oversized pin lost its source landmarks")
        command("button 1")
        move(1320, 740)
        wait(lambda: follows(1320, 740), "oversized clipped pin stopped following the pointer")
        command("button 0")
        workload = trace.read_bytes()[start:].decode(errors="replace")
        sizes = [(int(w), int(h)) for w, h in re.findall(
            r"wl_shm_pool[@#]\d+\.create_buffer\([^,]+,\s*\d+,\s*(\d+),\s*(\d+),", workload)]
        direct = re.findall(r"Rolling Pin: Vulkan direct (\d+)x(\d+)", workload)
        if args.render_node:
            assert direct, "oversized pin did not use Vulkan presentation"
        sizes.extend((int(w), int(h)) for w, h in direct)
        assert sizes and all(max(size) <= 2560 for size in sizes), ("oversized GPU texture", sizes)
        command("mods 4")
        command("scroll 15", settle=0.6)
        command("mods 0")
        presentation_width, presentation_height = 1600, 1120
        wait(lambda: follows(1320, 740), "zooming back to a cached image broke its viewport")
        command("button 1")
        move(2560, 720)
        wait(lambda: follows(2560, 720), "cached image did not reach seam after oversized zoom")
        time.sleep(0.5)
        start = trace.stat().st_size
        move(2580, 730)
        move(2560, 720)
        wait(lambda: follows(2560, 720), "restored cache did not follow the pointer")
        assert image_activity(start) == (0, 0), "returning from oversized mode did not restore caching"
        command("button 0")
        result["oversized_fallback"] = {"buffer_sizes": sizes, "source_landmarks": True,
                                        "returned_to_cache_without_repainting": True}
        cli("close", pin_id)
        wait(lambda: cli("status")["image_memory"]["in_use_bytes"] == 0, "closing pin retained its memory")
        result["closed_memory_released"] = True
        result["passed"] = all(p["image_repaints"] == 0 and p["buffers_created"] == 0
                               for p in result["phases"].values())
        assert args.measure_only or result["passed"], "clipping-only movement repainted or allocated buffers"
    finally:
        (report / "result.json").write_text(json.dumps(result, indent=2) + "\n")
        for process in reversed(processes):
            try:
                os.killpg(process.pid, signal.SIGTERM)
                process.wait(timeout=3)
            except ProcessLookupError:
                pass
            except subprocess.TimeoutExpired:
                os.killpg(process.pid, signal.SIGKILL)
                process.wait(timeout=3)
        for log in logs:
            log.close()
        shutil.rmtree(runtime)


if __name__ == "__main__":
    main()
