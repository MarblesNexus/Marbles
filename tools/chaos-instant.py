#!/usr/bin/env python3
"""Dauerbetrieb für Sofortzahlungen: ein Vermittler und mehrere Kunden als echte Programme,
die sich ständig bezahlen, während Wallets und Nodes hart beendet und eingefroren werden.

Danach schließen alle ihre Kanäle, und es muss stimmen: Alle Guthaben zusammen ergeben die
Geldmenge, und niemand hat mehr verloren als seine Zahlungen und die Gebühren.

Aufruf: tools/chaos-instant.py PROGRAMM LEERER_ORDNER MINUTEN [STARTZAHL]
Mit MARBLES_STEPS=300 passiert je Runde mehr, bevor alle schließen. PROGRAMM darf ein Skript sein, das je nach Ordner (n0 und
n1 minen, n2 ist der Vermittler) eine andere Version startet."""
import os, re, signal, subprocess, sys, threading, time

import chaos
from chaos import PASSWORD, PORT, ROOT, SEED, base, count, counts, field, nodes, rnd, run, start, units

MINUTES, COIN = float(sys.argv[3]), 100_000_000
CUSTOMERS = [3, 4, 5, 6]
HOST, chaos.N = 2, 7
# So viel dürfen Gebühren je Kanal und Runde höchstens kosten.
FEES = COIN // 200
code = None


class Session:
    """Ein laufendes `marbles instant`."""

    def __init__(self, i):
        self.i, self.lines = i, []
        extra = ["--listen", f"127.0.0.1:{PORT + 50}", "--host"] if i == HOST else []
        self.p = subprocess.Popen(base(i) + extra + ["instant"], stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.STDOUT, text=True)
        threading.Thread(target=self.read, daemon=True).start()
        self.say(PASSWORD)

    def read(self):
        for line in self.p.stdout:
            self.lines.append(line.rstrip())
            with open(f"{ROOT}/s{self.i}.log", "a") as log:
                log.write(f"{time.time():.1f} {line}")

    def say(self, line):
        try:
            self.p.stdin.write(line + "\n")
            self.p.stdin.flush()
        except OSError:
            pass

    def ask(self, line, pattern, patience=20):
        """Schickt einen Befehl und wartet auf eine passende Zeile."""
        at, end = len(self.lines), time.time() + patience
        self.say(line)
        while time.time() < end and self.p.poll() is None:
            found = next((m for l in self.lines[at:] if (m := re.search(pattern, l))), None)
            if found:
                return found.group(0)
            time.sleep(0.05)

    def alive(self):
        return self.p.poll() is None

    def kill(self):
        self.p.kill()
        self.p.wait()


sessions, paid, last_block = {}, [], 0


def fail(why):
    print(f"FEHLER (Startzahl {SEED}): {why}", flush=True)
    for i in [HOST] + CUSTOMERS:
        print(f"-- n{i}:", run(i, "balance"), "\n".join(state(i)) if sessions.get(i) and sessions[i].alive() else "aus", flush=True)
    sys.exit(1)


def state(i):
    """Zeilen von `status`, eine je Kanal."""
    s = sessions[i]
    if not s.ask("status", r"^(Kanal \w+: [^v].*verbunden$|Noch kein Kanal)"):
        return []
    time.sleep(0.2)
    at = max((n for n, l in enumerate(s.lines) if l.startswith("Noch kein Kanal")), default=-1)
    seen = {}
    for l in s.lines[at + 1:]:
        m = re.match(r"Kanal (\w+): (.*), (?:nicht )?verbunden$", l)
        if m:
            seen[m.group(1)] = m.group(2)
    return [f"{k} {v}" for k, v in seen.items()]


def mine(n=1):
    """Blöcke kommen nie schneller, als die Wallets schauen können: Das wäre kein Fehler von ihnen."""
    global last_block
    for _ in range(n):
        time.sleep(max(0, last_block + 1.5 - time.time()))
        for m in rnd.sample([0, 1], 2):
            if run(m, "generate", "1"):
                count("Blöcke")
                break
        last_block = time.time()


def total(i):
    b = run(i, "balance")
    return b and sum(units(field(b, k)) for k in ("verfügbar", "reifend", "gebunden"))


def settle():
    """Alle laufen und haben dieselbe Kette ohne wartende Zahlungen."""
    for i in range(chaos.N):
        if i not in chaos.up():
            start(i)
    begin = time.time()
    while time.time() < begin + 120:
        # Ein Block leert die Wartelisten, danach braucht er kurz bis zu allen.
        if int(time.time() - begin) % 6 == 0:
            mine()
        time.sleep(1)
        s = [run(i, "status") for i in range(chaos.N)]
        if all(s) and len({field(x, "Spitze") for x in s}) == 1 and all(field(x, "Wartende") == "0" for x in s):
            return s
    fail("Nodes finden nicht zusammen")


def awake():
    for i in [HOST] + CUSTOMERS:
        if i not in chaos.up():
            start(i)
            time.sleep(0.5)
        if not sessions.get(i) or not sessions[i].alive():
            sessions[i] = Session(i)


def open_all():
    awake()
    for i in CUSTOMERS:
        sessions[i].say(f"open {code} 4")
    end = time.time() + 240
    while time.time() < end:
        mine()
        if all(sum(" offen" in l for l in state(i)) >= 2 for i in CUSTOMERS):
            return
    fail("Kanäle gehen nicht auf")


def pay():
    a, b = rnd.sample(CUSTOMERS + [HOST], 2)
    if not (sessions[a].alive() and sessions[b].alive()):
        return
    amount = rnd.randint(200_000, COIN)
    text = f"{amount // COIN}.{amount % COIN:08}"
    bill = sessions[b].ask(f"request {text}", r"^marbles-pay-\S+", 5)
    if bill:
        at = [len(sessions[a].lines), len(sessions[b].lines)]
        sessions[a].say(f"pay {bill}")
        paid.append([a, b, amount, text, sessions[a], sessions[b], at])
        count("Zahlung")


def verdict(p):
    """Angekommen, zurück oder ungewiss, weil ein Absturz die Meldung verschluckte."""
    a, b, amount, text, sa, sb, at = p
    done = any(re.search(rf"(Bezahlt|Erhalten): {re.escape(text)}", l.replace(",", ".")) for s, n in ((sa, at[0]), (sb, at[1])) for l in s.lines[n:])
    if done:
        return "angekommen"
    back = any(re.search(rf"zurück: {re.escape(text)}|Fehler: Zu diesem", l.replace(",", ".")) for l in sa.lines[at[0]:])
    return "zurück" if back else "ungewiss"


def step():
    what = rnd.random()
    if what < 0.62:
        pay()
        time.sleep(rnd.choice([0, 0, 0.1, 0.5]))
    elif what < 0.74:
        mine()
    elif what < 0.86:
        i = rnd.choice([HOST] + CUSTOMERS)
        if sessions[i].alive():
            sessions[i].kill()
            count("Vermittler beendet" if i == HOST else "Kunde beendet")
            time.sleep(rnd.uniform(0, 1.5))
            sessions[i] = Session(i)
    elif what < 0.93:
        s = sessions[rnd.choice([HOST] + CUSTOMERS)]
        if s.alive():
            s.p.send_signal(signal.SIGSTOP)
            time.sleep(rnd.uniform(0.2, 2))
            s.p.send_signal(signal.SIGCONT)
            count("eingefroren")
    else:
        i = rnd.randrange(chaos.N)
        if i in chaos.up():
            nodes[i].kill()
            nodes[i].wait()
            count("Node beendet")
            time.sleep(rnd.uniform(0, 1))
            start(i)
            time.sleep(0.5)
    awake()


def close_all():
    """Erst gemeinsam schließen. Was dann noch offen ist, allein."""
    awake()
    for _ in range(6):
        mine()
    begin = time.time()
    while time.time() < begin + 600:
        busy = False
        for i in CUSTOMERS:
            left = [l for l in state(i) if "geschlossen" not in l]
            busy |= bool(left)
            if any(l.endswith(" offen") for l in left):
                # Manche schließen mit den Ersatzschlüsseln. Bis 0.7.0 kennt den Befehl niemand, dann eben gewöhnlich.
                how = rnd.choice(["close", "close-rescue"]) if time.time() < begin + 60 else "close-alone"
                sessions[i].say(how)
                count(how)
        busy |= any("geschlossen" not in l for l in state(HOST))
        if not busy:
            return
        mine(2)
    fail("Kanäle schließen nicht")


def refill():
    """Wer fast alles verschenkt hat, kann keinen Kanal mehr eröffnen. Die Miner helfen ihm aus."""
    poor = [i for i in CUSTOMERS if (total(i) or 0) < 6 * COIN]
    for i in poor:
        to = run(i, "address").strip()
        if not run(0, "send", to, "8") and not run(1, "send", to, "8"):
            fail("Miner können nicht aushelfen")
        count("ausgeholfen")
    if poor:
        mine(2)
        settle()


def round_of(steps):
    paid.clear()
    refill()
    before = {i: total(i) for i in [HOST] + CUSTOMERS}
    open_all()
    for _ in range(steps):
        step()
    close_all()
    s = settle()
    everything = [total(i) for i in range(chaos.N)]
    supply = units(field(s[0], "Coins im Umlauf"))
    if sum(everything) != supply:
        fail(f"Geldmenge passt nicht: {sum(everything)} statt {supply}")
    results = [(p, verdict(p)) for p in paid]
    for _, v in results:
        count(v)
    for i in [HOST] + CUSTOMERS:
        low = high = before[i]
        for (a, b, amount, *_), v in results:
            if v == "zurück":
                continue
            if a == i:
                low -= amount + amount // 1000 + 1
                high -= amount if v == "angekommen" else 0
            if b == i:
                high += amount
                low += amount if v == "angekommen" else 0
        fees = FEES * (2 * len(CUSTOMERS) if i == HOST else 2)
        # Der Vermittler verdient an jeder Zahlung.
        earned = sum(p[2] // 1000 + 1 for p in paid) if i == HOST else 0
        if not low - fees <= everything[i] <= high + fees + earned:
            fail(f"n{i} hat {everything[i]}, erwartet {low} bis {high}")


def main():
    global code
    print("Startzahl", SEED, flush=True)
    for i in range(chaos.N):
        chaos.make_wallet(i)
        start(i)
    time.sleep(2)
    # Nacheinander, sonst entstehen zwei lange Ketten, und die Nodes wehren sich zu Recht.
    for i in (0, 1):
        run(i, "generate", "25")
        end = time.time() + 60
        while time.time() < end and len({field(run(n, "status") or "Spitze: ?", "Spitze") for n in range(chaos.N)}) > 1:
            time.sleep(0.5)
    mine(6)
    for i, amount in [(HOST, "50")] + [(i, "12") for i in CUSTOMERS]:
        to = run(i, "address").strip()
        if not run(0, "send", to, amount) and not run(1, "send", to, amount):
            fail("Startguthaben fehlt")
        mine(2)
    settle()
    awake()
    code = sessions[HOST].ask("host", r"^127\.\S+\+\w+")
    if not code:
        fail("Vermittler nennt keine Adresse")
    end, rounds = time.time() + 60 * MINUTES, 0
    while time.time() < end:
        round_of(int(os.environ.get("MARBLES_STEPS", 60)))
        rounds += 1
        print(f"Runde {rounds} in Ordnung, {counts}", flush=True)
    print("FERTIG", flush=True)


try:
    main()
finally:
    for p in [s.p for s in sessions.values()] + [n for n in nodes if n]:
        if p.poll() is None:
            p.kill()
