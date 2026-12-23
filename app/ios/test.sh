#!/bin/sh
# Nach build.sh aufrufen: prüft Swift und Kern zusammen in einem laufenden Simulator.
# Aufruf: test.sh GERÄT ORDNER_DER_NODE [HOST:PORT [ORDNER]]     ORDNER behält
# die Daten. Die Node startet man mit dem Beispiel `playnet`.
set -eu
here=$(cd "$(dirname "$0")" && pwd)
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
nice xcrun -sdk iphonesimulator swiftc -swift-version 5 -target arm64-apple-ios17.0-simulator \
    -import-objc-header "$here/../core/marbles.h" "$here/../swift/Core.swift" "$here/../swift/Store.swift" "$here/test/main.swift" \
    -L "$here/../core/target/aarch64-apple-ios-sim/release" -lmarbles_app -lc++ -o "$work/test"
codesign --force --sign - "$work/test"
xcrun simctl spawn "$1" "$work/test" "$2" "${4:-$work}" "${3:-127.0.0.1:17556}"
