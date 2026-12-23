#!/usr/bin/env python3
"""Dauerbetrieb: mehrere echte Nodes im lokalen Testnetz, die zufällig minen, bezahlen,
hart beendet und eingefroren werden. In jeder Runde müssen danach alle dieselbe Kette
haben, und die Guthaben aller Wallets müssen zusammen die Geldmenge ergeben.

Aufruf: tools/chaos.py PROGRAMM ORDNER MINUTEN [STARTZAHL]"""
import os, pty, random, re, select, signal, subprocess, sys, time

BIN, ROOT, MINUTES = sys.argv[1], sys.argv[2], float(sys.argv[3])
SEED = int(sys.argv[4]) if len(sys.argv) > 4 else random.randrange(1 << 32)
N, PORT, PASSWORD = 5, int(os.environ.get("MARBLES_PORT", 19100)), "chaos lampe tiger"
rnd = random.Random(SEED)
nodes, counts = [None] * 16, {}


def base(i):
    return [BIN, "--net", "regtest", "--data", f"{ROOT}/n{i}"]


def make_wallet(i):
    os.makedirs(f"{ROOT}/n{i}")
    pid, fd = pty.fork()
    if pid == 0:
        os.execv(BIN, base(i) + ["wallet-new"])
    sent = 0
    while True:
        if select.select([fd], [], [], 0.7)[0]:
            try:
                if not os.read(fd, 4096):
                    break
            except OSError:
                break
        elif sent < 2:
            os.write(fd, (PASSWORD + "\n").encode())
            sent += 1
    os.waitpid(pid, 0)


def start(i):
    peers = [a for j in range(N) if j != i for a in ("--peer", f"127.0.0.1:{PORT + j}")]
    log = open(f"{ROOT}/n{i}.log", "a")
    nodes[i] = subprocess.Popen(base(i) + ["--listen", f"127.0.0.1:{PORT + i}"] + peers + ["run"], stdout=log, stderr=log)


def run(i, *words, light=False):
    extra = [a for j in range(N) for a in ("--peer", f"127.0.0.1:{PORT + j}")] if light else []
    try:
        r = subprocess.run(base(i) + extra + list(words), input=PASSWORD + "\n", capture_output=True, text=True, timeout=60)
    except subprocess.TimeoutExpired:
        return None
    return r.stdout if r.returncode == 0 else None


def up():
    return [i for i in range(N) if nodes[i] and nodes[i].poll() is None]


def count(what):
    counts[what] = counts.get(what, 0) + 1


def fail(why):
    print(f"FEHLER (Startzahl {SEED}): {why}", flush=True)
    for i in range(N):
        print(f"-- n{i}:", run(i, "status"), run(i, "balance"), flush=True)
    sys.exit(1)


def units(text):
    return int(text.replace(".", ""))


def field(text, name):
    return re.search(rf"^{name}[^:]*:\s*(\S+)", text, re.M).group(1)


def step():
    i, what = rnd.randrange(N), rnd.random()
    if i not in up():
        start(i)
        return count("Neustart")
    if what < 0.35:
        count("Blöcke") if run(i, "generate", str(rnd.randint(1, 2))) else None
    elif what < 0.75:
        to = run(rnd.randrange(N), "address")
        if to and run(i, "send", to.strip(), f"0.{rnd.randint(1, 99999999):08}"):
            count("Zahlung")
    elif what < 0.9:
        nodes[i].kill()
        nodes[i].wait()
        count("hart beendet")
    else:
        nodes[i].send_signal(signal.SIGSTOP)
        time.sleep(rnd.uniform(0.2, 3))
        nodes[i].send_signal(signal.SIGCONT)
        count("eingefroren")


def check():
    for i in range(N):
        if i not in up():
            start(i)
    begin = time.time()
    while True:
        time.sleep(1)
        # Ein Block bringt alle zusammen und leert die Wartelisten.
        if int(time.time() - begin) % 5 == 1:
            run(0, "generate", "1")
        status = [run(i, "status") for i in range(N)]
        if all(status) and len({field(s, "Spitze") for s in status}) == 1 and all(field(s, "Wartende") == "0" for s in status):
            break
        if time.time() - begin > 120:
            fail("Nodes finden nicht zusammen")
    total = 0
    for i in range(N):
        b = run(i, "balance")
        if not b:
            fail("kein Guthaben")
        total += sum(units(field(b, k)) for k in ("verfügbar", "reifend", "gebunden"))
    supply = {field(s, "Coins im Umlauf") for s in status}
    if len(supply) != 1 or units(supply.pop()) != total:
        fail(f"Geldmenge passt nicht: {total}")
    return field(status[0], "Höhe")


def main():
    print("Startzahl", SEED, flush=True)
    for i in range(N):
        make_wallet(i)
        start(i)
    time.sleep(2)
    for i in range(N):
        run(i, "generate", "7")
        time.sleep(1.5)
    end, rounds = time.time() + 60 * MINUTES, 0
    while time.time() < end:
        for _ in range(25):
            step()
        height = check()
        rounds += 1
        print(f"Runde {rounds} in Ordnung, Höhe {height}, {counts}", flush=True)
    print("FERTIG", flush=True)


if __name__ == "__main__":
    try:
        main()
    finally:
        for n in nodes:
            if n and n.poll() is None:
                n.kill()
