#!/bin/sh
# Installs Marbles for the current user, without root. Run again to update.
#   sh install.sh             install or update
#   sh install.sh --remove    remove the program; the wallet in ~/.marbles stays
set -eu
[ "$(id -u)" != 0 ] || { echo "Please run this without sudo." >&2; exit 1; }
data=${XDG_DATA_HOME:-$HOME/.local/share}
program=$data/marbles entry=$data/applications/marbles.desktop
if [ "${1:-}" = --remove ]; then
    rm -f "$program/marbles-desktop" "$program/marbles.png" "$entry"
    rmdir "$program" 2>/dev/null || true
    echo "Marbles was removed. Your wallet is still in $HOME/.marbles"
    exit
fi
here=$(cd "$(dirname "$0")" && pwd)
mkdir -p "$program" "$data/applications"
# Swapping the file in one step also works while Marbles is running.
cp "$here/marbles-desktop" "$program/marbles-desktop.new"
chmod 755 "$program/marbles-desktop.new"
mv -f "$program/marbles-desktop.new" "$program/marbles-desktop"
cp "$here/marbles.png" "$program/marbles.png"
cat > "$entry" <<END
[Desktop Entry]
Type=Application
Name=Marbles
Comment=Wallet and mining
Comment[de]=Wallet und Mining
Exec="$program/marbles-desktop"
Icon=$program/marbles.png
Categories=Office;Finance;
StartupWMClass=marbles
END
echo "Done. Open Marbles from your applications menu."
