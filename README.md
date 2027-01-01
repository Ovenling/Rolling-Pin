# Rolling Pin

> [!NOTE]
> This project is made with AI.

> [!WARNING]
> This project is still in early development. Bugs, incomplete features, and
> breaking changes are likely before 1.0.

[Release downloads](docs/releases.md) · [Windows](#windows-11-x64) · [NixOS](#install-on-nixos)

Independent floating image pins for Windows, X11 and Wayland, extracted from Cookie Cutter.
Rolling Pin has no screenshot capture,
annotation editor, Pantry integration, or dependency on the Cookie Cutter checkout.

![A landscape image pinned above a file manager window with Rolling Pin](docs/images/screenshot.webp)

Pins are ephemeral. They last until closed, the daemon exits, or the desktop
session ends.

## Image formats

Windows and Linux use the same built-in image decoders. Rolling Pin recognizes
files and piped input by their contents. Supported formats are PNG, JPEG,
JPEG XL, AVIF, WebP, GIF, BMP, TIFF, ICO, PNM (PBM, PGM, PPM, PAM), TGA,
QOI and SVG.
Copy, Save and drag-out use PNG.

AVIF preserves transparency, including in 10-bit images. JPEG XL supports
bare codestreams and containers and converts RGB and grayscale profiles to
8-bit sRGB. Animated images open as stills. For animated JPEG XL, Rolling Pin
displays the first complete frame.

Rolling Pin rasterizes SVGs on import using installed fonts. It supports inline
SVG viewports and embedded PNG, JPEG, GIF, WebP and AVIF images. Linked files,
network resources and SVG images inside data URIs are ignored. The SVG source
and its combined embedded data are each limited to 8 MiB. Up to 128 embedded
images share a 16-megapixel budget, subject to the configured image limits.
A document with no supported content is rejected.

## Windows 11 x64

Install [the per-user Windows package](docs/releases.md#windows-x64).
**Rolling Pin Settings** is the only Start menu entry. The optional
**Rolling Pin** desktop shortcut also opens settings. On the final screen, **Add a shortcut to the desktop** is checked by default. The setup wizard starts Rolling Pin in the background immediately and registers it for future sign-ins.

Right-click its notification area icon and choose **Pin an image…** or
**Pin from clipboard**. You can also use the PowerShell commands below. A pin stays above other windows. Drag it to move it,
scroll to adjust opacity, and hold Ctrl while scrolling to resize it.
Right-click for the full menu. The notification area icon lets you add
another pin, show or hide pins, restore interaction, close all pins or quit.

The [CLI](#commands) accepts files, piped image bytes and the clipboard.
The installer leaves PATH unchanged. For example, in PowerShell:

```powershell
$pin = Join-Path $env:LOCALAPPDATA 'Programs\Rolling Pin\rolling-pin.exe'
& $pin "$env:USERPROFILE\Pictures\photo.jpg" --width 640
& $pin --clipboard
& $pin status --json
& $pin quit
```

Setup registers `rolling-pind.exe --background` for this user's sign-in.
You can disable it in Windows **Startup apps**. Pinning an image still
starts the daemon if it has stopped. Use
`status --json` to see display names and pin geometry. Windows uses
per-monitor-aware desktop pixel coordinates and defaults to the primary
display. Drag a file onto a pin to open another image. Ctrl-drag exports
the original as a temporary PNG. Closing the pin removes the temporary file.

Pins and Settings use wgpu with Direct3D 12 on supported hardware.
Pins share a device and keep the decoded originals for export and CPU fallback.
Moving an unclipped pin reuses the existing window contents. Click-through
temporarily uses a Windows layered window. Restoring interaction tries to
resume acceleration if the pin was accelerated before.
Each entry in `status --json` under `views` reports `renderer` as `dx12` or `cpu`.

For diagnostics, set `ROLLING_PIN_RENDERER=cpu` before starting the daemon
or Settings to disable acceleration. Setting it to `dx12` also permits the
Microsoft software adapter for testing. Both modes retain CPU fallback.
Restart an existing daemon for environment changes to apply. Save any pins
you need before quitting.

With a pin focused, use **F** to flip, **R** or **Shift+R** to rotate, **C**
to crop, **Ctrl+C** to copy, and **Ctrl+S** to save a new PNG. Escape
cancels a crop or dismisses a menu. Otherwise it closes the focused pin.
Copy and Save always use the original pixels. Clipboard input supports
PNG, JPEG, AVIF and Windows DIB images. Copy provides both PNG and DIB V5.

See [browser setup](browser-extension/README.md) for Firefox and Chrome.

Configure pin behavior and limits in
`%APPDATA%\ing.ovenl.rolling_pin\config.toml`. Use `schema_version = 1`
and the same `[pin]` and `[limits]` keys as on Linux. The Windows Save As
dialog chooses the destination instead of the Linux `[save]` template.
`reload` rejects a limit that would invalidate an open pin. The per-session
control socket lives under `%LOCALAPPDATA%\ing.ovenl.rolling_pin`.

## Shared application library

The CLI, daemon (including Settings), and browser host are separate launchers
for one private library. Build the complete workspace or `cargo build -p rolling-pin-app`
before running them. Keep the launchers and their matching library together.
Cargo places them side by side. Windows installs `rolling_pin_app.dll` next
to the executables. Linux packages place `librolling_pin_app.so` in the
`lib` directory alongside `bin`. CLI and browser commands do not initialize graphics.

## Linux

On Wayland and composited X11, Rolling Pin prefers direct Vulkan presentation
for pin buffers of at least 1 MiB (262,144 pixels). The first eligible repaint
starts device initialization in the background. CPU painting continues until
a hardware adapter is ready. Small pins stay on the CPU in automatic mode.

Pins share a device and cache one immutable upload per accelerated pin.
A fragment shader samples the original in premultiplied color space, applies
opacity and paints the border directly into a Vulkan swapchain image. The
driver presents it on the existing Wayland subsurface or X11 window without
an application-side pixel readback. X11 drivers exposing only opaque
swapchains use this path for fully opaque pins at full opacity.

When the surface cannot present directly, or a crop guide or restore handle
is visible, scaled images can still use Vulkan compute with readback into
the native buffer. Unscaled, untransformed images use a CPU conversion in
this case. Missing drivers, unsupported sizes, insufficient memory or device
failure fall back to CPU painting. The image budget charges uploads, sampling
tables, three pixel buffers per active swapchain and temporary readback storage
when used. Driver overhead is separate. Copy and save use the decoded original.

Set `ROLLING_PIN_RENDERER=cpu` before launching the daemon to disable Vulkan.
Use `ROLLING_PIN_RENDERER=readback` to disable direct presentation while
keeping automatic Vulkan compute available.
For diagnostics, `ROLLING_PIN_RENDERER=vulkan` initializes synchronously on
the first eligible paint, includes small images, permits software Vulkan, and logs
the adapter and presentation path to stderr. CPU fallback remains
available in this mode. Restart the daemon for environment changes to apply.

On X11 the daemon uses RandR monitor geometry, one native window per pin,
and a separate window for the context menu. X Shape keeps transparent areas
clickable through to the windows below. With a compositing manager pins also
support partial transparency. The X11 clipboard and Ctrl-drag use native
selections and XDND. No compositor plugin, extension or elevated access is
required. The application prefers native Wayland when both displays are set.

The Wayland backend uses the original shared output roots,
pin-sized image buffers, multi-monitor dragging, transparent input regions,
default cursor, bounded image memory, clipboard ownership, and image/file dragging.

On the shared-memory path each visible pin slice normally retains one presentation buffer. A second
buffer is allocated when a repaint overlaps compositor use and released
once painting settles and the compositor lets go. Admission checks still
allow for both buffers. Opening a menu or changing focus reuses the existing
pin pixels. Unrotated 8-bit RGB and grayscale imports expand directly in
the final RGBA allocation.

Enlarged pins cache their complete image while its buffer dimensions fit within
the output's larger pixel axis. Moving across an edge updates a compositor crop
without resampling pixels. Larger presentations retain output-clipped rendering
because Wayland does not advertise the compositor's maximum texture size.

Run `devenv shell -- bash tests/native/pin_x11.sh target/debug` after building
the binaries and the `test-logind` example to check two X11 monitors,
clipboard round trips, movement, click-through, individual restoration,
visibility and lock/suspend handling on a private display and test bus.

### Build and try

Use the pinned standalone development environment:

```sh
devenv shell -- cargo build --workspace --locked
devenv shell -- target/debug/rolling-pin /path/to/image.png
cat /path/to/image.png | devenv shell -- target/debug/rolling-pin
devenv shell -- target/debug/rolling-pin status
devenv shell -- target/debug/rolling-pin quit
```

The first image command starts the sibling `rolling-pind` automatically. Run
`devenv shell -- target/debug/rolling-pind` to keep the daemon in the foreground.
The daemon requires a working logind display session and either a compositor
with layer-shell or the optional native GNOME build and companion extension.

Native qualification covers Sway, Niri, KDE Plasma/KWin, MangoWC, LabWC,
and Wayfire with the default package. GNOME Shell 50 uses the separate
`rolling-pin-gnome` package and our
`ing.ovenl.rolling_pin` Shell extension. Its windows use native Wayland.
The default Nix package excludes the GNOME backend and extension; only the GNOME
variant carries their additional size. That variant still uses layer-shell
when the compositor provides it.

The Nix binaries depend on `/nix/store`. On systems without Nix, use a
[native package](#debian-ubuntu-and-fedora-packages). These packages support the same
[image formats](#image-formats) and require a suitable compositor and logind.

`nix build` builds the independent package; its entry points are
`result/bin/rolling-pin` and `result/bin/rolling-pind`. The package includes
the `ing.ovenl.rolling_pin` icon in 16-, 32-, and 512-pixel sizes under `share/icons/hicolor`
and an optional user service under `lib/systemd/user/ing.ovenl.rolling_pin.service`.
Building does not install or activate that service.

## Debian, Ubuntu and Fedora packages

Follow the [package installation instructions](docs/releases.md) for your distribution.
The package starts `ing.ovenl.rolling_pin.service` with the systemd user
`graphical-session.target` on X11 and Wayland. No image opens at login.
Run `rolling-pin picture.png` to start the daemon on demand if it has stopped.
To opt out of login startup, run `systemctl --user mask ing.ovenl.rolling_pin.service`.

Each native package includes the layer-shell and GNOME backends. The included
GNOME Shell 50 extension needs [manual enablement](#gnome). Install the
[browser extension](browser-extension/README.md) separately. Firefox can use
the system-wide native messaging host. Google Chrome requires per-user
registration with the extension ID.

## Firefox and Chrome

Right-click an image and choose **Pin image with Rolling Pin** to open it as a
desktop pin. The add-on shows the result on the page. It uses the same image
formats, placement, and limits as the CLI. See [browser setup and troubleshooting](browser-extension/README.md).

## Install on NixOS

These steps assume an existing NixOS flake. While the repository is private,
Nix needs GitHub read access to `Ovenling/Rolling-Pin` even when using Cachix.

**Without Cachix**, go straight to the installation steps below. Nix uses
your configured caches and builds any missing packages locally.

**With Cachix**, [enable the Ovenling cache](#enable-cachix-on-nixos) first.
Then follow the same steps. On x86-64 Linux, Nix can download a matching
build. Keep the app’s pinned inputs to maximize cache hits.

Add this input at the top level of your system’s `flake.nix`.

```nix
inputs.rolling-pin.url = "github:Ovenling/Rolling-Pin/v0.1.2";
```

Bind the inputs in your existing `outputs` function with
`outputs = inputs@{ nixpkgs, ... }: ...`. Add the following entries to
your host’s `nixpkgs.lib.nixosSystem` module list, keeping your other modules.

```nix
modules = [
  ./configuration.nix
  inputs.rolling-pin.nixosModules.default
  { services.rolling-pin.enable = true; }
];
```

From the flake directory, replace `HOST` with the name under
`nixosConfigurations` and apply the configuration.

```sh
sudo nixos-rebuild switch --flake .#HOST
```

Keep the updated `flake.lock`. Run `rolling-pin image.png` with a local image.

### Enable Cachix on NixOS

This optional step trusts Ovenling’s signing key system-wide. Do it once
for all Ovenling apps. Add these settings inside `configuration.nix`,
appending to existing lists if present. The cache is public and needs no token.

```nix
nix.settings.substituters = [ "https://ovenling.cachix.org" ];
nix.settings.trusted-public-keys = [
  "ovenling.cachix.org-1:vqCffyVwImYT90BabnmfjphNsqCeiFj7KHYtrf/by10="
];
```

Before adding the app, rebuild with your host name and check that both
the URL and the signing key appear in the output.

```sh
sudo nixos-rebuild switch --flake .#HOST
grep -F ovenling.cachix.org /etc/nix/nix.conf
```

## NixOS and Home Manager

The flake exports the package, app, NixOS module and Home Manager module
under both `default` and `rolling-pin`. For example, `nix run . -- image.png`
and `nix run .#rolling-pin -- image.png` launch the same client.
Import the appropriate module and enable
`services.rolling-pin`; it installs the package, declares the systemd **user**
service, and generates the configuration. No separate package, service, or TOML
file declaration is needed.

For Home Manager, with Rolling Pin available as `inputs.rolling-pin`:

```nix
{
  imports = [ inputs.rolling-pin.homeManagerModules.default ];

  services.rolling-pin = {
    enable = true;
    settings = {
      globalShortcuts = {
        pinClipboard = [ "Ctrl+Alt+F8" ];
        toggleVisibility = [ "Ctrl+Alt+F9" ];
        restoreInteraction = [ "Ctrl+Alt+F10" ];
      };
      pin.minimum_opacity = 0.05;
      pin.maximum_count = 30;
      limits.maximum_image_memory_mib = 512;
    };
  };
}
```

For NixOS, import `inputs.rolling-pin.nixosModules.default` instead; the
`services.rolling-pin` service and settings options are identical. The service
still runs as each graphical-session user, rather than as a system daemon. Normally choose one
module for service ownership; Home Manager can override NixOS configuration
through the existing XDG layer order when both are used.

The module maps `settings.globalShortcuts` to `[global_shortcuts]` and converts
its action names to snake case. The other settings use the TOML names from
[config.example.toml](examples/config.example.toml).
Options are typed, unknown settings are rejected, and the module adds
`schema_version = 1`. Unset settings inherit lower layers and application defaults.
Home Manager writes `$XDG_CONFIG_HOME/ing.ovenl.rolling_pin/config.nix.toml`; NixOS writes
`/etc/xdg/ing.ovenl.rolling_pin/config.nix.toml`. An existing `config.toml` in the same
directory takes precedence. When migrating a manual Nix declaration, remove its
`xdg.configFile."ing.ovenl.rolling_pin/config.nix.toml"`, service and package entries.

`autostart` defaults to `true` and starts the service with
`graphical-session.target`. The compositor must import `WAYLAND_DISPLAY` and
`XDG_RUNTIME_DIR` into the systemd user manager. Set `autostart = false` for
on-demand startup, or set `package` to override the flake's package. Generated
settings are registered as service reload triggers; configuration reload keeps
existing pins alive. Home Manager embedded in NixOS also watches the generated
system settings when both modules are enabled. With separately managed Home
Manager and NixOS configurations, run `rolling-pin reload` after changing an
inherited system layer.

### Compositor layer rules

Home Manager can append opt-in layer rules to existing compositor configuration.
Both switches default to `false`; they add rules only while
`services.rolling-pin.enable = true`. These switches are Home Manager only.

For Hyprland, use a Home Manager version with Lua configuration support and
an enabled Hyprland module:

```nix
wayland.windowManager.hyprland = {
  enable = true;
  configType = "lua";
};
services.rolling-pin.hyprland.enable = true;
```

This disables layer animation for exactly `ing.ovenl.rolling_pin.pin` and
`ing.ovenl.rolling_pin.pin_menu`. Home Manager's older release module without `configType`
cannot enable this integration; update Home Manager or use the manual Lua rules
below.

For Mango, import Mango's Home Manager module first (for example,
`inputs.mango.hmModules.mango`), then enable both options:

```nix
wayland.windowManager.mango.enable = true;
services.rolling-pin.mango.enable = true;
```

This disables animation, blur and shadows for those same two namespaces. Existing
`extraConfig` is preserved. These switches do not configure key bindings or
session environment; the service's graphical session environment requirements still apply.

## GNOME

Build `nix build .#rolling-pin-gnome` for the daemon and companion extension.
The extension is also exported separately as `gnome-shell-extension-rolling-pin`.
It targets GNOME Shell **50**; other Shell versions need separate qualification.

With either Nix module, select the GNOME package:

```nix
services.rolling-pin.package =
  inputs.rolling-pin.packages.${pkgs.stdenv.hostPlatform.system}.rolling-pin-gnome;
```

After installing the selected package, log out and back in so GNOME discovers
the extension, then enable it:

```sh
gnome-extensions enable ing.ovenl.rolling_pin
systemctl --user restart ing.ovenl.rolling_pin.service # When using the module's service
```

Building a package alone does not install or enable the extension. A manual
development build uses `devenv shell -- cargo build --workspace --features
rolling-pin/gnome --locked --offline`; install the companion extension from
`gnome/extension` into GNOME's extension directory before using that build.

The extension supplies placement and window stacking while Rolling Pin retains
its shared roots, image subsurfaces, rendering and controls. It keeps pins hidden
through GNOME's lock mode. Disabling or losing the extension hides its windows
and stops the GNOME daemon; re-enable it and restart the daemon to create new
pins. Pins remain ephemeral.

## Commands

On Windows, use the PowerShell invocation [above](#windows-11-x64).

```sh
rolling-pin image.png
rolling-pin image.png --output DP-1
rolling-pin image.png --width 640 --x 100 --y 80
rolling-pin image.png --width 640 --height 480
rolling-pin image.png --json
cat image.jxl | rolling-pin
rolling-pin --clipboard
rolling-pin --clipboard --output DP-1 --width 640 --json
rolling-pin status --json
rolling-pin close PIN_ID
rolling-pin close-all
rolling-pin pins interactive
rolling-pin hide
rolling-pin show
rolling-pin reload
rolling-pin config check --file examples/config.example.toml --print
rolling-pin quit
```

Pinning prints only the pin ID followed by a newline, after the first compositor
frame. Use `--json` for a structured result such as `{"pin_id":"…"}`. Control
commands also use readable text by default and JSON only with `--json`. The
configuration checker retains its separate `--file` option for a TOML file.
Without `--output`, an image starts centered on the
first discovered output. Small images keep their native size; larger images fit
within 80% of that output. Invalid input, limits, presentation failures and invalid
configuration produce a nonzero exit status.

Use `--width WIDTH` or `--height HEIGHT` to set the initial displayed size in
logical pixels. The other dimension follows the image's aspect ratio. With both
options, the image fits inside that bounding box, preserving its aspect ratio.
Explicit dimensions can enlarge an image and replace the automatic 80% fit.

`--x X` and `--y Y` set the top-left position in global desktop logical pixels;
negative and fractional coordinates are accepted. Each omitted coordinate stays
centered on the selected output. Explicit positions can span monitors and use
the usual desktop reachability limits, so a pin cannot be placed completely
beyond the desktop's outer bounds. A position wholly inside a gap between
monitors moves to the nearest output. Dimensions must be positive and all geometry
must be finite. These options also work with piped input and clipboard imports.

On Linux, `--clipboard` imports one image from the current desktop clipboard. It prefers a
supported original encoding, including when a browser provides the image through
a source URL. URL recovery makes a separate request without browser cookies.
If the original is unavailable or unsupported, Rolling Pin uses the offered PNG.
Bind the command to a compositor shortcut to pin a copied image. The Nix package
includes the required helpers. On other installations, use GNU coreutils and, on Wayland, `wl-clipboard`. Rolling Pin downloads images directly and verifies HTTPS
certificates using the bundled WebPKI roots.

The Linux control socket is `$XDG_RUNTIME_DIR/ing.ovenl.rolling_pin/control.sock`. The directory
is private (`0700`), the socket is `0600`, and a file lock prevents duplicate
daemons. Piped input uses a private temporary file, removed after acknowledgement
or failure. Automatic startup diagnostics go to the private `daemon.log` beside
the socket. Rolling Pin and Cookie Cutter use independent namespaces and state.

Capture applications can exclude pins through a persistent control socket.
Send `{"command":"capture-hold"}` followed by a newline to the running daemon.
The normal response returns `ok: true` with `result.hidden: true` only after the
compositor confirms unmapping. Keep that connection open until screenshot frames
have been read; closing it releases the hold, including after cancellation or a
client crash. The socket protocol supports up to 16 simultaneous holds. It has
no short-lived CLI command and does not start a daemon on behalf of a capturer.

Holds compose with manual Hide/Show and lock/sleep visibility. New imports are
rejected while any hold exists. `show` removes the manual hide request and reports
the effective visibility, so it can still report hidden pins during a hold.
A failed or timed-out compositor acknowledgement never grants a capture hold.

## Pin controls

| Gesture | Action |
| --- | --- |
| Left-drag | Move across monitors |
| Wheel | Adjust opacity |
| Ctrl+wheel | Resize around the pointer |
| 0 | Reset opacity |
| Ctrl+0 | Reset size |
| Arrow keys | Move the focused pin by 1 logical pixel |
| Shift+arrow keys | Move the focused pin by 10 logical pixels |
| Escape | Cancel crop selection or close the menu |
| Right-click | Grouped Copy/Save, view, opacity and pin controls |
| Ctrl+left-drag | Offer the image as PNG or a temporary file URI |

The full menu appears even for a tiny pin. Copy and Save use the original image,
without presentation opacity, zoom, or borders. Transparent areas pass input
through. **Click through** lets you work underneath the image. Click the turquoise
lock at the top right of the visible image to restore just that pin, or run
`rolling-pin pins interactive` to restore all pins. The lock is never copied or saved.

On both platforms the pin context menu follows the system theme and uses the
same controls as Ovenling settings. The tray menu stays native. Select **Size**
or **Opacity** for decrease, increase and reset actions. Click decrease or
increase repeatedly without reopening the submenu. Reset closes the menu.

On Wayland the submenu replaces the list in place to fit near screen edges.
Choose **Back** or press Left or Escape to return. On Windows submenus open
beside the main menu.
Use Up and Down to navigate, Right to open a submenu and Enter to choose.
Escape in the main menu dismisses it.

**Increase size** and **Decrease size** resize around the pin's center by one
configured zoom step, using the same scale limits as Ctrl+wheel. The default
step multiplies or divides the size by 1.1.
**Flip horizontal** mirrors the displayed image. **Rotate clockwise** and
**Rotate counterclockwise** turn the current view 90 degrees about its center,
including flipped or cropped views. **Crop view** lets you left-drag a rectangle; release
to keep that area at its desktop position. An amber outline shows crop mode,
and excluded areas darken during selection. Escape or right-click cancels;
selections smaller than 2 logical pixels on either axis are ignored. **Reset view**
restores the full, unflipped, unrotated image around the current center, preserving
zoom. These controls change only the displayed view: Copy, Save and drag-out
always use the original image. No additional full-size image copy is retained.

Keyboard controls apply while the pin has focus; arrow nudges are per keypress. Selecting another application,
hiding pins or changing the output layout cancels an unfinished crop. The menu
fits the selected output, including outputs with a short logical height.

Reset size restores the initial size, including any `--width`/`--height` choice,
around its current center. Unchanged zoom and reset actions skip image repainting. Large
resizes use up to four CPU threads writing disjoint rows of the existing buffer;
frame pacing combines pending redraws, and shutdown/visibility changes can cancel
the work before publication.

For manual Hyprland setup, the equivalent Lua layer rules preserve immediate
mapping and unmapping for pins and their menu:

```lua
hl.layer_rule({
  name = "ing.ovenl.rolling_pin.pin_no_animation",
  match = { namespace = "^ing[.]ovenl[.]rolling_pin[.]pin$" },
  no_anim = true,
})
hl.layer_rule({
  name = "ing.ovenl.rolling_pin.pin_menu_no_animation",
  match = { namespace = "^ing[.]ovenl[.]rolling_pin[.]pin_menu$" },
  no_anim = true,
})
```

Pins hide on session lock/suspend and restore after unlock/resume. New imports
and destination publication are blocked while inactive. The daemon exits if its
lifecycle monitor fails. SIGTERM/SIGINT stop it; SIGHUP reloads configuration.

MangoWC 0.16.2 is qualified with these rules to keep its pin layers free of
animations and effects while other desktop animations remain enabled:

```ini
layerrule=noanim:1,noblur:1,noshadow:1,layer_name:^ing[.]ovenl[.]rolling_pin[.]pin$
layerrule=noanim:1,noblur:1,noshadow:1,layer_name:^ing[.]ovenl[.]rolling_pin[.]pin_menu$
```

## Global shortcuts

Open **Rolling Pin Settings** or run `rolling-pin settings`. Right-click the tray icon for
**Settings**, **About Rolling Pin** or **Quit Rolling Pin**. Linux requires a
StatusNotifierItem host with menu support. Left-click to pin from the clipboard
on Linux or choose an image on Windows. Click the icon at the right of a row to
pin the clipboard image, toggle visibility or restore interaction immediately.
These actions work even on desktops without global shortcut support.

All three shortcuts start unbound. Click a
binding or **Unbound**, choose **Record shortcut** and press a combination.
Select an existing combination to replace it. Escape cancels recording without
changing the binding. **Unbind** disables the action, and **Restore** removes
the override. Choose **Done**, then **Apply**, or **Discard** to undo edits.

The recorder reports conflicts before changing the binding. If a key is already in use, the existing shortcut stays in place.

While `rolling-pind` runs on Windows, X11 or a Wayland compositor advertising
`xx-hotkey-v1`, shortcuts can pin an image from the clipboard, hide or show all
pins, or restore interaction with click-through pins. Other desktops ignore the
shortcut settings and have no recorder. Compositor commands remain available.

At startup a reserved shortcut leaves other keys available. Run
`rolling-pin status --json` to see how many registered and the last error.
Applying a new set is atomic. If the desktop rejects it, the previous bindings stay active.

Here is a complete example for `config.toml`. Use `[]` to disable an inherited
shortcut. After editing the file, run `rolling-pin reload` if the daemon is running.

```toml
schema_version = 1

[global_shortcuts]
pin_clipboard = ["Ctrl+Alt+F8"]
toggle_visibility = ["Ctrl+Alt+F9"]
restore_interaction = ["Ctrl+Alt+F10"]
```

## Configuration

For the Windows location and Save As behavior, see [Windows](#windows-11-x64).

Start with [config.example.toml](examples/config.example.toml). Each present file must
include `schema_version = 1`. On Linux, system XDG configuration directories are loaded
from lowest to highest priority, followed by the user configuration directory.
Within each directory, `ing.ovenl.rolling_pin/config.nix.toml` is loaded before
`ing.ovenl.rolling_pin/config.toml`. The user root defaults to `~/.config`.

The sections are `[pin]`, `[save]`, `[limits]` and `[global_shortcuts]`. Unknown settings are rejected.
Defaults include 20 pins, opacity 1.0, a 128-megapixel image ceiling, and a
1024 MiB shared image budget. The budget counts tracked pixel/PNG/presentation
allocations, not total process, decoder, compositor, or driver memory.

On Linux, Save defaults to `Pictures/Rolling Pin/YYYY/MM/DD/Pin_DATE_TIME.png`, using UTC
for date templates and private mode `0600`. Saving never overwrites an existing
file. Drag-out files live under `$XDG_RUNTIME_DIR/ing.ovenl.rolling_pin/drag`, with private
permissions and normal removal when their pin is released. A crash can leave
temporary files until runtime-directory cleanup.

`reload` validates the complete merged configuration and presenter policy before
accepting it. An invalid reload leaves the previous configuration active.

## Verification

See [Windows installer and desktop checks](docs/releases.md#build-and-verify-the-installer) for Windows testing.

The compositor integration checks use actual pinned Lua-capable Home Manager
and Mango modules, independently of the older packaging Home Manager pin. They
exercise defaults, disabled integrations/application, compositor prerequisites,
configuration merging, exact namespaces and existing Nix module evaluation.
The syntax check runs Lua parsing and Mango's configuration parser without
building Rolling Pin or starting a compositor:

```sh
devenv shell -- nix eval --impure --json --file tests/nix/compositor-rules.nix evaluation
devenv shell -- nix build --impure --no-link --file tests/nix/compositor-rules.nix syntaxCheck
```

```sh
devenv shell -- cargo fmt --all -- --check
devenv shell -- cargo test --workspace --all-targets --locked --offline
devenv shell -- cargo clippy --workspace --all-targets --locked --offline
devenv shell -- python3 tests/cli.py
devenv shell -- cargo build --workspace --examples --locked --offline
devenv shell -- bash tests/native/build-input.sh
devenv shell -- python3 tests/native/run.py --memory
devenv shell -- python3 tests/native/standalone.py --image-formats --output target/image-formats-check
```

Native tests use owned headless Sway, virtual input, a private D-Bus bus and a
logind fixture. They do not control the active desktop or its clipboard/lock state.
To compare CPU and Vulkan pixels and time repaints including readback, run
`devenv shell -- cargo test --release --locked --offline -p rolling-pin --lib vulkan_matches_cpu -- --ignored --nocapture`.
After building the debug workspace and input helper, run
`devenv shell -- python3 tests/native/reference_controls.py --vulkan --output target/vulkan-controls`
with a fresh output directory. The report identifies the Vulkan adapter.
Use `--direct` in place of `--vulkan` to require swapchain presentation.
For hardware checks, supply a GPU render node available to the current user.
The following examples use the same node for both private Sway tests.

```sh
devenv shell -- python3 tests/native/reference_controls.py --direct --render-node /dev/dri/renderD128 --output target/direct-controls
devenv shell -- python3 tests/native/pin_clipping.py --render-node /dev/dri/renderD128 --output target/direct-clipping
```

The clipping regression measures enlarged-pin dragging at monitor seams, outer
edges and corners, checks image landmarks, and exercises oversized-buffer fallback.
Use a fresh `--output` directory when repeating the memory probe, which preserves
existing evidence rather than overwriting it. The copied nested Hyprland harness is also available for compositor-specific
qualification. Broad application drag interoperability and physical monitor
behavior still need user acceptance on the intended desktop.

For a release memory comparison, build the fixtures above and run the following
from a `devenv shell`. Use a new output directory for each build.

```sh
cargo build --release -p rolling-pin-app --features rolling-pin/gnome --locked --offline
python3 tests/native/pin_memory.py --daemon target/release/rolling-pind \
  --cli target/release/rolling-pin --sway "$(command -v sway)" --grim "$(command -v grim)" \
  --input target/native-input/native-input --output target/wayland-memory \
  --pins 5 --runs 3 --samples 3 --interval .08 --settle .25 --cpu-repetitions 1 \
  --large-rgb --expect-no-churn --expect-single-buffer
```

The probe measures five 800×600 RGBA pins through a cross-output drag and
menu close, then opens four 1920×1080 RGB pins and closes them via IPC.
Compare daemon PSS and combined daemon plus Sway PSS in `summary.json`.
The latter counts shared pages proportionally. The tracked image budget
is a separate measure of allocations. Omit `--expect-single-buffer` when
measuring older builds that retain both buffers.

The development environment includes all the compositors above. Run the
layer-shell matrix with:

```sh
devenv shell -- cargo build --workspace --bins --lib --examples --locked --offline
devenv shell -- bash tests/native/build-input.sh
devenv shell -- dev-test-compositors --compositor sway niri plasma mangowc labwc wayfire
# Also verify GNOME's missing-layer-shell diagnostic:
devenv shell -- dev-test-compositors --compositor gnome
```

Nested sessions use an owned headless Sway for virtual input and screenshots.
For software-only qualification MangoWC uses a no-network virtual-GPU
guest, with pinned QEMU/kernel tools and host llvmpipe rendering. It runs the
same behavior checks plus native-window focus checks. The VM exports the Nix
store read-only and only its owned artifact directory writable; it changes no
host devices or kernel modules. This fixture currently requires x86_64 and
about 2 GiB of guest RAM. GNOME runs headlessly with a private device namespace.
Every case has its own home, runtime, configuration,
non-activating session bus and logind fixture. No display server or user service
is installed, activated or replaced. Results, screenshots and protocol logs go
to a fresh `target/compositors-*` directory; `--output PATH` selects another
new directory, and `--bin-dir PATH` selects other development/package binaries.
The command exits nonzero if any selected compositor fails or is unsupported,
including stock GNOME. A passing case checks file/stdin import, geometry,
dragging, resizing, opacity, shared-surface reuse, Copy/Save, click-through,
capture holds, simulated lock/suspend visibility, close and shutdown. This is
single-output software-rendered qualification, not physical-display or broad
drag-receiver acceptance.

`tests/native/focus.py` separately checks startup focus, pin-click focus and
return to another native application, including actual key delivery. The extra
Plasma focus probe found startup focus theft; its common controls/rendering tests
pass, but that focus limitation remains. The three additions verify capture
holds against a full clean-background comparison from the compositor under test,
including MangoWC with its pin-specific rules and desktop animations enabled.

For the optional GNOME backend, build that feature and run the separate suite:

```sh
devenv shell -- cargo build --workspace --bins --lib --examples --features rolling-pin/gnome --locked --offline
devenv shell -- bash tests/gnome/run.sh
devenv shell -- python3 tests/native/gnome.py --output target/fresh-gnome-results
nix build --no-link .#checks.x86_64-linux.gnome-package-separation
```

This suite enables the extension only in its owned headless Shell and private
bus. It also tests native clipboard reception, missing/disabled extension,
Shell lock modes and output scaling with delayed placement readiness. The
test-only Shell evaluation/input service is restricted to that owned runtime;
the shipped extension exposes only its authenticated pin bridge.

See the [architecture guide](docs/architecture.md) for pin storage,
image decoding and window management on Linux and Windows.

Wayland test protocol XML files retain their upstream copyright notices.

### Settings accessibility and visual tests

Use Tab and Shift+Tab to focus pin actions and shortcuts, then Enter or
Space to activate a button. Press Escape to dismiss About or close settings. On Linux, run
`cargo test --locked -p rolling-pin --features visual-tests settings_visual_matrix`
to verify the accessible names, keyboard focus and compact and wide settings
layouts in both themes. The test uses temporary preferences and simulated
shortcut support. Review the PNGs in `crates/rolling-pin/tests/visual` before
accepting any changes generated with `OVENLING_UPDATE_GOLDENS=1`.
