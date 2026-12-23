#!/bin/sh
# Richtet eine Marbles-Node als Dienst ein, ohne Mining. Erneut aufrufen aktualisiert sie.
# Aufruf: sudo sh install.sh LISTEN_IP ERLAUBTES_NETZ [PEER ...]
# Beispiel: sudo sh install.sh 10.0.0.5 10.0.0.0/24 10.0.0.6
set -eu
[ "$(id -u)" = 0 ] || { echo "Bitte mit sudo starten" >&2; exit 1; }
[ $# -ge 2 ] || { echo "Aufruf: sudo sh install.sh LISTEN_IP ERLAUBTES_NETZ [PEER ...]" >&2; exit 1; }
listen=$1 net=$2
shift 2
port=17555
here=$(cd "$(dirname "$0")" && pwd)
options="--listen $listen:$port"
for peer in "$@"; do options="$options --peer $peer"; done
# Mit festen Peers bleibt die Node unter sich: Sie wählt niemanden sonst an.
[ $# = 0 ] || options="$options --only-peers"

id marbles >/dev/null 2>&1 || useradd --system --home-dir /var/lib/marbles --no-create-home --shell /sbin/nologin marbles
install -m 755 "$here/marbles" /usr/local/bin/marbles
install -m 644 "$here/marbles.service" /etc/systemd/system/marbles.service
echo "MARBLES_OPTIONS=$options" > /etc/marbles.conf
if command -v restorecon >/dev/null; then restorecon /usr/local/bin/marbles /etc/systemd/system/marbles.service /etc/marbles.conf; fi

# Nur das angegebene Netz darf herein. Bestehende Regeln bleiben unberührt.
if command -v firewall-cmd >/dev/null && firewall-cmd --state >/dev/null 2>&1; then
    rule="rule family=ipv4 source address=$net port port=$port protocol=tcp accept"
    firewall-cmd -q --add-rich-rule="$rule"
    firewall-cmd -q --permanent --add-rich-rule="$rule"
fi

systemctl daemon-reload
systemctl enable -q marbles
systemctl restart marbles
sleep 5
systemctl --no-pager --lines=5 status marbles
