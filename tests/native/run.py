#!/usr/bin/env python3
"""Run isolated Sway qualification with the extracted native pin harnesses."""
import argparse
from pathlib import Path
import shutil
import subprocess


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--output", default="target/native-results")
    parser.add_argument("--bin-dir", default="target/debug")
    parser.add_argument("--memory", action="store_true")
    args = parser.parse_args()
    root = Path(__file__).resolve().parents[2]
    output = Path(args.output).resolve()
    binaries = Path(args.bin_dir).resolve()
    helper = root / "target/native-input/native-input"
    common = ["--daemon", str(binaries / "rolling-pind"), "--cli", str(binaries / "rolling-pin"),
              "--input", str(helper), "--sway", shutil.which("sway"), "--grim", shutil.which("grim")]
    subprocess.run(["python3", str(root / "tests/native/standalone.py"), "--output", str(output / "standalone"), "--bin-dir", str(binaries)], check=True)
    cases = {"horizontal": [], "mixed-scale": ["--right-scale", "1.5"],
             "vertical": ["--vertical", "--right-scale", "2.0"],
             "overlap": ["--overlap", "--visibility-cycle"], "cursor": ["--default-cursor"],
             "memory-limit": ["--limited-memory"], "zoom-pressure": ["--zoom-pressure"],
             "hotplug": ["--remove-output", "--swaymsg", shutil.which("swaymsg")]}
    for name, flags in cases.items():
        print(name, flush=True)
        subprocess.run(["python3", str(root / "tests/native/pin_multimonitor.py"), *common,
                        *flags, "--output", str(output / name)], check=True)
    subprocess.run(["python3", str(root / "tests/native/pin_clipping.py"),
                    "--bin-dir", str(binaries), "--output", str(output / "clipping")], check=True)
    subprocess.run(["python3", str(root / "tests/native/pin_resize.py"),
                    "--bin-dir", str(binaries), "--output", str(output / "resize")], check=True)
    subprocess.run(["python3", str(root / "tests/native/pin_clipboard.py"),
                    "--bin-dir", str(binaries), "--output", str(output / "clipboard")], check=True)
    if args.memory:
        subprocess.run(["python3", str(root / "tests/native/pin_memory.py"), *common,
                        "--pins", "1", "5", "--runs", "1", "--expect-no-churn", "--expect-single-buffer",
                        "--output", str(output / "surface-reuse")], check=True)


if __name__ == "__main__":
    main()
