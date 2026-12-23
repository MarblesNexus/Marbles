#!/usr/bin/env python3
"""Startet das echte Netz: sucht den ersten Bitcoin-Block ab der angekündigten Uhrzeit und trägt seinen
Hash in src/params.rs ein. Danach neue Version bauen und veröffentlichen.

    python3 tools/start.py            einmal, am Tag des Starts
    python3 tools/start.py --probe 1798000000   nur zeigen, für irgendeine Uhrzeit

„Erster“ heißt: die kleinste Höhe mit einer Uhrzeit ab dem Start. Uhrzeiten von Bitcoin-Blöcken dürfen etwas
durcheinander sein, deshalb sucht das Programm noch ein Stück dahinter weiter. Mindestens drei Dienste müssen
antworten und alle dasselbe sagen, und drei Blöcke müssen schon darauf aufbauen. Nachprüfen kann es jeder mit jedem Explorer.
"""
import json
import pathlib
import re
import sys
import time
import urllib.request

SERVICES = ["https://blockstream.info/api", "https://mempool.space/api", "https://mempool.emzy.de/api", "https://btcscan.org/api"]
DEEP, MARGIN = 3, 24  # Bestätigungen, Blöcke zum Weitersuchen
FILE = pathlib.Path(__file__).resolve().parent.parent / "src/params.rs"


def ask(url):
    request = urllib.request.Request(url, headers={"User-Agent": "curl/8"})
    for rest in (2, 1, 0):
        try:
            with urllib.request.urlopen(request, timeout=20) as answer:
                return json.loads(answer.read(2_000_000))
        except (OSError, ValueError) as why:
            if not rest:
                raise OSError(f"{url}: {why}") from why
            time.sleep(1)


def first(service, start):
    """(Höhe, Hash, Uhrzeit) und Höhe der Spitze."""
    tip = int(ask(f"{service}/blocks/tip/height"))
    found, height, early = None, tip, 0
    while early < MARGIN:
        for block in ask(f"{service}/blocks/{height}"):
            if block["height"] != height:
                sys.exit(f"{service}: Antwort unverständlich")
            if block["timestamp"] >= start:
                found, early = (height, block["id"], block["timestamp"]), 0
            else:
                early += 1
            height -= 1
        if tip - height > 5_000:
            sys.exit("Die Uhrzeit liegt zu weit zurück")
    return found, tip


def main():
    text = FILE.read_text()
    probe = sys.argv[1:2] == ["--probe"]
    start = int(sys.argv[2]) if probe else int(re.search(r"pub const START: u64 = ([\d_]+);", text)[1].replace("_", ""))
    if start >= 4_102_444_800:
        sys.exit("Es ist noch kein Termin angekündigt (START in src/params.rs)")
    if time.time() < start:
        sys.exit(f"Zu früh. Es geht los am {time.strftime('%d.%m.%Y um %H:%M UTC', time.gmtime(start))}")
    answers = []
    for service in SERVICES:
        try:
            answers.append(first(service, start))
        except OSError as why:
            print(f"Antwortet nicht: {why}", file=sys.stderr)
    if len(answers) < 3:
        sys.exit("Zu wenige Dienste erreichbar")
    block = answers[0][0]
    if block is None or any(found != block for found, _ in answers):
        sys.exit(f"Noch kein Block, oder die Dienste sind sich nicht einig: {answers}")
    if min(tip for _, tip in answers) < block[0] + DEEP:
        sys.exit(f"Block {block[0]} ist gefunden, aber noch zu frisch. In ein paar Minuten noch einmal")
    if not re.fullmatch(r"0{16}[0-9a-f]{48}", block[1]):
        sys.exit(f"Das ist kein Bitcoin-Hash: {block[1]}")
    print(f"Bitcoin-Block {block[0]} vom {time.strftime('%d.%m.%Y %H:%M:%S UTC', time.gmtime(block[2]))}\n{block[1]}")
    if not probe:
        old = "const BIRTH: Option<&str> = None;"
        if text.count(old) != 1:
            sys.exit("Der Start ist schon eingetragen")
        FILE.write_text(text.replace(old, f'const BIRTH: Option<&str> = Some("{block[1]}");'))
        print("Eingetragen. Jetzt Vermittler eintragen, Version erhöhen, bauen und prüfen")


main()
