#!/usr/bin/env python3
"""Builds WHITEPAPER.pdf from text.html and the figures drawn here.

Usage: paper/build.py PATH_TO_CHROME_HEADLESS_SHELL
Figures with data are computed from the consensus rules, not drawn by hand."""
import math, pathlib, re, subprocess, sys, tempfile

HERE = pathlib.Path(__file__).parent
INK, SOFT, GRID, BLUE, ORANGE, PALE, GRAY = "#191919", "#666666", "#e4e4e4", "#257de0", "#f47230", "#e6f0fc", "#f4f4f4"


def text(x, y, s, size=12, fill=INK, anchor="start", weight=400):
    return f'<text x="{x}" y="{y}" font-size="{size}" fill="{fill}" text-anchor="{anchor}" font-weight="{weight}">{s}</text>'


def box(x, y, w, h, fill="#fff", stroke="#b8b8b8", r=5, dash=""):
    d = f' stroke-dasharray="{dash}"' if dash else ""
    return f'<rect x="{x}" y="{y}" width="{w}" height="{h}" rx="{r}" fill="{fill}" stroke="{stroke}"{d}/>'


def arrow(x1, y1, x2, y2, color=SOFT):
    return f'<line x1="{x1}" y1="{y1}" x2="{x2}" y2="{y2}" stroke="{color}" stroke-width="1.5" marker-end="url(#a)"/>'


def line(x1, y1, x2, y2, color=SOFT, width=1.5, dash=""):
    d = f' stroke-dasharray="{dash}"' if dash else ""
    return f'<line x1="{x1}" y1="{y1}" x2="{x2}" y2="{y2}" stroke="{color}" stroke-width="{width}"{d}/>'


def svg(h, *parts, label):
    head = f'<marker id="a" viewBox="0 0 8 8" refX="7" refY="4" markerWidth="6" markerHeight="6" orient="auto"><path d="M0 0L8 4L0 8z" fill="{SOFT}"/></marker>'
    return f'<svg viewBox="-1 0 682 {h}" role="img" aria-label="{label}"><defs>{head}</defs>{"".join(parts)}</svg>'


def chain():
    p = []
    for i, x in enumerate((0, 236, 472)):
        p += [box(x, 24, 208, 158, GRAY), text(x + 12, 44, ("Block n − 1", "Block n", "Block n + 1")[i], 12, INK, weight=600)]
        rows = ["previous block", "payments (Merkle root)", "history: all earlier work", "coins: all unspent coins", "time · clock · difficulty · nonce"]
        for j, r in enumerate(rows):
            new = j in (2, 3)
            p += [box(x + 10, 54 + j * 24, 188, 20, PALE if new else "#fff", BLUE if new else "#d0d0d0", 3), text(x + 18, 68 + j * 24, r, 11)]
        if i:
            p.append(arrow(x + 10, 64, x - 25, 64))
    for x in (0, 236, 472):
        p += [line(x + 104, 182, x + 104, 200), box(x, 200, 100, 34), text(x + 50, 221, "Contents", 11, INK, "middle"),
              box(x + 108, 200, 100, 34, "#fff", "#b8b8b8", 5, "4 3"), text(x + 158, 221, "Signatures", 11, INK, "middle")]
    p += [text(0, 12, "Header, 172 bytes", 11, SOFT), text(0, 254, "Dashed: may be deleted after about two weeks", 11, SOFT)]
    return svg(260, *p, label="Three linked blocks. Each header commits to history and coins.")


def size():
    parts = [("Signature", 3309, BLUE, "#fff"), ("Public key", 1952, ORANGE, INK), ("Everything else", 219, "#00b894", INK)]
    total, x, p = 5480, 0, []
    assert sum(v for _, v, _, _ in parts) == total
    for name, v, c, ink in parts:
        w = v / total * 676
        p.append(f'<rect x="{x:.1f}" y="4" width="{w:.1f}" height="28" rx="4" fill="{c}"/>')
        if w > 60:
            p.append(text(f"{x + 10:.1f}", 23, f"{v:,} bytes", 12, ink, weight=600))
        x += w + 2
    x = 0
    for name, v, c, _ in parts:
        s = name if v > 300 else f"{name}, {v} bytes (amounts, addresses, inputs)"
        p += [f'<rect x="{x}" y="46" width="10" height="10" rx="2" fill="{c}"/>', text(x + 16, 55, s, 12)]
        x += 110
    return svg(62, *p, label="Size of a simple payment")


def address():
    p = [box(260, 4, 160, 32, PALE, BLUE), text(340, 24, "Address", 12, INK, "middle", 600)]
    leaves = [("Everyday key", "ML-DSA signature", True), ("Backup key", "SLH-DSA signature", False), ("Optional: savings", "key + earliest time", False), ("Optional: shared", "2 of 3 keys + delay", False)]
    for x in (170, 510):
        p += [line(340, 36, x, 66), box(x - 48, 66, 96, 24, GRAY), text(x, 82, "hash", 11, SOFT, "middle")]
    for i, (a, b, shown) in enumerate(leaves):
        cx = 80 + i * 173.3
        p += [line(170 if i < 2 else 510, 90, round(cx), 120), box(round(cx - 78), 120, 156, 50, PALE if shown else "#fff", BLUE if shown else "#b8b8b8", 5, "" if shown else "4 3"),
              text(round(cx), 141, a, 12, INK, "middle", 600), text(round(cx), 158, b, 11, SOFT, "middle")]
    p += [text(2, 192, "Solid: shown when spending", 11, SOFT), text(678, 192, "Dashed: stays hidden", 11, SOFT, "end")]
    return svg(198, *p, label="An address is a hash tree of spending conditions")


def plot(x0, y0, w, h, xs, ys, points, xname, title, xmax, ymax, end=None, wash=True):
    X, Y = lambda v: x0 + v / xmax * w, lambda v: y0 + h - v / ymax * h
    p = [text(x0 - 30, y0 - 16, title, 12, INK, weight=600)]
    for v in ys:
        p += [line(x0, f"{Y(v):.1f}", x0 + w, f"{Y(v):.1f}", GRID, 1), text(x0 - 6, f"{Y(v) + 4:.1f}", v, 11, SOFT, "end")]
    p += [text(f"{X(v):.1f}", y0 + h + 16, v, 11, SOFT, "middle") for v in xs]
    p.append(text(x0 + w / 2, y0 + h + 33, xname, 11, SOFT, "middle"))
    d = "M" + "L".join(f"{X(a):.1f} {Y(b):.1f}" for a, b in points)
    if wash:
        p.append(f'<path d="{d}L{X(points[-1][0]):.1f} {y0 + h}L{x0} {y0 + h}z" fill="{BLUE}" fill-opacity=".1"/>')
    p.append(f'<path d="{d}" fill="none" stroke="{BLUE}" stroke-width="2" stroke-linejoin="round"/>')
    for v, y, s, dx, dy, anchor in end or []:
        p += [f'<circle cx="{X(v):.1f}" cy="{Y(y):.1f}" r="4.5" fill="{BLUE}" stroke="#fff" stroke-width="2"/>', text(f"{X(v) + dx:.1f}", f"{Y(y) + dy:.1f}", s, 11, INK, anchor)]
    return "".join(p), X, Y


def emission():
    # Same integer arithmetic as block_reward in src/params.rs.
    left, day, supply, reward = 50_000_000 * 10**8, 0, [], []
    while day <= 50 * 365.25:
        if day % 60 == 0 or day == 4018:
            supply.append((day / 365.25, 50 - left / 1e14))
            reward.append((day / 365.25, (left >> 23) / 1e8))
        left -= (left >> 23) * 1440
        day += 1
    s11 = min(supply, key=lambda q: abs(q[0] - 11))
    r11 = min(reward, key=lambda q: abs(q[0] - 11))
    a, X, Y = plot(34, 34, 285, 150, (0, 10, 20, 30, 40, 50), (0, 10, 20, 30, 40, 50), supply, "Years after launch", "Coins issued, millions", 50, 50, [(*s11, f"{s11[1]:.1f} after 11 years", 9, 14, "start")])
    cap = line(34, Y(50), 319, Y(50), SOFT, 1.5, "6 4") + text(40, Y(50) + 14, "Cap: 50 million", 11, SOFT)
    b, *_ = plot(390, 34, 285, 150, (0, 10, 20, 30, 40, 50), range(7), reward, "Years after launch", "Reward per block, MRBLS", 50, 6, [(*r11, f"{r11[1]:.2f} after 11 years", 9, -5, "start")])
    return svg(222, a, cap, b, label="Supply approaches 50 million, reward declines smoothly")


def brake():
    pts = [(0, 0), (10, 0), (10.01, .5)] + [(d, min(3 * d / 60, 24)) for d in range(11, 721)]
    a, X, Y = plot(34, 34, 636, 140, range(0, 721, 60), (0, 6, 12, 18, 24), pts, "Blocks that would be replaced", "Required public lead, hours", 720, 24, [(60, 3, "60 blocks: 3 hours", 10, 13, "start"), (480, 24, "480 blocks and more: 24 hours", 0, 20, "start")])
    return svg(212, a, label="Waiting time before a deep rewrite is accepted")


def light():
    p = [box(0, 62, 118, 44, PALE, BLUE), text(59, 81, "Light wallet", 12, INK, "middle", 600), text(59, 97, "asks up to 8 nodes", 10.5, SOFT, "middle")]
    p += [arrow(118, 76, 168, 44), arrow(118, 92, 168, 124)]
    for y, name, c in ((44, "Chain shown by node A", BLUE), (124, "Chain shown by node B", ORANGE)):
        p.append(text(330, y - 18 if y < 80 else y + 28, name, 12, INK))
    xs = [178 + i * 19 for i in range(26)]
    p += [line(178, 84, 292, 84, "#b8b8b8", 2), line(292, 84, 311, 44, "#b8b8b8", 2), line(311, 44, 660, 44, "#b8b8b8", 2), line(292, 84, 311, 124, "#b8b8b8", 2), line(311, 124, 660, 124, "#b8b8b8", 2)]
    p += [f'<rect x="{x - 5}" y="79" width="10" height="10" rx="2" fill="#9c9c9c"/>' for x in xs[:7]]
    checked = {8, 12, 15, 17} | set(range(19, 26))
    for y, c in ((44, BLUE), (124, ORANGE)):
        for i, x in enumerate(xs[7:], 7):
            on = i in checked
            p.append(f'<rect x="{x - 5}" y="{y - 5}" width="10" height="10" rx="2" fill="{c if on else "#fff"}" stroke="{c if on else "#b8b8b8"}"/>')
    p += [text(292, 107, "last shared block", 11, SOFT, "end"), text(311, 88, "random samples, denser toward the end", 11, SOFT), text(660, 88, "last 1,000: all", 11, SOFT, "end")]
    p += [text(178, 172, "Filled: work is recomputed. The chain with more genuine work wins.", 11, SOFT)]
    return svg(180, *p, label="How a light wallet settles a dispute between two nodes")


def channel():
    out = [box(0, 20, 124, 120, GRAY), text(62, 44, "On chain", 12, INK, "middle", 600), box(12, 62, 100, 54, PALE, BLUE), text(62, 85, "Deposit", 12, INK, "middle"), text(62, 102, "10 MRBLS", 11, SOFT, "middle"),
           box(556, 20, 124, 120, GRAY), text(618, 44, "On chain", 12, INK, "middle", 600), box(568, 62, 100, 54, PALE, BLUE), text(618, 85, "Payout", 12, INK, "middle"), text(618, 102, "A 4 · B 6", 11, SOFT, "middle"),
           text(340, 14, "Off chain: any number of instant updates, both sides sign", 12, INK, "middle", 600)]
    states = [(10, 0), (9, 1), (7, 3), (4, 6)]
    for i, (a, b) in enumerate(states):
        x = 158 + i * 94
        w = 80 * a / 10
        out.append(arrow(x - (34 if i == 0 else 14), 80, x - 2, 80))
        out.append(f'<rect x="{x}" y="66" width="{w}" height="28" rx="4" fill="{BLUE}"/>')
        if b:
            out.append(f'<rect x="{x + w + 2}" y="66" width="{80 - w - 2}" height="28" rx="4" fill="{ORANGE}"/>')
        out.append(text(x + 40, 112, f"A {a} · B {b}", 11, INK, "middle"))
        if i < 3:
            out.append(text(x + 40, 128, "replaced", 11, SOFT, "middle"))
    out.append(text(158 + 3 * 94 + 40, 128, "newest", 11, SOFT, "middle"))
    out.append(arrow(158 + 3 * 94 + 84, 80, 554, 80))
    out += [f'<rect x="230" y="150" width="10" height="10" rx="2" fill="{BLUE}"/>', text(246, 159, "Share of A", 11), f'<rect x="340" y="150" width="10" height="10" rx="2" fill="{ORANGE}"/>', text(356, 159, "Share of B", 11)]
    return svg(166, *out, label="A payment channel: one deposit, many updates, one payout")


figures = {f.__name__: f for f in (chain, size, address, emission, brake, light, channel)}
html = re.sub(r"\{\{(\w+)\}\}", lambda m: figures[m[1]](), (HERE / "text.html").read_text())
with tempfile.TemporaryDirectory() as tmp:
    page = pathlib.Path(tmp) / "paper.html"
    page.write_text(html)
    subprocess.run([sys.argv[1], "--headless", "--no-pdf-header-footer", f"--user-data-dir={tmp}/profile", f"--print-to-pdf={HERE.parent / 'WHITEPAPER.pdf'}", page.as_uri()], check=True, capture_output=True)
