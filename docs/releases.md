# Rolling Pin releases

GitHub Releases provides the x86-64 packages for Debian 13, Ubuntu 26.04 and Fedora 44.
Use the package that matches your distribution and release. For a downloaded DEB,
run `sudo apt install ./<file>.deb` with the actual filename. For an RPM, use
`sudo dnf install ./<file>.rpm`. The release manifest identifies each target,
source commit and package checksum. The SPDX SBOM describes the release source.

You can verify a downloaded package using `gh release verify-asset TAG FILE -R
OWNER/rolling-pin` or check all downloaded files against `SHA256SUMS`.

GitHub provides the tagged application source as ZIP and tar.gz downloads.
These generated downloads are outside the release manifest and `SHA256SUMS`.

## Windows x64

Download `Rolling-Pin-VERSION-x64-setup.exe` from the same release as the
Linux packages. The installer is unsigned. Verify its SHA-256 against
`SHA256SUMS` or use `gh release verify-asset` before running it.

Setup installs only for the current account in
`%LOCALAPPDATA%\Programs\Rolling Pin`. It adds one Start menu entry,
**Rolling Pin Settings**. The optional **Rolling Pin** desktop shortcut opens
the same settings window. On the final screen, **Add a shortcut to the desktop** is checked by default.

The setup wizard starts the background process immediately. To pin a file, run `rolling-pind.exe --open` from the installation
folder in Command Prompt. Setup leaves PATH unchanged. Once Rolling Pin is
running, right-click its notification area icon and choose **Pin an image…**
or **Pin from clipboard**.

Silent setup (`/S`) skips the immediate launch. Both modes register `rolling-pind.exe --background` for
the current user's next sign-in. The daemon listens for configured shortcuts
without opening a window. Disable it in Windows **Startup apps** to opt out.
Upgrades restore a missing sign-in entry. Launching Rolling Pin still starts it on demand.

Install browser extensions separately. Setup registers the native host for
Firefox. When the Chrome Web Store ID is configured in the release, it also
registers the host for Chrome and Chromium. To allow a locally loaded
extension, replace `EXTENSION_ID` with its actual ID and run in PowerShell.

```powershell
$bin = Join-Path $env:LOCALAPPDATA 'Programs\Rolling Pin'
& "$bin\rolling-pin-browser-host.exe" install --chrome-id EXTENSION_ID
```

Save any pins you want to keep, then quit Rolling Pin before upgrading or
uninstalling. Run the newer installer to update in place. To remove the app,
use **Settings → Apps → Installed apps**. Uninstall removes the application,
its shortcuts and browser registrations. Your settings and logs are kept by
default. Checking **Also permanently delete all Rolling Pin app data**
removes the two `ing.ovenl.rolling_pin` AppData folders.
Images saved elsewhere are kept. Upgrades and silent uninstalls keep your data.

### Build and verify the installer

On Linux, use the Rust toolchain and MinGW packages from the Windows job in
[the release workflow](../.github/workflows/release.yml), Python 3.11+ and
NSIS. Run `bash packaging/windows/build.sh` at the repository root. The
output is `Rolling-Pin-VERSION-x64-setup.exe` in `$CARGO_TARGET_DIR/windows`
or `target/windows` by default.

The Windows build downloads checksum-pinned libavif and dav1d sources,
builds the decoder with Meson, Ninja and CMake, and links it statically.
To reuse an existing build, set `OVENLING_AVIF_PREFIX` to the absolute
output directory of `bash packaging/windows/build-avif.sh DIRECTORY`.
Refresh `packaging/AVIF-NOTICES.txt` from the two upstream license files
when you update these libraries.

The release workflow checks the three executables' architecture, Windows
subsystems and DLL imports. It also checks the private `rolling_pin_app.dll`
entry points. Assembly verifies the installer checksum.

Run [the installation test](../packaging/windows/check-installer.ps1) manually.
It opens PNG and 10-bit AVIF files, tests system fonts and embedded AVIF
inside SVGs, checks the decoder notices, shortcuts and browser registration, verifies
that a running session blocks replacement, reinstalls the candidate over a
stale version entry and uninstalls it. Use a disposable Windows account for
this test. With the source checkout and installer available, run the following command.

```powershell
$version = '0.1.2'  # Set this to the installer version.
.\packaging\windows\check-installer.ps1 -Version $version -Installer ".\Rolling-Pin-$version-x64-setup.exe"
```

With the GNU Windows target installed for the stable rustup toolchain,
the standalone development environment provides the same build on Linux:

```sh
devenv --profile windows shell -- windows-installer
```

To exercise the desktop controls, use an unlocked test session with an
empty clipboard and no running Rolling Pin daemon. The following tests
drive the mouse and keyboard. Supply a small, opaque, landscape PNG with
different colors on the left and right, and a landscape JPEG.

```powershell
$bin = Join-Path $env:LOCALAPPDATA 'Programs\Rolling Pin'
powershell.exe -NoProfile -File .\tests\windows\pins.ps1 -Bin $bin -Image .\test.png -Jpeg .\test.jpg
powershell.exe -STA -NoProfile -File .\tests\windows\dialogs.ps1 -Bin $bin -Image .\test.png
```

The first script checks the actual topmost windows, gestures, view changes,
clipboard transfer and visibility. The second checks the file dialogs,
click-through, individual pin reactivation and a drag into a native drop target. It compares
the saved and dragged PNGs with the original pixel by pixel.

For the [mixed-DPI check](../tests/windows/monitors.ps1), extend the desktop
across two adjacent displays with different scaling settings. Use a 320×200
opaque PNG with a solid orange left half and a blue right half. Start with
default settings and no running daemon.

```powershell
powershell.exe -NoProfile -File .\tests\windows\monitors.ps1 -Bin $bin -Image .\test.png
```

The check selects each display by name, drags a single pin across the seam
in both directions and checks its DPI, physical bounds and displayed colors
before and after zoom, reset and keyboard movement. It leaves the display
configuration unchanged.

Assembly requires the installer, its digest, version and source
commit. The final publisher verifies the installer against both the release
manifest and `SHA256SUMS` before GitHub locks the release.

## Browser extensions

Each tagged release includes two unsigned extension ZIPs alongside the Linux
packages and Windows installer. Download `pin-with-rolling-pin-firefox.zip` and `pin-with-rolling-pin-chrome.zip` from GitHub
Releases. See the [browser guide](../browser-extension/README.md) for local
testing. The Firefox ZIP is an upload package. Permanent installation in
standard Firefox requires a Mozilla signature.

The release manifest and `SHA256SUMS` cover both archives. The assembly job
checks the ZIPs and excludes them from the Actions artifact used to transfer
the rest of the release. The publisher recreates them from the same commit,
verifies the original checksums and uploads them directly into the draft
before GitHub locks the release.

### Optional store updates

Both stores are **off by default**. The separate `browserUpdates.firefox`
and `browserUpdates.chrome` switches in [the release configuration](../.github/release.json)
are booleans. Keep them false until you want later tags to submit public updates.
A private GitHub repository can still publish a public browser extension.

1. Submit each first version manually in [Firefox Add-ons](https://extensionworkshop.com/documentation/publish/submitting-an-add-on/)
   and the [Chrome Web Store](https://developer.chrome.com/docs/webstore/publish).
   Fill out the store listings, including privacy details and instructions
   for testing with the desktop app. Wait for the first versions to be public.
2. For Firefox, keep the original add-on ID in
   [the identity file](../packaging/browser/identity.json). In the GitHub
   environment `firefox-addons`, set secrets `AMO_JWT_ISSUER` and
   `AMO_JWT_SECRET` from [Mozilla API credentials](https://addons.mozilla.org/en-US/developers/addon/api/key/).
   The workflow [adds a version](https://mozilla.github.io/addons-server/topics/api/addons.html#version-create)
   to the existing listing, inheriting its license. It never creates or edits a listing.
3. For Chrome, set `chromeId` in the identity file to this extension's item ID
   so the desktop host can authorize it. Enable the Chrome Web Store API and
   [link a service account to the publisher](https://developer.chrome.com/docs/webstore/service-accounts).
   Configure [GitHub OIDC federation](https://docs.github.com/en/actions/how-tos/secure-your-work/security-harden-deployments/oidc-in-google-cloud-platform)
   for the trusted repository and tagged release workflow. In the GitHub
   environment `chrome-web-store`, set variables `CWS_PUBLISHER_ID` (publisher ID),
   `CWS_WORKLOAD_IDENTITY_PROVIDER` (full provider resource name) and
   `CWS_SERVICE_ACCOUNT` (service account email). No Google key file is needed.
4. Restrict the environments to trusted release tags and consider required
   reviewers. Set the desired switch to true in a reviewed commit before
   tagging a **newer** version. The extension version follows the workspace
   version. The first manual release does not need these credentials.

Each enabled job runs only after the GitHub release succeeds. It downloads its
own ZIP from that release, verifies the digest, and submits it for review.
Approval and availability are controlled by each store. A failure leaves
the GitHub release intact. Check the affected store's dashboard before
rerunning just the failed job. Already published or pending versions are
skipped. Resolve conflicting drafts or rejected submissions manually.

## Third-party notices

After changing dependencies, refresh the shared Linux notice file with
the locked Cargo sources. The release workflow compares it with the generated
copy. Windows setup generates its own complete runtime notices at build time.

```sh
cargo fetch --locked
python3 packaging/notices.py --linux packaging/THIRD-PARTY-NOTICES.txt
```

## Linux login startup

The DEB and RPM start the user service with `graphical-session.target` in a
X11 or Wayland session. To opt out, run `systemctl --user mask ing.ovenl.rolling_pin.service`.
Use `systemctl --user unmask ing.ovenl.rolling_pin.service` to restore login startup.

## Install with Nix

The flake exposes a standalone package for NixOS and other systems running Nix.
On NixOS, you can install it in your profile or add its package output to
`environment.systemPackages`. NixOS and Home Manager modules, where available,
provide declarative service and configuration management.

For a standalone user profile, run the following command.

```sh
nix profile add github:Ovenling/Rolling-Pin/v0.1.2#rolling-pin
```

For GNOME Shell 50, `#rolling-pin-gnome` includes the companion extension.
Use `#gnome-shell-extension-rolling-pin` to install the extension separately.
See [GNOME setup](../README.md#gnome) for activation and module settings.

For a declarative setup, add the release flake as an input and use
`inputs.rolling-pin.packages.${pkgs.stdenv.hostPlatform.system}.rolling-pin` in
`environment.systemPackages` or `home.packages`. Commit your configuration's
`flake.lock` to record the exact revision and locked dependencies.

See [Install on NixOS](../README.md#install-on-nixos) for the flake input, installation steps and optional Ovenling Cachix configuration.

## Build and publish

1. Enable **Immutable releases** in the repository's GitHub settings.
   Restrict `v*` tags to trusted maintainers with a tag ruleset where available.
   The workflow uses the built-in `GITHUB_TOKEN` and checks immutability
   after publication.
2. Set the project and package versions consistently. Push a `vMAJOR.MINOR.PATCH`
   tag from a release-ready commit. The workflow verifies the tag and all draft
   assets before publication. GitHub then locks the tag and assets and creates
   a release attestation. Publish any fixes under a new version.
3. Cachix is optional. Set the Actions variable `CACHIX_CACHE` to the cache
   name to use it before the Nix flake check and build. For a private cache,
   set the Actions secret `CACHIX_READ_TOKEN` to a read-only token. Set
   `CACHIX_AUTH_TOKEN` to a write token to upload and pin the Nix
   outputs after the tag build. Cache failures do not block the release.

The Windows job passes its SHA-256 digest separately from the file.
Assembly checks the installer, native packages and Nix outputs
against the pinned commit and version, then adds the SPDX inventory, manifest
and `SHA256SUMS`. Only the publish job has `contents: write`. It checks
the checksum list against the digest from assembly, verifies the exact
file set and checks every uploaded digest before publishing. It uses
`attestations: read` to verify the published release with `gh release verify`.

The publisher retries draft lookup and attestation verification if GitHub
needs time to show them. Each check allows up to two minutes of backoff.
It never retries release creation, uploads or publication automatically.

If an upload stops, rerun the failed publish job from the same run to reuse
the original files. The publisher fills in missing assets on a matching
draft. It refuses conflicting assets, prereleases, changed tags and already
published releases. If a final check fails after publication, verify the
existing release before preparing a new version.

The GNOME Shell extension includes the MIT grant for Ovenling's code.
GNOME Shell retains its own GPL terms. See the
[GNOME extension license guidelines](https://gjs.guide/extensions/review-guidelines/review-guidelines.html).
