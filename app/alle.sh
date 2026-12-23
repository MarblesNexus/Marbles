#!/bin/sh
# Prüft und baut alle Apps auf einmal. Eine neue Version gibt es nur, wenn alles durchkommt:
# Was nicht geprüft werden konnte, zählt als Fehler.
#
# Auf Linux aufrufen: app/alle.sh ZIELORDNER [PEER ...]
#   MARBLES_MAC           Befehl, der eine Shell-Zeile auf einem Mac mit Xcode ausführt
#   MARBLES_WINDOWS       Befehl, der `cargo ...` für Windows ausführt, im Ordner $DIR
#   MARBLES_WINDOWS_TEST  Befehl, der alle Tests als Windows-Programme ausführt
#   MARBLES_TESTS         so viele Kern-Tests zugleich, sie warten meist nur aufeinander
#   MARBLES_IPHONE        nicht leer: auch die iPhone-App, die seit 0.6.2 ruht
#   MARBLES_TARGET        Ordner für die Bauergebnisse von Clippy
# Auf dem Mac ruft es sich selbst auf: app/alle.sh --mac ZIELORDNER [PEER ...]
set -u
root=$(cd "$(dirname "$0")/.." && pwd)
here=$root/app/swift
. "$root/app/version.sh"
jobs=${MARBLES_JOBS:-3}
failed=0

# Führt einen Schritt aus und merkt sich, ob er klappte. Einzelheiten stehen im Protokoll.
step() {
    name=$1; shift
    log="$out/protokoll/$(echo "$name" | tr -d ':' | tr ' /' '__').txt"
    if "$@" > "$log" 2>&1; then echo "ok      $name"; else echo "FEHLER  $name, siehe $log"; failed=1; fi
}
in_dir() { cd "$1" && shift && "$@"; }
# Ohne Zwischenstände und Debugger-Daten braucht das Bauen nur einen Bruchteil des Platzes.
export CARGO_INCREMENTAL=0 CARGO_PROFILE_DEV_DEBUG=0
lint() { CARGO_TARGET_DIR=${MARBLES_TARGET:-target/clippy} nice -n 19 cargo clippy -j"$jobs" --locked --all-targets -- -D warnings; }

mac_app() { sh "$root/app/swift/build.sh" "$root/assets/mac-icon.png" "$out" "$@"; }
ios_app() { mkdir -p "$out/iphone" && sh "$root/app/ios/build.sh" "$root/assets/ios-icon.png" "$out/iphone" "$@"; }

terminal() { (cd "$root" && nice cargo build -j"$jobs" --release --locked) && cp "$root/target/release/marbles" "$out/marbles"; }

# Was wir uns bewusst nicht vorwerfen lassen, steht mit Grund in `.cargo/audit.toml`.
audit() {
    command -v cargo-audit >/dev/null || cargo install -q cargo-audit --locked || return 1
    for lock in Cargo.lock tor/Cargo.lock app/core/Cargo.lock app/desktop/Cargo.lock; do
        (cd "$root" && cargo audit --file "$lock") || return 1
    done
}

if [ "${1:-}" = --mac ]; then
    out=$2; shift 2
    mkdir -p "$out/protokoll"
    step "Bekannte Lücken in fremdem Code" audit
    step "Mac: Terminal" terminal
    step "Mac: App bauen" mac_app "$@"
    step "Mac: App prüfen" sh "$root/app/swift/test.sh"
    if [ -n "${MARBLES_IPHONE:-}" ]; then
        step "iPhone: App bauen" ios_app "$@"
        step "iPhone: App prüfen" sh "$root/app/ios/alles.sh" "$out"
    fi
    exit $failed
fi

[ $# -ge 1 ] || { sed -n '2,12p' "$0"; exit 2; }
mkdir -p "$1/protokoll"
out=$(cd "$1" && pwd); shift
echo "Marbles $version"
mac=
if [ -n "${MARBLES_MAC:-}" ]; then
    # Der Mac arbeitet nebenher. Nur der Quelltext geht hinüber.
    (cd "$root" && tar c --exclude target --exclude .git .cargo src app tor vendor assets examples Cargo.toml Cargo.lock) \
        | $MARBLES_MAC "mkdir -p marbles-alle/src && rm -rf marbles-alle/fertig && tar x -C marbles-alle/src && MARBLES_IPHONE=${MARBLES_IPHONE:-} sh marbles-alle/src/app/alle.sh --mac \"\$PWD/marbles-alle/fertig\" $*" \
        > "$out/protokoll/mac.txt" 2>&1 &
    mac=$!
fi
step "Kern: Tests" in_dir "$root" nice -n 19 cargo test -j"$jobs" --locked --no-fail-fast -- --test-threads "${MARBLES_TESTS:-$jobs}"
step "Tor: Tests" in_dir "$root/tor" nice -n 19 cargo test -j"$jobs" --locked
for part in . tor app/core app/desktop; do step "Regeln: $part" in_dir "$root/$part" lint; done
step "Brücke: Tests" in_dir "$root/app/core" nice -n 19 cargo test -j"$jobs" --locked
step "Linux: Tests" in_dir "$root/app/desktop" nice -n 19 cargo test -j"$jobs" --locked
step "Linux: Terminal" terminal
step "Linux: App bauen" sh "$root/app/desktop/build.sh"
[ ! -e "$root/app/desktop/target/release/marbles-desktop" ] || cp "$root/app/desktop/target/release/marbles-desktop" "$out/"
if [ -n "${MARBLES_WINDOWS:-}" ]; then
    export DIR=$root/app/desktop
    step "Windows: App bauen" $MARBLES_WINDOWS cargo build -j"$jobs" --release --locked
else echo "FEHLER  Windows: App nicht gebaut, MARBLES_WINDOWS fehlt"; failed=1; fi
if [ -n "${MARBLES_WINDOWS_TEST:-}" ]; then step "Windows: Tests" $MARBLES_WINDOWS_TEST
else echo "FEHLER  Windows: Tests nicht gelaufen, MARBLES_WINDOWS_TEST fehlt"; failed=1; fi
if [ -n "$mac" ]; then
    wait "$mac" || failed=1
    cat "$out/protokoll/mac.txt"
else echo "FEHLER  Mac: nicht geprüft, MARBLES_MAC fehlt"; failed=1; fi
[ $failed = 0 ] && echo "Alle Apps haben Version $version" || echo "Nicht veröffentlichen: Es fehlt noch etwas"
exit $failed
