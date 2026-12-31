#!/usr/bin/env python3
"""Verify reference controls with real input/pixels in an owned Sway session."""
import argparse
import json
from pathlib import Path
import struct
import tempfile
import traceback
import zlib

from compositors import Session, PROJECT, WIDTH
from standalone import decoded
from pin_menu import menu_background, action_y, menu_position


COLORS = [(220, 30, 40), (20, 210, 60), (30, 70, 230), (235, 205, 25)]


def fixture_png():
    def chunk(kind, value):
        return struct.pack("!I", len(value)) + kind + value + struct.pack("!I", zlib.crc32(kind + value))
    rows = []
    for y in range(100):
        rows.append(b"\0" + b"".join(bytes((*COLORS[(y >= 50) * 2 + (x >= 80)], 255)) for x in range(160)))
    return (b"\x89PNG\r\n\x1a\n" + chunk(b"IHDR", struct.pack("!2I5B", 160, 100, 8, 6, 0, 0, 0))
            + chunk(b"IDAT", zlib.compress(b"".join(rows))) + chunk(b"IEND", b""))


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--output", required=True)
    parser.add_argument("--compositor", choices=("sway", "gnome"), default="sway")
    parser.add_argument("--vulkan", action="store_true", help="require Vulkan pin rendering and report the adapter")
    parser.add_argument("--direct", action="store_true", help="require a direct Vulkan presentation")
    parser.add_argument("--render-node", help="use a DRM render node for headless Sway and require DMA-BUF")
    args = parser.parse_args()
    if args.render_node and (not args.direct or args.compositor != "sway"):
        parser.error("--render-node requires --direct on Sway")
    report = Path(args.output).resolve()
    report.mkdir(parents=True, exist_ok=False)
    result = {"compositor": args.compositor, "status": "failed", "checks": []}
    with tempfile.TemporaryDirectory(prefix="rpcomp-reference-") as temporary:
        session_type = Session
        if args.compositor == "gnome":
            from gnome import GnomeSession
            session_type = GnomeSession
        s = session_type(Path(temporary), report, PROJECT / "target/debug")
        try:
            if args.render_node:
                s.start("sway", render_node=args.render_node)
            else:
                s.start(args.compositor)
            env = s.env | {"WAYLAND_DEBUG": "client"}
            if args.vulkan or args.direct:
                # Keep software rendering on the private compositor only.
                for key in ("__EGL_VENDOR_LIBRARY_FILENAMES", "LIBGL_DRIVERS_PATH",
                            "GALLIUM_DRIVER", "LIBGL_ALWAYS_SOFTWARE"):
                    env.pop(key, None)
                env["ROLLING_PIN_RENDERER"] = "vulkan"
            daemon = s.launch([str(s.binaries / "rolling-pind")], "daemon", env=env)
            s.wait(lambda: (s.root / "ing.ovenl.rolling_pin/control.sock").is_socket(), "daemon not ready")
            assert daemon.poll() is None
            source = fixture_png()
            image = s.root / "reference.png"
            image.write_bytes(source)

            def pixel(x, y):
                data = s.pixels()
                offset = (y * WIDTH + x) * 3
                return tuple(data[offset:offset + 3])

            def rect():
                data = s.pixels()
                points = [(i // 3 % WIDTH, i // 3 // WIDTH) for i in range(0, len(data), 3)
                          if tuple(data[i:i + 3]) in COLORS]
                if not points:
                    return None
                return (min(x for x, y in points) - 2, min(y for x, y in points) - 2,
                        max(x for x, y in points) + 3, max(y for x, y in points) + 3)

            def expect_rect(expected):
                s.wait(lambda: rect() == expected, f"expected geometry {expected}, got {rect()}")

            def open_menu(bounds):
                x, y = bounds[0] + 8, bounds[1] + 8
                mx, my = menu_position(x, y, 800, 600)
                s.point("rightclick", x, y)
                s.wait(lambda: menu_background(pixel(mx + 190, my + 58)), "menu missing")
                return mx, my

            def menu(action, bounds):
                mx, my = open_menu(bounds)
                if action.startswith("size-"):
                    s.point("click", mx + 20, my + action_y("size"))
                    s.wait(lambda: not menu_background(pixel(mx + 190, my + 185)), "size submenu missing")
                s.point("click", mx + 20, my + action_y(action))
                if action.startswith("size-"):
                    key(1)
                    key(1)

            def key(code, shift=False, control=False):
                if args.compositor == "gnome":
                    if shift: s.input("down 42 0")
                    if control: s.input("down 29 0")
                    s.input(f"key {code} 0")
                    if control: s.input("up 29")
                    if shift: s.input("up 42")
                else:
                    s.input(f"key {code} {(1 if shift else 0) | (4 if control else 0)}")

            def drag(x, y, dx, dy):
                s.point("move", x, y)
                s.input("button 1")
                s.point("move", x + dx, y + dy)
                s.input("button 0")

            s.cli(str(image), "--x", "200", "--y", "140")
            initial = (200, 140, 360, 240)
            expect_rect(initial)
            if args.direct:
                s.point("move", 230, 165)
                s.input("scroll 15")
                s.wait(lambda: 190 <= pixel(230, 165)[0] < COLORS[0][0],
                       "opacity did not blend with the compositor background")
                s.input("scroll -15")
                s.wait(lambda: pixel(230, 165) == COLORS[0], "opacity did not recover")
                result["checks"].append("opacity_round_trip")
            mx, my = open_menu(initial)
            s.screenshot("grouped-menu")
            for offset in [68, 237, 310]:
                s.point("click", mx + 20, my + offset)
                s.wait(lambda: menu_background(pixel(mx + 190, my + 58)), "separator closed the menu")
            s.point("click", mx + 20, my + action_y("copy"))
            assert decoded(s.clipboard()) == decoded(source), "first group did not Copy original image"
            result["checks"].append("grouped_menu_separators_noninteractive_and_copy_first")

            mx, my = open_menu(initial)
            s.point("click", mx + 20, my + action_y("size"))
            s.wait(lambda: not menu_background(pixel(mx + 190, my + 185)), "size submenu missing")
            for step in ("size-up", "size-up", "size-down"):
                s.point("click", mx + 20, my + action_y(step))
                s.wait(lambda: menu_background(pixel(mx + 190, my + 16)), "size submenu closed")
            key(1)
            key(1)
            enlarged = (192, 135, 368, 245)
            expect_rect(enlarged)
            menu("size-down", enlarged)
            expect_rect(initial)
            result["checks"].append("size_menu_zoom_step_preserves_center_and_round_trips")

            s.point("click", 280, 190)
            s.input("down 29 0" if args.compositor == "gnome" else "mods 4")
            s.input("scroll -15")
            s.input("up 29" if args.compositor == "gnome" else "mods 0")
            s.wait(lambda: rect() != initial, "pin did not resize")
            key(11, control=True)
            expect_rect(initial)
            drag(220, 160, 20, 10)
            moved = (220, 150, 380, 250)
            expect_rect(moved)
            key(106)
            key(108, shift=True)
            nudged = (221, 160, 381, 260)
            expect_rect(nudged)
            result["checks"].append("free_drag_resize_and_keyboard_nudges")
            drag(251, 190, -214, 0)
            expect_rect((7, 160, 167, 260))
            result["checks"].append("drag_release_preserves_position_near_edge")

            s.cli("close-all")
            s.cli(str(image), "--x", "200", "--y", "140")
            expect_rect(initial)
            menu("flip", initial)
            s.wait(lambda: pixel(240, 165) == COLORS[1], "horizontal flip pixels wrong")
            menu("rotate", initial)
            rotated = (230, 110, 330, 270)
            expect_rect(rotated)
            s.wait(lambda: pixel(255, 150) == COLORS[3], "rotation after flip pixels wrong")
            s.screenshot("flipped-and-rotated")
            result["checks"].append("flip_then_clockwise_rotation_pixels_and_geometry")

            menu("rotate-counterclockwise", rotated)
            expect_rect(initial)
            s.wait(lambda: pixel(240, 165) == COLORS[1], "counterclockwise did not undo clockwise on flipped view")
            menu("rotate-counterclockwise", initial)
            expect_rect(rotated)
            s.wait(lambda: pixel(255, 150) == COLORS[0], "counterclockwise rotation pixels wrong")
            menu("rotate", rotated)
            expect_rect(initial)
            menu("rotate", initial)
            expect_rect(rotated)
            result["checks"].append("counterclockwise_rotation_pixels_and_inverse_after_flip")

            menu("crop", rotated)
            s.point("move", 234, 114)
            s.input("button 1")
            s.point("move", 278, 186)
            s.screenshot("crop-selection")
            s.input("button 0")
            cropped = (234, 114, 278, 186)
            expect_rect(cropped)
            s.wait(lambda: pixel(250, 145) == COLORS[3], "cropped pixels wrong")
            s.screenshot("cropped")
            result["checks"].append("crop_transformed_view_keeps_selected_desktop_position")

            menu("size-up", cropped)
            s.wait(lambda: rect() != cropped, "cropped view did not enlarge")
            expanded_crop = rect()
            assert abs((expanded_crop[0] + expanded_crop[2]) - (cropped[0] + cropped[2])) <= 1
            assert abs((expanded_crop[1] + expanded_crop[3]) - (cropped[1] + cropped[3])) <= 1
            menu("size-down", expanded_crop)
            expect_rect(cropped)
            menu("rotate-counterclockwise", cropped)
            unturned_crop = (220, 128, 292, 172)
            expect_rect(unturned_crop)
            menu("rotate", unturned_crop)
            expect_rect(cropped)
            result["checks"].append("size_and_inverse_rotation_preserve_cropped_view")

            menu("copy", cropped)
            assert decoded(s.clipboard()) == decoded(source), "Copy exported the transformed view"
            menu("save", cropped)
            saved = s.wait(lambda: list((s.root / "Pictures/saved").glob("*.png")), "Save missing")
            assert decoded(saved[0].read_bytes()) == decoded(source), "Save exported the transformed view"
            result["checks"].append("copy_and_save_preserve_original_pixels")

            menu("reset-view", cropped)
            restored = (176, 100, 336, 200)
            expect_rect(restored)
            s.wait(lambda: pixel(215, 125) == COLORS[0], "Reset view did not restore orientation")
            menu("crop", restored)
            s.point("click", 195, 120)
            # A tiny click cancels without changing the view.
            expect_rect(restored)
            menu("crop", restored)
            s.point("move", 195, 120)
            s.input("button 1")
            s.point("move", 245, 160)
            key(1)
            s.input("button 0")
            expect_rect(restored)
            result["checks"].append("reset_view_and_escape_cancel")
            second = s.cli(str(image), "--x", "500", "--y", "350")["pin_id"]
            menu("crop", restored)
            s.point("click", 520, 370)
            s.wait(lambda: pixel(restored[0], restored[1]) == (112, 158, 230),
                   "clicking another pin did not cancel the first crop")
            s.cli("close", second)
            drag(restored[0] + 20, restored[1] + 20, 10, 10)
            restored = tuple(value + 10 for value in restored)
            expect_rect(restored)
            result["checks"].append("same_root_pin_focus_change_cancels_crop")
            s.cli("hide")
            s.wait(lambda: rect() is None, "Hide left visible image")
            s.cli("show")
            expect_rect(restored)
            s.screenshot("restored")
            result["checks"].append("visibility_preserved")
            s.cli("quit")
            daemon.wait(timeout=10)
            assert daemon.returncode == 0
            if args.vulkan or args.direct:
                log = (report / "daemon.log").read_text(errors="replace")
                direct = log.count("Rolling Pin: Vulkan direct")
                assert (direct or "Rolling Pin: Vulkan scaled" in log) and "reverting to CPU" not in log
                result["direct_presentations"] = direct
                if args.direct:
                    assert "Rolling Pin: Vulkan direct 160x100" in log, "missing direct first frame"
                    assert "Rolling Pin: Vulkan direct 176x110" in log, "missing direct zoom"
                if args.render_node:
                    assert "zwp_linux_buffer_params_v1" in log, "missing DMA-BUF import"
                    result["checks"].append("dma_buf_import")
                result["adapter"] = next(line for line in log.splitlines() if "Rolling Pin Vulkan:" in line)
                result["checks"].append("vulkan_resampling")
            result["status"] = "passed"
        except Exception:
            result["error"] = traceback.format_exc()
            try:
                s.screenshot("failure")
            except Exception:
                pass
            raise
        finally:
            s.close()
            (report / "result.json").write_text(json.dumps(result, indent=2) + "\n")
    print(json.dumps(result, indent=2))


if __name__ == "__main__":
    main()
