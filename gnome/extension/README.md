# Rolling Pin companion extension

This extension is only for the optional native Wayland GNOME build. It targets
GNOME Shell 50 and bridge version 1. It does not implement layer shell or expose
Shell evaluation. Install and enable it through the separately packaged GNOME
variant; development tests do not install or enable it on the current desktop.

The service is `ing.ovenl.rolling_pin.bridge1` at `/ing/ovenl/rolling_pin/bridge1`.
Every call authenticates the unique D-Bus sender's Unix PID. Registered native
windows must have that PID, the exact `ing.ovenl.rolling_pin.gnome` app ID, and a
`ing.ovenl.rolling_pin:<session UUID>:<surface UUID>` title. UUIDs use canonical lowercase
hexadecimal spelling. There are at most 16 sessions and 64 surfaces per session,
with one privileged window per surface. At most 64 authentication calls can be
pending; callers receive an error when the bridge is busy.

The client first maps a transparent root, then polls `Place` until the extension
confirms the exact committed global logical frame geometry and no existing Shell
map animation. Only then may it attach visible image subsurfaces. Keyboard
capability never activates a window automatically. Shared output roots retain
the DOCK role so Mutter cannot constrain them below its panel; keyboard-capable
menus may use NORMAL. Native click focus is qualified independently. Menus are
raised above roots. Session loss, explicit release, disable and internal
failure revoke registrations and inhibit/hide owned windows. The client must exit
when the bridge disappears.

`Focus(s token, s surface, u time) -> b` requests on-demand native focus. The
client uses a real Wayland pointer press's compositor timestamp. When closing
its still-focused menu it can restore its own root using that last press time,
before unmapping the menu, so Copy retains a valid core clipboard claim.
It requires an authenticated existing surface with keyboard
capability and an exact already-owned native window. Locked, revoked, unknown
and passive windows cannot receive focus. The boolean reports acceptance of the
request; keyboard delivery remains asynchronous. Placement, mapping and keyboard
capability changes never request focus.

The extension remains enabled in both `user` and `unlock-dialog` session modes.
Locking retains the bridge and registrations while acquiring one mapping inhibit
for each owned window. Unlock releases only that temporary inhibit after both
the session mode and screen shield report unlocked. Explicitly released windows
retain their inhibit permanently; unlock never shows actors directly or overrides
the client's manual hide or capture hold.

The animation predicate injection uses GNOME Shell 50 internals and is scoped to
authenticated owned windows. Updating the supported Shell version requires
checking its map/destroy/size-change paths and running native qualification.

Run the focused tests from the repository root with GJS and dbus-run-session:

```sh
devenv shell -- bash tests/gnome/run.sh
```

`GJS=/absolute/path/to/gjs` selects a GJS executable when it is not on PATH.
The policy suite runs without a bus. The bridge suite owns a fresh private bus,
tests real sender/PID credentials and cleanup, and connects to no desktop bus.
These checks do not replace the isolated GNOME native compositor qualification.
