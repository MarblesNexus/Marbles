#!/bin/sh
# Baut die Fenster-App für Linux, ohne Pfade dieses Rechners im Programm.
set -eu
cd "$(dirname "$0")"
export RUSTFLAGS="--remap-path-prefix=$HOME=/build"
export CFLAGS="-ffile-prefix-map=$HOME=/build" CXXFLAGS="-ffile-prefix-map=$HOME=/build"
nice cargo build -j3 --release --locked
