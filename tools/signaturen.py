#!/usr/bin/env python3
"""Vergleicht unsere Unterschriften mit OpenSSL, einer unabhängigen Umsetzung.

Rechnet eine Node anders als die anderen, spaltet sich die Kette. Deshalb müssen beide bei jeder
Unterschrift dasselbe sagen, auch bei kaputten: verfälschte Bits, vertauschte oder doppelte
Hinweise, Reste an Stellen, die leer sein müssen.

Aufruf:  cargo build --release --example signaturen && tools/signaturen.py [ANZAHL]
Braucht Python mit cryptography ab 47 und OpenSSL ab 3.5.
"""
import os, random, subprocess, sys, tempfile
from cryptography.exceptions import InvalidSignature
from cryptography.hazmat.primitives.asymmetric.mldsa import MLDSA65PrivateKey, MLDSA65PublicKey

CONTEXT = b"marbles-tx-v2"
ROUNDS = int(sys.argv[1]) if len(sys.argv) > 1 else 20
TARGET = os.environ.get("CARGO_TARGET_DIR", "target")
OURS = subprocess.Popen([f"{TARGET}/release/examples/signaturen"], stdin=subprocess.PIPE, stdout=subprocess.PIPE, text=True)
ML, SLH = 1, 2
OMEGA, K = 55, 6  # Hinweise von ML-DSA-65: 55 Plätze, danach 6 Zähler


def ask(*words):
    OURS.stdin.write(" ".join(w.hex() if isinstance(w, bytes) else str(w) for w in words) + "\n")
    OURS.stdin.flush()
    return OURS.stdout.readline().split()


def openssl(scheme, public, msg, sig):
    if scheme == ML:
        try:
            MLDSA65PublicKey.from_public_bytes(public).verify(sig, msg, CONTEXT)
            return True
        except (InvalidSignature, ValueError):
            return False
    with tempfile.TemporaryDirectory() as d:
        # Öffentlicher Schlüssel nach RFC 9909: Kennung, dann die 32 Bytes.
        der = bytes.fromhex("3030300b0609608648016503040314032100") + public
        for name, data in (("key", der), ("msg", msg), ("sig", sig)):
            with open(f"{d}/{name}", "wb") as f:
                f.write(data)
        done = subprocess.run(["openssl", "pkeyutl", "-verify", "-pubin", "-keyform", "DER", "-inkey", f"{d}/key", "-in", f"{d}/msg",
                               "-sigfile", f"{d}/sig", "-pkeyopt", f"context-string:{CONTEXT.decode()}"], capture_output=True, text=True)
        text = done.stdout + done.stderr
        assert "Verified Successfully" in text or "Verification Failure" in text or "verify" in text.lower(), text
        return done.returncode == 0


def flip(data, at=None):
    data = bytearray(data)
    data[random.randrange(len(data)) if at is None else at] ^= 1 << random.randrange(8)
    return bytes(data)


def hints(sig):
    """Dieselben Hinweise anders aufgeschrieben, und Aufschriften, die es nicht geben darf."""
    body, tail = sig[: -OMEGA - K], bytearray(sig[-OMEGA - K:])
    counts = list(tail[OMEGA:])
    starts = [0] + counts[:-1]
    for start, end in zip(starts, counts):
        if end - start >= 2:
            t = bytearray(tail)
            t[start], t[start + 1] = t[start + 1], t[start]
            yield "vertauscht", body + bytes(t)
            t = bytearray(tail)
            t[start + 1] = t[start]
            yield "doppelt", body + bytes(t)
    used = counts[-1]
    if used < OMEGA:
        t = bytearray(tail)
        t[OMEGA - 1] = 1
        yield "Rest am Ende", body + bytes(t)
        t = bytearray(tail)
        t[used] = t[used - 1] if used else 0
        t[OMEGA + K - 1] += 1
        yield "letzter noch einmal", body + bytes(t)
    for value in (OMEGA + 1, 255, 0):
        t = bytearray(tail)
        t[OMEGA + K - 1] = value
        yield f"Zähler {value}", body + bytes(t)
    t = bytearray(tail)
    t[OMEGA] = min(255, counts[1] + 1)
    yield "Zähler fällt", body + bytes(t)


def coefficients(sig):
    """Werte von z an und über der Grenze."""
    for raw in (0, (1 << 20) - 1, 196, 195, 197, (1 << 20) - 196):
        data = bytearray(sig)
        at = 48 + 5 * random.randrange(640)
        word = int.from_bytes(data[at:at + 5], "little")
        data[at:at + 5] = (word >> 20 << 20 | raw).to_bytes(5, "little")
        yield f"z = {raw}", bytes(data)


def main():
    random.seed(ROUNDS)
    count, good = 0, 0
    for scheme, rounds in ((ML, ROUNDS), (SLH, max(2, ROUNDS // 20))):
        for _ in range(rounds):
            seed, msg = random.randbytes(32), random.randbytes(32)
            public, sig = map(bytes.fromhex, ask("sign", scheme, seed, msg))
            cases = [("echt", public, msg, sig), ("andere Nachricht", public, flip(msg), sig), ("anderer Schlüssel", flip(public), msg, sig)]
            cases += [("Bit verdreht", public, msg, flip(sig)) for _ in range(20)]
            cases += [("zu kurz", public, msg, sig[:-1]), ("zu lang", public, msg, sig + b"\0")]
            if scheme == ML:
                cases += [("Anfang verdreht", public, msg, flip(sig, random.randrange(48)))]
                cases += [(name, public, msg, s) for name, s in [*hints(sig), *coefficients(sig)]]
                other = MLDSA65PrivateKey.from_seed_bytes(seed)
                assert other.public_key().public_bytes_raw() == public, "anderer Schlüssel aus demselben Startwert"
                cases.append(("echt", public, msg, other.sign(msg, CONTEXT)))
            for name, *case in cases:
                ours, theirs = ask("verify", scheme, *case) == ["1"], openssl(scheme, *case)
                if ours != theirs or ours != (name == "echt"):
                    sys.exit(f"UNTERSCHIED bei Verfahren {scheme}, {name}: wir {ours}, OpenSSL {theirs}\n" + " ".join(c.hex() for c in case))
                count, good = count + 1, good + ours
    print(f"{count} Unterschriften verglichen, {good} gültig, kein Unterschied zu OpenSSL")


main()
