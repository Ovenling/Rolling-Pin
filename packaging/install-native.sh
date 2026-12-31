#!/usr/bin/env bash
# Stage the distro-owned files. Never touch user profiles or activate services.
set -euo pipefail
root=${1:?missing staging root}
libdir=${2:?missing Mozilla library directory}
app=ing.ovenl.rolling_pin
install -Dm755 target/release/librolling_pin_app.so "$root/usr/lib/librolling_pin_app.so"
for binary in rolling-pin rolling-pind rolling-pin-browser-host; do
    install -Dm755 "target/release/$binary" "$root/usr/bin/$binary"
done
install -Dm644 "packaging/desktop/$app.settings.desktop" "$root/usr/share/applications/$app.settings.desktop"
install -Dm644 LICENSE "$root/usr/share/doc/rolling-pin/copyright"
install -Dm644 -t "$root/usr/share/doc/rolling-pin" packaging/THIRD-PARTY-NOTICES.txt
install -Dm644 -t "$root/usr/share/doc/rolling-pin" examples/config.example.toml
units=$root/usr/lib/systemd/user
install -Dm644 "packaging/systemd/$app.service" "$units/$app.service"
install -d "$units/graphical-session.target.wants"
ln -sfn "../$app.service" "$units/graphical-session.target.wants/$app.service"
for icon in assets/icons/*x*/"$app.png"; do
    size=$(basename "$(dirname "$icon")")
    install -Dm644 "$icon" "$root/usr/share/icons/hicolor/$size/apps/$app.png"
done
install -Dm644 -t "$root/usr/share/gnome-shell/extensions/$app" gnome/extension/{metadata.json,*.js}

python3 - "$root$libdir/mozilla/native-messaging-hosts/$app.json" <<'PY'
import json
from pathlib import Path
import sys

manifest = Path(sys.argv[1])
identity = json.loads(Path("packaging/browser/identity.json").read_text())
if identity["host"] != manifest.stem:
    raise SystemExit("Rolling Pin browser host name must match the application ID")
manifest.parent.mkdir(parents=True, exist_ok=True)
manifest.write_text(json.dumps({
    "name": identity["host"],
    "description": "Pin with Rolling Pin",
    "path": "/usr/bin/rolling-pin-browser-host",
    "type": "stdio",
    "allowed_extensions": [identity["firefoxId"]],
}, indent=2) + "\n")
PY
