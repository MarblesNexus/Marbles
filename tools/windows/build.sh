#!/bin/sh
# Baut unter Linux das Fenster (marbles-desktop.exe) und das Terminal-Programm (marbles.exe). Braucht podman und einmal: rustup target add x86_64-pc-windows-gnu
# Zum Testen: `cargo test --no-run` im selben Container, dann mit Wine 10 aus Debian ausführen.
# Wine 11.23 aus Fedora 45 blieb beim Einrichten hängen.
set -eu
root=$(cd "$(dirname "$0")/../.." && pwd)
export PATH="$HOME/.cargo/bin:$PATH"
(cd "$root" && cargo fetch --locked && cd app/desktop && cargo fetch --locked)
podman build -q -t marbles-win "$root/tools/windows"
podman run --rm --userns=keep-id --security-opt label=disable --network none \
    -v "$HOME/.cargo:$HOME/.cargo" -v "$HOME/.rustup:$HOME/.rustup:ro" -v "$root:$root" -w "$root" \
    -e CARGO_HOME="$HOME/.cargo" -e RUSTUP_HOME="$HOME/.rustup" -e PATH="$HOME/.cargo/bin:/usr/bin" \
    -e CARGO_TARGET_X86_64_PC_WINDOWS_GNU_LINKER=x86_64-w64-mingw32-gcc \
    -e RUSTFLAGS="--remap-path-prefix=$HOME=/build" \
    -e CFLAGS="-ffile-prefix-map=$HOME=/build" -e CXXFLAGS="-ffile-prefix-map=$HOME=/build" \
    marbles-win nice sh -c '
        set -e
        build() { cargo build -j3 --release --locked --offline --target x86_64-pc-windows-gnu --target-dir "$1"; }
        build target/windows
        cd app/desktop && build ../../target/windows-app'
echo "Fertig: target/windows/… und target/windows-app/x86_64-pc-windows-gnu/release"
