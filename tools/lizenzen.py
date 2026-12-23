#!/usr/bin/env python3
"""Sammelt die Lizenztexte aller fremden Bausteine, die in den Programmen stecken.
Aufruf: tools/lizenzen.py ZIEL     (vorher `cargo fetch` in ., app/core und app/desktop)"""
import json, pathlib, subprocess, sys

ROOT = pathlib.Path(__file__).resolve().parent.parent
texts, without = {}, []
packages = {}
for folder in (".", "app/core", "app/desktop"):
    out = subprocess.run(["cargo", "metadata", "--format-version", "1", "--locked", "--offline"], cwd=ROOT / folder, check=True, capture_output=True).stdout
    packages |= {(p["name"], p["version"]): p for p in json.loads(out)["packages"]}
for (name, version), p in sorted(packages.items()):
    # Eigenes braucht keinen fremden Text, auch nicht der Platzhalter in vendor/sysinfo.
    if name.startswith("marbles") or name == "sysinfo" and p["manifest_path"].startswith(str(ROOT)):
        continue
    home = pathlib.Path(p["manifest_path"]).parent
    found = [f for f in sorted(home.rglob("*")) if f.is_file() and f.name.upper().startswith(("LICENSE", "LICENCE", "COPYING", "NOTICE", "UNLICENSE", "COPYRIGHT")) and f.suffix != ".rs"]
    title = f"{name} {version} ({p['license'] or 'see text'})"
    if not found:
        without.append(f"{title} {p['repository'] or ''} {', '.join(p['authors'])}".strip())
    for f in found:
        texts.setdefault(f.read_text(errors="replace").strip(), []).append(title)
texts.setdefault((ROOT / "app/desktop/assets/AdwaitaSans-LICENSE.txt").read_text().strip(), []).append("Adwaita Sans font")
line = "=" * 78
body = "Marbles contains the following third-party software.\n\n" + "".join(f"{line}\n{chr(10).join(dict.fromkeys(n))}\n{line}\n\n{t}\n\n" for t, n in texts.items())
if without:
    body += f"{line}\nPackages that ship no license file of their own; the license is named here\n{line}\n\n" + "\n".join(without) + "\n"
pathlib.Path(sys.argv[1]).write_text(body)
print(f"{len(packages)} Pakete, {len(texts)} Texte, {len(without)} ohne eigene Datei, {len(body) // 1024} kB")
