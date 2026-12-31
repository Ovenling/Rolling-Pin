#!/usr/bin/env python3
"""Check opening-size resets and measure large zooms in a private compositor."""
from pin_menu import action_y, menu_position
import argparse
import hashlib
import json
import os
import re
from pathlib import Path
import select
import shutil
import signal
import statistics
import struct
import subprocess
import tempfile
import time
import zlib

from pin_memory import cpu_time
from session_bus import start_logind

WIDTH, HEIGHT = 3840, 2160
SOURCE_WIDTH, SOURCE_HEIGHT = 4096, 2304
RED = bytes((220, 30, 40))


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--bin-dir", default="target/debug")
    parser.add_argument("--output", required=True)
    parser.add_argument("--measure-only", action="store_true")
    parser.add_argument("--baseline-result", help="Require at least a 3.3x submission improvement over this same-host record")
    args = parser.parse_args()
    project = Path(__file__).resolve().parents[2]
    binaries = Path(args.bin_dir).resolve()
    report = Path(args.output).resolve()
    report.mkdir(parents=True, exist_ok=False)
    root = Path(tempfile.mkdtemp(prefix="rp-resize-"))
    root.chmod(0o700)
    env = os.environ.copy()
    for name in ("DISPLAY", "WAYLAND_DISPLAY", "WAYLAND_SOCKET", "SWAYSOCK", "DBUS_SESSION_BUS_ADDRESS",
                 "DBUS_SYSTEM_BUS_ADDRESS", "NOTIFY_SOCKET", "WAYLAND_DEBUG"):
        env.pop(name, None)
    env.update(HOME=str(root), XDG_RUNTIME_DIR=str(root), XDG_CONFIG_HOME=str(root / "config"),
               XDG_CONFIG_DIRS=str(root / "system"), XDG_CACHE_HOME=str(root / "cache"),
               WLR_BACKENDS="headless", WLR_HEADLESS_OUTPUTS="1", WLR_RENDERER="pixman",
               WLR_LIBINPUT_NO_DEVICES="1", LIBGL_ALWAYS_SOFTWARE="1", GALLIUM_DRIVER="llvmpipe")
    config = root / "config/ing.ovenl.rolling_pin/config.toml"
    config.parent.mkdir(parents=True)
    config.write_text("schema_version = 1\n")
    (root / "sway.conf").write_text("xwayland disable\nseat seat0 fallback true\n"
                                   f"output HEADLESS-1 mode {WIDTH}x{HEIGHT} position 0 0 scale 1 bg #285078 solid_color\n")
    def chunk(kind, data):
        return struct.pack("!I", len(data)) + kind + data + struct.pack("!I", zlib.crc32(kind + data))
    source = root / "large.png"
    row = b"\0" + (RED + b"\xff") * SOURCE_WIDTH
    source.write_bytes(b"\x89PNG\r\n\x1a\n" + chunk(b"IHDR", struct.pack("!2I5B", SOURCE_WIDTH, SOURCE_HEIGHT, 8, 6, 0, 0, 0))
                       + chunk(b"IDAT", zlib.compress(row * SOURCE_HEIGHT)) + chunk(b"IEND", b""))
    processes, logs = [], []
    trace = report / "daemon.log"
    result = {"source": [SOURCE_WIDTH, SOURCE_HEIGHT], "output": [WIDTH, HEIGHT],
              "daemon_sha256": hashlib.sha256((binaries / "rolling-pind").read_bytes()).hexdigest(),
              "scope": "release daemon CPU and input-to-submission time in private software Sway, not physical frame latency"}
    def launch(command, name, **kwargs):
        log = (report / f"{name}.log").open("wb")
        logs.append(log)
        child = subprocess.Popen(command, env=kwargs.pop("env", env), stderr=log, start_new_session=True, **kwargs)
        processes.append(child)
        return child
    def wait(predicate, label, timeout=20):
        deadline = time.monotonic() + timeout
        while time.monotonic() < deadline:
            value = predicate()
            if value:
                return value
            time.sleep(0.002)
        raise AssertionError(label)
    def command(text, settle=0):
        inputs.stdin.write(text + "\n")
        inputs.stdin.flush()
        assert select.select([inputs.stdout], [], [], 15)[0]
        assert inputs.stdout.readline().strip() == "ok", text
        if settle:
            time.sleep(settle)
    def cli(*words):
        process = subprocess.run([str(binaries / "rolling-pin"), "--json", *words], env=env, capture_output=True, timeout=20)
        assert process.returncode == 0, (words, process.stderr.decode())
        return json.loads(process.stdout)
    def repainted(offset):
        with trace.open("rb") as stream:
            stream.seek(offset)
            return b".damage_buffer(" in stream.read()
    def presented(text, dimensions=None):
        offset = trace.stat().st_size
        started = time.monotonic()
        command(text)
        def submitted():
            if dimensions is None:
                return repainted(offset)
            data = trace.read_text()
            # Rust's presenter and CLI run on separate threads. Match the
            # expected buffer, not a previous frame's pending redraw.
            buffers = {int(i): (int(w), int(h)) for i, w, h in re.findall(
                r"\.create_buffer\((?:new id )?wl_buffer[@#](\d+),\s*0,\s*(\d+),\s*(\d+),", data)}
            attached = re.findall(r"\.attach\(wl_buffer[@#](\d+),", data[offset:])
            return any(buffers.get(int(i)) == dimensions for i in attached)
        wait(submitted, "resize did not submit its expected image")
        cli("status")
        return time.monotonic() - started
    def bounds():
        ppm = subprocess.check_output([shutil.which("grim"), "-s", "1", "-t", "ppm", "-"], env=env, timeout=15)
        header, pixels = ppm.split(b"\n255\n", 1)
        assert header.split() == [b"P6", str(WIDTH).encode(), str(HEIGHT).encode()]
        xs, ys = [], []
        for y in range(HEIGHT):
            row = pixels[y * WIDTH * 3:(y + 1) * WIDTH * 3]
            first, last = row.find(RED), row.rfind(RED)
            if first >= 0:
                xs.extend((first // 3, last // 3))
                ys.append(y)
        return [min(xs), min(ys), max(xs), max(ys)] if xs else None
    def open_pin():
        cli("close-all")
        pin = cli(str(source), "--output", "HEADLESS-1")["pin_id"]
        def keyboard_ready():
            command(f"click {WIDTH // 2} {HEIGHT // 2} {WIDTH} {HEIGHT}", 0.05)
            changes = re.findall(r"wl_keyboard[@#]\d+\.(enter|leave)", trace.read_text())
            return changes and changes[-1] == "enter"
        wait(keyboard_ready, "pin's passive first frame did not become keyboard-interactive")
        settle_paints()
        return pin

    def settle_paints():
        last_count, changed = -1, time.monotonic()
        def paint_settled():
            nonlocal last_count, changed
            count = trace.read_bytes().count(b".damage_buffer(")
            if count != last_count:
                last_count, changed = count, time.monotonic()
            return time.monotonic() - changed > 0.75
        wait(paint_settled, "initial pointer/focus redraws did not settle")
    try:
        sway = launch([shutil.which("sway"), "--unsupported-gpu", "--config", str(root / "sway.conf")], "sway", stdout=subprocess.DEVNULL)
        def display():
            assert sway.poll() is None, (report / "sway.log").read_text()
            return next(root.glob("wayland-*.lock"), None)
        env["WAYLAND_DISPLAY"] = wait(display, "private compositor startup").name.removesuffix(".lock")
        inputs = launch([str(project / "target/native-input/native-input")], "input", stdin=subprocess.PIPE, stdout=subprocess.PIPE, text=True)
        assert select.select([inputs.stdout], [], [], 15)[0] and inputs.stdout.readline().strip() == "ready"
        logind = start_logind(root, env, launch)
        daemon = launch([str(binaries / "rolling-pind")], "daemon", env=env | {"WAYLAND_DEBUG": "client"}, stdout=subprocess.DEVNULL)
        def ready():
            assert daemon.poll() is None, trace.read_text()
            return (root / "ing.ovenl.rolling_pin/control.sock").exists()
        wait(ready, "daemon startup")
        cli("status")
        open_pin()
        opening = bounds()
        # 80% of a 3840x2160 output = 3072x1728, with two-pixel borders.
        assert opening and opening[2] - opening[0] + 1 == 3068 and opening[3] - opening[1] + 1 == 1724, opening
        result["opening_bounds"] = opening
        command("mods 4", 0.05)
        times = []
        cpu_before = cpu_time(daemon.pid)["total_seconds"]
        for _ in range(6):
            times.append(presented("scroll -15", (3379, 1901)))
            times.append(presented("scroll 15", (3072, 1728)))
        result["large_resize"] = {"events": len(times), "cpu_seconds": cpu_time(daemon.pid)["total_seconds"] - cpu_before,
                                  "median_submission_ms": statistics.median(times) * 1000, "submission_seconds": times}
        command("mods 0", 0.05)
        assert bounds() == opening, "alternating zooms lost the pointer anchor"
        # A queued run must arrive at the same size without rendering every
        # obsolete intermediate step. Capture only while waiting for the final
        # dimensions; individual-step timing above excludes screenshots.
        command("mods 4", 0.05)
        offset = trace.stat().st_size
        for _ in range(12):
            command("scroll 15")
        expected_width = round(3072 / 1.1**12) - 4
        def burst_finished():
            box = bounds()
            return box if box and abs((box[2] - box[0] + 1) - expected_width) <= 2 else None
        shrunk = wait(burst_finished, "queued zooms lost their final scale")
        cli("status")
        workload = trace.read_bytes()[offset:]
        result["queued_zoom"] = {"events": 12, "repaints": workload.count(b".damage_buffer("), "final_bounds": shrunk}
        command("mods 0", 0.05)
        for method in ("keyboard", "menu"):
            open_pin()
            command("mods 4", 0.05)
            presented("scroll 60", (2098, 1180))
            command("mods 0", 0.05)
            smaller = bounds()
            assert smaller[2] - smaller[0] < opening[2] - opening[0]
            if method == "keyboard":
                presented("key 11 4", (3072, 1728))
            else:
                mx, my = menu_position(WIDTH // 2, HEIGHT // 2, WIDTH, HEIGHT)
                command(f"rightclick {WIDTH // 2} {HEIGHT // 2} {WIDTH} {HEIGHT}", 0.1)
                command(f"click {mx + 20} {my + action_y('size', HEIGHT)} {WIDTH} {HEIGHT}", 0.1)
                presented(f"click {mx + 20} {my + action_y('reset-size', HEIGHT)} {WIDTH} {HEIGHT}", (3072, 1728))
            # The client logs attach before the synchronized child and
            # parent commits are flushed. Sample the first visible change,
            # then check its exact size and center below.
            def reset_visible():
                box = bounds()
                return box if box and box != smaller else None
            reset = wait(reset_visible, f"{method} reset was not displayed")
            result[f"{method}_reset"] = {"before": smaller, "after": reset, "matches_opening_size_and_center": reset == opening}
        # Neither repeated wheel input at the cap nor an already-reset shortcut
        # should allocate/paint another full-size image.
        open_pin()
        config.write_text("schema_version = 1\n[pin]\nmaximum_scale = 1.0\n")
        cli("reload")
        settle_paints()
        command("mods 4", 0.05)
        offset = trace.stat().st_size
        for _ in range(12):
            command("scroll -15")
        command("key 11 4")
        time.sleep(0.05)
        cli("status")
        time.sleep(0.05)
        cli("status")
        settle_paints()
        result["scale_limit_repaints"] = trace.read_bytes()[offset:].count(b".damage_buffer(")
        assert bounds() == opening, "scale cap changed the opening size"
        # Lock the private session while a large render can be in flight, then
        # verify hide/restore on the same pin and its retained opening size.
        config.write_text("schema_version = 1\n")
        cli("reload")
        command("mods 4", 0.05)
        command("scroll -15")
        time.sleep(0.005)
        logind.stdin.write("lock\n"); logind.stdin.flush()
        assert logind.stdout.readline().strip() == "ok"
        wait(lambda: cli("status")["hidden"], "large render did not respect lock")
        logind.stdin.write("unlock\n"); logind.stdin.flush()
        assert logind.stdout.readline().strip() == "ok"
        wait(lambda: not cli("status")["hidden"], "large pin did not restore after unlock")
        command("mods 0", 0.05)
        result["large_render_lock_restore"] = True
        cli("close-all")
        assert cli("status")["pin_count"] == 0
        cli("quit")
        assert daemon.wait(timeout=10) == 0
        (report / "result.json").write_text(json.dumps(result, indent=2) + "\n")
        print(json.dumps(result, indent=2), flush=True)
        if not args.measure_only:
            assert all(result[f"{method}_reset"]["matches_opening_size_and_center"] for method in ("keyboard", "menu")), "Reset size must restore the opening size around the current center"
            assert result["queued_zoom"]["repaints"] < result["queued_zoom"]["events"], "queued zooms repaint obsolete intermediate sizes"
            assert result["scale_limit_repaints"] == 0, "zooming against the scale limit repaints needlessly"
        if args.baseline_result:
            baseline = json.loads(Path(args.baseline_result).read_text())
            assert result["large_resize"]["median_submission_ms"] < baseline["large_resize"]["median_submission_ms"] * 0.3, "large resize still spends too long before submitting the frame"
    finally:
        if not (report / "result.json").exists():
            (report / "partial-result.json").write_text(json.dumps(result, indent=2) + "\n")
        for process in reversed(processes):
            if process.poll() is None:
                os.killpg(process.pid, signal.SIGTERM)
                try:
                    process.wait(timeout=5)
                except subprocess.TimeoutExpired:
                    os.killpg(process.pid, signal.SIGKILL)
                    process.wait(timeout=5)
        for log in logs:
            log.close()
        shutil.rmtree(root)


if __name__ == "__main__":
    main()
