# Pin with Rolling Pin

In Firefox 140 or newer or Google Chrome on Linux or Windows, right-click an
image and choose **Pin image with Rolling Pin**. The extension shows the result
on the page when the browser allows it.

The extension first reads the image in the clicked frame. When the browser
allows it, this works with signed-in pages and with `blob:` and `data:`
images. It sends the original bytes in chunks to the local host without
copying cookies or changing the clipboard. If only the displayed pixels
are readable, it sends a PNG snapshot. That fallback loses animation and
file metadata. If neither method is available, the app tries the original
HTTP(S) URL without browser credentials. Some cross-site and restricted
images therefore remain inaccessible. The transfer limit is 64 MiB.

Rolling Pin applies the same image format and size checks as the CLI.
Update both the extension and the native host together. For direct transfers
the host accepts `{"type":"pin-image-bytes","size":123}`, requests each
384 KiB chunk by byte offset, and receives a base64 JSON string. The last
chunk may be shorter. Only a complete file is passed to the CLI.

## Build the browser packages

Run either command from the project root. Both create unpacked Firefox and
Chrome extensions and two unsigned ZIPs from the same JavaScript and icons.

```sh
devenv shell -- python3 browser-extension/build.py --out result-browser
nix build .#browser-extensions
```

The Python build writes to `result-browser/`. Nix writes to
`result/share/rolling-pin/browser-extensions/`.

| Browser | Load for development | Store upload |
| --- | --- | --- |
| Firefox | In `about:debugging`, choose **This Firefox → Load Temporary Add-on** and select `firefox/manifest.json`. | `pin-with-rolling-pin-firefox.zip` |
| Chrome | Enable developer mode at `chrome://extensions`, choose **Load unpacked** and select `chrome/`. | `pin-with-rolling-pin-chrome.zip` |

A temporary Firefox add-on disappears on restart. A permanent install in
standard Firefox requires a Mozilla-signed XPI. To build just the unsigned
Firefox package, use `nix build .#firefox-extension`. The XPI and unpacked
extension are in `result/share/rolling-pin/firefox/`.

## Connect the browser to Rolling Pin

Install the extension separately in each browser.

### Windows

Keep `rolling-pin-browser-host.exe`, `rolling-pin.exe` and `rolling-pind.exe`
in the same directory. The Windows installer registers Firefox for the current user.
For a manual installation, open PowerShell in that directory and run

```powershell
.\rolling-pin-browser-host.exe install
```

To connect Google Chrome and Chromium as well, replace `ID` with the
32-letter ID shown in `chrome://extensions`.

```powershell
.\rolling-pin-browser-host.exe install --chrome-id ID
```

The host writes manifests under `%LOCALAPPDATA%\ing.ovenl.rolling_pin\NativeMessagingHosts`
and registers them under `HKEY_CURRENT_USER`. Firefox allows only
`rolling_pin@ovenl.ing`. Chrome and Chromium share one allowed extension ID.
Run the command again with a new ID if your unpacked extension moves.
Registration requires no administrator privileges.

To remove manual registrations, run `.\rolling-pin-browser-host.exe uninstall`
from the same directory. Do this before moving a manual installation. Setup
refuses to replace registrations belonging to another installation.

### Linux

Install `rolling-pin`, `rolling-pind` and `rolling-pin-browser-host` together.
The Nix and native packages include all three.

For Firefox, the DEB and RPM packages register the system-wide host.
For a per-user install, run `rolling-pin-browser-host install`. This writes
the Firefox registration under `~/.mozilla/native-messaging-hosts/`.

To register Google Chrome as well, copy the extension's 32-letter ID from
`chrome://extensions` and replace `ID` below.

```sh
rolling-pin-browser-host install --chrome-id ID
```

The Chrome manifest under `~/.config/google-chrome/NativeMessagingHosts/`
allows only that extension. For a custom Chrome user data directory, place
the manifest under its `NativeMessagingHosts/` directory. Repeat registration
after moving the binaries or upgrading a Nix profile. Use
`rolling-pin-browser-host uninstall` to remove manual registrations.

### NixOS and Home Manager

With Rolling Pin enabled, `services.rolling-pin.browser.enable = true;` in
the NixOS module connects Firefox configured through `programs.firefox`.
Use the per-user command for Chrome or manage both browsers with Home Manager.

In Home Manager, enable `services.rolling-pin.browser.enable`. For an unpacked
or pre-release Chrome build, set `services.rolling-pin.browser.chromeExtensionId`
to the ID from `chrome://extensions`. Home Manager maintains the host paths
across upgrades. Choose one registration method for each per-user manifest.

Firefox uses the ID from the [browser identity file](../packaging/browser/identity.json).
Set `chromeId` there to the Chrome Web Store item ID before packaging the desktop
app for the store build. With no configured Chrome ID or override, setup
registers only Firefox.

## Troubleshooting

If the browser cannot find the host, check the registration method and the
extension's exact ID. Restart the browser if its package or wrapper changed.
If a download fails, try a directly accessible image URL. On Linux and
Windows, the native host uses rustls with bundled WebPKI roots. HTTPS
sites that require a private certificate authority may fail to load even
when the browser trusts them.

If Rolling Pin cannot confirm creation, check `rolling-pin status` before retrying.
On Linux, the daemon needs an X11 or Wayland session.

The extension uses temporary tab access to read the selected image and show
the result. Only the URL fallback sends a web address to the local host.

## Verification

```sh
devenv shell -- dev-test-browser
devenv shell -- cargo build --workspace --locked --offline
devenv shell -- python3 tests/browser_host.py
nix build --no-link .#checks.x86_64-linux.browser
nix build --no-link .#checks.x86_64-linux.firefox-extension
```
