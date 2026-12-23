#!/bin/sh
# Baut Fenster und Terminal-Programm so, dass sie auch auf älteren Linux-Systemen laufen (ab
# glibc 2.34: Ubuntu 22.04, Debian 12, RHEL 9). Braucht podman. Das Ergebnis enthält keine
# Pfade dieses Rechners.
set -eu
root=$(cd "$(dirname "$0")/../.." && pwd)
jobs=${MARBLES_JOBS:-3}
export PATH="$HOME/.cargo/bin:$PATH"
(cd "$root" && cargo fetch --locked && cd app/desktop && cargo fetch --locked)
podman build -q -t marbles-linux "$root/tools/linux"
mkdir -p "$root/target/linux"
podman run --rm --security-opt label=disable --network none --cpus "$jobs" -e jobs="$jobs" \
    -v "$HOME/.cargo/registry:/build/registry" -v "$HOME/.rustup:/rustup:ro" -v "$HOME/.cargo/bin:/cargo-bin:ro" \
    -v "$root:/marbles:ro" -v "$root/target/linux:/ziel" \
    -e CARGO_HOME=/build -e RUSTUP_HOME=/rustup -e PATH=/cargo-bin:/usr/bin -e CARGO_TARGET_DIR=/ziel \
    marbles-linux nice -n 19 sh -c '
        set -e
        cd /marbles && cargo build -j"$jobs" --release --locked --offline
        cd app/desktop && cargo build -j"$jobs" --release --locked --offline'
strip -o "$root/target/linux/marbles" "$root/target/linux/release/marbles"
cp "$root/target/linux/release/marbles-desktop" "$root/target/linux/marbles-desktop"
echo "Fertig: target/linux/marbles und target/linux/marbles-desktop"
