"""Build Firefox and Chrome Manifest V3 packages from one extension source."""

import argparse
import json
from pathlib import Path
import tomllib
from zipfile import ZIP_DEFLATED, ZipFile, ZipInfo


ROOT = Path(__file__).resolve().parents[1]
SOURCES = ROOT / "browser-extension"


def build(output):
    package = tomllib.loads((SOURCES / "package.toml").read_text(encoding="utf-8"))
    identity = json.loads((ROOT / "packaging/browser/identity.json").read_text(encoding="utf-8"))
    cargo = tomllib.loads((ROOT / "Cargo.toml").read_text(encoding="utf-8"))
    icons = {str(size): "icons/" + package["icon_file"].format(size=size)
             for size in package["icon_sizes"]}
    resources = {name: (SOURCES / "extension" / name).read_bytes() for name in package["files"]}
    resources["LICENSE"] = (ROOT / "LICENSE").read_bytes()
    for size, name in icons.items():
        resources[name] = (ROOT / package["icon_source"].format(size=size)).read_bytes()

    base = {
        "manifest_version": 3,
        "name": package["name"],
        "version": cargo["workspace"]["package"]["version"],
        "description": package["description"],
        "icons": icons,
    }
    if "popup" in package:
        base["action"] = {
            "default_title": package["name"],
            "default_popup": package["popup"],
            "default_icon": icons,
        }

    firefox = base | {
        "permissions": ["menus", *package["permissions"]],
        "background": {"scripts": ["background.mjs"], "type": "module"},
        "browser_specific_settings": {
            "gecko": {
                "id": identity["firefoxId"],
                "strict_min_version": "140.0",
                "data_collection_permissions": {"required": ["websiteContent"]},
            },
        },
    }
    chrome = base | {
        "permissions": ["contextMenus", *package["permissions"]],
        "background": {"service_worker": "background.mjs", "type": "module"},
    }

    for browser, manifest in (("firefox", firefox), ("chrome", chrome)):
        folder = output / browser
        files = resources | {"manifest.json": (json.dumps(manifest, indent=2) + "\n").encode()}
        for name, content in files.items():
            path = folder / name
            path.parent.mkdir(parents=True, exist_ok=True)
            path.write_bytes(content)
        with ZipFile(output / f"{package['slug']}-{browser}.zip", "w") as archive:
            for name, content in sorted(files.items()):
                archive.writestr(ZipInfo(name), content, compress_type=ZIP_DEFLATED)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--out", required=True, type=Path)
    build(parser.parse_args().out)
