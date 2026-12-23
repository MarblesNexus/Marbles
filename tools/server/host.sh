#!/bin/sh
# Turns a public node (see public.sh) into a host for Marble Run, so that people nearby and far
# away can pay each other within seconds. A host keeps some Marbles of its own ready and earns the
# Marble Toll, a small fee for every payment it passes on. It can never take the money of its customers.
# Its wallet is open on this server: only put on it what you could bear to lose.
# Run it again to update, the wallet stays.
#   sudo sh host.sh [NAME]     NAME: how others reach this server, if its address is not enough
# MARBLES_WISH names a file with the answers from `marbles-host settings`, see node.sh.
set -eu
[ "$(id -u)" = 0 ] || { echo "Please run this with sudo." >&2; exit 1; }
[ -e /etc/marbles.conf ] && grep -q -e '--public' /etc/marbles.conf || { echo "A host needs a public Marbles node first, see public.sh." >&2; exit 1; }
port=17557
data=/var/lib/marbles
secret=/etc/marbles-host.password
words=/root/marbles-host-words.txt
conf=/etc/marbles-host.conf
here=$(cd "$(dirname "$0")" && pwd)
marbles() { setpriv --reuid marbles --regid marbles --clear-groups /usr/local/bin/marbles --lang en --data $data "$@"; }
umask 077

is_private() {
    case "$1" in
        "" | 10.* | 127.* | 169.254.* | 192.168.* | 172.1[6-9].* | 172.2[0-9].* | 172.3[01].* | 100.6[4-9].* | 100.[7-9][0-9].* | 100.1[01][0-9].* | 100.12[0-7].*) ;;
        *) return 1 ;;
    esac
}

# How others reach this server: what you said, what you said last time, or its own address. Some providers
# keep that address to themselves. Then our website tells where the call came from, as every website could.
name=${1:-}
[ -n "$name" ] || name=$(sed -n 's/^MARBLES_NAME=//p' $conf 2>/dev/null || true)
[ -n "$name" ] || name=$(ip -4 route get 1.1.1.1 2>/dev/null | sed -n 's/.* src \([0-9.]*\).*/\1/p')
[ -n "${1:-}" ] || ! is_private "$name" || name=$(curl -q -4 --fail --silent --max-time 20 --proto '=https' https://marbles.nexus/cdn-cgi/trace | sed -n 's/^ip=//p' || true)
if is_private "$name"; then
    echo "This server does not know its public address. Put it, or a name that leads to it, at the end of the line:" >&2
    echo "  ... | sudo sh -s host NAME" >&2
    exit 1
fi
case "$name" in
    *[!A-Za-z0-9.-]*) echo "This is not an address or a name: $name" >&2; exit 1 ;;
esac

# The words are the money. If this step breaks off, there is no wallet yet and it starts over.
if [ ! -e $data/wallet.txt ]; then
    head -c 24 /dev/urandom | base64 > $secret
    cat $secret $secret | marbles wallet-new > $words.new
    mv $words.new $words
fi
[ -e $secret ] || { echo "$secret is missing. Put the password of the wallet there." >&2; exit 1; }
grep -qs '^MARBLES_HOST=' $conf || echo "MARBLES_HOST=" > $conf
sed -i '/^MARBLES_NAME=/d' $conf
echo "MARBLES_NAME=$name" >> $conf

install -m 755 "$here/marbles-host" /usr/local/bin/marbles-host
install -m 644 "$here/marbles-host.service" /etc/systemd/system/marbles-host.service
if command -v ufw >/dev/null; then
    ufw allow $port/tcp comment "Marbles host" >/dev/null
elif command -v firewall-cmd >/dev/null && firewall-cmd --state >/dev/null 2>&1; then
    firewall-cmd -q --add-port=$port/tcp
    firewall-cmd -q --permanent --add-port=$port/tcp
fi
# The same onion address as the node, only one more port.
if grep -qs '^HiddenServiceDir /var/lib/tor/marbles/' /etc/tor/torrc && ! grep -q "^HiddenServicePort $port " /etc/tor/torrc; then
    sed -i "\#^HiddenServiceDir /var/lib/tor/marbles/#a HiddenServicePort $port 127.0.0.1:$port" /etc/tor/torrc
    systemctl reload tor 2>/dev/null || systemctl restart tor 2>/dev/null || true
fi

systemctl daemon-reload
systemctl stop marbles-host 2>/dev/null || true
if [ -s "${MARBLES_WISH:-}" ]; then
    # shellcheck disable=SC2046
    marbles payout-set "$(sed -n 's/^keep //p' "$MARBLES_WISH" | awk '{ printf "%.8f", $1 / 100000000 }')" $(sed -n 's/^to //p' "$MARBLES_WISH") || echo "The payout stays as it was."
    # shellcheck disable=SC2046
    marbles payout-mine $(sed -n 's/^mine \([a-z]*\) \([0-9]*\) .*/\1 \2/p' "$MARBLES_WISH" | grep . || echo off) >/dev/null
fi
/usr/local/bin/marbles-host room
# The node may still be reading its copy of the chain.
tries=0
until marbles status >/dev/null 2>&1; do
    tries=$((tries + 1))
    [ $tries -lt 60 ] || { echo "The node does not answer. Look at it with: journalctl -u marbles" >&2; exit 1; }
    sleep 2
done
onion=$(cat /var/lib/tor/marbles/hostname 2>/dev/null || true)
first=
[ -s $conf.code ] || first=yes
{ cat $secret; echo "host $name:$port"; [ -z "$onion" ] || echo "host $onion:$port"; echo quit; } \
    | marbles --host --listen "[::]:$port" instant | grep + > $conf.code || true
[ -s $conf.code ] || { echo "The host did not start, please try again." >&2; exit 1; }
systemctl enable -q marbles-host
rm -f $data/instant/host.txt
systemctl start marbles-host 2>/dev/null || true
# It writes down how it is doing as soon as it is ready.
tries=0
while [ ! -e $data/instant/host.txt ] && [ $tries -lt 30 ]; do
    tries=$((tries + 1))
    sleep 1
done
if [ ! -e $data/instant/host.txt ]; then
    journalctl -u marbles-host -n 5 --no-pager -o cat >&2 || true
    echo "The host did not start, see above." >&2
    exit 1
fi

echo
echo "Your host is running. Three things are left to do:"
if [ -e $words ]; then
    echo "1. Write down the 24 words of its wallet:   sudo marbles-host words"
else
    echo "1. Write down the 24 words of its wallet. You have done that already."
fi
echo "2. Send it some Marbles, it lends a twentieth of what it has to each customer:"
echo "     $(marbles address)"
echo "3. Tell others how to find it. This is no secret:"
sed 's/^/     /' $conf.code
echo
marbles payout
echo "To change that: sudo marbles-host settings"
echo "To see how it is doing: sudo marbles-host"
echo
if [ -n "$first" ]; then marbles-host check; else marbles-host check once; fi
