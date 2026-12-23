#!/bin/sh
# Sets up or updates a public Marbles node on a Linux server:
#   curl -fsSL https://marbles.nexus/node.sh | sudo sh
# Removes it again:
#   curl -fsSL https://marbles.nexus/node.sh | sudo sh -s remove
# Makes it a host for Marble Run too, so that others can pay each other within seconds. It asks
# three questions first, and Enter is a good answer to each:
#   curl -fsSL https://marbles.nexus/node.sh | sudo sh -s host
# The same without questions:
#   ... | sudo sh -s host [NAME] [--to ADDRESS,ADDRESS] [--keep AMOUNT] [--mine]
#
# It loads one package from the same website, compares its checksum and sets up a service that
# keeps running. A node does not mine and has no wallet. A host has one, and it mines only if you
# say so. The address of the server becomes known to everyone, that is what a public node is for.
set -eu

base=https://marbles.nexus/download
version=@VERSION@
file=marbles-$version-terminal-linux.tar.gz
sum=@terminal-linux@
data=/var/lib/marbles
kept=/root/marbles-host-wallet

stop() {
    echo "$1" >&2
    exit 1
}

main() {
    [ "$(id -u)" = 0 ] || stop "Please run this line with sudo."
    [ "$(uname -s)" = Linux ] && [ -d /run/systemd/system ] || stop "This needs a Linux server with systemd, for example Debian, Ubuntu or Fedora."
    case "${1:-}" in
        "") add ;;
        host)
            shift
            read_options "$@"
            add host "$name" ;;
        remove) remove ;;
        *) stop "Unknown word: $1. There is only: host, remove" ;;
    esac
}

read_options() {
    name= to= keep= mine= answered=
    while [ $# -gt 0 ]; do
        case "$1" in
            --to | --keep) [ -n "${2:-}" ] || stop "Something is missing after $1. Nothing was changed." ;;
        esac
        case "$1" in
            --to) to=$(echo "$2" | tr ',' ' '); answered=yes; shift ;;
            --keep) keep=$2; answered=yes; shift ;;
            --mine) mine=yes; answered=yes ;;
            -*) stop "Unknown option: $1. There is only: --to, --keep, --mine" ;;
            *) name=$1 ;;
        esac
        shift
    done
}

# All questions come before the work: whoever stops here has changed nothing.
ask() {
    mkdir -p "$work/ask/instant"
    [ ! -e $data/instant/payout.txt ] || cp $data/instant/payout.txt "$work/ask/instant/"
    if [ -n "$answered" ]; then
        MARBLES_TRY=$work sh "$work/server/marbles-host" set "$to" "$keep" "$mine" </dev/null || stop "Nothing was changed."
    elif [ ! -e $data/instant/payout.txt ] && (exec </dev/tty) 2>/dev/null; then
        echo
        echo "This sets up a host for Marble Run on this server. It takes about five minutes."
        echo "Three questions first. Enter always takes what is in brackets."
        MARBLES_TRY=$work sh "$work/server/marbles-host" settings </dev/tty || stop "Nothing was changed."
    else
        return 0
    fi
    MARBLES_WISH=$work/ask/instant/payout.txt
    export MARBLES_WISH
}

add() {
    [ "$(uname -m)" = x86_64 ] || stop "There is no finished program for this processor yet. The source code is on https://marbles.nexus"
    libc=$(getconf GNU_LIBC_VERSION 2>/dev/null | cut -d. -f2) || true
    [ "${libc:-0}" -ge 34 ] || stop "This Linux is too old for the finished program. It needs glibc 2.34, for example Ubuntu 22.04 or Debian 12."
    [ "$(awk '/^MemTotal/ {print $2}' /proc/meminfo)" -ge 850000 ] || stop "The node needs a server with at least 1 GB of memory."

    work=$(mktemp -d)
    trap 'rm -rf "$work"' EXIT
    trap 'exit 1' HUP INT TERM
    echo "Downloading Marbles $version ..."
    curl -q --fail --show-error --silent --proto '=https' --output "$work/$file" "$base/$file" || stop "The download failed. Nothing was changed."
    found=$(sha256sum "$work/$file")
    [ "${found%% *}" = "$sum" ] || stop "The checksum is wrong. Nothing was changed."
    tar -xzf "$work/$file" -C "$work" --no-same-owner
    cp "$work/marbles" "$work/server/"
    [ "${1:-}" != host ] || ask
    sh "$work/server/public.sh" </dev/null
    if [ "${1:-}" != host ] && [ ! -e /etc/systemd/system/marbles-host.service ]; then
        check
    else
        sh "$work/server/host.sh" "${2:-}" </dev/null
        echo
    fi
    echo "To update, use the same line again. To remove the node, put this at its end: -s remove"
}

# Other nodes only call back if the server can be reached.
check() {
    echo "Waiting up to two minutes for a call from outside ..."
    tries=0
    while [ $tries -lt 24 ]; do
        if /usr/local/bin/marbles --lang de --data $data peers 2>/dev/null | grep -q eingehend; then
            echo "Your node can be reached from outside. Thank you for making the network stronger!"
            return
        fi
        tries=$((tries + 1))
        sleep 5
    done
    echo "Nobody has called yet. That can take longer while the network is small. If your provider"
    echo "has a firewall of its own, open TCP port 17555 there. To look again later:"
    echo "  sudo marbles --data $data peers"
}

remove() {
    [ -e /etc/marbles.conf ] || stop "There is no public Marbles node here."
    grep -q -e '--public' /etc/marbles.conf || stop "This is a private node, not one from this script. Nothing was changed."
    # Never delete money.
    if [ -e /etc/systemd/system/marbles-host.service ]; then
        grep -qs '^closed ' $data/instant/host.txt || ! ls $data/instant/open $data/instant/*.channel 2>/dev/null | grep -q . || stop "This is a host, and customers still have channels with it. First pay everything out with: sudo marbles-host stop
Nothing was changed."
        systemctl disable -q --now marbles-host 2>/dev/null || true
        (umask 077; mkdir -p $kept; cp -p $data/wallet.txt /etc/marbles-host.password $kept/)
        [ -s $kept/wallet.txt ] || stop "The wallet could not be copied to $kept."
        rm -f /etc/systemd/system/marbles-host.service /etc/marbles-host.* /usr/local/bin/marbles-host $data/wallet.txt /etc/systemd/system/marbles.service.d/mining.conf
        rmdir /etc/systemd/system/marbles.service.d 2>/dev/null || true
        if command -v ufw >/dev/null; then
            ufw delete allow 17557/tcp >/dev/null 2>&1 || true
        elif command -v firewall-cmd >/dev/null && firewall-cmd --state >/dev/null 2>&1; then
            firewall-cmd -q --remove-port=17557/tcp || true
            firewall-cmd -q --permanent --remove-port=17557/tcp || true
        fi
        echo "The wallet of the host and its password are now in $kept. Your 24 words open it anywhere."
    fi
    [ ! -e $data/wallet.txt ] || stop "There is a wallet on this server. Nothing was changed."
    systemctl disable -q --now marbles 2>/dev/null || true
    rm -f /etc/systemd/system/marbles.service /etc/marbles.conf /usr/local/bin/marbles
    systemctl daemon-reload
    if grep -qs '^# Marbles node, begin' /etc/tor/torrc; then
        sed -i '/^# Marbles node, begin/,/^# Marbles node, end/d' /etc/tor/torrc
        systemctl restart tor 2>/dev/null || true
        rm -rf /var/lib/tor/marbles
    fi
    if command -v ufw >/dev/null; then
        ufw delete allow 17555/tcp >/dev/null 2>&1 || true
    elif command -v firewall-cmd >/dev/null && firewall-cmd --state >/dev/null 2>&1; then
        firewall-cmd -q --remove-port=17555/tcp || true
        firewall-cmd -q --permanent --remove-port=17555/tcp || true
    fi
    rm -rf $data
    userdel marbles 2>/dev/null || true
    echo "Done. The node and its copy of the chain are gone. Tor stays installed if it is there."
}

# Last line on purpose: a download that breaks off does nothing.
main "$@"
