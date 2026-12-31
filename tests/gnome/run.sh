#!/usr/bin/env bash
set -euo pipefail
cd "$(dirname "$0")/../.."
gjs_bin=${GJS:-gjs}
export GIO_USE_VFS=local
export GSETTINGS_BACKEND=memory
"$gjs_bin" -m tests/gnome/policy.js
# dbus-run-session replaces the inherited bus address. VFS is disabled so GIO
# does not start GVfs services against the developer's desktop runtime.
dbus-run-session -- "$gjs_bin" -m tests/gnome/bridge.js
