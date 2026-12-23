#!/bin/sh
# Sets up a public Marbles node on a rented server: anyone may find it and connect, over IPv4
# and IPv6. No wallet, no mining, all old blocks, so newcomers can start from it. If Tor is
# available, it also gets an onion address for people who do not want to show their own address.
# Run it again to update. The files marbles and marbles.service lie next to it.
#   sudo sh public.sh [OPTION ...]     more options for `marbles run`
set -eu
[ "$(id -u)" = 0 ] || { echo "Please run this with sudo." >&2; exit 1; }
[ -d /run/systemd/system ] || { echo "This needs a Linux with systemd." >&2; exit 1; }
port=17555
onion_port=17600   # only on this machine, Tor delivers here
torrc=/etc/tor/torrc
program=/usr/local/bin/marbles
conf=/etc/marbles.conf
here=$(cd "$(dirname "$0")" && pwd)

if [ -e $conf ] && ! grep -q -e '--public' $conf; then
    echo "Marbles is already set up here as a private node, see $conf. Nothing was changed." >&2
    exit 1
fi

# The onion address is a bonus. Without it the node works all the same.
add_tor() {
    ours=
    command -v tor >/dev/null || {
        ours=yes
        if command -v apt-get >/dev/null; then
            apt-get -qq update && DEBIAN_FRONTEND=noninteractive apt-get -qq -y install --no-install-recommends tor
        elif command -v dnf >/dev/null; then
            dnf -y -q install tor
        fi
    } >/dev/null 2>&1 || true
    command -v tor >/dev/null && [ -e $torrc ] || return 1
    if ! grep -q '^HiddenServiceDir /var/lib/tor/marbles/' $torrc; then
        cp -p $torrc $torrc.before-marbles
        {
            echo
            echo "# Marbles node, begin"
            # Our own Tor only accepts for Marbles. One that was here before keeps its settings.
            [ -z "$ours" ] || echo "SocksPort 0"
            echo "HiddenServiceDir /var/lib/tor/marbles/"
            echo "HiddenServicePort $port 127.0.0.1:$onion_port"
            echo "# Marbles node, end"
        } >> $torrc
        systemctl enable -q tor 2>/dev/null || true
        if ! systemctl restart tor 2>/dev/null; then
            mv $torrc.before-marbles $torrc
            systemctl restart tor 2>/dev/null || true
            return 1
        fi
        rm -f $torrc.before-marbles
    fi
}

echo "Setting up the node ..."
onion=--onion-port\ $onion_port
add_tor || onion=
id marbles >/dev/null 2>&1 || useradd --system --home-dir /var/lib/marbles --no-create-home --shell /usr/sbin/nologin marbles
[ ! -e $program ] || cp -p $program $program.old
install -m 755 "$here/marbles" $program
install -m 644 "$here/marbles.service" /etc/systemd/system/marbles.service
# Your own changes to the options survive an update. Older versions named the test network here,
# and would stay there when the real one starts.
[ ! -e $conf ] || sed -i 's/--net testnet[0-9]* //' $conf
if [ ! -e $conf ] || [ $# -gt 0 ]; then
    echo "MARBLES_OPTIONS=--listen [::]:$port --public $onion $*" > $conf
fi

# Only this port is added, existing rules stay as they are.
if command -v ufw >/dev/null; then
    ufw allow $port/tcp comment "Marbles node" >/dev/null
elif command -v firewall-cmd >/dev/null && firewall-cmd --state >/dev/null 2>&1; then
    firewall-cmd -q --add-port=$port/tcp
    firewall-cmd -q --permanent --add-port=$port/tcp
fi

systemctl daemon-reload
systemctl enable -q marbles
systemctl restart marbles
sleep 5
if ! systemctl is-active -q marbles; then
    journalctl -u marbles -n 5 --no-pager -o cat >&2 || true
    if [ -e $program.old ]; then
        mv $program.old $program
        systemctl restart marbles || true
        echo "The new version did not start. The old one is back." >&2
    else
        systemctl disable -q --now marbles || true
        echo "The node did not start, see above. It is switched off again." >&2
    fi
    exit 1
fi
rm -f $program.old
echo "Done. The node is running and starts again with the server."
[ -z "$onion" ] || [ ! -s /var/lib/tor/marbles/hostname ] || echo "Onion address: $(cat /var/lib/tor/marbles/hostname)"
