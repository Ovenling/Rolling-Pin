"""Submit a checked ZIP as an update to an existing public browser extension."""

import argparse
import base64
import hashlib
import hmac
from http.client import HTTPSConnection, HTTPException
import io
import json
import os
from pathlib import Path
import re
import time
from urllib.parse import quote
import uuid
from zipfile import ZipFile


AMO = "addons.mozilla.org"
CWS = "chromewebstore.googleapis.com"


def require(condition, message):
    if not condition:
        raise SystemExit(message)


def env(key):
    value = os.environ.get(key)
    require(value, f"Missing {key}")
    return value


def firefox_token():
    def encode(data):
        return base64.urlsafe_b64encode(data).rstrip(b"=")

    now = int(time.time())
    claims = {"iss": env("AMO_JWT_ISSUER"), "jti": uuid.uuid4().hex, "iat": now, "exp": now + 60}
    token = encode(b'{"alg":"HS256","typ":"JWT"}') + b"." + encode(json.dumps(claims).encode())
    signature = hmac.digest(env("AMO_JWT_SECRET").encode(), token, "sha256")
    return "JWT " + (token + b"." + encode(signature)).decode()


def request(host, path, body=None, content_type="application/json", *, missing_ok=False):
    # Use fixed origins, never follow redirects or replay an ambiguous POST.
    method = "GET" if body is None else "POST"
    auth = firefox_token() if host == AMO else "Bearer " + env("CWS_ACCESS_TOKEN")
    headers = {"Authorization": auth, "Content-Type": content_type, "Accept": "application/json"}
    connection = HTTPSConnection(host, timeout=45)
    try:
        connection.request(method, path, body=body, headers=headers)
        response = connection.getresponse()
        if missing_ok and response.status == 404:
            return None
        require(200 <= response.status < 300,
                f"{host} {method} returned HTTP {response.status}. Check the store dashboard.")
        return json.loads(response.read())
    except (OSError, HTTPException, ValueError):
        raise SystemExit(f"{host} {method} failed. Check the store dashboard before retrying.") from None
    finally:
        connection.close()


def version_key(value):
    require(re.fullmatch(r"[0-9]+(?:\.[0-9]+){0,3}", value), "Unexpected store version")
    parts = tuple(map(int, value.split(".")))
    return parts + (0,) * (4 - len(parts))


def firefox(guid, version, data):
    addon = "/api/v5/addons/addon/" + quote(guid, safe="") + "/"
    listing = request(AMO, addon)
    current = listing.get("current_version") or {}
    require(listing["guid"] == guid and listing["status"] == "public" and current.get("version"),
            "Firefox needs an existing, approved public listing. Submit the first version manually.")
    versions = addon + "versions/"
    if current["version"] == version:
        return "Firefox already published this version."
    require(version_key(current["version"]) < version_key(version), "Firefox has a newer version.")
    existing = request(AMO, versions + version + "/", missing_ok=True)
    if existing is not None:
        require(existing["version"] == version and existing["channel"] == "listed"
                and not existing.get("is_disabled") and existing["file"]["status"] in ("public", "unreviewed"),
                "Conflicting Firefox submission. Check the developer dashboard.")
        return "Firefox already received this version."

    boundary = uuid.uuid4().hex
    body = (
        f'--{boundary}\r\nContent-Disposition: form-data; name="channel"\r\n\r\nlisted\r\n'
        f'--{boundary}\r\nContent-Disposition: form-data; name="upload"; filename="extension.zip"\r\n'
        'Content-Type: application/zip\r\n\r\n'
    ).encode() + data + f"\r\n--{boundary}--\r\n".encode()
    upload = request(AMO, "/api/v5/addons/upload/", body, f"multipart/form-data; boundary={boundary}")
    upload_id = upload["uuid"]
    require(re.fullmatch(r"[a-fA-F0-9-]{32,36}", upload_id), "Invalid Firefox upload ID")
    # Without addon=, full_check validates a new listing instead of an update.
    path = f"/api/v5/addons/upload/{upload_id}/?full_check=true&addon={int(listing['id'])}"
    for _ in range(60):
        status = request(AMO, path)
        if status.get("processed") is True:
            break
        time.sleep(5)
    else:
        raise SystemExit("Firefox validation timed out.")
    require(status["uuid"] == upload_id and status["channel"] == "listed"
            and status["valid"] is True and status["submitted"] is False and status["version"] == version,
            "Firefox upload failed validation or does not match the release.")
    # Only create a version. Never PUT the add-on or replace listing metadata.
    result = request(AMO, versions, json.dumps({"upload": upload_id}).encode())
    require(result["version"] == version and result["channel"] == "listed",
            "Unexpected Firefox submission response.")
    return "Firefox update submitted."


def chrome(item, version, data):
    publisher = env("CWS_PUBLISHER_ID")
    require(re.fullmatch(r"[A-Za-z0-9_-]+", publisher), "Invalid Chrome publisher ID")
    name = f"publishers/{publisher}/items/{item}"
    path = "/v2/" + name

    def call(suffix, body=None, *, upload=False):
        url = ("/upload" if upload else "") + path + ":" + suffix
        result = request(CWS, url, body, "application/zip" if upload else "application/json")
        require(result["itemId"] == item and result["name"] == name, "Unexpected Chrome item.")
        return result

    def versions(revision):
        return {channel["crxVersion"] for channel in revision.get("distributionChannels", [])}

    status = call("fetchStatus")
    published = status.get("publishedItemRevisionStatus") or {}
    current = versions(published)
    require(published.get("state") == "PUBLISHED" and current,
            "Chrome needs an existing published item. Submit the first version manually.")
    if version in current:
        return "Chrome already published this version."
    require(all(version_key(old) < version_key(version) for old in current), "Chrome has a newer version.")
    submitted = status.get("submittedItemRevisionStatus") or {}
    if submitted.get("state") == "PENDING_REVIEW" and version in versions(submitted):
        return "Chrome already received this version."
    require(not submitted or (submitted.get("state") in ("REJECTED", "CANCELLED")
                              and version not in versions(submitted)),
            "Another Chrome submission needs attention. Check the developer dashboard.")
    require(status.get("lastAsyncUploadState") != "IN_PROGRESS", "Another Chrome upload is in progress.")
    upload = call("upload", data, upload=True)
    state = upload["uploadState"]
    if state == "IN_PROGRESS":
        for _ in range(60):
            time.sleep(5)
            state = call("fetchStatus").get("lastAsyncUploadState")
            if state != "IN_PROGRESS":
                break
    else:
        require(upload.get("crxVersion") == version, "Unexpected Chrome upload version.")
    require(state == "SUCCEEDED", "Chrome upload failed or timed out. No submission made.")
    result = call("publish", b"{}")
    require(result["state"] in ("PENDING_REVIEW", "PUBLISHED"), "Unexpected Chrome submission status.")
    return "Chrome update submitted."


def submit(browser, folder):
    config = json.loads(Path(".github/release.json").read_text())
    require(config["browserUpdates"][browser] is True, f"{browser} updates are disabled.")
    version = env("VERSION")
    require(env("GITHUB_EVENT_NAME") == "push" and env("GITHUB_REF") == f"refs/tags/v{version}"
            and re.fullmatch(r"\d+\.\d+\.\d+", version), "Expected the release tag.")
    identity = json.loads(Path("packaging/browser/identity.json").read_text())
    archive, = folder.glob(f"*-{browser}.zip")
    require(archive.is_file() and not archive.is_symlink(), "Missing browser archive.")
    data = archive.read_bytes()
    require(hashlib.sha256(data).hexdigest() == env("ZIP_SHA256"), "Browser archive checksum mismatch.")
    with ZipFile(io.BytesIO(data)) as package:
        manifest = json.loads(package.read("manifest.json"))
    require(manifest["version"] == version and manifest["manifest_version"] == 3,
            "Browser archive does not match the release.")
    if browser == "firefox":
        guid = identity["firefoxId"]
        require(manifest["browser_specific_settings"]["gecko"]["id"] == guid,
                "Firefox add-on ID mismatch.")
        return firefox(guid, version, data)
    item = identity["chromeId"]
    require(re.fullmatch(r"[a-p]{32}", item or "") and manifest["background"].get("service_worker"),
            "Configure the Chrome Web Store item ID and supply the Chrome archive.")
    return chrome(item, version, data)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("browser", choices=("firefox", "chrome"))
    parser.add_argument("folder", type=Path)
    args = parser.parse_args()
    print(submit(args.browser, args.folder))
