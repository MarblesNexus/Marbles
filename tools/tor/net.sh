#!/bin/bash
# Privates Tor-Netz: 3 Verzeichnisse (zugleich Relais), 4 Relais, 1 Onion-Dienst, 1 Client
cd /tmp; mkdir n; cd n
common="TestingTorNetwork 1
AssumeReachable 1
ExitPolicyRejectPrivate 0
ClientDNSRejectInternalAddresses 0
ClientRejectInternalAddresses 0
EnforceDistinctSubnets 0
PathsNeededToBuildCircuits 0.67
SafeLogging 0"
auth=""
for i in 1 2 3; do
  mkdir -p a$i/keys; chmod -R 700 a$i
  (cd a$i/keys; echo pw | tor-gencert --create-identity-key -m 12 -a 127.0.0.$i:700$i --passphrase-fd 0 >/dev/null 2>&1)
  v3=$(grep '^fingerprint' a$i/keys/authority_certificate | cut -d' ' -f2)
  printf 'ORPort 5001\nDataDirectory %s\nAddress 127.0.0.1\nNickname a%s\nAssumeReachable 1\n' $PWD/a$i $i > fp.tmp
  fp=$(tor -f fp.tmp --list-fingerprint 2>/dev/null | tail -1 | cut -d' ' -f2-)
  auth="$auth
DirAuthority a$i orport=500$i no-v2 v3ident=$v3 127.0.0.$i:700$i ${fp// /}"
done
for i in 1 2 3; do printf '%s\n' "$common$auth" "DataDirectory $PWD/a$i" "Nickname a$i" "Address 127.0.0.$i" "OutboundBindAddress 127.0.0.$i" "ORPort 127.0.0.$i:500$i" "DirPort 127.0.0.$i:700$i" "SocksPort 0" "AuthoritativeDirectory 1" "V3AuthoritativeDirectory 1" "ContactInfo x@invalid" "ExitRelay 0" "V3AuthNIntervalsValid 2" "TestingV3AuthInitialVotingInterval 20" "TestingV3AuthInitialVoteDelay 4" "TestingV3AuthInitialDistDelay 4" "V3AuthVotingInterval 20" "V3AuthVoteDelay 4" "V3AuthDistDelay 4" "TestingDirAuthVoteGuard *" "TestingDirAuthVoteHSDir *" "TestingMinExitFlagThreshold 0" "Log notice file $PWD/a$i.log" > a$i.rc; done
for i in 4 5 6 7; do mkdir -m 700 r$i; exit=0; [ $i -ge 6 ] && exit=1; printf '%s\n' "$common$auth" "DataDirectory $PWD/r$i" "Nickname r$i" "Address 127.0.0.$i" "OutboundBindAddress 127.0.0.$i" "ORPort 127.0.0.$i:500$i" "SocksPort 0" "ExitRelay $exit" "ExitPolicy accept *:*" "Log notice file $PWD/r$i.log" > r$i.rc; done
mkdir -m 700 hs c; printf '%s\n' "$common$auth" "DataDirectory $PWD/hs" "SocksPort 0" "HiddenServiceDir $PWD/hs/marbles" "HiddenServicePort 17556 127.0.0.1:17600" "Log notice file $PWD/hs.log" > hs.rc
printf '%s\n' "$common$auth" "DataDirectory $PWD/c" "SocksPort 127.0.0.1:9050" "Log notice file $PWD/c.log" > c.rc
for f in *.rc; do tor -f $f >/dev/null 2>&1 & done
for t in $(seq 75); do grep -q "Bootstrapped 100" c.log 2>/dev/null && break; sleep 1; done
echo "Tor bereit nach ${t}s"; tail -1 c.log; grep -q "Bootstrapped 100" c.log || { grep -h "warn" *.log | cut -c21-190 | sort | uniq -c | sort -rn | head -12; exit; }
name=$(cat hs/marbles/hostname); echo "Onion-Adresse: ${name:0:8}…"
M="/marbles --net regtest"; export MARBLES_PASSWORD=geheim-im-test
mkdir A B C; for d in A B C; do printf 'geheim-im-test\ngeheim-im-test\n' | $M --data $d wallet-new >$d.new 2>&1 || cat $d.new; done
$M --data A --no-listen --onion-port 17600 run > A.log 2>&1 & 
sleep 2; $M --data A generate 3
ip addr add 9.9.9.9/32 dev lo
$M --data C --listen 9.9.9.9:17556 --peer 127.0.0.1:1 run > C.log 2>&1 &
s=$SECONDS
$M --data B --tor --only-peers --peer $name --peer 9.9.9.9 run > B.log 2>&1 &
for t in $(seq 40); do grep -q "Node läuft" B.log && break; sleep 0.5; done
for t in $(seq 55); do
  [ -z "$o" ] && $M --data B peers 2>/dev/null | grep -q onion && o=$((SECONDS-s))
  [ -z "$e" ] && $M --data B peers 2>/dev/null | grep -q "9.9.9.9" && e=$((SECONDS-s))
  [ -n "$o$c" ] || { timeout 8 curl -s -m 8 --socks5-hostname 127.0.0.1:9050 http://$name:17556/ >/dev/null 2>&1; r=$?; [ $r = 52 -o $r = 56 -o $r = 1 ] && c="$((SECONDS-s)) (curl $r)"; }
  [ -n "$o" -a -n "$e" ] && break; sleep 1; done
echo "Marbles über Onion nach: ${o:-nie}s, über Tor-Ausgang nach: ${e:-nie}s, curl über Onion nach: ${c:-nie}"
sleep 2; $M --data B status | sed -n 2p; $M --data B peers | cut -c1-8,57-; echo "A sieht: $($M --data A peers)"; echo "C sieht: $($M --data C peers)"
grep -hE "warn|HS_DESC|rend" hs.log c.log | cut -c21-200 | sort | uniq -c | sort -rn | head -12; cat B.log C.log
echo "--- Tor beenden"; pkill -f "tor -f c.rc"; for t in 1 2 3 4 5 6 7 8; do sleep 1; [ -z "$($M --data B peers)" ] && break; done; echo "Peers danach: $($M --data B peers | grep -c .)"; tail -1 B.log
