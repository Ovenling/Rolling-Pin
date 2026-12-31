# Rolling Pin architecture

The CLI and browser host submit requests to the per-user daemon. The daemon
owns the pins and their windows. Both platforms use the same placement rules
and image decoders.

## Pin state and memory

`rolling-pin-core` manages pin identities, placement, scaling, opacity and
output changes. Memory leases bound the image data retained by pins.
`rolling-pin-render` and `rolling-pin-shared-memory` provide checked RGBA
storage, protected mappings and PNG encoding.

## Pin menus

`rolling-pin-menu` defines the actions, page order, shortcut hints and logical
row sizes. Its egui painter uses `ovenling-ui` and the same software renderer
as the settings fallback. Wayland presents a page on a separate layer surface.
X11 maps its own menu window using the same painter.
Windows supplies owner-drawn rows to the native popup tracker, which owns
focus, submenu positioning and dismissal. Tray menus remain native.

## Linux presentation

On X11, `crates/rolling-pin/src/pins/x11.rs` uses `ovenling-x11` surfaces,
input shapes, the X11 clipboard and XDND. It shares pin state, gestures,
menu painting and capture exclusion with the Wayland implementation.

On Wayland, `crates/rolling-pin/src/pins.rs` presents pins on shared output roots with
pin-sized buffers and subsurfaces. It handles gestures, menus, transparent
input regions and transfers. `ovenling-wayland` bounds connection setup.
Both Linux backends share the clipboard service, image memory budget
and logind listener in `ovenling-crossplatform`. File imports reject non-regular
files and reserve memory before decoding.

The Linux owner is `crates/rolling-pin/src/daemon.rs`, with client `main.rs`, small
IPC in `rolling-pin-core/src/protocol.rs`, correlated acknowledgements in `ack.rs`, and cancellable
image work in `jobs.rs`. Socket-scoped capture exclusion is implemented in
`capture_holds.rs`, with serialized compositor acknowledgements in `visibility.rs`.

## Shared image decoding

`crates/rolling-pin-image` detects [formats](../README.md#image-formats) by
content and decodes the source into straight-alpha RGBA8 pixels. Linux
retains the pixels in protected image storage. Windows uses them in the
layered-window presenter. Clipboard access and window management stay with
each platform.

The AVIF decoder uses libavif 1.2 or newer with dav1d on both platforms.
It parses the dimensions and reserves space for the full frame before
decoding, including when the container specifies a smaller display crop.
It applies cropping, rotation and mirroring in that order. The SVG
renderer uses a cached system font database and bounds embedded rasters
before rendering. External image references cannot access files or the
network.

## Windows presentation

Both platforms use the same CLI parser, TOML configuration, control messages,
initial placement, pin geometry and source-to-view transformations. These
last three are in `rolling-pin-core/src/{placement,pin,reference}.rs`.
The Windows-only implementation in `crates/rolling-pin-windows` owns
topmost layered windows, the notification area icon, file dialogs, clipboard
and shell drag sources. The Windows daemon keeps UI objects on its message
thread. A session-specific local socket passes bounded control messages to
that thread. The native messaging host shares the browser protocol and
uses per-user Windows registration. `ovenling-windows` handles the session
ID, background launch, browser registration, D3D12 presentation and
layered-window fallback. Rolling Pin retains the pin transforms and
chooses when to retry or switch to software rendering.

## Verification

The [verification guide](../README.md#verification) covers standalone imports,
compositor integration, and the optional GNOME backend. The two-output
Hyprland regression in `tests/native/pin_hyprland.py` checks image coverage
after crossing a monitor boundary in both directions, before a menu redraw.
