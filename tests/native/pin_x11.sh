#!/usr/bin/env bash
# Synthetic data on a private, authenticated X server.
set -euo pipefail
umask 077
export PATH="$(realpath "${1:-target/debug}"):$PATH"
work=$(mktemp -d /tmp/rolling-pin-x11.XXXXXXXX)
cleanup() {
    for p in "${app:-}" "${daemon:-}" "${login:-}" "${bus:-}" "${server:-}"; do
        [[ -n $p ]] || continue
        kill "$p" 2>/dev/null || :
        wait "$p" 2>/dev/null || :
    done
    rm -rf -- "$work"
}
trap cleanup EXIT
unset DISPLAY WAYLAND_DISPLAY WAYLAND_SOCKET EGL_PLATFORM SWAYSOCK HYPRLAND_INSTANCE_SIGNATURE
export HOME="$work" XDG_RUNTIME_DIR="$work/run" XDG_STATE_HOME="$work/state"
export XDG_SESSION_TYPE=x11 XDG_CURRENT_DESKTOP= XDG_CONFIG_HOME="$work/config"
export XDG_DATA_HOME="$work/data" XDG_CACHE_HOME="$work/cache" XAUTHORITY="$work/auth"
export DBUS_SESSION_BUS_ADDRESS="unix:path=$work/no-session-bus" LIBGL_ALWAYS_SOFTWARE=1
mkdir -m700 "$XDG_RUNTIME_DIR" "$XDG_CONFIG_HOME"
touch "$XAUTHORITY"
export DISPLAY=:$((301 + RANDOM))
xauth -f "$XAUTHORITY" add "$DISPLAY" . "$(od -An -N16 -tx1 /dev/urandom | tr -d ' \n')"
Xvfb "$DISPLAY" -screen 0 1280x800x24 -nolisten tcp -auth "$XAUTHORITY" -noreset >"$work/server.log" 2>&1 &
server=$!
for _ in {1..100}; do
    xrandr -q >/dev/null 2>&1 && break
    sleep .05
done
kill -0 "$server" || { cat "$work/server.log"; exit 1; }
xrandr --setmonitor LEFT 640/170x800/200+0+0 screen
xrandr --setmonitor RIGHT 640/170x800/200+640+0 none
xrandr --listmonitors | grep -F 'Monitors: 2'
wait_for() {
    for _ in {1..100}; do
        if "$@"; then return 0; fi
        sleep .06
    done
    echo "Timed out waiting for $*" >&2
    return 1
}
# Exercise the same lock/suspend handling as the Wayland fixture and keep
# the caller's real session state completely independent from this display.
export DBUS_SYSTEM_BUS_ADDRESS="unix:path=$work/test-system-bus"
export ROLLING_PIN_TEST_BUS="$DBUS_SYSTEM_BUS_ADDRESS"
dbus-daemon --session --nofork --address="$DBUS_SYSTEM_BUS_ADDRESS" --print-address=1 >"$work/address" &
bus=$!
wait_for test -s "$work/address"
mkfifo "$work/control"
exec 6<>"$work/control"
target/debug/examples/test-logind <&6 >"$work/fixture" &
login=$!
wait_for grep -q '^ready$' "$work/fixture"
magick -size 420x290 gradient:gold-turquoise -depth 8 PNG24:"$work/source.png"
rolling-pind &
daemon=$!
wait_for rolling-pin status --json
rolling-pin "$work/source.png" --output RIGHT
xwininfo -root -tree | grep '"Rolling Pin".*420x290+750+255'
rolling-pin close-all
rolling-pin "$work/source.png" --x 70 --y 80
window=$(xdotool search --onlyvisible --name '^Rolling Pin$')
xdotool mousemove 160 162 mousedown 1
for x in 222 350 503 631 715 810; do xdotool mousemove "$x" 162; sleep .04; done
xdotool mouseup 1
moved() { xwininfo -id "$window" | grep -E 'Absolute upper-left X: +720$'; }
wait_for moved
xdotool click 3
menu() { xdotool search --onlyvisible --name '^Rolling Pin menu$'; }
wait_for menu
xdotool mousemove 915 181 click 1
copied() { xclip -selection clipboard -t TARGETS -out 2>/dev/null | grep -Fx 'image/png'; }
wait_for copied
timeout 5 xclip -selection clipboard -t image/png -out >"$work/copy.png"
magick compare -metric AE "$work/source.png" "$work/copy.png" null:
rolling-pin --clipboard --x 70 --y 80
xdotool mousemove 160 162 click 3
wait_for menu
xdotool mousemove 230 493 click 1
pointer() { xdotool getmouselocation --shell | grep -Fx "WINDOW=$1"; }
xdotool mousemove 480 90
left=$(xdotool getmouselocation --shell | sed -n 's/WINDOW=//p')
xdotool mousemove 175 164
if pointer "$left"; then echo 'Click-through still intercepts input' >&2; exit 1; fi
xdotool mousemove 480 90 click 1 mousemove 175 164
wait_for pointer "$left"
rolling-pin hide
if xdotool search --onlyvisible --name '^Rolling Pin$'; then exit 1; fi
rolling-pin show
[[ $(xdotool search --onlyvisible --name '^Rolling Pin$' | wc -l) == 2 ]]
hidden() { ! xdotool search --onlyvisible --name '^Rolling Pin$' >/dev/null; }
shown() { [[ $(xdotool search --onlyvisible --name '^Rolling Pin$' | wc -l) == 2 ]]; }
for action in lock unlock sleep resume; do
    echo "$action" >&6
    case "$action" in
        lock|sleep) wait_for hidden ;;
        unlock|resume) wait_for shown ;;
    esac
done
rolling-pin close-all
rolling-pin quit
wait "$daemon"
unset daemon
