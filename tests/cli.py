#!/usr/bin/env python3
"""Behavioral CLI checks; run after cargo build --workspace."""
import base64
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
import json
import os
from pathlib import Path
import shlex
import shutil
import subprocess
import tempfile
from concurrent.futures import ThreadPoolExecutor
import socket
import threading
import tomllib
import unittest

CLI = Path(__file__).resolve().parents[1] / "target/debug/rolling-pin"
IMAGE_FIXTURES = CLI.parents[2] / "crates/rolling-pin/tests/fixtures/image-formats"
PNG = base64.b64decode("iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR4nGNgUGj4DwACZAGgLoXfCgAAAABJRU5ErkJggg==")


class CliTests(unittest.TestCase):
    def setUp(self):
        self.root = tempfile.TemporaryDirectory(prefix="rolling-pin-cli-")
        root = Path(self.root.name)
        self.env = dict(os.environ, HOME=str(root), XDG_RUNTIME_DIR=str(root),
                        XDG_CONFIG_HOME=str(root / "config"),
                        XDG_CONFIG_DIRS=str(root / "system"))
        self.env.pop("WAYLAND_DISPLAY", None)
        self.env.pop("WAYLAND_SOCKET", None)

    def tearDown(self):
        self.root.cleanup()

    def run_cli(self, *args, input=None):
        return subprocess.run([str(CLI), *args], input=input, capture_output=True,
                              env=self.env, timeout=10)

    def run_with_response(self, args, response, input=None, expected_image=None):
        """Use the real CLI against one complete daemon-protocol response."""
        runtime = Path(self.root.name) / "ing.ovenl.rolling_pin"
        runtime.mkdir(mode=0o700, exist_ok=True)
        path = runtime / "control.sock"
        with socket.socket(socket.AF_UNIX) as listener:
            listener.bind(str(path))
            path.chmod(0o600)
            listener.listen(1)
            listener.settimeout(3)
            def serve():
                try:
                    stream, _ = listener.accept()
                except socket.timeout:
                    return None
                with stream:
                    stream.settimeout(3)
                    request = json.loads(stream.makefile("rb").readline())
                    if expected_image is not None:
                        self.assertEqual(Path(request["path"]).read_bytes(), expected_image)
                    stream.sendall(json.dumps({"ok": True, "result": response, "error": None}).encode() + b"\n")
                    return request
            with ThreadPoolExecutor(max_workers=1) as pool:
                future = pool.submit(serve)
                result = self.run_cli(*args, input=input)
                request = future.result(timeout=4)
        path.unlink()
        return result, request

    def test_positional_image_prints_only_its_id_unless_json_is_requested(self):
        image = Path(self.root.name) / "image with spaces.png"
        image.write_bytes(b"image input is decoded by the daemon")
        pin_id = "57c80796-a6a2-43f8-9571-64f4b513c6ad"
        result, request = self.run_with_response([str(image)], {"pin_id": pin_id})
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(result.stdout, (pin_id + "\n").encode())
        self.assertEqual(request, {"command": "pin", "path": str(image.resolve()), "output": None})
        for args in [["--json", str(image)], [str(image), "--output", "DP-1", "--json"]]:
            result, request = self.run_with_response(args, {"pin_id": pin_id})
            self.assertEqual(result.returncode, 0, result.stderr)
            self.assertEqual(json.loads(result.stdout), {"pin_id": pin_id})
            self.assertEqual(request["path"], str(image.resolve()))
            self.assertEqual(request["output"], "DP-1" if "--output" in args else None)

    def test_removed_image_file_option_is_rejected_before_daemon_start(self):
        image = Path(self.root.name) / "image.png"
        image.write_bytes(b"image")
        result = self.run_cli("--file", str(image))
        self.assertNotEqual(result.returncode, 0)
        self.assertIn(b"unknown option --file", result.stderr)
        self.assertFalse((Path(self.root.name) / "ing.ovenl.rolling_pin").exists())

    def test_initial_geometry_is_forwarded_for_file_and_stdin(self):
        image = Path(self.root.name) / "image.png"
        image.write_bytes(b"decoded by daemon")
        pin_id = "57c80796-a6a2-43f8-9571-64f4b513c6ad"
        flags = ["--width", "320.5", "--height", "200", "--x", "-1920.25", "--y", "40"]
        for positional, data in [([str(image)], None), ([], b"encoded image")]:
            with self.subTest(stdin=data is not None):
                result, request = self.run_with_response([*flags, *positional], {"pin_id": pin_id}, input=data)
                self.assertEqual(result.returncode, 0, result.stderr)
                self.assertEqual(result.stdout, (pin_id + "\n").encode())
                self.assertEqual({key: request[key] for key in ("width", "height", "x", "y")},
                                 {"width": 320.5, "height": 200, "x": -1920.25, "y": 40})
                self.assertFalse(list((Path(self.root.name) / "ing.ovenl.rolling_pin").glob("stdin-*")))

    def test_invalid_geometry_is_rejected_before_staging_or_daemon_start(self):
        for option in ("--width", "--height", "--x", "--y"):
            values = [None, "", "abc", "NaN", "inf", "-inf", "1e999"]
            if option in ("--width", "--height"):
                values += ["0", "-1"]
            for value in values:
                with self.subTest(option=option, value=value):
                    args = [option] if value is None else [option, value]
                    result = self.run_cli(*args, input=b"image bytes")
                    self.assertNotEqual(result.returncode, 0)
                    self.assertIn(option.encode(), result.stderr)
                    self.assertNotIn(b"unknown option", result.stderr)
                    self.assertFalse((Path(self.root.name) / "ing.ovenl.rolling_pin").exists())

    def clipboard_helper(self, script):
        bin_dir = Path(self.root.name) / "bin"
        bin_dir.mkdir(exist_ok=True)
        helper = bin_dir / "wl-paste"
        helper.write_text("#!/bin/sh\n" + script)
        helper.chmod(0o700)
        self.env["PATH"] = str(bin_dir) + os.pathsep + self.env["PATH"]

    def clipboard_offer(self, offers):
        types = " ".join(shlex.quote(mime) for mime in offers)
        lines = ['case "$*" in', f"  --list-types) printf '%s\\n' {types} ;;"]
        for index, (mime, data) in enumerate(offers.items()):
            if data is not None:
                payload = Path(self.root.name) / f"clipboard-{index}"
                payload.write_bytes(data)
                request = shlex.quote(f"--no-newline --type {mime}")
                lines.append(f"  {request}) exec cat {shlex.quote(str(payload))} ;;")
        self.clipboard_helper("\n".join([*lines, "  *) exit 2 ;;", "esac", ""]))

    def test_clipboard_prefers_a_supported_original_and_reuses_pin_geometry(self):
        pin_id = "57c80796-a6a2-43f8-9571-64f4b513c6ad"
        for extension in ("jxl", "webp", "avif"):
            with self.subTest(extension=extension):
                original = (IMAGE_FIXTURES / f"red.{extension}").read_bytes()
                self.clipboard_offer({"image/png": PNG, "image/unknown": None,
                                      "image/heif": None, f"image/{extension}": original})
                result, request = self.run_with_response(
                    ["--clipboard", "--json", "--output", "DP-1", "--width", "320", "--x", "-9.5"],
                    {"pin_id": pin_id}, input=b"ignored stdin", expected_image=original,
                )
                self.assertEqual(result.returncode, 0, result.stderr)
                self.assertEqual(json.loads(result.stdout), {"pin_id": pin_id})
                self.assertEqual({key: request[key] for key in ("output", "width", "x")},
                                 {"output": "DP-1", "width": 320.0, "x": -9.5})
                self.assertFalse(Path(request["path"]).exists())

    def test_clipboard_recovers_an_exact_browser_image_from_html(self):
        pin_id = "57c80796-a6a2-43f8-9571-64f4b513c6ad"
        for extension in ("webp", "svg"):
            with self.subTest(extension=extension):
                source = (IMAGE_FIXTURES / f"red.{extension}").read_bytes()
                mime = "image/svg+xml" if extension == "svg" else "image/webp"
                html = b'<img src="data:' + mime.encode() + b';base64,' + base64.b64encode(source) + b'"/>'
                offers = {"text/html": html}
                if extension == "webp":
                    offers.update({"text/_moz_htmlcontext": None,
                                   "image/jpeg": b"browser-generated JPEG", "image/png": PNG})
                else:
                    offers["chromium/x-source-url"] = None
                self.clipboard_offer(offers)
                result, _ = self.run_with_response(
                    ["--clipboard"], {"pin_id": pin_id}, expected_image=source,
                )
                self.assertEqual(result.returncode, 0, result.stderr)

    def test_http_clipboard_recovers_original_or_uses_offered_png_without_curl(self):
        original = (IMAGE_FIXTURES / "red.jxl").read_bytes()
        requests = []

        class ImageHandler(BaseHTTPRequestHandler):
            def log_message(self, *_args):
                pass

            def do_GET(self):
                requests.append(self.path)
                self.send_response(200)
                self.send_header("Content-Type", "image/jxl")
                # Both paths send valid image bytes. Only one transfer completes.
                length = len(original) + (1 if self.path == "/truncated" else 0)
                self.send_header("Content-Length", str(length))
                self.end_headers()
                self.wfile.write(original)

        server = ThreadingHTTPServer(("127.0.0.1", 0), ImageHandler)
        worker = threading.Thread(target=server.serve_forever, args=(0.05,), daemon=True)
        worker.start()
        self.addCleanup(server.server_close)
        self.addCleanup(worker.join)
        self.addCleanup(server.shutdown)
        self.env["NO_PROXY"] = self.env["no_proxy"] = "127.0.0.1"
        helpers = Path(self.root.name) / "bin"
        helpers.mkdir()
        for name in ("cat", "timeout"):
            (helpers / name).symlink_to(shutil.which(name))
        for path, expected in [("/original", original), ("/truncated", PNG)]:
            with self.subTest(path=path):
                requests.clear()
                url = f"http://127.0.0.1:{server.server_port}{path}"
                self.clipboard_offer({
                    "text/html": f'<img src="{url}">'.encode(),
                    "text/_moz_htmlcontext": None,
                    "image/jpeg": b"browser-generated JPEG",
                    "image/png": PNG,
                })
                self.env["PATH"] = str(helpers)
                result, request = self.run_with_response(
                    ["--clipboard"], {"pin_id": "57c80796-a6a2-43f8-9571-64f4b513c6ad"},
                    expected_image=expected,
                )
                self.assertEqual(result.returncode, 0, result.stderr)
                self.assertEqual(requests, [path])
                self.assertFalse(Path(request["path"]).exists())

    def test_clipboard_uses_offered_png_when_original_cannot_be_imported(self):
        pin_id = "57c80796-a6a2-43f8-9571-64f4b513c6ad"
        for offers in (
            {"image/webp": b"not a WebP" * 30},
            {"image/heic": (IMAGE_FIXTURES / "red.heic").read_bytes()},
            {"text/html": b'<img src="blob:https://example.org/unavailable"/>'},
            {"text/html": b'<img src="data:image/webp;base64,bm90IGEgV2ViUA=="/>'},
        ):
            with self.subTest(offers=offers):
                self.clipboard_offer({**offers, "image/png": PNG})
                result, request = self.run_with_response(
                    ["--clipboard"], {"pin_id": pin_id}, expected_image=PNG,
                )
                self.assertEqual(result.returncode, 0, result.stderr)
                self.assertFalse(Path(request["path"]).exists())

    def test_clipboard_without_supported_image_does_not_start_daemon(self):
        self.clipboard_helper(
            '[ "$*" = "--list-types" ] && printf "text/plain\\nimage/unknown\\n"\n'
        )
        result = self.run_cli("--clipboard")
        self.assertNotEqual(result.returncode, 0)
        self.assertIn(b"clipboard has no supported image", result.stderr.lower())
        runtime = Path(self.root.name) / "ing.ovenl.rolling_pin"
        self.assertFalse((runtime / "control.sock").exists())
        self.assertFalse(list(runtime.glob("stdin-*")))

    def test_clipboard_import_stops_at_the_configured_byte_limit(self):
        config = Path(self.root.name) / "config/ing.ovenl.rolling_pin/config.toml"
        config.parent.mkdir(parents=True)
        config.write_text("schema_version = 1\n[limits]\nmaximum_image_memory_mib = 1\n")
        self.clipboard_helper(
            'case "$*" in\n'
            '  --list-types) printf "image/png\\n" ;;\n'
            '  "--no-newline --type image/png") exec dd if=/dev/zero bs=1048576 count=2 ;;\n'
            '  *) exit 2 ;;\n'
            'esac\n'
        )
        result = self.run_cli("--clipboard")
        self.assertNotEqual(result.returncode, 0)
        self.assertIn(b"byte limit", result.stderr)
        runtime = Path(self.root.name) / "ing.ovenl.rolling_pin"
        self.assertFalse((runtime / "control.sock").exists())
        self.assertFalse(list(runtime.glob("stdin-*")))

    def test_clipboard_and_image_path_are_mutually_exclusive(self):
        path = Path(self.root.name) / "image.png"
        path.touch()
        for args in (["--clipboard", str(path)], [str(path), "--clipboard"]):
            result = self.run_cli(*args)
            self.assertNotEqual(result.returncode, 0)
            self.assertIn(b"cannot combine --clipboard", result.stderr)
        self.assertFalse((Path(self.root.name) / "ing.ovenl.rolling_pin").exists())

    def test_geometry_options_on_control_commands_are_rejected(self):
        for command in ("status", "close-all", "hide", "show", "quit"):
            result = self.run_cli(command, "--width", "100")
            self.assertNotEqual(result.returncode, 0)
        self.assertFalse((Path(self.root.name) / "ing.ovenl.rolling_pin").exists())

    def test_control_output_requires_json_flag_for_json(self):
        response = {"pin_count": 1, "pins": ["57c80796-a6a2-43f8-9571-64f4b513c6ad"], "hidden": False, "inactive": False}
        result, _ = self.run_with_response(["status"], response)
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertIn(b"Pins: 1", result.stdout)
        with self.assertRaises(json.JSONDecodeError):
            json.loads(result.stdout)
        result, _ = self.run_with_response(["status", "--json"], response)
        self.assertEqual(json.loads(result.stdout), response)

    def test_show_reports_effective_visibility_during_a_capture_hold(self):
        result, request = self.run_with_response(["show"], {"hidden": True})
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(request, {"command": "show"})
        self.assertEqual(result.stdout, b"Pins hidden.\n")

    def test_config_check_retains_its_explicit_configuration_file(self):
        config = Path(self.root.name) / "settings.toml"
        config.write_text("schema_version = 1\n[pin]\nmaximum_count = 3\n")
        result = self.run_cli("config", "check", "--file", str(config), "--print")
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(tomllib.loads(result.stdout.decode())["pin"]["maximum_count"], 3)
        result = self.run_cli("config", "check", "--file", str(config), "--print", "--json")
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(json.loads(result.stdout)["pin"]["maximum_count"], 3)

    def test_mutating_commands_use_text_or_explicit_json(self):
        pin_id = "57c80796-a6a2-43f8-9571-64f4b513c6ad"
        cases = [
            (["close", pin_id], {"closed": pin_id}),
            (["close-all"], {"pin_count": 0}),
            (["pins", "interactive"], {"restored": 2}),
            (["hide"], {"hidden": True}),
            (["show"], {"hidden": False}),
            (["reload"], {"reloaded": True}),
            (["quit"], {"stopping": True}),
        ]
        for args, response in cases:
            with self.subTest(command=args):
                result, _ = self.run_with_response(args, response)
                self.assertEqual(result.returncode, 0, result.stderr)
                self.assertTrue(result.stdout.strip())
                with self.assertRaises(json.JSONDecodeError):
                    json.loads(result.stdout)
                result, _ = self.run_with_response([*args, "--json"], response)
                self.assertEqual(result.returncode, 0, result.stderr)
                self.assertEqual(json.loads(result.stdout), response)

    def test_help_and_version_do_not_require_a_daemon(self):
        result = self.run_cli("--help")
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertIn(b"rolling-pin", result.stdout)
        self.assertEqual(self.run_cli("--version").returncode, 0)

    def test_pin_configuration_is_independent(self):
        root = Path(self.root.name) / "config"
        (root / "ing.ovenl.cookie_cutter").mkdir(parents=True)
        (root / "ing.ovenl.cookie_cutter/config.toml").write_text("invalid cookie cutter config")
        result = self.run_cli("config", "check")
        self.assertEqual(result.returncode, 0, result.stderr)
        (root / "ing.ovenl.rolling_pin").mkdir()
        (root / "ing.ovenl.rolling_pin/config.toml").write_text("[pin]\nmaximum_count = 0\n")
        self.assertNotEqual(self.run_cli("config", "check").returncode, 0)

    def test_unknown_settings_and_screenshot_commands_are_rejected(self):
        config = Path(self.root.name) / "bad.toml"
        config.write_text("[capture]\ninclude_cursor = true\n")
        self.assertNotEqual(self.run_cli("config", "check", "--file", str(config)).returncode, 0)
        self.assertNotEqual(self.run_cli("capture").returncode, 0)

    def test_empty_input_and_missing_file_are_rejected(self):
        self.assertNotEqual(self.run_cli(input=b"").returncode, 0)
        self.assertNotEqual(self.run_cli("/nonexistent/rolling-pin.png").returncode, 0)
        runtime = Path(self.root.name) / "ing.ovenl.rolling_pin"
        self.assertFalse(runtime.exists() and list(runtime.glob("stdin-*")))

    def test_invalid_arguments_do_not_start_a_daemon(self):
        for args in [("--bogus",), ("--file",), ("close", "not-a-uuid"),
                     ("status", "unexpected")]:
            self.assertNotEqual(self.run_cli(*args).returncode, 0)
        self.assertFalse((Path(self.root.name) / "ing.ovenl.rolling_pin/control.sock").exists())


if __name__ == "__main__":
    unittest.main()
