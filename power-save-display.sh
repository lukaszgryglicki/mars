#!/bin/sh
set -eu

case "$#:${1-}" in
    1:on|1:off) ;;
    *) echo "Usage: $0 on|off" >&2; exit 2 ;;
esac

export DISPLAY="${DISPLAY:-:0}"
if ! LC_ALL=C xset q | grep -q 'DPMS is '; then
    echo "Cannot access an X11 display with DPMS on $DISPLAY" >&2
    exit 1
fi

# A FreeBSD ssh or tmux shell may lack the desktop's session bus.
if [ -z "${DBUS_SESSION_BUS_ADDRESS:-}" ] && command -v procstat >/dev/null; then
    for pid in $(pgrep -U "$(id -u)" -x xfce4-session); do
        DBUS_SESSION_BUS_ADDRESS=$(procstat -e "$pid" | tr ' ' '\n' | awk -v display="${DISPLAY%.*}" '
            /^DISPLAY=/ { sub(/\.[0-9]+$/, ""); same = (substr($0, 9) == display) }
            /^DBUS_SESSION_BUS_ADDRESS=/ { sub(/^[^=]*=/, ""); bus = $0 }
            END { if (same) print bus }')
        [ -z "$DBUS_SESSION_BUS_ADDRESS" ] || break
    done
    export DBUS_SESSION_BUS_ADDRESS
fi
: "${DBUS_SESSION_BUS_ADDRESS:?Run this from your Xfce session}"
if ! gdbus wait --session --timeout 2 org.xfce.SessionManager; then
    echo "Cannot reach the Xfce session" >&2
    exit 1
fi

if [ "$1" = on ]; then
    xfconf-query -c xfce4-power-manager -p /xfce4-power-manager/dpms-enabled -n -t bool -s true
    xfce4-power-manager --daemon
    gdbus wait --session --timeout 5 org.xfce.PowerManager
    xset s on +dpms
else
    xfce4-power-manager --quit
    xset s off -dpms
    xset s reset
fi

LC_ALL=C xset q | awk -v mode="$1" '
    /timeout:/ { print; saver = (mode == "on" ? $2 > 0 : $2 == 0) }
    /Standby:/ { print }
    /DPMS is/ { print; dpms = ($3 == (mode == "on" ? "Enabled" : "Disabled")) }
    END { exit !(saver && dpms) }' || {
    echo "Could not switch display power saving $1" >&2
    exit 1
}
