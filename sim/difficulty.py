#!/usr/bin/env python3
"""Vergleicht Verfahren zur Anpassung der Schwierigkeit unter Angriffen.

LWMA     gewichteter Schnitt der letzten 60 Blöcke
ASERT h  fester Zeitplan: Je h Stunden Rückstand halbiert sich die Schwierigkeit

Ehrliche haben zusammen Leistung 1 (normal: 60 s pro Block) und tragen die echte Zeit
ein. Von Stunde 24 bis 30 kommt ein Angreifer mit Vielfachem davon dazu.
"""
import random
from concurrent.futures import ProcessPoolExecutor

T, FUTURE, MEDIAN = 60, 180, 11
BEGIN, STOP, END = 24 * 3600, 30 * 3600, 72 * 3600


def lwma(chain, _):
    if len(chain) <= 6:
        return 60.0
    recent = chain[-61:]
    n = len(recent) - 1
    weighted = total = 0
    prev = recent[0][0]
    for i, (time, difficulty) in enumerate(recent[1:], 1):
        time = max(time, prev + 1)
        weighted += min(time - prev, 6 * T) * i
        prev = time
        total += difficulty
    return total * (n + 1) * T * 0.99 / (2 * max(weighted, n * n * T / 20))


def asert(chain, half_life):
    if not chain:
        return 60.0
    late = chain[-1][0] - chain[0][0] - T * (len(chain) - 1)
    return max(60.0 * 2.0 ** max(min(-late / half_life, 200), -200), 0.01)


def run(args):
    rule, param, power, trick, seed = args
    rng = random.Random(seed)
    chain, real, now, evil_blocks, attack_blocks = [], [], 0.0, 0, 0
    while now < END:
        d = rule(chain, param)
        while True:  # Leistung ändert sich mitten in der Suche
            active = BEGIN <= now < STOP
            rate = (1 + (power if active else 0)) / d
            edge = BEGIN if now < BEGIN else STOP if active else float("inf")
            dt = rng.expovariate(rate)
            if now + dt <= edge:
                now += dt
                break
            now = edge
        if now >= END:
            break
        last = sorted(t for t, _ in chain[-MEDIAN:])
        low = last[len(last) // 2] + 1 if last else 0
        evil = active and rng.random() < power / (1 + power)
        t = {"ehrlich": now, "Vergangenheit": low, "Zukunft": now + FUTURE}[trick] if evil else now
        chain.append((max(int(t), low), d))
        real.append(now)
        attack_blocks += active
    calm = [t for t in real if 6 * 3600 < t < BEGIN]
    gaps = sorted(b - a for a, b in zip(calm, calm[1:]))
    after = [STOP] + [t for t in real if t > STOP] + [END]
    longest = max(b - a for a, b in zip(after, after[1:]))
    return gaps[int(len(gaps) * 0.99)], attack_blocks / 360, longest / 60, (len(real)) / (END / T)


def cell(args):
    rows = [run((*args, seed)) for seed in range(40)]
    return [sorted(col)[len(rows) // 2] for col in zip(*rows)] + [max(r[2] for r in rows)]


if __name__ == "__main__":
    rules = [("LWMA", lwma, 0)] + [(f"ASERT {h}h", asert, h * 3600) for h in (0.5, 1, 2, 6, 12)]
    cases = [(p, t) for p, t in ((3, "ehrlich"), (20, "ehrlich"), (3, "Vergangenheit"), (20, "Vergangenheit"), (3, "Zukunft"))]
    with ProcessPoolExecutor(12) as pool:
        jobs = {(n, c): pool.submit(cell, (r, p, *c)) for n, r, p in rules for c in cases}
        for c in cases:
            print(f"Angreifer {c[0]}x, Zeitstempel: {c[1]}")
            print("   Verfahren   ruhig:99%-Abstand  Blöcke im Angriff  Stillstand danach (Median/max)  Blöcke gesamt")
            for n, *_ in rules:
                p99, speed, gap, total, worst = jobs[n, c].result()
                print(f"   {n:10} {p99:8.0f}s {speed:14.2f}x {gap:16.0f} min / {worst:.0f} min {total:14.2f}x")
