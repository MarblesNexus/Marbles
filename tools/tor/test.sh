#!/bin/sh
# Zwei Nodes treffen sich über das echte Tor-Programm, in einem eigenen kleinen Tor-Netz.
# Der Container hat keinen Netzzugang, nichts davon erreicht das Internet.
# Aufruf nach „cargo build“: sh tools/tor/test.sh     Dauer: etwa eine Minute
set -eu
here=$(cd "$(dirname "$0")" && pwd)
podman build -q -t marbles-tor "$here" >/dev/null
podman run --rm --network none --cap-add NET_ADMIN --cpus 1.5 --security-opt label=disable \
    -v "$here/net.sh:/net.sh:ro" -v "$here/../../target/debug/marbles:/marbles:ro" marbles-tor bash /net.sh
