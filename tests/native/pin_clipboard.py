#!/usr/bin/env python3
"""Check clipboard image import and Copy in an owned headless Sway session."""
import argparse
from pathlib import Path
import subprocess
import tempfile
import uuid

from compositors import HEIGHT, PROJECT, Session, WIDTH
from pin_menu import menu_background, action_y, menu_position
from standalone import decoded, png


def offer(session, mime, data, name):
    source = session.root / name
    source.write_bytes(data)
    with source.open("rb") as stream:
        owner = session.launch(["wl-copy", "--foreground", "--type", mime], name, stdin=stream)

    def ready():
        assert owner.poll() is None, f"{name} clipboard owner exited"
        result = session.run(["wl-paste", "--no-newline", "--type", mime])
        return result.returncode == 0 and result.stdout == data

    session.wait(ready, f"{mime} clipboard offer did not become available")


def check_clipboard(session):
    source = png(160, 100)
    offer(session, "image/png", source, "source-image")
    x, y, width, height = 120, 100, 96, 60
    pin_id = session.cli("--clipboard", "--x", str(x), "--y", str(y), "--width", str(width),
                         "--height", "80", "--output", "HEADLESS-1")["pin_id"]
    assert str(uuid.UUID(pin_id)) == pin_id
    assert session.cli("status")["pins"] == [pin_id]
    expected_bounds = (x + 2, y + 2, x + width - 2, y + height - 2)
    bounds = session.wait(session.bounds, "clipboard image did not render")
    assert bounds == expected_bounds, (bounds, expected_bounds)

    result = session.run([str(session.binaries / "rolling-pin"), "--clipboard"],
                         stdin=subprocess.DEVNULL, check=True)
    plain_id = str(uuid.UUID(result.stdout.decode().strip()))
    assert result.stdout == f"{plain_id}\n".encode()
    assert plain_id != pin_id
    session.cli("close", plain_id)

    def reject_without_image():
        result = session.cli("--clipboard", success=False)
        error = result.stderr.decode().lower()
        assert "clipboard" in error and "image" in error, error
        assert session.cli("status")["pins"] == [pin_id]

    offer(session, "text/plain", b"non-image clipboard contents", "source-text")
    reject_without_image()
    session.run(["wl-copy", "--foreground", "--clear"], check=True)
    session.wait(lambda: session.run(["wl-paste", "--list-types"]).returncode != 0,
                 "clipboard did not clear")
    reject_without_image()

    click_x, click_y = x + width // 2, y + height // 2
    menu_x, menu_y = menu_position(click_x, click_y, WIDTH, HEIGHT)
    session.point("rightclick", click_x, click_y)
    menu_sample = ((menu_y + 58) * WIDTH + menu_x + 190) * 3
    session.wait(lambda: menu_background(session.pixels()[menu_sample:menu_sample + 3]),
                 "clipboard pin context menu did not render")
    session.point("click", menu_x + 20, menu_y + action_y("copy"))

    def copied():
        result = session.run(["wl-paste", "--no-newline", "--type", "image/png"])
        return result.returncode == 0 and decoded(result.stdout) == decoded(source)

    session.wait(copied, "Copy did not publish the original clipboard image")

    webp = PROJECT / "crates/rolling-pin/tests/fixtures/image-formats/red.webp"
    offer(session, "image/webp", webp.read_bytes(), "source-webp")
    webp_pin = session.cli("--clipboard")["pin_id"]
    assert set(session.cli("status")["pins"]) == {pin_id, webp_pin}


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--output", required=True, type=Path)
    parser.add_argument("--bin-dir", default=PROJECT / "target/debug", type=Path)
    args = parser.parse_args()
    report = args.output.resolve()
    report.mkdir(parents=True, exist_ok=False)
    with tempfile.TemporaryDirectory(prefix="rpcomp-clipboard-") as temporary:
        session = Session(Path(temporary), report, args.bin_dir.resolve())
        try:
            session.start("sway")
            daemon = session.launch([str(session.binaries / "rolling-pind")], "daemon")
            session.wait(lambda: (session.root / "ing.ovenl.rolling_pin/control.sock").is_socket(), "daemon not ready")
            check_clipboard(session)
            session.cli("quit")
            assert daemon.wait(timeout=5) == 0
        finally:
            session.close()
    print("Native clipboard pin checks passed")


if __name__ == "__main__":
    main()
