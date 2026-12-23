#!/usr/bin/env python3
"""Ein sehr starker Miner kommt in ein kleines Netz und geht wieder: Wie lange steht es danach?"""
import random
from statistics import median
T=60
def run(hl,power,hours,own,rng):
    begin,stop,end=24*3600,(24+hours)*3600,(24+hours+240)*3600
    now=0.;t0=None;n=0;last=0.;times=[];evil=0
    def diff(t): return max(60*2**max(min((T*(n-1)-(t-t0))/hl,60),-60),.05) if n else 60.
    while now<end:
        # own: Schwierigkeit nach eigener Uhrzeit des Blocks (in 60-s-Schritten), sonst nach Vorgaenger
        while True:
            act=begin<=now<stop
            d=diff(now if own and n else last)
            rate=(1+(power if act else 0))/d
            edge=begin if now<begin else stop if act else 1e18
            if own: edge=min(edge,now+60)
            dt=rng.expovariate(rate)
            if now+dt<=edge: now+=dt;break
            now=edge
            if now>=end: break
        if now>=end: break
        n+=1
        if t0 is None:t0=now
        last=now;times.append(now)
        if act and rng.random()<power/(1+power): evil+=1
    after=[stop]+[t for t in times if t>stop]
    gap=max(b-a for a,b in zip(after,after[1:]))/60 if len(after)>1 else 14400
    # Stunden bis wieder 45 Bloecke/h
    rec=next((k for k in range(240) if sum(stop+k*3600<t<=stop+(k+1)*3600 for t in after)>=45),240)
    return gap,rec,evil/(hours*60)
rng=random.Random(5)
print("Halbw. Regel      Staerke Dauer | laengste Pause danach  wieder normal nach  Beute (x normaler Ausschuettung)")
for power,hours in ((20,6),(100,1),(100,6),(100,24),(1000,6)):
    for hl,own in ((6,0),(6,1),(2,0),(2,1),(1,0),(1,1)):
        r=[run(hl*3600,power,hours,own,rng) for _ in range(9)]
        a,b,c=(median(x) for x in zip(*r))
        print(f"{hl:3} h  {'eigene Zeit' if own else 'Vorgaenger '} {power:6}x {hours:3} h | {a:8.0f} min {b:14.0f} h {c:16.1f}x")
