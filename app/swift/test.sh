#!/bin/sh
# Nach build.sh aufrufen: prüft Swift und Kern zusammen, in einem eigenen Ordner. `test.sh ORDNER` behält ihn.
set -eu
here=$(cd "$(dirname "$0")" && pwd)
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
nice xcrun swiftc -swift-version 5 -target arm64-apple-macos14.0 -import-objc-header "$here/../core/marbles.h" \
    "$here/Core.swift" "$here/Store.swift" "$here/test/main.swift" \
    -L "$here/../core/target/release" -lmarbles_app -lc++ -o "$work/test"
"$work/test" "${1:-$work/data}"
