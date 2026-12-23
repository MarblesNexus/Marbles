#!/bin/sh
# Verbindet das Heimnetz mit einer öffentlichen Node, ohne ihr die eigene Internetadresse zu
# zeigen: Diese Node spricht zu Hause mit HEIM-NODE und nach draußen nur über Tor mit ONION.
# Sie lernt keine Adressen und gibt keine weiter. Kein Wallet, kein Mining.
# Nur für diesen Rechner stellt sie außerdem Tor auf Port 9050 bereit. Eine Wallet hier darf
# damit Vermittler anrufen: --only-peers --tor --peer HEIM-NODE --peer VERMITTLER
# Aufruf: sh bruecke.sh PROGRAMM ORDNER HEIM-NODE ADRESSE.onion      Beenden: podman stop marbles-bruecke
set -eu
[ $# = 4 ] || { echo "Aufruf: sh bruecke.sh PROGRAMM ORDNER HEIM-NODE ADRESSE.onion" >&2; exit 1; }
podman image exists marbles-tor || podman build -t marbles-tor "$(dirname "$0")"
podman run -d --init --replace --name marbles-bruecke --cpus 0.5 --memory 700m --security-opt label=disable \
    --cap-drop all --security-opt no-new-privileges \
    -p 127.0.0.1:9050:9050 \
    -v "$(realpath "$1")":/marbles:ro -v "$(realpath "$2")":/daten localhost/marbles-tor sh -c '
        tor -f /keine --ignore-missing-torrc --defaults-torrc /keine --SocksPort 0.0.0.0:9050 --DataDirectory /daten/tor --Log "notice stdout" &
        exec nice -n 19 /marbles --lang de --data /daten/kette --no-listen --tor --only-peers --peer "$1" --peer "$2" run
    ' - "$3" "$4"
