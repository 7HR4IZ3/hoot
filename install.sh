#!/bin/sh
# Installs what build.sh built, for this user only. `install.sh --remove` takes it away.
set -eu
cd "$(dirname "$0")"
data="${XDG_DATA_HOME:-$HOME/.local/share}"
app="$data/hoot"; bin="$HOME/.local/bin/hoot"
entry="$data/applications/hoot.desktop"; icon="$data/icons/hicolor/scalable/apps/hoot.svg"
if [ "${1:-}" = --remove ]; then
    rm -f "$bin" "$entry" "$icon" "$app/hoot" "$app/hoot-bridge" "$app"/fonts/Inter*.ttf "$app/fonts/LICENSE.txt"
    rmdir "$app/fonts" "$app" 2>/dev/null || true
    echo "Hoot is removed."; exit 0
fi
[ ! -e "$bin" ] || [ -L "$bin" ] || { echo "$bin exists and isn't ours" >&2; exit 1; }
mkdir -p "$app/fonts" "$HOME/.local/bin" "$(dirname "$entry")" "$(dirname "$icon")"
# Renamed into place, so a running Hoot isn't disturbed.
for f in hoot hoot-bridge; do install -m 755 "build/$f" "$app/$f.new" && mv -f "$app/$f.new" "$app/$f"; done
install -m 644 build/fonts/* "$app/fonts/"
install -m 644 packaging/hoot.svg "$icon"
ln -sfn "$app/hoot" "$bin"
cat > "$entry" <<END
[Desktop Entry]
Type=Application
Name=Hoot
GenericName=AirDrop
Comment=Send and receive files with nearby iPhones, iPads and Macs
Exec=$app/hoot %F
Icon=hoot
Terminal=false
Categories=Network;FileTransfer;
Keywords=airdrop;share;iphone;send;receive;
StartupWMClass=hoot
END
update-desktop-database "$(dirname "$entry")" 2>/dev/null || true
echo "Hoot is installed. Find it in your launcher, or run: hoot"
