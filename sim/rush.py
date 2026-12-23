#!/usr/bin/env python3
"""Massenflucht: Reicht die Zeit, wenn sehr viele Kanäle auf einmal auf die Kette müssen?

Ein Vermittler reicht für alle Kanäle auf einmal alte Stände ein. Jeder muss innerhalb der Wartezeit
ersetzt werden, sonst gilt der alte. Gerechnet wird Block für Block, mit zwei Uhren:

Blöcke        die Wartezeit zählt Blöcke
ruhige Uhr    sie schlägt nur, wenn der Median der letzten 11 Blöcke höchstens drei Viertel voll ist,
              sonst mit jedem 8. Block (`SLOWEST_CLOCK`)

Vereinfacht: Gebühren gibt es nicht, wer zuerst wartet, kommt zuerst dran. Der Angreifer reicht so schnell ein, wie es für ihn am
besten ist: Seine Stände teilen sich jeden Block mit den Antworten, `share` ist sein Anteil. `other` ist, was
Unbeteiligte dauernd von jedem Block belegen. `empty` ist der Anteil eines Miners, der nur leere Blöcke baut: Damit kippt er
den Median immer wieder, und die Uhr schlägt zu schnell. Dafür braucht er keine Mehrheit.
"""
import random

WINDOW, CALM, DELAY = 11, 0.75, 4320
# So viel eines Blocks belegt ein eingereichter alter Stand und die Antwort darauf, die ihre Gebühr selbst mitbringt.
# Gemessen und festgehalten in tests/channel.rs.
CHEAT, ANSWER = 10_815 / 1_000_000, 16_198 / 1_000_000
SHARES = [0.1, 0.25, 0.5, 0.75, 0.9]


def lost(channels, slowest, share, other, empty=0.0):
    """Wie viele Kanäle kommen zu spät, und wie viele Blöcke dauert alles?"""
    fills, clock, h, dice = [0.0] * WINDOW, 0, 0, random.Random(7)
    shown = []                 # (Uhr beim Einreichen, Anzahl), älteste zuerst
    todo, late, first = channels, 0.0, 0
    while todo > 1e-6 or first < len(shown):
        h += 1
        room = 0.0 if dice.random() < empty else 1 - other
        waiting = first < len(shown)
        his = min(todo, (room * share if waiting else room) / CHEAT)
        left = room - his * CHEAT
        used = his * CHEAT
        while first < len(shown) and left > 1e-12:
            when, count = shown[first]
            n = min(count, left / ANSWER)
            left, used = left - n * ANSWER, used + n * ANSWER
            if clock + 1 >= when + DELAY:
                late += n
            shown[first] = (when, count - n)
            if count - n < 1e-9:
                first += 1
        fills.append(used + other if room else 0.0)
        fills.pop(0)
        if slowest == 1 or h % slowest == 0 or sorted(fills)[WINDOW // 2] <= CALM:
            clock += 1
        if his:
            todo -= his
            shown.append((clock, his))
    return late, h


def limit(slowest, other, empty=0.0):
    """Größte Zahl von Kanälen, bei der niemand zu spät kommt, egal wie der Angreifer einreicht."""
    low, high = 1_000, 20_000_000
    while high - low > low // 50:
        middle = (low + high) // 2
        if any(lost(middle, slowest, s, other, empty)[0] > 0.5 for s in SHARES):
            high = middle
        else:
            low = middle
    return low


def speed(empty, blocks=500_000):
    """So viel schneller geht die Uhr in vollen Zeiten, wenn jemand diesen Anteil der Blöcke leer lässt."""
    dice, last, clock = random.Random(1), [1.0] * WINDOW, 0
    for h in range(1, blocks + 1):
        last = last[1:] + [0.0 if dice.random() < empty else 1.0]
        clock += h % 8 == 0 or sorted(last)[WINDOW // 2] <= CALM
    return clock / blocks * 8


if __name__ == "__main__":
    print("Andere belegen   Blöcke zählen      ruhige Uhr   (Kanäle, bei denen niemand zu spät kommt)")
    for other in [0, 0.25, 0.5]:
        row = [limit(s, other) for s in (1, 8)]
        print(f"{other:13.0%}   " + "   ".join(f"{n:>13,}" for n in row).replace(",", "."))
    print("\nLeere Blöcke   Uhr geht   Kanäle")
    for empty in [0.2, 0.3, 0.4]:
        print(f"{empty:12.0%}   {speed(empty):7.2f}x   {limit(8, 0.0, empty):,}".replace(",", "."))
    late, h = lost(1_000_000, 8, 0.5, 0.0)
    print(f"Eine Million Kanäle: {late:.0f} zu spät, fertig nach {h / 1440:.0f} Tagen")
