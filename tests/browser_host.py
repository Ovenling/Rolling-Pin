#!/usr/bin/env python3
"""Exercise the Firefox and Chrome host, downloads, and the real image CLI in a private runtime."""

import argparse
import base64
from concurrent.futures import ThreadPoolExecutor
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
import json
import os
from pathlib import Path
import socket
import struct
import subprocess
import tempfile
import threading
import unittest


ROOT = Path(__file__).resolve().parents[1]
BIN_DIR = ROOT / "target/debug"
IMAGE_PATH = "/image?token=quoted%22%5C&variant=[large]"
ACCEPT = "image/avif,image/jxl,image/webp,image/png,image/jpeg,image/svg+xml,image/*;q=0.8,*/*;q=0.5"
IMAGE = (ROOT / "crates/rolling-pin/tests/fixtures/image-formats/red.jxl").read_bytes()
IDENTITY = json.loads((ROOT / "packaging/browser/identity.json").read_text())
HOST_NAME = "ing.ovenl.rolling_pin"
CHROME_ID = "abcdefghijklmnopabcdefghijklmnop"
CHROME_ORIGIN = f"chrome-extension://{CHROME_ID}/"
PIN_ID = "57c80796-a6a2-43f8-9571-64f4b513c6ad"


def frame(message):
    data = json.dumps(message).encode()
    return struct.pack("=I", len(data)) + data


class ImageServer(BaseHTTPRequestHandler):
    def log_message(self, *_args):
        pass

    def redirect(self, location):
        self.send_response(302)
        self.send_header("Location", location)
        self.end_headers()

    def do_GET(self):
        self.server.requests.append((self.path, self.headers))
        if self.path == IMAGE_PATH:
            self.send_response(200)
            self.send_header("Content-Type", "application/octet-stream")
            self.end_headers()
            self.wfile.write(IMAGE)
        elif self.path.startswith("/redirect/"):
            remaining = int(self.path.rsplit("/", 1)[1])
            self.redirect(IMAGE_PATH if remaining == 1 else f"/redirect/{remaining - 1}")
        elif self.path == "/file-redirect":
            self.redirect("file:///etc/passwd")
        elif self.path == "/credentials":
            self.redirect(f"http://user:password@127.0.0.1:{self.server.server_port}{IMAGE_PATH}")
        elif self.path in ("/oversize", "/empty", "/truncated"):
            lengths = {"/oversize": 64 * 1024 * 1024 + 1, "/empty": 0, "/truncated": len(IMAGE) + 1}
            self.send_response(200)
            self.send_header("Content-Length", str(lengths[self.path]))
            self.end_headers()
            if self.path == "/truncated":
                # A decodable image cannot compensate for an incomplete HTTP transfer.
                self.wfile.write(IMAGE)
        else:
            self.send_error(404)


class BrowserHostTests(unittest.TestCase):
    def setUp(self):
        temp = tempfile.TemporaryDirectory(prefix="rolling-pin-browser-")
        self.addCleanup(temp.cleanup)
        self.home = Path(temp.name)
        self.env = dict(os.environ, HOME=temp.name, XDG_RUNTIME_DIR=temp.name,
                        XDG_CONFIG_HOME=str(self.home / "config"),
                        XDG_CONFIG_DIRS=str(self.home / "system"))
        self.env.pop("CHROME_CONFIG_HOME", None)
        self.env.pop("WAYLAND_DISPLAY", None)
        self.env.pop("WAYLAND_SOCKET", None)
        self.manifest = self.home / ".mozilla/native-messaging-hosts" / f"{HOST_NAME}.json"
        self.chrome = self.home / "config/google-chrome/NativeMessagingHosts" / f"{HOST_NAME}.json"

    def start_server(self):
        server = ThreadingHTTPServer(("127.0.0.1", 0), ImageServer)
        self.requests = server.requests = []
        # The host and sibling CLI must work without an external downloader.
        self.env["PATH"] = str(self.home / "empty-bin")
        self.env["NO_PROXY"] = self.env["no_proxy"] = "127.0.0.1"
        worker = threading.Thread(target=server.serve_forever, args=(0.05,), daemon=True)
        worker.start()
        self.addCleanup(server.server_close)
        self.addCleanup(worker.join)
        self.addCleanup(server.shutdown)
        return f"http://127.0.0.1:{server.server_port}"

    def run_host(self, *args, data=b""):
        return subprocess.run([BIN_DIR / "rolling-pin-browser-host", *args], input=data,
                              capture_output=True, env=self.env, timeout=10)

    def exchange(self, message, *, chrome=False):
        args = (CHROME_ORIGIN,) if chrome else (str(self.manifest), IDENTITY["firefoxId"])
        result = self.run_host(*args, data=frame(message))
        self.assertEqual(result.returncode, 0, result.stderr)
        (size,) = struct.unpack("=I", result.stdout[:4])
        self.assertEqual(size, len(result.stdout) - 4)
        return json.loads(result.stdout[4:])

    def test_reports_pin_after_cli_ack_and_preserves_original_image_bytes(self):
        base = self.start_server()
        runtime = self.home / "ing.ovenl.rolling_pin"
        runtime.mkdir(mode=0o700)
        path = runtime / "control.sock"
        with socket.socket(socket.AF_UNIX) as listener:
            listener.bind(str(path))
            path.chmod(0o600)
            listener.listen()
            listener.settimeout(4)

            def serve():
                stream, _ = listener.accept()
                with stream:
                    stream.settimeout(4)
                    request = json.loads(stream.makefile("rb").readline())
                    self.assertEqual(request["command"], "pin")
                    self.assertEqual(Path(request["path"]).read_bytes(), IMAGE)
                    ack = {"ok": True, "result": {"pin_id": PIN_ID}, "error": None}
                    stream.sendall(json.dumps(ack).encode() + b"\n")

            with ThreadPoolExecutor(max_workers=1) as pool:
                future = pool.submit(serve)
                wire = frame({"type": "pin-image-bytes", "size": len(IMAGE)})
                result = self.run_host(CHROME_ORIGIN, data=wire + frame(base64.b64encode(IMAGE).decode()))
                future.result()
                data = result.stdout
                for expected in ({"offset": 0}, {"ok": True, "pin_id": PIN_ID}):
                    size, = struct.unpack("=I", data[:4])
                    self.assertEqual(json.loads(data[4:4+size]), expected)
                    data = data[4+size:]
                self.assertFalse(data)
                self.assertFalse(self.requests)

            for chrome, hops in [(False, 5), (True, 0)]:
                with self.subTest(chrome=chrome, hops=hops), ThreadPoolExecutor(max_workers=1) as pool:
                    self.requests.clear()
                    chain = [f"/redirect/{n}" for n in range(hops, 0, -1)] + [IMAGE_PATH]
                    source = chain[0]
                    future = pool.submit(serve)
                    result = self.exchange({"type": "pin-image", "url": base + source}, chrome=chrome)
                    future.result()
                    self.assertEqual(result, {"ok": True, "pin_id": PIN_ID})
                    self.assertEqual([path for path, _ in self.requests], chain)
                    for _, headers in self.requests:
                        self.assertEqual(headers.get("Accept"), ACCEPT)
                        for name in ("Authorization", "Cookie", "Referer"):
                            self.assertNotIn(name, headers)
        self.assertEqual(list(runtime.glob("stdin-*")), [])

    def test_rejects_bad_requests_and_failed_downloads_before_pinning(self):
        base = self.start_server()
        for request in [
            {"type": "pin-image", "url": base + IMAGE_PATH, "path": "/etc/passwd"},
            {"type": "status"},
        ]:
            with self.subTest(request=request):
                result = self.exchange(request)
                self.assertFalse(result["ok"])
                self.assertTrue(result["error"])
        self.assertFalse(self.requests)
        self.assertFalse((self.home / "ing.ovenl.rolling_pin").exists())

    def test_refuses_unsafe_urls_and_incomplete_transfers_before_starting_cli(self):
        base = self.start_server()
        for url, expected_paths in [
            ("file:///etc/passwd", []),
            (base.replace("http://", "http://user@") + IMAGE_PATH, []),
            (base.replace("http://", "http://user:password@") + IMAGE_PATH, []),
            (base + "/credentials", ["/credentials"]),
            (base + "/file-redirect", ["/file-redirect"]),
            (base + "/redirect/6", [f"/redirect/{n}" for n in range(6, 0, -1)]),
            (base + "/missing", ["/missing"]),
            (base + "/empty", ["/empty"]),
            (base + "/oversize", ["/oversize"]),
            (base + "/truncated", ["/truncated"]),
        ]:
            with self.subTest(url=url):
                self.requests.clear()
                result = self.exchange({"type": "pin-image", "url": url})
                self.assertFalse(result["ok"])
                self.assertTrue(result["error"])
                self.assertNotIn("password", result["error"])
                self.assertNotIn("token=", result["error"])
                if url.endswith("/oversize"):
                    self.assertIn("limit", result["error"])
                self.assertEqual([path for path, _ in self.requests], expected_paths)
                self.assertFalse((self.home / "ing.ovenl.rolling_pin").exists())

    def test_oversize_or_truncated_native_frames_fail_without_a_reply(self):
        for data in [struct.pack("=I", 64 * 1024 + 1), struct.pack("=I", 20) + b"{}"]:
            result = self.run_host(data=data)
            self.assertNotEqual(result.returncode, 0)
            self.assertEqual(result.stdout, b"")

    def test_install_and_uninstall_own_registration_and_preserve_external_registration(self):
        result = self.run_host("install")
        self.assertEqual(result.returncode, 0, result.stderr)
        manifest = json.loads(self.manifest.read_text())
        self.assertEqual(manifest["allowed_extensions"], [IDENTITY["firefoxId"]])
        self.assertNotIn("allowed_origins", manifest)
        if IDENTITY["chromeId"] is None:
            self.assertFalse(self.chrome.exists())
        else:
            self.assertEqual(json.loads(self.chrome.read_text())["allowed_origins"],
                             [f'chrome-extension://{IDENTITY["chromeId"]}/'])
        self.assertEqual(manifest["name"], HOST_NAME)
        self.assertEqual(manifest["type"], "stdio")
        self.assertEqual(Path(manifest["path"]), (BIN_DIR / "rolling-pin-browser-host").resolve())
        self.assertEqual(self.run_host("install").returncode, 0)
        self.assertEqual(self.run_host("uninstall").returncode, 0)
        self.assertFalse(self.manifest.exists())

        original = self.home / "managed.json"
        original.write_text("{}\n")
        self.manifest.symlink_to(original)
        for command in ["install", "uninstall"]:
            self.assertNotEqual(self.run_host(command).returncode, 0)
            self.assertTrue(self.manifest.is_symlink())
            self.assertEqual(original.read_text(), "{}\n")

    def test_chrome_registration_uses_one_origin_and_respects_config_home(self):
        self.env["CHROME_CONFIG_HOME"] = str(self.home / "Chrome config")
        chrome = self.home / "Chrome config/google-chrome/NativeMessagingHosts" / self.chrome.name
        result = self.run_host("install", "--chrome-id", CHROME_ID)
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertFalse(self.chrome.exists())
        manifest = json.loads(chrome.read_text())
        self.assertEqual(manifest["allowed_origins"], [CHROME_ORIGIN])
        self.assertNotIn("allowed_extensions", manifest)
        self.assertEqual(manifest["name"], HOST_NAME)
        self.assertEqual(manifest["type"], "stdio")
        self.assertEqual(Path(manifest["path"]), (BIN_DIR / "rolling-pin-browser-host").resolve())
        before = self.manifest.read_bytes(), chrome.read_bytes()
        self.assertEqual(self.run_host("install", "--chrome-id", CHROME_ID).returncode, 0)
        self.assertEqual((self.manifest.read_bytes(), chrome.read_bytes()), before)
        self.assertEqual(self.run_host("uninstall").returncode, 0)
        self.assertEqual(self.run_host("uninstall").returncode, 0)
        self.assertFalse(self.manifest.exists() or chrome.exists())

    def test_invalid_chrome_ids_and_browser_launches_are_rejected(self):
        for extension_id in ("*", "a" * 31, "a" * 33, "q" * 32, "A" * 32, CHROME_ORIGIN):
            with self.subTest(extension_id=extension_id):
                result = self.run_host("install", "--chrome-id", extension_id)
                self.assertNotEqual(result.returncode, 0)
                self.assertFalse(self.manifest.exists() or self.chrome.exists())
        for args in [(CHROME_ORIGIN + "other",), ("chrome-extension://*/",),
                     ("https://example.org/",), (str(self.manifest), "unknown@example.org")]:
            with self.subTest(args=args):
                result = self.run_host(*args, data=frame({"type": "status"}))
                self.assertNotEqual(result.returncode, 0)
                self.assertEqual(result.stdout, b"")

    def test_chrome_conflicts_are_checked_before_changing_firefox(self):
        self.chrome.parent.mkdir(parents=True)
        self.chrome.write_text('{"name":"unrelated"}')
        self.assertNotEqual(self.run_host("install", "--chrome-id", CHROME_ID).returncode, 0)
        self.assertFalse(self.manifest.exists())
        self.assertEqual(self.chrome.read_text(), '{"name":"unrelated"}')
        self.chrome.unlink()
        self.assertEqual(self.run_host("install", "--chrome-id", CHROME_ID).returncode, 0)
        original = self.home / "external.json"
        self.chrome.rename(original)
        self.chrome.symlink_to(original)
        before = self.manifest.read_bytes(), original.read_bytes()
        for args in [("install", "--chrome-id", CHROME_ID), ("uninstall",)]:
            self.assertNotEqual(self.run_host(*args).returncode, 0)
            self.assertTrue(self.chrome.is_symlink())
            self.assertEqual((self.manifest.read_bytes(), original.read_bytes()), before)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--bin-dir", type=Path, default=BIN_DIR)
    BIN_DIR = parser.parse_args().bin_dir.resolve()
    unittest.main(argv=[__file__])
