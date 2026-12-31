"""Check the two browser archives actually produced by the package build."""

import json
from pathlib import Path
import sys
from zipfile import ZipFile


def verify(root, version):
    resources = {}
    for browser in ("firefox", "chrome"):
        folder = root / browser
        files = {p.relative_to(folder).as_posix(): p.read_bytes() for p in folder.rglob("*") if p.is_file()}
        archive_path, = root.glob(f"*-{browser}.zip")
        with ZipFile(archive_path) as archive:
            assert sorted(archive.namelist()) == sorted(files)
            assert all(archive.read(name) == data for name, data in files.items())

        assert b"MIT License" in files["LICENSE"]
        manifest = json.loads(files.pop("manifest.json"))
        assert manifest["manifest_version"] == 3
        assert manifest["version"] == version
        assert set(manifest["icons"].values()) <= files.keys()
        assert "nativeMessaging" in manifest["permissions"]
        assert "host_permissions" not in manifest
        background = manifest["background"]
        if browser == "firefox":
            assert background["scripts"] == ["background.mjs"]
            assert manifest["browser_specific_settings"]["gecko"]["id"]
        else:
            assert background["service_worker"] == "background.mjs"
            assert "browser_specific_settings" not in manifest
        assert "background.mjs" in files
        if "action" in manifest:
            assert manifest["action"]["default_popup"] in files
        resources[browser] = files

    assert resources["firefox"] == resources["chrome"]


if __name__ == "__main__":
    verify(Path(sys.argv[1]), sys.argv[2])
