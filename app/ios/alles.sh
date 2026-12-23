#!/bin/sh
# Prüft die iPhone-App in einem eigenen Simulator gegen eine Node im Spielnetz. Danach sind
# beide wieder weg. Aufruf: alles.sh ORDNER, darin liegen `marbles` und `iphone/Marbles.app`.
set -eu
root=$(cd "$(dirname "$0")/../.." && pwd)
out=$1 jobs=${MARBLES_JOBS:-3}
name=Marbles-Test-$$
cd "$root/app/core" && nice cargo build -j"$jobs" --release --locked --example playnet
runtime=$(xcrun simctl list runtimes | sed -n 's/^iOS .* - \(com\.apple[^ ]*\).*/\1/p' | tail -1)
kind=$(xcrun simctl list devicetypes | sed -n 's/^iPhone .*(\(com\.apple[^ )]*\)).*/\1/p' | head -1)
device=$(xcrun simctl create "$name" "$kind" "$runtime")
work=$(mktemp -d)
./target/release/examples/playnet "$work/node" > "$work/node.log" 2>&1 &
node=$!
# Im frischen Simulator stürzen Apples eigene Dienste gern ab, und der Mac zeigt das beim nächsten
# Anmelden als Problembericht. Nur die Berichte dieses einen Simulators kommen wieder weg.
forget() { sleep 5; grep -ls "SimDevice.$device" ~/Library/Logs/DiagnosticReports/*.ips | while read -r report; do rm -f "$report"; done; }
trap 'kill $node; xcrun simctl shutdown "$device"; xcrun simctl delete "$device"; rm -r "$work"; forget' EXIT
for i in 1 2 3 4 5 6 7 8 9 10; do "$out/marbles" --net regtest --data "$work/node" status > /dev/null 2>&1 && break; sleep 1; done
xcrun simctl boot "$device"
xcrun simctl bootstatus "$device" -b
"$out/marbles" --net regtest --data "$work/node" generate 20
# Die App muss sich auch wirklich starten lassen.
xcrun simctl install "$device" "$out/iphone/Marbles.app"
xcrun simctl launch "$device" marbles.wallet -MarblesNet regtest
sleep 3
xcrun simctl spawn "$device" launchctl list | grep -q marbles.wallet
sh "$root/app/ios/test.sh" "$device" "$work/node"
