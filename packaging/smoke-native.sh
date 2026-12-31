#!/usr/bin/env bash
# Exercise the installed package without opening a display or starting a service.
set -euo pipefail
version=${1:?missing release version}
app=ing.ovenl.rolling_pin
[[ $(/usr/bin/rolling-pin --version) == "rolling-pin $version" ]]
/usr/bin/rolling-pin --help >/dev/null
/usr/bin/rolling-pin-browser-host --help >/dev/null
test -s "/usr/lib/systemd/user/$app.service"
link="/usr/lib/systemd/user/graphical-session.target.wants/$app.service"
test -L "$link"
test "$link" -ef "/usr/lib/systemd/user/$app.service"
grep -Fxq 'ConditionEnvironment=|WAYLAND_DISPLAY' "$link"
grep -Fxq 'ConditionEnvironment=|DISPLAY' "$link"
test -s "/usr/share/icons/hicolor/512x512/apps/$app.png"
settings="/usr/share/applications/$app.settings.desktop"
desktop-file-validate "$settings"
grep -Fxq 'Exec=rolling-pin settings' "$settings"
test -s "/usr/share/gnome-shell/extensions/$app/extension.js"
test -s /usr/share/doc/rolling-pin/copyright
cmp packaging/THIRD-PARTY-NOTICES.txt /usr/share/doc/rolling-pin/THIRD-PARTY-NOTICES.txt
for binary in /usr/lib/librolling_pin_app.so /usr/bin/rolling-pin /usr/bin/rolling-pind /usr/bin/rolling-pin-browser-host; do
    links=$(ldd "$binary")
    [[ $links != *'not found'* && $links != *'/nix/store/'* ]]
done
/usr/bin/rolling-pin config check --file /usr/share/doc/rolling-pin/config.example.toml
for tool in timeout wl-paste; do command -v "$tool" >/dev/null; done
python3 - "$app" <<'PY'
import json
from pathlib import Path
import struct
import subprocess
import sys

app = sys.argv[1]
path, = Path("/usr").glob(f"lib*/mozilla/native-messaging-hosts/{app}.json")
host = json.loads(path.read_text())
assert host["type"] == "stdio"
assert host["path"] == "/usr/bin/rolling-pin-browser-host"
identity = json.loads(Path("packaging/browser/identity.json").read_text())
assert host["name"] == identity["host"] == app
assert host["allowed_extensions"] == [identity["firefoxId"]]
# Invalid messages are answered locally, without a browser, compositor or network.
reply = subprocess.check_output([host["path"]], input=struct.pack("=I", 2) + b"{}", timeout=10)
assert struct.unpack("=I", reply[:4])[0] == len(reply) - 4
assert json.loads(reply[4:])["ok"] is False
PY
