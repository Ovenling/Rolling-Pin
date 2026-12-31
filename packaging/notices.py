"""Generate redistribution notices for the locked Linux or Windows build."""

import argparse
from collections import defaultdict
import json
from pathlib import Path
import subprocess
import textwrap
import xml.etree.ElementTree as ET


def runtime_packages(linux):
    target = "x86_64-unknown-linux-gnu" if linux else "x86_64-pc-windows-gnu"
    options = ["--features", "rolling-pin/gnome"] if linux else []
    data = json.loads(subprocess.check_output([
        "cargo", "metadata", "--format-version=1", "--locked", "--offline",
        "--filter-platform", target, *options,
    ]))
    nodes = {node["id"]: node for node in data["resolve"]["nodes"]}
    packages = {p["id"]: p for p in data["packages"]}
    pending = list(data["workspace_members"])
    seen = set()
    while pending:
        key = pending.pop()
        if key in seen:
            continue
        seen.add(key)
        package = packages[key]
        if package["source"] is not None:
            yield package
        for dep in nodes[key]["deps"]:
            if any(k["kind"] is None for k in dep["dep_kinds"]):
                pending.append(dep["pkg"])


def notices(linux):
    packages = sorted(runtime_packages(linux), key=lambda p: (p["name"], p["version"]))
    roots = {p["name"]: Path(p["manifest_path"]).parent for p in packages}
    groups = defaultdict(set)
    for package in packages:
        name = package["name"]
        license_id = package["license"]
        root = Path(package["manifest_path"]).parent
        files = sorted(p for p in root.iterdir() if p.is_file() and
                       p.name.upper().startswith(("LICENSE", "LICENCE", "NOTICE", "COPYING", "COPYRIGHT")))
        if name in {"ovenling-tray", "ovenling-shortcut-editor"}:
            owner = "ovenling-ui" if name == "ovenling-tray" else "ovenling-hotkeys"
            files = [roots[owner] / "LICENSE"]
        if name == "self_cell" and license_id == "Apache-2.0 OR GPL-2.0-only":
            license_id = "Apache-2.0"
            files = [p for p in files if p.name != "LICENSE-GPLv2"]
        if not files:
            if name == "clipboard-win" and license_id == "BSL-1.0":
                files = [roots["error-code"] / "LICENSE"]
            elif name == "hexf-parse" and license_id == "CC0-1.0":
                files = [Path(__file__).parent / "windows/CC0-1.0.txt"]
            elif license_id in {"Apache-2.0", "MIT OR Apache-2.0", "MIT/Apache-2.0",
                                "Apache-2.0/MIT", "Apache-2.0 OR MIT"}:
                license_id = "Apache-2.0"
                files = [roots["serde"] / "LICENSE-APACHE"]
            else:
                raise SystemExit(f"Missing dependency notice for {name}")
        for path in files:
            text = path.read_text(encoding="utf-8-sig").strip()
            if not text:
                raise SystemExit(f"Empty notice for {name}: {path.name}")
            label = f"{name} {package['version']} ({license_id})"
            if license_id == "MPL-2.0":
                label += f" — source: https://static.crates.io/crates/{name}/{name}-{package['version']}.crate"
            groups[text].add(label)
    groups[Path("assets/fonts/lucide/LICENSE").read_text().strip()].add("Lucide 1.52.0 (settings and pin menu icons)")
    groups[Path("assets/fonts/inter/LICENSE.txt").read_text().strip()].add("Inter (OFL-1.1)")
    if linux:
        grant = ET.parse(roots["ovenling-hotkeys"] / "protocols/xx-hotkey-v1.xml").findtext("copyright")
        groups[textwrap.dedent(grant).strip()].add("xx-hotkey-v1 (MIT)")
    if not linux:
        yield Path("packaging/AVIF-NOTICES.txt").read_text(encoding="utf-8").strip()
    for text, projects in groups.items():
        yield "\n".join(sorted(projects)) + "\n\n" + text


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--linux", action="store_true", help="use Linux release features")
    parser.add_argument("output", type=Path)
    args = parser.parse_args()
    platform = "Linux" if args.linux else "Windows"
    header = f"Rolling Pin for {platform} — third-party notices"
    text = "\n\n".join([header, *notices(args.linux)])
    text = "\n".join(line.rstrip() for line in text.splitlines())
    args.output.write_text(text + "\n", encoding="utf-8", newline="\n")
