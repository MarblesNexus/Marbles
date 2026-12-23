#!/bin/sh
# Removes Marbles for the current user on macOS and Linux:
#   curl -fsSL https://marbles.nexus/uninstall.sh | sh
#
# It removes the program and its menu entry. It never touches your wallet in ~/.marbles.
set -eu

stop() {
    echo "$1" >&2
    exit 1
}

main() {
    [ "$(id -u)" != 0 ] || stop "Please run this without sudo."
    found=
    case "$(uname -s)" in
        Darwin) running Marbles; remove_mac /Applications; remove_mac "$HOME/Applications" ;;
        Linux) running marbles-desktop; remove_linux "${XDG_DATA_HOME:-$HOME/.local/share}" ;;
        *) stop "This script is for macOS and Linux." ;;
    esac
    if [ -n "$found" ]; then
        echo "Done. Marbles was removed."
    else
        echo "Marbles is not installed in the usual place. If you unpacked it yourself, just delete that folder."
    fi
    if [ -d "$HOME/.marbles" ]; then
        echo "Your wallet is still in $HOME/.marbles. Install Marbles again and it is back."
        echo "Delete that folder only if you have the 24 words on paper or no coins in it."
        echo "Before that, turn off instant payments in Marbles and note the codes of shared accounts: the 24 words alone may not bring those back."
    fi
}

running() {
    ! pgrep -x -u "$(id -u)" "$1" >/dev/null 2>&1 || stop "Marbles is still running. Close it, then run this line again."
}

remove_mac() {
    app=$1/Marbles.app
    # Another program could have the same name.
    [ "$(defaults read "$app/Contents/Info" CFBundleIdentifier 2>/dev/null)" = marbles.wallet ] || return 0
    rm -rf "$app" || stop "Your Mac did not allow it. Move Marbles from $1 to the Trash instead."
    found=yes
}

remove_linux() {
    program=$1/marbles entry=$1/applications/marbles.desktop
    [ ! -e "$program/marbles-desktop" ] || found=yes
    rm -f "$program/marbles-desktop" "$program/marbles.png"
    rmdir "$program" 2>/dev/null || true
    # Only the entry that opens this copy.
    if grep -qsF "Exec=\"$program/marbles-desktop\"" "$entry"; then
        rm -f "$entry"
        found=yes
    fi
}

# Last line on purpose: a download that breaks off does nothing.
main
