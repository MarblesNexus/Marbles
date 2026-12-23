#!/bin/sh
# Baut das Programm so, dass keine Pfade dieses Rechners darin stehen.
# Aufruf: tools/release.sh [Optionen für cargo build]
set -e
cd "$(dirname "$0")/.."
here=$(pwd)
export RUSTFLAGS="--remap-path-prefix=$HOME=/build --remap-path-prefix=$here=/marbles"
export CFLAGS="-ffile-prefix-map=$HOME=/build -ffile-prefix-map=$here=/marbles"
export CXXFLAGS="$CFLAGS"
cargo build --release --target-dir target/public "$@"
program=target/public/release/marbles
strip "$program"
if grep -aqF -e "$HOME" -e "$here" "$program"; then
    echo "Fehler: Im Programm stehen noch Pfade dieses Rechners" >&2
    exit 1
fi
echo "Fertig: $program"
