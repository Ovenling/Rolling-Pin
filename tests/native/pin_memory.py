#!/usr/bin/env python3
"""Measure pin memory and surface reuse in an isolated three-output Sway session.

The reported process total is daemon PSS + private compositor PSS, which avoids
counting their shared image buffers twice. It excludes this harness, the input
helper, and short-lived CLI/screenshot processes. RSS is recorded separately and
must not be summed to estimate unique resident memory. The compositor baseline
includes three 2560x1440 software-rendered outputs; compare phase deltas as well
as absolute values. No processes or sockets from the user's session are used.
"""

from session_bus import start_logind
from pin_menu import action_y, menu_position
import argparse
import hashlib
import json
import os
from pathlib import Path
import re
import select
import shutil
import signal
import socket
import statistics
import struct
import subprocess
import sys
import tempfile
import time
import zlib


OUTPUT_WIDTH, OUTPUT_HEIGHT, OUTPUT_COUNT = 2560, 1440, 3
WIDTH, HEIGHT = OUTPUT_WIDTH * OUTPUT_COUNT, OUTPUT_HEIGHT
PIN_WIDTH, PIN_HEIGHT = 800, 600
RED = bytes((220, 30, 40))
ENVIRONMENT_KEYS = (
    "LD_LIBRARY_PATH", "__EGL_VENDOR_LIBRARY_FILENAMES", "LIBGL_DRIVERS_PATH",
    "WLR_BACKENDS", "WLR_HEADLESS_OUTPUTS", "WLR_RENDERER",
    "WLR_LIBINPUT_NO_DEVICES", "LIBGL_ALWAYS_SOFTWARE", "GALLIUM_DRIVER",
    "ROLLING_PIN_PRIVATE_COMPOSITOR_TEST", "TMPDIR",
)
CHURN_PATTERNS = {
    "surface_created": r"\bwl_compositor[@#]\d+\.create_surface\(",
    "surface_destroyed": r"\bwl_surface[@#]\d+\.destroy\(",
    "layer_created": r"\bzwlr_layer_shell_v1[@#]\d+\.get_layer_surface\(",
    "layer_destroyed": r"\bzwlr_layer_surface_v1[@#]\d+\.destroy\(",
    "subsurface_created": r"\bwl_subcompositor[@#]\d+\.get_subsurface\(",
    "subsurface_destroyed": r"\bwl_subsurface[@#]\d+\.destroy\(",
}


def write_png(path, color, width=PIN_WIDTH, height=PIN_HEIGHT, *, alpha=True):
    def chunk(kind, data):
        return (struct.pack("!I", len(data)) + kind + data
                + struct.pack("!I", zlib.crc32(kind + data)))
    pixel = bytes((*color, 255) if alpha else color)
    raw = (b"\0" + pixel * width) * height
    path.write_bytes(b"\x89PNG\r\n\x1a\n"
                     + chunk(b"IHDR", struct.pack("!2I5B", width, height, 8, 6 if alpha else 2, 0, 0, 0))
                     + chunk(b"IDAT", zlib.compress(raw)) + chunk(b"IEND", b""))


def smaps(pid):
    values = {}
    for line in Path(f"/proc/{pid}/smaps_rollup").read_text().splitlines():
        match = re.fullmatch(r"([A-Za-z_]+):\s+(\d+) kB", line)
        if match:
            values[match[1] + "_bytes"] = int(match[2]) * 1024
    assert "Rss_bytes" in values and "Pss_bytes" in values, values
    return values


def cpu_time(pid):
    # Fields 14/15 are utime/stime; comm can itself contain spaces or ')'.
    fields = Path(f"/proc/{pid}/stat").read_text().rsplit(") ", 1)[1].split()
    ticks = os.sysconf("SC_CLK_TCK")
    user, system = int(fields[11]) / ticks, int(fields[12]) / ticks
    return {"user_seconds": user, "system_seconds": system, "total_seconds": user + system}


def red_bounds(pixels):
    """Find exact fixture pixels row-wise without allocating per-pixel objects."""
    xs, ys = [], []
    stride = WIDTH * 3
    for y in range(HEIGHT):
        row = pixels[y * stride:(y + 1) * stride]
        first, last = row.find(RED), row.rfind(RED)
        if first >= 0:
            assert first % 3 == 0 and last % 3 == 0
            xs.extend((first // 3, last // 3))
            ys.append(y)
    return [min(xs), min(ys), max(xs), max(ys)] if ys else None


def summarize_samples(samples):
    return {
        "image_in_use_bytes": statistics.median(s["image_memory"]["in_use_bytes"] for s in samples),
        "image_high_water_bytes": max(s["image_memory"]["high_water_bytes"] for s in samples),
        "daemon_rss_bytes": statistics.median(s["daemon"]["Rss_bytes"] for s in samples),
        "daemon_pss_bytes": statistics.median(s["daemon"]["Pss_bytes"] for s in samples),
        "sway_rss_bytes": statistics.median(s["sway"]["Rss_bytes"] for s in samples),
        "sway_pss_bytes": statistics.median(s["sway"]["Pss_bytes"] for s in samples),
        "combined_pss_bytes": statistics.median(s["combined_pss_bytes"] for s in samples),
    }


def run(args, pin_count, run_number, output):
    output.mkdir(parents=True, exist_ok=False)
    runtime = Path(tempfile.mkdtemp(prefix="cc-pin-memory-"))
    runtime.chmod(0o700)
    env = os.environ.copy()
    for key in ("DISPLAY", "WAYLAND_DISPLAY", "WAYLAND_SOCKET", "SWAYSOCK",
                "DBUS_SESSION_BUS_ADDRESS", "NOTIFY_SOCKET", "WAYLAND_DEBUG"):
        env.pop(key, None)
    env.update(HOME=str(runtime), XDG_RUNTIME_DIR=str(runtime),
               XDG_CONFIG_HOME=str(runtime / "config"), XDG_CACHE_HOME=str(runtime / "cache"),
               XDG_CONFIG_DIRS=str(runtime / "system-config"), WLR_BACKENDS="headless",
               WLR_HEADLESS_OUTPUTS=str(OUTPUT_COUNT), WLR_RENDERER="pixman",
               WLR_LIBINPUT_NO_DEVICES="1", LIBGL_ALWAYS_SOFTWARE="1", GALLIUM_DRIVER="llvmpipe",
               ROLLING_PIN_PRIVATE_COMPOSITOR_TEST="1", TMPDIR="/tmp")
    sway_config = "xwayland disable\nseat seat0 fallback true\n" + "".join(
        f"output HEADLESS-{i + 1} mode {OUTPUT_WIDTH}x{OUTPUT_HEIGHT} "
        f"position {i * OUTPUT_WIDTH} 0 scale 1 bg #285078 solid_color\n"
        for i in range(OUTPUT_COUNT))
    (runtime / "sway.conf").write_text(sway_config)
    (output / "sway.conf").write_text(sway_config)
    config = runtime / "config/ing.ovenl.rolling_pin/config.toml"
    config.parent.mkdir(parents=True)
    config.write_text("schema_version = 1\n")
    processes, logs, phases, markers = [], [], {}, []
    daemon_log = output / "daemon.stderr"
    started = time.monotonic_ns()
    result = {
        "pin_count": pin_count, "run": run_number, "pin_dimensions": [PIN_WIDTH, PIN_HEIGHT],
        "outputs": {"count": OUTPUT_COUNT, "size": [OUTPUT_WIDTH, OUTPUT_HEIGHT], "scale": 1},
        "environment": {key: env.get(key) for key in ENVIRONMENT_KEYS},
        "phases": phases, "markers": markers,
        "fixture_layout": "pins stacked on output one; top red pin moves while other pins stay",
        "memory_scope": "daemon PSS + owned Sway PSS; transient clients and harness excluded",
        "closed_phase": "all pins closed through their context menus; daemon and compositor remain alive",
    }

    def launch(command, tag, debug=False, **kwargs):
        log = (output / f"{tag}.stderr").open("wb")
        logs.append(log)
        child_env = dict(env, WAYLAND_DEBUG="client") if debug else env
        process = subprocess.Popen(command, env=child_env, stderr=log, start_new_session=True, **kwargs)
        processes.append(process)
        return process

    def wait(predicate, message, timeout=15):
        deadline = time.monotonic() + timeout
        while time.monotonic() < deadline:
            value = predicate()
            if value:
                return value
            time.sleep(0.06)
        raise AssertionError(message)

    def cli(*command):
        return subprocess.check_output([args.cli, "--json", *command], env=env, stderr=subprocess.PIPE, timeout=15).decode()

    def status():
        return json.loads(cli("status", "--json"))

    def capture():
        ppm = subprocess.check_output([args.grim, "-s", "1", "-t", "ppm", "-"], env=env, timeout=15)
        header, pixels = ppm.split(b"\n255\n", 1)
        assert header.split() == [b"P6", str(WIDTH).encode(), str(HEIGHT).encode()], header
        assert len(pixels) == WIDTH * HEIGHT * 3
        return pixels

    def mark(label):
        marker = {"label": label, "monotonic_ns": time.monotonic_ns(),
                  "elapsed_ns": time.monotonic_ns() - started,
                  "daemon_log_offset": daemon_log.stat().st_size}
        markers.append(marker)
        (output / "markers.json").write_text(json.dumps(markers, indent=2) + "\n")
        return marker

    try:
        sway = launch([args.sway, "--unsupported-gpu", "--config", str(runtime / "sway.conf")],
                      "sway", stdout=subprocess.DEVNULL)

        def display():
            assert sway.poll() is None, (output / "sway.stderr").read_text()
            return next(runtime.glob("wayland-*.lock"), None)

        env["WAYLAND_DISPLAY"] = wait(display, "private Sway did not start").name.removesuffix(".lock")
        inputs = launch([args.input], "input", stdin=subprocess.PIPE, stdout=subprocess.PIPE, text=True)
        assert select.select([inputs.stdout], [], [], 15)[0], "input helper startup timed out"
        assert inputs.stdout.readline().strip() == "ready"
        start_logind(runtime, env, launch)
        daemon = launch([args.daemon], "daemon", debug=True, stdout=subprocess.DEVNULL)
        # The Sway launcher can be a dbus-run-session wrapper. Ask the
        # private Wayland socket which process actually serves this display.
        with socket.socket(socket.AF_UNIX) as client:
            client.connect(str(runtime / env["WAYLAND_DISPLAY"]))
            credentials = client.getsockopt(socket.SOL_SOCKET, socket.SO_PEERCRED, 12)
            sway_pid, _, _ = struct.unpack("iII", credentials)
        result["pids"] = {"daemon": daemon.pid, "sway": sway_pid}

        def ready():
            assert daemon.poll() is None, daemon_log.read_text()
            try:
                return status()["state"] == "idle"
            except subprocess.CalledProcessError:
                return False

        wait(ready, "daemon did not become idle")

        def command(text):
            inputs.stdin.write(text + "\n")
            inputs.stdin.flush()
            assert select.select([inputs.stdout], [], [], 15)[0], "input command timed out"
            assert inputs.stdout.readline().strip() == "ok", text
            time.sleep(0.10)

        def point(action, x, y):
            command(f"{action} {round(x)} {round(y)} {WIDTH} {HEIGHT}")

        def centered(expected_x, expected_y):
            bounds = red_bounds(capture())
            return bounds if bounds and abs((bounds[0] + bounds[2]) / 2 - expected_x) < 3 \
                and abs((bounds[1] + bounds[3]) / 2 - expected_y) < 3 else None

        def phase(name, bounds=None):
            time.sleep(args.settle)
            marker = mark(name)
            samples = []
            for _ in range(args.samples):
                state = status()
                daemon_memory, sway_memory = smaps(daemon.pid), smaps(sway_pid)
                samples.append({"monotonic_ns": time.monotonic_ns(), "pin_count": state["pin_count"],
                                "image_memory": state["image_memory"], "daemon": daemon_memory,
                                "sway": sway_memory, "combined_pss_bytes": daemon_memory["Pss_bytes"]
                                + sway_memory["Pss_bytes"]})
                time.sleep(args.interval)
            phases[name] = {"marker": marker, "red_bounds": bounds, "samples": samples,
                            "median": summarize_samples(samples)}
            (output / "result.json").write_text(json.dumps(result, indent=2) + "\n")
            print(json.dumps({"pins": pin_count, "run": run_number, "phase": name,
                              **phases[name]["median"]}), flush=True)

        point("move", 1280, 720)
        phase("no_pins")
        for i in range(pin_count):
            fixture = runtime / f"pin-{i}.png"
            write_png(fixture, RED if i == pin_count - 1 else (30, 180 + i, 70))
            assert "pin_id" in cli(str(fixture), "--output", "HEADLESS-1")
        wait(lambda: status()["pin_count"] == pin_count, "not all pins were imported")
        initial = wait(lambda: red_bounds(capture()), "tracked red pin did not appear")
        assert initial[2] - initial[0] > 790 and initial[3] - initial[1] > 590, initial
        center_x, center_y = (initial[0] + initial[2]) // 2, (initial[1] + initial[3]) // 2
        assert center_x < OUTPUT_WIDTH, ("initial pin must be on output one", initial)
        phase("idle", initial)

        point("move", center_x, center_y)
        drag_start = mark("before_button_press")
        command("button 1")
        point("move", center_x + 80, center_y)
        bounds = wait(lambda: centered(center_x + 80, center_y), "in-output drag lost pointer grab")
        phase("in_output_held", bounds)
        point("move", OUTPUT_WIDTH, center_y)
        bounds = wait(lambda: centered(OUTPUT_WIDTH, center_y), "pin did not span the first seam")
        pixels = capture()
        for x in (OUTPUT_WIDTH - 1, OUTPUT_WIDTH):
            offset = ((center_y - 20) * WIDTH + x) * 3
            assert pixels[offset:offset + 3] == RED, "gap or border appeared at the first seam"
        del pixels
        phase("seam_spanning_held", bounds)
        subprocess.run([args.grim, "-s", "1", str(output / "seam.png")], env=env, check=True)

        destination = OUTPUT_WIDTH + 800
        point("move", destination, center_y)
        bounds = wait(lambda: centered(destination, center_y), "pin stopped at the first seam")
        phase("destination_held", bounds)
        # Visit all three outputs and cross both seams repeatedly within one grab.
        for x in (OUTPUT_WIDTH * 2, OUTPUT_WIDTH * 2 + 800, OUTPUT_WIDTH - 800, destination):
            point("move", x, center_y)
            wait(lambda: centered(x, center_y), f"drag stopped following pointer at {x}")
        # No screenshots inside this fixed workload: their readbacks would add
        # compositor work. CPU is process work for this test, not frame latency.
        waypoints = (1760, 2560, 3360, 5120, 5920, 5120, 3360, 2560, 1760, destination)
        cpu_before = {"daemon": cpu_time(daemon.pid), "sway": cpu_time(sway_pid)}
        cpu_start = mark("cpu_workload_start")
        for _ in range(args.cpu_repetitions):
            for x in waypoints:
                point("move", x, center_y)
        time.sleep(args.settle)
        cpu_end = mark("cpu_workload_end")
        cpu_after = {"daemon": cpu_time(daemon.pid), "sway": cpu_time(sway_pid)}
        cpu_delta = {process: {field: cpu_after[process][field] - cpu_before[process][field]
                               for field in cpu_before[process]} for process in cpu_before}
        result["controlled_drag_cpu"] = {
            "scope": "daemon + owned Sway process CPU for fixed movement commands; not frame latency",
            "clock_ticks_per_second": os.sysconf("SC_CLK_TCK"),
            "waypoints_x": list(waypoints), "y": center_y, "repetitions": args.cpu_repetitions,
            "movement_commands": len(waypoints) * args.cpu_repetitions,
            "per_command_settle_seconds": 0.10, "final_settle_seconds": args.settle,
            "elapsed_seconds": (cpu_end["monotonic_ns"] - cpu_start["monotonic_ns"]) / 1e9,
            "before": cpu_before, "after": cpu_after, "delta": cpu_delta,
            "combined_cpu_seconds": sum(value["total_seconds"] for value in cpu_delta.values()),
        }
        wait(lambda: centered(destination, center_y), "repeated CPU workload lost pointer grab")
        mark("before_button_release")
        command("button 0")
        bounds = wait(lambda: centered(destination, center_y), "pin jumped on release")
        phase("released", bounds)
        if args.expect_single_buffer:
            # Each 1:1 pin fits on one output at rest. Allow a decoded source,
            # one presentation buffer and up to 64 KiB source mapping padding
            # per pin, plus the shared transparent root pixel pool.
            limit = pin_count * (2 * PIN_WIDTH * PIN_HEIGHT * 4 + 65536) + 64
            for stage in ("idle", "released"):
                retained = phases[stage]["median"]["image_in_use_bytes"]
                assert retained <= limit, f"{stage}: retained {retained} image bytes, limit {limit}"
            result["single_buffer_at_rest"] = True
        drag_end = mark("after_button_release_settled")
        log = daemon_log.read_bytes()[drag_start["daemon_log_offset"]:drag_end["daemon_log_offset"]].decode(errors="replace")
        (output / "held-drag.wayland.log").write_text(log)
        result["surface_churn"] = {name: len(re.findall(pattern, log)) for name, pattern in CHURN_PATTERNS.items()}
        assert re.search(r"\bwl_compositor[@#]\d+\.create_surface\(", daemon_log.read_text()), \
            "WAYLAND_DEBUG surface messages absent; cannot assert no churn"
        result["drag_checks"] = {"in_output": True, "seam_pixels_contiguous": True,
                                 "all_three_outputs": True, "reverse_and_repeat": True,
                                 "release_kept_position": True}
        subprocess.run([args.grim, "-s", "1", str(output / "released.png")], env=env, check=True)

        # Reopen the menu after release, close the moved pin, then each stacked
        # original pin. Closing through actual input also proves post-drag use.
        for remaining in range(pin_count, 0, -1):
            x = destination if remaining == pin_count else center_x
            point("rightclick", x, center_y)
            output_left = (x // OUTPUT_WIDTH) * OUTPUT_WIDTH
            menu_left, menu_top = menu_position(x, center_y, OUTPUT_WIDTH, OUTPUT_HEIGHT, output_left)
            point("click", menu_left + 10, menu_top + action_y("close", OUTPUT_HEIGHT))
            wait(lambda: status()["pin_count"] == remaining - 1, "context menu did not close pin")
        wait(lambda: status()["image_memory"]["in_use_bytes"] == 0, "closing all pins retained image budget")
        result["drag_checks"]["post_release_context_menu"] = True
        result["drag_checks"]["closed_released_image_memory"] = True
        phase("closed")
        if args.large_rgb:
            # Exercise packed RGB conversion separately from the RGBA drag
            # workload. Closing via IPC leaves the menus out of this phase.
            for i in range(4):
                path = runtime / f"rgb-{i}.png"
                write_png(path, (35, 80 + i, 165), 1920, 1080, alpha=False)
                assert "pin_id" in cli(str(path), "--output", "HEADLESS-1")
            wait(lambda: status()["pin_count"] == 4, "RGB pins missing")
            phase("four_rgb_1080p")
            cli("close-all")
            wait(lambda: status()["image_memory"]["in_use_bytes"] == 0, "RGB buffers retained")
            phase("closed_rgb_1080p")
        result["no_surface_churn"] = not any(result["surface_churn"].values())
        result["passed"] = not args.expect_no_churn or result["no_surface_churn"]
        if not result["passed"]:
            result["failure"] = "surfaces were created or destroyed during the held drag and release"
        return result
    except BaseException as error:
        result["passed"] = False
        result["failure"] = repr(error)
        if "WAYLAND_DISPLAY" in env:
            subprocess.run([args.grim, "-s", "1", str(output / "failure.png")],
                           env=env, check=False, timeout=15, stderr=subprocess.DEVNULL)
        raise
    finally:
        (output / "result.json").write_text(json.dumps(result, indent=2) + "\n")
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
        shutil.rmtree(runtime)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    for name in ("daemon", "cli", "sway", "input", "grim", "output"):
        parser.add_argument("--" + name, required=True)
    parser.add_argument("--pins", nargs="+", type=int, default=[1, 5])
    parser.add_argument("--runs", type=int, default=3)
    parser.add_argument("--samples", type=int, default=5)
    parser.add_argument("--interval", type=float, default=0.15)
    parser.add_argument("--settle", type=float, default=0.4)
    parser.add_argument("--cpu-repetitions", type=int, default=3)
    parser.add_argument("--expect-no-churn", action="store_true")
    parser.add_argument("--large-rgb", action="store_true",
                        help="also measure four 1920×1080 RGB pins and memory after close-all")
    parser.add_argument("--expect-single-buffer", action="store_true",
                        help="check that settled pins release spare presentation buffers")
    args = parser.parse_args()
    assert all(1 <= count <= 20 for count in args.pins)
    assert args.runs > 0 and args.samples > 0 and args.cpu_repetitions > 0 \
        and args.interval >= 0 and args.settle >= 0
    for name in ("daemon", "cli", "sway", "input", "grim"):
        setattr(args, name, str(Path(getattr(args, name)).resolve()))
    output = Path(args.output).resolve()
    output.mkdir(parents=True, exist_ok=True)
    metadata = {
        "arguments": vars(args), "command": sys.argv,
        "kernel": os.uname().release, "started_at": time.strftime("%Y-%m-%dT%H:%M:%S%z"),
        "harness_sha256": hashlib.sha256(Path(__file__).read_bytes()).hexdigest(),
        "instrumentation": "WAYLAND_DEBUG=client on daemon; native input helper; /proc smaps_rollup/stat",
        "binaries_sha256": {name: hashlib.sha256(Path(getattr(args, name)).read_bytes()).hexdigest()
                            for name in ("daemon", "cli", "sway", "input", "grim")},
    }
    # The launchers can stay identical across different daemon builds.
    app = Path(args.daemon).with_name("librolling_pin_app.so")
    if app.is_file():
        metadata["binaries_sha256"]["app"] = hashlib.sha256(app.read_bytes()).hexdigest()
    (output / "metadata.json").write_text(json.dumps(metadata, indent=2) + "\n")
    results = [run(args, count, repetition, output / f"pins-{count}-run-{repetition}")
               for count in args.pins for repetition in range(1, args.runs + 1)]
    aggregate = {}
    for count in args.pins:
        runs = [result for result in results if result["pin_count"] == count]
        aggregate[str(count)] = {
            phase: {field: statistics.median(run_result["phases"][phase]["median"][field] for run_result in runs)
                    for field in runs[0]["phases"][phase]["median"]}
            for phase in runs[0]["phases"]}
    cpu_medians = {
        str(count): {field: statistics.median(result["controlled_drag_cpu"][field] for result in results
                                            if result["pin_count"] == count)
                     for field in ("combined_cpu_seconds", "elapsed_seconds")}
        for count in args.pins}
    report = {"passed": all(result["passed"] for result in results), "median_across_runs": aggregate,
              "median_controlled_drag_cpu": cpu_medians,
              "runs": results}
    (output / "summary.json").write_text(json.dumps(report, indent=2) + "\n")
    print(json.dumps({"passed": report["passed"], "summary": str(output / "summary.json"),
                      "surface_churn": [result["surface_churn"] for result in results]}), flush=True)
    return 0 if report["passed"] else 1


if __name__ == "__main__":
    sys.exit(main())
