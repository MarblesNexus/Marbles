"""Modell der zweiten Ebene aus ZWEITE-EBENE.md: Größen und Angriffe.

Ein Angreifer baut zufällige Zahlungen aus allem, was er kennt. Geprüft wird, ob der
Ehrliche rechtzeitig bekommt, was ihm zusteht, auch wenn der Angreifer nie aufhört. Zur Gegenprobe wird je eine Regel
abgeschaltet: Dann MUSS das Modell Verluste finden, sonst prüft es nichts.
Unterschriften und Hashes gelten hier als unfälschbar, Gebühren sind null.

Aufruf: python3 sim/layer2.py [LÄUFE]
"""
import random
import sys
from collections import namedtuple
from concurrent.futures import ProcessPoolExecutor

# keys: alle müssen unterschreiben. after: Wartezeit. secrets: alle müssen gezeigt werden.
# fixed: die ersten Ausgänge der Zahlung. above: lose Unterschrift mit höherer Nummer.
Cond = namedtuple("Cond", "keys after secrets fixed above tag", defaults=((), 0, (), None, None, None))
Coin = namedtuple("Coin", "amount address height")
DELAY = 6
LATENCY = 3  # so spät reagiert der Ehrliche höchstens


class Chain:
    def __init__(self, broken=None):
        self.height, self.coins, self.next, self.broken = 0, {}, 0, broken

    def add(self, amount, address):
        self.coins[self.next] = Coin(amount, address, self.height)
        self.next += 1
        return self.next - 1

    def spend(self, who, ins, outs):
        """ins: [(Coin-Nummer, Bedingung, lose Unterschrift oder None)]. Prüft alle Regeln."""
        if len({i for i, _, _ in ins}) < len(ins) or any(i not in self.coins for i, _, _ in ins):
            return False
        coins = [self.coins[i] for i, _, _ in ins]
        if any(a <= 0 for a, _ in outs) or sum(c.amount for c in coins) < sum(a for a, _ in outs):
            return False
        for place, ((_, c, loose), coin) in enumerate(zip(ins, coins)):
            if c not in coin.address or not set(c.secrets) <= who.secrets:
                return False
            if self.height < coin.height + c.after and self.broken != "wait":
                return False
            special = c.fixed is not None or c.above is not None
            if special and self.broken != "first":
                if place != 0 or sum(o.address == coin.address for o in coins) != 1:
                    return False
            if c.fixed is not None and tuple(outs[: len(c.fixed)]) != c.fixed:
                return False
            if c.above is None:
                if not set(c.keys) <= who.keys:
                    return False
            else:
                if loose is None or loose not in who.signed:
                    return False
                tag, number, out = loose
                if tag != c.tag and self.broken != "tag":
                    return False
                if number <= c.above and self.broken != "number":
                    return False
                if outs[0] != out:
                    return False
        for i, _, _ in ins:
            del self.coins[i]
        for amount, address in outs:
            self.add(amount, address)
        return True


class Party:
    def __init__(self, *keys):
        self.keys, self.secrets, self.signed = set(keys), set(), set()

    def owns(self, address):
        return any(set(c.keys) <= self.keys and c.keys and not c.secrets and c.fixed is None and c.above is None for c in address)


def pay_to(key):
    return (Cond(keys=(key,)),)


class Channel:
    """Kanal zwischen Gastgeber H und einem Nutzer. Stand n: Der Nutzer hat balances[n]."""

    def __init__(self, i, user, total, balances):
        self.tag, self.user, self.total, self.balances = f"k{i}", user, total, balances
        self.secret = f"s{i}"

    def state(self, n):
        mine = self.balances[n]
        fixed = tuple((a, pay_to(k)) for a, k in ((mine, self.user), (self.total - mine, "H")) if a)
        both = Cond(keys=("H", self.user), above=n, tag=self.tag)
        return (both, Cond(after=DELAY, fixed=fixed), Cond(keys=("H",), secrets=(self.secret,)))

    def loose(self, n):
        return (self.tag, n, (self.total, self.state(n)))

    def last(self):
        return len(self.balances) - 1


def tree(channels):
    """Adresse des Baums und alle Adressen darin."""
    if len(channels) == 1:
        a = channels[0].state(0)
        return a, [a]
    half = len(channels) // 2
    (l, ls), (r, rs) = tree(channels[:half]), tree(channels[half:])
    fixed = ((sum(c.total for c in channels[:half]), l), (sum(c.total for c in channels[half:]), r))
    a = (Cond(fixed=fixed), Cond(keys=("H",), secrets=tuple(c.secret for c in channels)))
    return a, [a, *ls, *rs]


def attack(rng, chain, evil, seen, gifts):
    """Eine zufällige Zahlung. Was übrig bleibt, nimmt der Angreifer."""
    if gifts and rng.random() < 0.1:  # eigenes Geld auf eine fremde Adresse, um Doppelte zu schaffen
        chain.add(rng.choice((4, 8)), rng.choice(seen))
        return
    ins, outs = [], []
    locked = [i for i, c in chain.coins.items() if len(c.address) > 1]
    pool = locked if locked and rng.random() < 0.9 else sorted(chain.coins)
    for i in rng.sample(pool, min(len(pool), rng.choice((1, 1, 2, 3)))):
        c = rng.choice(chain.coins[i].address)
        loose = None
        if c.above is not None:
            if not evil.signed:
                continue
            fitting = [s for s in sorted(evil.signed, key=str) if s[0] == c.tag]
            loose = rng.choice(fitting if fitting and rng.random() < 0.8 else sorted(evil.signed, key=str))
        ins.append((i, c, loose))
        if not outs:
            outs = list(c.fixed or ([loose[2]] if loose else []))
    if not ins:
        return
    rest = sum(chain.coins[i].amount for i, _, _ in ins) - sum(a for a, _ in outs)
    if rest > 0:
        outs.append((rest, pay_to("X")))
    chain.spend(evil, ins, outs)


def defend(chain, me, channels, unfold):
    """Was die Wallet tut: neuesten Stand einreichen, Fertiges abholen."""
    for i, coin in list(chain.coins.items()):
        if i not in chain.coins or me.owns(coin.address):
            continue
        for c in coin.address:  # fertig geräumt: alle Codes bekannt
            if c.secrets and set(c.keys) <= me.keys and set(c.secrets) <= me.secrets:
                chain.spend(me, [(i, c, None)], [(coin.amount, pay_to(min(me.keys)))])
                break
        if i not in chain.coins:
            continue
        for ch in channels:
            tagged = [c for c in coin.address if c.tag == ch.tag]
            if tagged and tagged[0].above < ch.last():
                need = ch.total - coin.amount  # fehlt nur, wenn der Angreifer zu wenig einzahlt
                if need <= 0:
                    chain.spend(me, [(i, tagged[0], ch.loose(ch.last()))], [ch.loose(ch.last())[2]])
            elif tagged:
                settle = coin.address[1]
                chain.spend(me, [(i, settle, None)], list(settle.fixed))
        if i in chain.coins and unfold and coin.address[0].fixed and not coin.address[0].after:
            chain.spend(me, [(i, coin.address[0], None)], list(coin.address[0].fixed))


def run(seed, broken, honest_host):
    rng = random.Random(seed)
    chain = Chain(broken)
    channels = []
    for i in range(4):
        # Gleiche Beträge und dieselbe Auszahlungsadresse: der schlimmste Fall.
        user = "U" if i < 2 and not honest_host else "X"
        balances = [0] + [rng.choice((1, 4, 7, 8)) for _ in range(rng.randint(1, 4))]
        if not honest_host and i == 1 and rng.random() < 0.7:
            balances = channels[0].balances
        channels.append(Channel(i, user, 8, balances))
    root, seen = tree(channels)
    seen += [c.state(n) for c in channels for n in range(len(c.balances))]
    chain.add(32, root)
    honest, evil = (Party("H"), Party("X")) if honest_host else (Party("U"), Party("H", "X"))
    for c in channels:
        # Jeder Stand ist von beiden unterschrieben. Der Angreifer hat alle aufgehoben.
        evil.signed |= {c.loose(n) for n in range(1, len(c.balances))}
        honest.signed.add(c.loose(c.last()))
        if c.user == "X":
            evil.secrets.add(c.secret)
    gone = [c for c in channels if honest_host and rng.random() < 0.5]
    honest.secrets |= {c.secret for c in gone}  # Nutzer ist ausgezogen und schon bezahlt
    if honest_host:
        due = 32 - sum(c.balances[-1] for c in channels if c not in gone)
        mine = channels
    else:
        mine = channels[:2]
        due = sum(c.balances[-1] for c in mine)
    leave = rng.randint(0, 25)
    gifts = rng.random() < 0.3  # Geschenke verdecken Verluste, deshalb nicht immer
    for _ in range(leave + 30):
        chain.height += 1
        for _ in range(rng.randint(0, 12)):
            attack(rng, chain, evil, seen, gifts)
        if chain.height % LATENCY == 0:
            defend(chain, honest, mine, chain.height >= leave)
    return sum(c.amount for c in chain.coins.values() if honest.owns(c.address)) >= due


def sizes():
    key, sig = 1952, 3309
    one, two = 1 + key + sig, 2 * (1 + key + sig)
    body = lambda ins, outs: 24 + 36 * ins + 41 * outs
    cond = lambda keys, extra=0: 4 + 1 + 32 + 2 + 4 + 33 * keys + extra  # ein Nachbar im Merkle-Baum
    simple = body(1, 2) + cond(1) + one
    pair = simple + body(1, 2) + cond(2) + two
    print(f"Normale Zahlung                      {simple:7} Bytes")
    print(f"Heutiger Kanal, auf und zu           {pair:7} Bytes")
    for n in (16, 256, 512):
        sweep = body(1, 1) + cond(1, 32 * n) + one + 32 * n
        each = (simple + sweep) / n
        print(f"Gruppe mit {n:3}, auf und geräumt      {each:7.0f} Bytes je Nutzer ({pair / each:.0f}-mal weniger)")
    n, depth = 256, 4
    level = body(1, 4) + cond(0, 32 + 2)
    # Stand einreichen mit eigenem Coin für die Gebühr, dann Auszahlung
    state = body(2, 2) + cond(2, 8 + 32) + 32 + two + cond(1) + one
    settle = body(1, 2) + cond(0, 32 + 2 + 4)
    weight = depth * (level + 3000) + state + settle + 1000
    print(f"Allein aus einer 256er-Gruppe raus   {depth * level + state + settle:7} Bytes, mindestens {weight / 1e8:.5f} Marbles")
    print(f"Alle gleichzeitig raus: {1_000_000 // (state + settle + level // 3)} Kanäle je Block")
    print(f"Wächter speichert je Kanal rund {two + 200} Bytes, egal wie viele Zahlungen")


def losses(case):
    broken, host, runs = case
    return sum(not run(s, broken, host) for s in range(runs))


if __name__ == "__main__":
    runs = int(sys.argv[1]) if len(sys.argv) > 1 else 4000
    sizes()
    fine = True
    cases = [(broken, host) for broken in (None, "wait", "first", "tag", "number") for host in (False, True)]
    with ProcessPoolExecutor(3) as pool:
        results = pool.map(losses, [(*case, runs) for case in cases])
        for (broken, host), bad in zip(cases, results):
            who = "ehrlicher Gastgeber" if host else "ehrlicher Nutzer"
            print(f"Regel aus: {broken or 'keine':7} {who:20} {bad:5} Verluste in {runs}")
            fine &= (bad > 0) == (broken is not None)
    sys.exit(not fine)
