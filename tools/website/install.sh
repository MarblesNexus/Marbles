#!/bin/sh
# Installs or updates Marbles for the current user on macOS and Linux:
#   curl -fsSL https://marbles.nexus/install.sh | sh
#
# It loads one package from the same website, compares its checksum, puts the program in
# place and opens it. It needs no root and never touches your wallet.
set -eu

base=https://marbles.nexus/download
version=@VERSION@

stop() {
    echo "$1" >&2
    exit 1
}

main() {
    [ "$(id -u)" != 0 ] || stop "Please run this without sudo."
    case "$(uname -s) $(uname -m)" in
        "Darwin arm64")
            [ "$(sw_vers -productVersion | cut -d. -f1)" -ge 14 ] || stop "Marbles needs macOS 14 or later."
            file=marbles-$version-macos.zip sum=@macos@ name=Marbles ;;
        "Linux x86_64")
            libc=$(getconf GNU_LIBC_VERSION 2>/dev/null | cut -d. -f2) || true
            [ "${libc:-0}" -ge 34 ] || stop "This Linux is too old for the finished program. It needs glibc 2.34, for example Ubuntu 22.04 or Debian 12."
            file=marbles-$version-linux.tar.gz sum=@linux@ name=marbles-desktop ;;
        *) stop "There is no finished program for this computer yet. The source code is on https://marbles.nexus" ;;
    esac
    ! pgrep -x -u "$(id -u)" "$name" >/dev/null 2>&1 || stop "Marbles is still running. Close it, then run this line again."

    work=$(mktemp -d)
    trap 'rm -rf "$work"' EXIT
    trap 'exit 1' HUP INT TERM
    echo "Downloading Marbles $version ..."
    curl -q --fail --show-error --progress-bar --proto '=https' --output "$work/$file" "$base/$file" || stop "The download failed. Nothing was changed."
    if command -v sha256sum >/dev/null; then
        found=$(sha256sum "$work/$file")
    else
        found=$(shasum -a 256 "$work/$file")
    fi
    [ "${found%% *}" = "$sum" ] || stop "The checksum is wrong. Nothing was changed."
    if [ "$name" = Marbles ]; then install_mac; else install_linux; fi
    echo "Your wallet is protected by 24 words. Write them on paper, nobody can replace them."
}

install_mac() {
    folder=/Applications
    [ -w "$folder" ] || folder=$HOME/Applications
    mkdir -p "$folder"
    app=$folder/Marbles.app new=$folder/.Marbles.app.new old=$folder/.Marbles.app.old
    rm -rf "$new" "$old"
    ditto -x -k "$work/$file" "$work/out"
    ditto "$work/out/Marbles.app" "$new"
    # Another program could have the same name.
    if [ -e "$app" ] && [ "$(defaults read "$app/Contents/Info" CFBundleIdentifier 2>/dev/null)" != marbles.wallet ]; then
        rm -rf "$new"
        stop "There is already another program called Marbles in $folder. Nothing was changed."
    fi
    # If the second step fails, the old program comes back.
    [ ! -e "$app" ] || mv "$app" "$old"
    mv "$new" "$app" || { [ ! -e "$old" ] || mv "$old" "$app"; stop "Marbles could not be replaced. Nothing was changed."; }
    rm -rf "$old"
    echo "Done. Marbles is in $folder."
    open "$app" || echo "Open it from there."
}

install_linux() {
    tar -xzf "$work/$file" -C "$work"
    sh "$work/marbles/install.sh"
    program=${XDG_DATA_HOME:-$HOME/.local/share}/marbles/marbles-desktop
    [ -z "${DISPLAY:-}${WAYLAND_DISPLAY:-}" ] || nohup "$program" </dev/null >/dev/null 2>&1 &
}

# Last line on purpose: a download that breaks off does nothing.
main
