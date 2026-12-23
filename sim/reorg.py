#!/usr/bin/env python3
"""Vergleicht Bremsen gegen späte Umschreibungen der Kette.

Keine Bremse   schwerste Kette gewinnt sofort (Bitcoin)
Wartezeit xF   ersetzt ein Zweig mehr als 10 Blöcke, muss er F mal so lange, wie er
               umschreibt, öffentlich und ohne Unterbrechung vorne liegen
Faktor (MESS)  der Zweig braucht ein Vielfaches der Arbeit (Ethereum Classic 2020)

Vereinfacht: feste Schwierigkeit, keine Laufzeiten im Netz, 1 Block pro Minute
bei voller ehrlicher Rechenleistung. Zeiten in Minuten.
"""
import random
from concurrent.futures import ProcessPoolExecutor

FREE, CAP, LIMIT = 10, 1440, 7 * 1440


def wait(rule, depth):
    return min(rule[1] * depth, CAP) if rule[0] == "wait" and depth > FREE else 0


def factor(rule, depth):
    """Kurve nach ECIP-1100, Alter des Zweigs hier als Tiefe * 60 s."""
    if rule[0] != "mess":
        return 1.0
    x = min(depth * 60, 25132)
    return (128 + (3 * x**2 - 2 * x**3 // 25132) * 3840 // 25132**2) / 128


def race(rule, own_rate, rival_rate, own, rival, t, may_reveal, rng):
    """Bis der Rivale `own` ablöst. Liefert die Dauer oder None."""
    since = need = None
    while t < LIMIT:
        dt = rng.expovariate(own_rate + rival_rate)
        if since is not None and t + dt >= since + need:
            return since + need
        t += dt
        if rng.random() < own_rate / (own_rate + rival_rate):
            own += 1
        else:
            rival += 1
        ahead = rival > own * factor(rule, own) and may_reveal(own)
        if not ahead:
            since = None
        elif since is None:
            since, need = t, wait(rule, own)
            if need == 0:
                return t
    return None


def attack(args):
    rule, power, confirmations, trials, seed = args
    rng = random.Random(seed)
    out = [race(rule, 1, power, 0, 0, 0, lambda own: own >= confirmations, rng) for _ in range(trials)]
    return summary(out)


def heal(args):
    """Netz war `split` Minuten geteilt. Wann sind beide Seiten wieder einig?"""
    rule, share, split, trials, seed = args
    rng = random.Random(seed)
    out = []
    for _ in range(trials):
        a = sum(1 for _ in arrivals(share, split, rng))
        b = sum(1 for _ in arrivals(1 - share, split, rng))
        t, since, need, leader, done = 0.0, None, None, None, None
        while t < LIMIT:
            low, high = min(a, b), max(a, b)
            now = None if a == b else a > b
            ok = now is not None and high > low * factor(rule, low)
            if not ok or now != leader:
                since = None
            leader = now
            if ok and since is None:
                since, need = t, wait(rule, low)
            dt = rng.expovariate(1)
            if since is not None and t + dt >= since + need:
                done = since + need
                break
            t += dt
            if rng.random() < share:
                a += 1
            else:
                b += 1
        out.append(done)
    return summary(out)


def arrivals(rate, span, rng):
    t = rng.expovariate(rate)
    while t < span:
        yield t
        t += rng.expovariate(rate)


def summary(out):
    done = sorted(x for x in out if x is not None)
    pick = lambda q: done[int(q * (len(done) - 1))] if done else None
    return len(done) / len(out), pick(0.5), pick(0.95)


RULES = [("keine Bremse", ("none",)), ("Wartezeit x1", ("wait", 1)), ("Wartezeit x3", ("wait", 3)),
         ("Wartezeit x6", ("wait", 6)), ("Faktor (MESS)", ("mess",))]
h = lambda m: "   –  " if m is None else f"{m / 60:5.1f}h"

if __name__ == "__main__":
    attacks = [(p, z) for p in (1.2, 2, 5) for z in (10, 60)]
    splits = [(0.5, 60), (0.5, 360), (0.7, 360)]
    with ProcessPoolExecutor(8) as pool:
        ja = {(n, c): pool.submit(attack, (r, *c, 1000, 1)) for n, r in RULES for c in attacks}
        jh = {(n, c): pool.submit(heal, (r, *c, 400, 2)) for n, r in RULES for c in splits}
        print("ANGRIFF: Erfolg binnen 7 Tagen, mittlere Dauer. Kosten = Dauer x Angreiferleistung")
        for p, z in attacks:
            print(f" Angreifer {p}x so stark wie alle Ehrlichen, Händler wartet {z} Blöcke")
            for n, _ in RULES:
                ok, med, _ = ja[n, (p, z)].result()
                print(f"   {n:14} {ok:4.0%}  {h(med)}")
        print("HEILUNG nach ehrlicher Netztrennung: wieder einig binnen 7 Tagen, Median, 95 %")
        for s, d in splits:
            print(f" {s:.0%}/{1 - s:.0%} getrennt für {d // 60} h")
            for n, _ in RULES:
                ok, med, late = jh[n, (s, d)].result()
                print(f"   {n:14} {ok:4.0%}  {h(med)}  {h(late)}")
