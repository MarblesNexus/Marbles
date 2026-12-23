#!/usr/bin/env python3
"""Angriffe auf ein kleines Netz: umschreiben mit viel mehr Rechenleistung, Neulinge umzingeln."""
import random
from math import comb
from statistics import median
def attack(p, depth, brake, rng):
    """Privater Zweig ab `depth` Bloecken zurueck. Minuten bis er uebernommen wird."""
    t=own=riv=0.0; own=depth; since=None
    while t<7*1440:
        t+=rng.expovariate(1+p)
        if rng.random()<1/(1+p): own+=1
        else: riv+=1
        if riv<=own: since=None; continue
        if brake=="10x" and riv>=10*own: return t
        if since is None: since=(t,min(3*own,1440))
        if t>=since[0]+since[1]: return t
    return None
rng=random.Random(1)
print("Leistung  Tiefe | mit 10x-Abkuerzung | ohne")
for p in (5,12,20,40,100):
    for d in (30,60,360):
        r=[[x for x in (attack(p,d,b,rng) for _ in range(150)) if x] for b in ("10x","none")]
        print(f"{p:6}x {d:6}  | {median(r[0]):9.0f} min     | {median(r[1]):6.0f} min")
print("\nNeuling waehlt 8 Nodes zufaellig: Anteil, der NUR beim Angreifer landet")
for honest in (3,5,10,30):
    print(honest,"ehrliche:",*(f"{evil} boese {comb(evil,8)/comb(evil+honest,8):.0%}  " for evil in (10,20,50,100)))
print("\nZusaetzlich alle 10 min ein kurzer Besuch bei einer zufaelligen bekannten Node: Median bis zur ersten ehrlichen")
for honest,evil in ((3,20),(3,100),(10,100)):
    q=honest/(honest+evil); n=1
    while 1-(1-q)**n<.5: n+=1
    print(honest,evil,n*10,"min")
