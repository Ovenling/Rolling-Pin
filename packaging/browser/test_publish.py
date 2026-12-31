"""Offline contract checks. No store credentials, network access or real uploads."""

import hashlib
import io
import json
from pathlib import Path
import tempfile
import unittest
from unittest.mock import patch
from zipfile import ZipFile

import publish


GUID = "test@example.org"
ITEM = "abcdefghijklmnop" * 2
NAME = f"publishers/test/items/{ITEM}"
VERSION = "1.2.3"
DATA = b"test ZIP bytes"
UPLOAD_ID = "12345678-1234-1234-1234-123456789abc"


def listing(version="1.2.2"):
    return {"id": 42, "guid": GUID, "status": "public", "current_version": {"version": version}}


def validation(**fields):
    return dict({"processed": True, "submitted": False, "valid": True,
                 "uuid": UPLOAD_ID, "channel": "listed", "version": VERSION}, **fields)


def chrome(**fields):
    return {"name": NAME, "itemId": ITEM, **fields}


def revision(state, version):
    return {"state": state, "distributionChannels": [{"crxVersion": version}]}


def published(**fields):
    return chrome(publishedItemRevisionStatus=revision("PUBLISHED", "1.2.2"), **fields)


class StoreTests(unittest.TestCase):
    def setUp(self):
        self.calls = self.enterContext(patch.object(publish, "request"))
        self.enterContext(patch.object(publish.time, "sleep"))
        self.enterContext(patch.dict(publish.os.environ, {
            "CWS_PUBLISHER_ID": "test", "VERSION": VERSION, "GITHUB_EVENT_NAME": "push",
            "GITHUB_REF": "refs/tags/v" + VERSION,
        }, clear=True))

    def test_switches_default_closed_before_reading_credentials(self):
        for browser in ("firefox", "chrome"):
            with patch.object(Path, "read_text", return_value='{"browserUpdates":{"firefox":false,"chrome":false}}'):
                with self.assertRaisesRegex(SystemExit, "disabled"):
                    publish.submit(browser, Path("."))
        self.calls.assert_not_called()

    def test_archive_gate(self):
        with tempfile.TemporaryDirectory() as temp:
            output = Path(temp)
            with ZipFile(output / "test-chrome.zip", "w") as archive:
                archive.writestr("manifest.json", json.dumps({
                    "version": VERSION, "manifest_version": 3, "background": {"service_worker": "background.mjs"},
                }))
            checksum = hashlib.sha256((output / "test-chrome.zip").read_bytes()).hexdigest()
            for ref, digest, item, reason in (
                ("refs/heads/main", checksum, ITEM, "tag"),
                ("refs/tags/v" + VERSION, "wrong", ITEM, "checksum"),
                ("refs/tags/v" + VERSION, checksum, None, "item ID"),
            ):
                config = {"browserUpdates": {"chrome": True}, "chromeId": item}
                with patch.object(Path, "read_text", return_value=json.dumps(config)), \
                        patch.dict(publish.os.environ, GITHUB_REF=ref, ZIP_SHA256=digest):
                    with self.assertRaisesRegex(SystemExit, reason):
                        publish.submit("chrome", output)
            self.calls.assert_not_called()

    def firefox(self, *responses):
        self.calls.side_effect = responses
        return publish.firefox(GUID, VERSION, DATA)

    def chrome(self, *responses):
        self.calls.side_effect = responses
        return publish.chrome(ITEM, VERSION, DATA)

    def test_firefox_submits_only_existing_listing_version(self):
        self.firefox(listing(), None, {"uuid": UPLOAD_ID}, {"processed": False}, validation(),
                     {"channel": "listed", "version": VERSION})
        get, lookup, upload, _, validate, submit = self.calls.call_args_list
        self.assertEqual(get.args[1], "/api/v5/addons/addon/test%40example.org/")
        self.assertEqual(lookup.args[1], get.args[1] + "versions/" + VERSION + "/")
        self.assertEqual(upload.args[1], "/api/v5/addons/upload/")
        self.assertIn(DATA, upload.args[2])
        self.assertIn("full_check=true&addon=42", validate.args[1])
        self.assertEqual(submit.args[1], get.args[1] + "versions/")
        self.assertEqual(json.loads(submit.args[2]), {"upload": UPLOAD_ID})

    def test_firefox_no_first_or_wrong_listing(self):
        for info in (listing(None), listing() | {"status": "incomplete"}, listing() | {"guid": "other"}):
            with self.assertRaises(SystemExit):
                self.firefox(info)

    def test_firefox_no_resubmission(self):
        self.firefox(listing(VERSION))
        self.firefox(listing(), {
            "version": VERSION, "channel": "listed", "file": {"status": "unreviewed"},
        })
        self.assertTrue(all(len(c.args) == 2 for c in self.calls.call_args_list))

    def test_firefox_invalid_upload_never_creates_version(self):
        for fields in ({"valid": False}, {"version": "0.0.1"}, {"channel": "unlisted"}, {"submitted": True}):
            with self.assertRaises(SystemExit):
                self.firefox(listing(), None, {"uuid": UPLOAD_ID}, validation(**fields))

    def test_chrome_submits_after_upload(self):
        self.chrome(published(), chrome(uploadState="SUCCEEDED", crxVersion=VERSION),
                    chrome(state="PENDING_REVIEW"))
        status, upload, submit = self.calls.call_args_list
        self.assertEqual(status.args[1], f"/v2/{NAME}:fetchStatus")
        self.assertEqual(upload.args[1:], (f"/upload/v2/{NAME}:upload", DATA, "application/zip"))
        self.assertEqual(submit.args[1:3], (f"/v2/{NAME}:publish", b"{}"))

    def test_chrome_async_upload(self):
        self.chrome(published(), chrome(uploadState="IN_PROGRESS"),
                    published(lastAsyncUploadState="IN_PROGRESS"),
                    published(lastAsyncUploadState="SUCCEEDED"), chrome(state="PENDING_REVIEW"))
        self.assertEqual(len(self.calls.call_args_list), 5)

    def test_chrome_rejects_unpublished_or_conflicting_item(self):
        for status in (chrome(), published(itemId="wrong"), published(lastAsyncUploadState="IN_PROGRESS"),
                       published(submittedItemRevisionStatus=revision("PENDING_REVIEW", "1.2.4")),
                       published(submittedItemRevisionStatus=revision("STAGED", VERSION))):
            with self.assertRaises(SystemExit):
                self.chrome(status)

    def test_chrome_no_resubmission(self):
        self.chrome(chrome(publishedItemRevisionStatus=revision("PUBLISHED", VERSION)))
        self.chrome(published(submittedItemRevisionStatus=revision("PENDING_REVIEW", VERSION)))
        self.assertTrue(all(c.args[2] is None for c in self.calls.call_args_list))

    def test_chrome_refuses_failed_or_mismatched_upload(self):
        with self.assertRaises(SystemExit):
            self.chrome(published(), chrome(uploadState="IN_PROGRESS"), published(lastAsyncUploadState="FAILED"))
        with self.assertRaises(SystemExit):
            self.chrome(published(), chrome(uploadState="SUCCEEDED", crxVersion="1.2.1"))


if __name__ == "__main__":
    unittest.main()
