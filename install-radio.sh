#!/bin/sh
# As root: lets AirDrop run with Wi-Fi not connected, by running the radio service built from owly/
# in place of the `owly` package's, which stays as it is.
#   install-radio.sh PATH_TO_OWLYD COUNTRY     install-radio.sh --remove
set -eu
[ "$(id -u)" = 0 ] || { echo "run this as root" >&2; exit 1; }
bin=/usr/local/lib/hoot/owlyd
drop=/etc/systemd/system/owlyd.service.d/hoot.conf
conf=/etc/owly/radio.toml
mark="# Written by Hoot."
if [ "${1:-}" = --remove ]; then
    rm -f "$bin" "$drop"
    if grep -qxF "$mark" "$conf" 2>/dev/null; then rm -f "$conf"; fi
    systemctl daemon-reload; systemctl stop owlyd.service
    echo "The owly package's radio service is back. hostapd is still installed."; exit 0
fi
owlyd=$1; country=$2
case "$country" in [A-Z][A-Z]) ;; *) echo "bad country: $country" >&2; exit 1 ;; esac
command -v hostapd >/dev/null || pacman -S --needed --noconfirm hostapd
install -D -m 755 "$owlyd" "$bin.new" && mv -f "$bin.new" "$bin"
install -d "$(dirname "$drop")" "$(dirname "$conf")"
printf '[Service]\nExecStart=\nExecStart=%s\n' "$bin" > "$drop"
if [ -e "$conf" ]; then echo "$conf exists: left alone"; else
    printf '%s\n# Off Wi-Fi, nothing else says which 5 GHz channels are allowed here.\ncountry = "%s"\n' "$mark" "$country" > "$conf"
fi
systemctl daemon-reload
# Starts again when it's next asked for.
systemctl stop owlyd.service
echo "Installed."
