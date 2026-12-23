# Marble Run, die Murmelbahn: sofort bezahlen

Unsere zweite Ebene heißt **Marble Run**, auf Deutsch **Murmelbahn**: einmal aufgebaut, und jede Zahlung
rollt sofort ans Ziel. Der Entwurf ist vom 23.12.2026, seit 0.6.0 ist er samt Gruppen ganz eingebaut. Alles
läuft nur mit Spielgeld. Nachrechnen: `python3 sim/layer2.py`

## Ziel

Bezahlen in Sekunden, fast kostenlos, beliebig oft. Die Wallet zeigt ein Guthaben und einen
Knopf „Senden“, den Rest erledigt sie selbst. Niemand muss jemandem sein Geld anvertrauen.

## Unsere Besonderheit

Eine quantensichere Unterschrift samt Schlüssel belegt 5.261 Bytes, und mehrere lassen sich
nicht zusammenfassen. Bauarten für Bitcoin, bei denen viele gemeinsam unterschreiben, lohnen
sich bei uns nicht. Hashes sind dagegen klein (32 Bytes) und quantensicher. **Die Leitidee:
Hashes statt Unterschriften, wo immer es geht.**

## Reichen unsere Grundregeln?

Für den ersten Prototyp ja. Für die Verbesserungen kamen drei Bausteine dazu:

| Neuer Baustein | Bedeutung | Wofür |
|---|---|---|
| **Feste Auszahlung** | Das Guthaben darf nur an vorher festgelegte Ziele gehen. Keine Unterschrift nötig | Viele Kanäle in einem Eintrag |
| **Lose Unterschrift mit Nummer** | Gilt für jeden älteren Stand desselben Kanals, nicht nur für eine bestimmte Zahlung | Neu ersetzt alt, ohne Strafe |
| **Mehrere Geheimcodes** | Bis zu 512 Codes in einer Bedingung statt einem | Gruppe günstig auflösen |

Sie gelten ab dem Neustart des Testnetzes. Das laufende Testnetz kennt sie nicht: Bis zum
Neustart darf dort niemand solche Adressen benutzen. Gewöhnliche Adressen ändern sich nicht.

**Genaue Regeln** (jede einzelne ist nötig, siehe Prüfung):
1. Feste Auszahlung: Die ersten Ausgänge der Zahlung stimmen genau mit der Festlegung überein.
   Weitere Eingänge und Ausgänge sind erlaubt, damit jeder die Gebühr nachlegen kann.
2. Lose Unterschrift: Sie umfasst Netz, Kanal-Kennung, Nummer, die ersten Ausgänge und eine Notiz
   von 32 Bytes. Die Nummer muss höher sein als die in der Bedingung. Die Notiz prüft die Kette
   nicht, sie macht sie nur öffentlich: Darin steht, was man zum Ersetzen dieses Standes wissen
   muss. Ohne sie müsste jeder alle alten Stände aufheben. Das fiel erst beim Umbau auf.
3. Ein Guthaben mit 1. oder 2. steht an erster Stelle der Zahlung, und nur eines je Adresse. Sonst
   ließen sich zwei Guthaben mit einer einzigen Auszahlung verbrauchen.
4. Die Kennung ist für jeden Kanal neu und zufällig.

## So funktioniert es

**Gastgeber** kann jeder sein, der eine Node dauerhaft laufen lässt und Marbles bereitstellt. Er
verdient kleine Gebühren am Weiterleiten. Stehlen kann er nichts.

1. **Einsteigen:** Ein Gastgeber öffnet mit *einer* Zahlung Kanäle für bis zu 64 Leute (möglich wären 512). Ihre Adressen
   stecken als Baum aus festen Auszahlungen in einem einzigen Hash. Neue Nutzer brauchen dafür
   weder Coins noch eine Unterschrift und können gleich Geld empfangen.
2. **Bezahlen:** Beide unterschreiben den neuen Stand mit der nächsten Nummer. Ein Hin und Her
   genügt. Zu Fremden geht es über Gastgeber, gesichert mit einem Geheimcode wie bisher.
3. **Wechseln oder Aussteigen:** Der Nutzer bekommt sein Geld an anderer Stelle, und genau dabei wird
   sein Räumungscode bekannt. Beides passiert zusammen oder gar nicht.
4. **Auflösen:** Hat der Gastgeber alle Codes, holt er sein Geld mit einer Unterschrift zurück. Fehlen
   einige, klappt er nur deren Äste auf. Wer lange offline war, verliert nichts. Es gibt kein
   Ablaufdatum wie bei [Ark](https://bitcoinops.org/en/topics/ark/).
5. **Notausgang:** Antwortet der Gastgeber nicht, reicht der Nutzer den neuesten Stand selbst ein und
   bekommt sein Geld nach der Wartezeit. Dafür braucht er niemandes Erlaubnis.

**Alte Stände** kosten nicht mehr das ganze Geld: Reicht jemand einen ein, etwa aus einer alten
Sicherung, ersetzt ihn der neueste. Die Idee stammt von
[Eltoo](https://bitcoinops.org/en/topics/eltoo/) und fehlt Bitcoin bis heute.

**Wächter:** Beliebige Nodes heben den neuesten Stand verschlüsselt auf. Lesen können sie ihn erst,
wenn jemand einen alten einreicht. Auch dann sehen sie die Aufteilung nicht vorab, und Geld
umlenken können sie nie.

## Gerechnet

| | Erster Prototyp (Dezember 2026) | Entwurf |
|---|---|---|
| Platz in der Kette je Nutzer, auf und zu | 16.255 Bytes | 107 Bytes (256er-Gruppe, alle räumen) |
| Zahlungen je Kanal | 65.000 | unbegrenzt |
| Alter Stand eingereicht | alles weg | wird ersetzt |
| Speicher des Wächters je Kanal | noch kein Wächter vorgesehen | rund 10,7 kB, egal wie viele Zahlungen |
| Allein aussteigen | 16,3 kB samt Öffnen | rund 18 kB, mindestens 0,00031 Marbles |

Zum Vergleich: Eine normale Zahlung belegt 5.480 Bytes.

## Geprüft

Das Modell lässt einen Angreifer zufällige Zahlungen aus allem bauen, was er kennt, auch aus
allen alten Ständen. Je 1.500 Durchläufe, einmal gegen einen ehrlichen Nutzer und einmal gegen
einen ehrlichen Gastgeber:

- Mit allen Regeln: **kein Verlust**.
- Fehlt eine Regel (Wartezeit, erste Stelle, Kennung, Nummer): jedes Mal Verluste. Das Modell
  erkennt Fehler also.

Dieselben Angriffe laufen auch gegen den echten Kern, mit echten Unterschriften
(`tests/covenants.rs`). In einer Kopie wurde jede der elf Prüfungen einzeln abgeschaltet, und jedes
Mal schlugen die Tests an.

Der Kanal selbst läuft in `tests/channel.rs` gegen die echte Kette: Betrugsversuche mit jedem alten
Stand, verlorene Nachrichten, alte Sicherungen und zufällige Abläufe mit Abbruch mitten in einer
Zahlung, rund 1.900 am Stück ohne Verlust. Auch hier wurden 16 Prüfungen einzeln abgeschaltet, und
die Tests bemerken jede.

**Nicht im Modell:** Gebühren, volle Blöcke, laufende Zahlungen über mehrere Stationen und echte
Kryptografie. Ein Modell ist kein Beweis.

## Speichern und Übertragen

Zwischen zwei Bekannten, mit Spielgeld: `marbles --net regtest run`, daneben `marbles --net regtest instant`. Der
eine lädt mit `invite` ein, der andere eröffnet mit `open CODE BETRAG`.

- **Erst speichern, dann senden.** Jeder neue Stand liegt verschlüsselt auf der Platte, bevor eine
  Unterschrift hinausgeht. Klappt das nicht, hört das Programm auf.
- **Leitung:** Beide kennen das Geheimnis aus der Einladung. Damit ist sie verschlüsselt und auch gegen
  Quantencomputer sicher. Fremde kommen über die Anmeldung nicht hinaus.
- **Schlüssel:** Anders als sonst bleibt die Wallet entsperrt, solange sie sofort bezahlen soll. Die Node
  bekommt den Schlüssel trotzdem nie.

Gemessen am 23.12.2026 zwischen zwei Rechnern im lokalen Netz, mit Speichern auf beiden Seiten:

| | |
|---|---|
| Eine Zahlung hin und zurück bestätigt | 15 ms im Mittel, höchstens 29 ms |
| 300 Zahlungen nacheinander | 5 Sekunden |
| 8 harte Abstürze mitten im Bezahlen | beide Seiten danach auf den Cent gleich |
| 453 Zahlungen insgesamt | 2 Einträge in der Kette |

Über das Internet kommt die Laufzeit der Leitung dazu, meist unter einer Zehntelsekunde.

**Schneller seit 0.5.6.** Vorher fragte jede Seite vor jedem Schritt, ob sie dran ist. Jetzt gibt den Zug
weiter, wer fertig ist (`pass_turn`), und gespeichert wird nur noch, was einen Absturz überstehen muss.
Gemessen mit `many_pay_at_once` über einen Vermittler, alles auf einem einzigen Prozessorkern:

| | vorher | jetzt |
|---|---|---|
| Zahlungen je Sekunde bei einem Vermittler | 28 | 42 |
| Eine Zahlung nach der anderen, Leitung mit 50 ms je Richtung | 603 ms | 410 ms |

Fast die Hälfte der Zeit kostet das sichere Speichern. Das bleibt: Erst speichern, dann senden.

## Über andere bezahlen

Der Empfänger tippt `request BETRAG` und gibt die Rechnung weiter, der Zahlende tippt `pay RECHNUNG`.
Gastgeber ist, wer mit `--host` läuft.

- **Alles oder nichts:** Jede Station sperrt den Betrag mit demselben Hash. Erst der Geheimcode des
  Empfängers löst ihn ein, rückwärts durch alle Stationen. Kein Gastgeber kann das Geld behalten.
- **Kosten:** je Gastgeber 0,05 Prozent, höchstens 0,005 Marbles, und höchstens vier hintereinander.
- **Antwortet jemand nicht,** entscheidet die Kette. Geprüft sind ein und zwei schweigende Gastgeber
  hintereinander und Abstürze mitten im Weiterreichen.
- **Was ein Gastgeber sieht:** Betrag, den Gastgeber des Empfängers und eine Zufallszahl. Der des Empfängers erfährt
  außerdem, dass sein Kunde eine Rechnung geschrieben hat, aber nicht, über wie viel oder für wen.

## Eine Adresse bezahlen

Eine Rechnung braucht zuerst den Empfänger: Seine Wallet denkt sich den Geheimcode aus. Seit 0.8.0 geht es auch ohne sie sofort,
wenn beide einen Kanal **beim selben Gastgeber** haben. Alles andere an eine Adresse geht über die Kette. Ausführlich und mit
allen Regeln auf Englisch: [MARBLE-RUN.md](MARBLE-RUN.md#paying-an-address). Code: `src/mailbox.rs`, `src/instant/cards.rs`,
`src/instant/direct.rs`.

- **Postfach:** In jeder neuen Adresse steckt der Fingerabdruck eines öffentlichen Schlüssels für ML-KEM-768. Den Schlüssel selbst hebt der
  Gastgeber des Empfängers auf, der Zahlende prüft ihn an der Adresse. Ein fremdes Postfach lässt sich so nicht anhängen.
- **Der Zahlende vergisst den Code:** Seine Wallet verschließt ein frisches Geheimnis mit diesem Schlüssel und behält nur den Hash des Codes. Ausrechnen
  kann ihn danach nur der Empfänger. Betrag und Adresse stecken mit darin, der Gastgeber kann beides nicht ändern.
- **Nie beides:** Ist der Empfänger nicht erreichbar, kommt das Geld aus dem Tresor, mit Ansage. War der Betrag schon gesperrt, geschieht
  das nur mit einem Beleg, dass er zurück ist. Eine abgelaufene Zeit oder eine getrennte Leitung ist keiner.
- **Schweigt jemand mitten in der Zahlung,** hängt der Betrag fest: beim Gastgeber gut zwölf Tage, rund neun, wenn man den Kanal in den ersten sechs Tagen selbst
  schließt, beim Empfänger rund sechs. Bei vollen Blöcken dauert es länger. Behalten kann ihn keiner von beiden.
- **Was der Gastgeber mehr sieht:** Er erkennt, dass mehrere Zahlungen an dieselbe Adresse gehen, und eine öffentliche kann er seinem Kunden
  zuordnen. Deshalb für jeden Kontakt eine eigene.

## Öffentliche Gastgeber

Mit `--host` und `--listen` nennt der Befehl `host` eine Adresse, die jeder kennen darf. Wer sie als
`--peer` angibt, bezahlt darüber sofort.

- **Erster Anruf:** Die Adresse enthält einen Fingerabdruck des Schlüssels. Beide einigen sich mit
  ML-KEM-768 auf ein Geheimnis, danach läuft alles wie mit einer Einladung. Stiehlt jemand später den
  Schlüssel des Gastgebers, kann er mitgeschnittene erste Anrufe öffnen und die Beträge darin lesen,
  aber kein Geld bewegen.
- **Empfangen:** Ist die Einzahlung bestätigt, eröffnet der Gastgeber einen zweiten Kanal mit eigenem
  Geld: höchstens so viel wie der Kunde, höchstens 20 Marbles und ein Zwanzigstel seines freien Guthabens.
- **Leere Versprechen:** Wer nur anklopft oder nie einzahlt, wird vergessen. Höchstens 50 Fremde und 500
  offene Einzahlungen zugleich, davon 16 je Anschluss, und über Tor höchstens die Hälfte der
  Einzahlungen. Ist es voll, geht der Fremde, der am längsten zögert.
- **Viele Kunden:** Gemessen mit echten Leitungen und Kanälen (`src/instant/load.rs`), alles auf einem Kern, auch
  die Kunden. Mit den Gruppen in 0.6.0 war Arbeit dazugekommen, die mit dem Quadrat der Kunden wuchs:

  | Kunden zugleich | 0.6.0 bis 0.6.2, je Nachricht (längste) | danach |
  |---|---|---|
  | 250 | 0,15 ms (0,6 ms) | 0,10 ms (0,4 ms) |
  | 1.000 | 1,3 ms (184 ms) | 0,13 ms (0,5 ms) |
  | 2.000 | 13 ms (2,5 s) | 0,17 ms (0,7 ms) |

  Bis 0.6.2 hatte jeder Kunde vier eigene Threads, und nach ein paar tausend Kunden war der Speicher eines kleinen
  Servers voll. Jetzt bedienen höchstens vier Threads alle Leitungen (`src/instant/wire.rs`), einen eigenen braucht nur,
  wer sich gerade anmeldet. Kommt die Wallet nicht nach, wartet jede Leitung, bis wieder Platz ist
  (`src/instant/post.rs`). Was längst ausgezahlt ist, wirft ein Vermittler weg. Wer nie etwas abholt, hält die anderen
  nicht auf. Je Kunde braucht er höchstens 90 KB Speicher (gemessen samt der Gegenseite), der kleinste Server mit 1 GB
  reicht damit für rund 5.000. Der Dienst darf die Hälfte des Speichers benutzen, auf einem größeren also mehr.
- **Nur ansehen, was sich ändert:** Ein Vermittler geht nicht mehr bei jeder Nachricht alle Kanäle durch. Die Liste der
  Kanäle merkt sich selbst, welche seit der letzten Runde jemand verändern konnte (`src/instant/roster.rs`), und das
  prüft der Übersetzer: Anders kommt man an einen Kanal zum Ändern nicht heran. Für wen eine Zahlung ist, steht in der
  Rechnung nur als Zahl, mit der Fremde nichts anfangen können. Der Empfänger kündigt sie seinem Vermittler deshalb an,
  sobald er die Rechnung schreibt. Sonst müsste der alle Kanäle durchprobieren. Er erfährt so auch von
  Rechnungen, die nie jemand bezahlt, aber weder Betrag noch Zweck.
- **Eindeutige Namen:** Bis 0.6.2 lag jeder Kanal unter einem Namen aus 4 Bytes in der Ablage. Bei 100.000 Kanälen hätten
  wahrscheinlich zwei denselben gehabt, und mit etwas Rechnen hätte ein Kunde das auch absichtlich geschafft: Der
  Vermittler hätte den Stand des einen mit dem des anderen überschrieben. Jetzt sind es 32 Bytes.
- **Viele Zahlungen:** Unterschrift und Speichern kosten das meiste. Deshalb sichert ein Vermittler alles, was gerade
  ansteht, mit einem Schreibvorgang und arbeitet weiter, während die Platte schreibt. Hinaus geht eine Nachricht erst,
  wenn sicher liegt, worauf sie beruht. Zwischen zwei Vermittlern gibt eine Unterschrift bis zu 200 Zahlungen weiter.
  Geprüft und unterschrieben wird auf allen Kernen. Gemessen auf einem Mac mit zehn Kernen, auf dem auch alle Kunden
  laufen (`many_pay_at_once`, `one_channel_carries_many_payments`):

  | Zahlungen je Sekunde | ein Kern, wartet auf die Platte | jetzt |
  |---|---|---|
  | 64 Paare bezahlen sich | 361 | 880 |
  | 200 Kunden bezahlen denselben Empfänger | 598 | 1.530 |
  | ebenso, dazu 5.000 untätige Kunden | nicht gemessen | 1.300 |
  | ebenso, dazu 20.000 untätige Kunden | nicht gemessen | 1.020 |

  Bis 0.6.2 waren es auf einem Kern der Workstation rund 55, weil jede Zahlung einzeln gespeichert wurde.
- **Eine Rechnung für beides:** Sie enthält auch eine Adresse. Geht es nicht sofort, bezahlt dieselbe
  Rechnung über die Kette.
- **Passwort:** einmal beim Öffnen. Ohne weiteres Passwort gehen höchstens 1 Marble je Zahlung und
  zusammen 5 hinaus. Die Grenze prüft der Kern, nicht die Oberfläche.
- **Handy:** Es lässt sich seinen Kanal beweisen, wie sein Guthaben. Verschwindet die Einzahlung, liest
  es die Blöcke seitdem und ersetzt einen alten Stand selbst.

**Vor echtem Geld nötig:** Gastgeber von verschiedenen Leuten. Die Wallet nutzt seit 0.6.0 zwei zugleich, und
jeder bewacht den anderen. Gehören beide demselben, nützt das nichts, und so ist es im Testnetz noch. Bleibt die
App dann länger als die Wartezeit zu (jetzt drei Tage), könnte er einen alten Stand auszahlen.

## Gruppen

Eingebaut seit 0.6.0 (`src/group.rs`, `src/instant/team.rs`). Jeder Kunde hat zwei Kanäle: einen, in den er
selbst einzahlt, und einen Platz in einer Gruppe, in die der Vermittler einzahlt. Nur der zweite teilt sich
seinen Eintrag in der Kette.

- **Sammeln:** Melden sich mehrere Kunden, wartet der Vermittler zwei Blöcke und zahlt dann einmal für alle ein, für
  höchstens 64. Der Baum verzweigt sich je vierfach und ist höchstens drei Ebenen tief.
- **Prüfen statt vertrauen:** Jeder Kunde rechnet seinen Weg durch den Baum selbst nach. Erst danach gilt sein Platz.
  Jedes Angebot bekommt einen frischen Schlüssel, sonst gäbe es zwei verschiedene erste Stände.
- **Umziehen statt schließen:** Braucht jemand seinen Platz nicht mehr, bezahlt er sich selbst: erst sperrt er sein
  Guthaben im alten Platz, dann der Vermittler dasselbe in einem anderen Kanal, beides mit dem Räumungscode
  als Geheimcode. Das kostet nichts, dauert unter einer Sekunde und berührt die Kette nicht.
- **Räumen:** Kennt der Vermittler alle Codes eines Astes, holt er ihn mit einer Unterschrift zurück. Fehlen nach der
  doppelten Wartezeit weniger als die Hälfte, klappt er den Ast auf und räumt die Teile einzeln.
- **Allein gehen:** Jeder kann den Weg zu seinem Platz aufklappen, einen Block je Ebene, ohne eigenes Geld und ohne
  den Vermittler. Die anderen merken davon nichts.
- **Wächter** erkennen einen solchen Kanal an seiner Kennung, weil sein Ort in der Kette vorher nicht feststeht.
- **Alt und neu:** Wallets vor 0.6.0 bekommen wie bisher einen einzelnen Kanal. Zuerst müssen die Vermittler auf die
  neue Version, danach die Wallets.

**Gemessen** mit 64 Mitgliedern (`tests/group.rs`): Einzahlung und Räumen zusammen unter 350 Bytes je Kanal statt
rund 11.000. Der Kanal, in den der Kunde selbst einzahlt, bleibt ein eigener Eintrag. Wer neu dazukommt, braucht
insgesamt also etwa halb so viel Platz wie vorher, und nur wer ohne eigenes Geld anfängt, fast keinen. Das geht
technisch, die Apps bieten es noch nicht an.

**Beim Prüfen gefunden, bevor es veröffentlicht war:** In der ersten Fassung sperrte der Vermittler das Guthaben im neuen
Kanal, ohne im alten etwas in der Hand zu haben. Ein Kunde hätte sich den alten Platz über die Kette auszahlen lassen
und danach im neuen noch einmal eingelöst. Deshalb die Sperre zuerst im alten Platz, mit denselben Fristen wie
bei jeder weitergereichten Zahlung (`a_cheating_customer_never_gets_paid_twice`).

## Läden

Wer viel empfängt, füllt seinen Platz. Ist nur noch ein Viertel dessen frei, was er hat, bittet die Wallet um einen
größeren: doppelt so groß wie das, was ihm dort schon gehört, höchstens ein Zwanzigstel vom freien Geld des
Vermittlers. Sobald er bestätigt ist, zieht das alte Guthaben von selbst um. Das geht achtmal hintereinander,
danach beginnt es von vorn. Der Vermittler bindet dabei nie mehr als der Laden selbst. Über 100 Marbles hinaus
wächst ein Platz nur, solange dort höchstens die Hälfte von allem liegt, was der Laden besitzt. Zum Start ist bei 20
Marbles ganz Schluss (`GROW` in `src/instant/pocket.rs`).

## Empfangen bei geschlossener App

Hat der Empfänger seine App zu, hebt der Vermittler eine Zahlung bis 1 Marble bis zu einem Tag auf. Einlösen kann er
sie nicht, ihm fehlt der Geheimcode. Der Zahlende darf seine App inzwischen schließen. Öffnet der Empfänger seine
nicht rechtzeitig, geht das Geld zurück. Größere Beträge gehen gleich über die Kette.

## Tresor und Marble Run

Die Apps zeigen zwei Beträge und ihre Summe (`src/instant/pocket.rs`, `src/instant/desk.rs`). Der **Tresor** liegt auf der
Kette, dafür genügen immer die 24 Wörter. In **Marble Run** liegt, was in Sekunden bezahlt. Kanäle und Gastgeber bekommt
niemand zu sehen.

- **Aufladen:** nur auf Wunsch und mit Passwort, 1 bis 25 Marbles (`LIMIT`). Bis 20 liegen beim ersten Gastgeber, der Rest bei einem
  zweiten. Fällt einer aus, geht es ohne Pause weiter. Meldet sich niemand, bleibt das Geld im Tresor, und die App sagt es.
- **Auszahlen:** alles oder ein Teil. Bliebe weniger als 1 Marble, dann alles. Mit dem Gastgeber dauert es rund zwei
  Minuten. Antwortet er eine Minute lang nicht, geht es allein, dann gilt die Wartezeit.
- **Dazuladen und Teile auszahlen** bauen den Kanal neu. Der alte bleibt offen, bis der neue benutzbar ist. Reicht das freie Geld
  dafür nicht, schließt der alte zuerst.
- **Nachladen** von selbst gibt es nur, wenn man es beim Aufladen ankreuzt, höchstens einmal in 30 Blöcken.
- **Keine geschenkten Plätze:** Auch wer nur empfangen will, lädt zuerst auf. Sonst könnten Fremde das Geld des Gastgebers binden,
  ohne selbst etwas einzusetzen. Alle anderen bekommen ihre Marbles über die Kette in den Tresor.
- **30 Tage Stille:** Hört ein Gastgeber zehn Wartezeiten lang nichts von einem Kunden, zahlt er ihn aus (`settle_quiet`). Danach finden
  die 24 Wörter alles ohne fremde Hilfe wieder. War der Gastgeber selbst aus, wartet er noch einen Tag.
- **Umstieg von 0.7.0:** Was schon in Marble Run liegt, bleibt dort. Nachgeladen wird nicht mehr, das erklärt die App einmal.
- **Im Verlauf unsichtbar:** Aufladen und Auszahlen sind keine Zahlungen und stehen nicht in der Liste. Nur die Guthabenkurve
  rechnet sie mit (Zeilen `move` in `view`).
- **Eine Rechnung für alle Apps:** Die Zeile `run` in `view` nennt Tresor, Marble Run und Unterwegs, zusammen immer genau alles.
  Die Sätze dazu (`says`, `road`, `note`) kommen fertig aus dem Kern.
- **Weg wählen:** `check-pay` sagt vor dem Senden, ob es sofort geht und was es kostet. Reicht das
  Geld auf der Kette nicht, legt `send` erst alles zusammen und bezahlt mit dem nächsten Block.
- **Gastgeber wechseln:** Antwortet einer dreimal nicht, nimmt die Wallet beim nächsten Öffnen eines
  Kanals den nächsten. Schließt ein Kunde, holt der Gastgeber seinen Gegenkanal von selbst zurück.
- **Volle Blöcke:** Bleibt eine Zahlung beim einseitigen Schließen liegen, geht sie mit höherer Gebühr
  noch einmal hinaus, siehe „Mitbieten“. Das bezahlt eigenes Geld außerhalb des Kanals. Wer keines
  hat, ist auf das Polster im Kanal angewiesen.
- **Kosten:** rund 0,00006 Marbles je Öffnen oder Schließen. Beim Öffnen liegen dazu 0,00045 Marbles
  für das Schließen bereit. Was davon übrig ist, kommt zurück.

## Verlorenes Gerät

Zu jedem Kanal gehört etwas Zufälliges, das die 24 Wörter nicht kennen. Deshalb bekommt jeder
Gastgeber, bei dem man einen Kanal hat, ein verschlüsseltes Päckchen (`src/instant/safe.rs`).

- **Inhalt:** die Umrisse aller eigenen Kanäle, auch der bei anderen Gastgebern. Öffnen können es nur
  die 24 Wörter, und auch danach fragen kann nur, wer sie hat.
- **Zeitpunkt:** Es liegt beim Gastgeber, bevor die Einzahlung hinausgeht.
- **Auf dem neuen Gerät:** Nach dem Wiederherstellen fragt die Wallet jeden bekannten Gastgeber. Den
  neuesten Stand schickt danach die Gegenseite oder ein Wächter, belegt mit der eigenen Unterschrift.
- **Gastgeber verschwunden:** Mit einem zweiten findet man auch den Kanal beim ersten, samt neuestem
  Stand, und kann ihn allein schließen.
- **Grenzen:** Mindestens ein Gastgeber muss noch da und der Wallet bekannt sein. Kanäle, die nur per
  Einladung zwischen zwei Leuten entstanden, sichert nur, wer zusätzlich einen Gastgeber hat.
  Verschweigt der einzige Gastgeber den neuesten Stand, fällt es nicht auf. Verlauf und offene
  Rechnungen kommen nicht zurück. Dieselben Wörter nie auf zwei Geräten zugleich benutzen.

## Wächter

Jeder verbundene Gastgeber passt auf die anderen Kanäle auf. Ein eigener zweiter Rechner geht auch:
dort `invite`, hier `friend CODE`.

- Er bekommt den neuesten Stand verschlüsselt und kann ihn erst lesen, wenn jemand einen Stand
  einreicht. Ist der alt, ersetzt er ihn. Umlenken kann er nichts.
- Hat der Besitzer nur noch eine alte Datei, bekommt er vom Wächter den neuesten Stand zurück.
- Er braucht dafür selbst ein kleines Guthaben und muss laufen. Gesperrte Zahlungen, die gerade
  unterwegs sind, kann er nicht für den Besitzer abholen.

**Dauertest am 26.12.2026** mit 0.7.0 (`tools/chaos-instant.py`): vier Läufe mit je einem Vermittler und
vier Kunden, 973 Sofortzahlungen, 320 harte Abbrüche mitten im Betrieb, kein Geld verloren oder doppelt.
Alles auf einem Rechner, nicht über das echte Internet.

**Angegriffen am 23.12.2026.** Behoben: Ein Fremder konnte einem Wächter gefälschte Stände geben, die
ihn abstürzen ließen oder den echten verdrängten (4.000 manipulierte Stände: vorher 5 Abstürze und
2.815 angenommen, jetzt keiner). Eine erfundene Entfernung brachte die Wegsuche zum Absturz, und
16 langsame Verbindungen sperrten einen Gastgeber für alle anderen.

## Mitbieten

Gefunden am 25.12.2026 und nachgestellt: Ein Betrüger reicht nacheinander viele alte Stände ein.
Jeder verschiebt die Auszahlung ein wenig, bis eine gesperrte Zahlung verfallen ist und er sie behält.
Mit der alten Regel stahl er so 3 Marbles für 0,038 Marbles Gebühren.

- **Neue Regel** (`Bid` in `src/channel.rs`): Zwei Blöcke lang genügt die Mindestgebühr. Danach bietet
  die Wallet mit jedem Block viermal so viel, bis zu einem Zehntel dessen, was auf dem Spiel steht.
  Gezählt wird ab dem Beginn des Schließens und nach der Zahl der alten Stände, nicht bei jedem neu.
- **Ergebnis:** Im selben Angriff verbrennt der Betrüger 2,7 Marbles, gewinnt 15 Blöcke und bekommt
  nichts. Uns kostet die Abwehr rund 0,3 Marbles (`stalling_with_old_states_costs_more_than_it_steals`).
- **Viele zugleich:** Jede Abwehr braucht einen eigenen Betrag außerhalb des Kanals. Vermittler teilen
  ihr freies Geld deshalb von selbst auf 32 Beträge auf.
- **Wächter** wissen nicht, worum es geht, und bieten höchstens das 64-Fache des Mindesten.

## Härtung seit 0.5.6

- **Veraltete Kette:** Fehlt der eigenen Node der Uhr nach mehr als die halbe Wartezeit (im Testnetz
  720 Blöcke), legt die Wallet auf und nimmt niemanden an, bis sie aufgeholt hat. Sonst könnte der
  Kanal längst ausgezahlt sein, und eine Zahlung darin gäbe dem Vermittler den Geheimcode umsonst.
  Fristen zählen ab der Höhe, die die Kette der Uhr nach haben müsste.
- **Massenabhebung:** Lassen viele abgesprochene Kanäle ihre Zahlungen im selben Block verfallen, muss
  der Vermittler alle in den wenigen Blöcken Reserve einlösen (bei Lightning „Flood and Loot“). Deshalb
  sind höchstens 1.200 fremde Zahlungen zugleich unterwegs. Jeder Kanal bekommt höchstens ein
  Zweiunddreißigstel des Freien, ein selbst gewählter Vermittler ein Viertel. Allein kann so niemand alle Plätze belegen, mit sehr vielen eigenen Kanälen schon.
- **Verstopfte Wege:** Zwischen zwei Vermittlern passen 200 Zahlungen zugleich in einen Kanal, bis 0.6.2 waren es 10. Damals
  konnte ein einziger Kunde sie alle absichtlich hängen lassen, dann war der Weg für jeden anderen tagelang zu. Jetzt
  bekommt ein Kunde höchstens ein Viertel der freien Plätze. In seinen eigenen Kanal passen nur 10, er braucht also
  sehr viele Kanäle.
- **Falsche Vermittler:** Vermittler zu sein kann jeder von sich behaupten, auch unter der Nummer eines anderen. Bis
  0.6.2 bekam er dann dessen Zahlungen und konnte sie tagelang festhalten, stehlen konnte er sie nicht. Jetzt ist die
  Nummer der Fingerabdruck eines Schlüssels aus der Wallet, und in jedem Kanal unterschreibt der Vermittler dessen
  Adresse. In der stecken frische Schlüssel beider Seiten, der Ausweis gilt also nirgendwo sonst (`src/instant/atlas.rs`).
- **Erfundene Wege:** Jeder Vermittler unterschreibt eine Liste derer, mit denen er Kanäle hat. Ein Weg zwischen zweien
  zählt nur, wenn beide ihn nennen. Die Listen reichen Vermittler untereinander weiter, jede gilt zwei Tage. Kunden
  bekommen nur, was dabei herauskommt, und danach nur noch, was sich ändert.
- **Erfundene Vermittler:** Vermittler sein darf jeder, auch hundertfach. Von einem Fremden nehmen wir höchstens 30 Listen, von
  einem selbst gewählten Nachbarn 1.000. So füllt jeder nur seinen eigenen Teil. Selbst gewählte gehen immer vor.
- **Viele Schließungen zugleich:** Die Node merkt sich, was in den letzten 6.000 Blöcken ausgegeben
  wurde, und liest nur Blöcke neu, in denen etwas Gesuchtes steht.
- **Fertig heißt fertig:** Zehn Blöcke zählen ab der letzten Abholung, nicht ab der Auszahlung davor. Eine
  abgelaufene Zahlung, die der andere nie abholt, hält den Kanal nicht für immer offen.
- **Alte Sicherung:** Zahlungen ohne bekannten Auftrag gibt ein Vermittler erst zurück, wenn er alle
  anderen Kanäle abgeglichen hat.
- **Eine Rechnung, eine Zahlung:** Der Zahlende merkt sich jede Rechnung dauerhaft, bevor Geld dafür
  hinausgeht, und zahlt sie kein zweites Mal, auch nicht über die Kette (`src/instant/paid.rs`). Den
  Geheimcode kennt ein Vermittler vom ersten Mal und könnte das zweite behalten. Nur wenn sicher nichts
  bezahlt ist, wird sie wieder frei. Ein Gerät, das aus den 24 Wörtern kommt, weiß davon nichts mehr.
- **Unsinn beim Wächter:** Zu einem Kanal können mehrere etwas abgeben. Reichte jemand zwei alte
  Stände nacheinander ein, folgte der Wächter dem zweiten nur mit einem davon, zufällig welchem. Wer
  genug Unsinn ablegte, schaltete ihn so aus. Jetzt folgt er mit allen. Ablegen darf nur, wer
  eingeladen ist oder einen offenen Kanal hat, höchstens 20 Stände. Ist der Kanal zu, verschwinden sie.

## Sind Kanäle der richtige Weg?

Recherche und Nachrechnen vom 25.12.2026. Ergebnis: **ja, aber nicht einzelne Kanäle allein.** Für viele
Nutzer braucht es Gruppen, und eine Wallet darf nie an nur einem Vermittler hängen.

**Warum überhaupt eine zweite Ebene:** Eine Zahlung belegt 5.480 Bytes, die Kette schafft 3 je Sekunde. Selbst
mit einem Block je Sekunde wären es 180, bei 86 GB am Tag für jede Node.

| Anderer Weg | Wer | Warum nicht |
|---|---|---|
| Sehr schnelle Blöcke | Kaspa | Sekunden statt sofort, und jede Node müsste ein Vielfaches speichern |
| Abstimmung der Reichen | Dash, 1.000 Dash Pfand | Wer viel hat, entscheidet. Widerspricht „nichts Zentrales“ |
| Abstimmung über Blöcke | Crosslink (Zcash), noch Testnetz | dauert über eine Minute, bringt Staking |
| Gemeinsamer Topf mit Betreiber | [Ark](https://second.tech/docs/learn/intro) | Sofort nur, wenn Sender und Betreiber sich nicht absprechen. Guthaben laufen ab, bei Second nach 28 Tagen |
| Schlüssel weiterreichen | [Spark](https://docs.spark.money/learn/trust-model) | Man muss glauben, dass Betreiber alte Schlüssel löschen. Braucht Rechentricks, die ML-DSA nicht kann |
| Beweise statt Zahlungen (STARK) | Forschung | Quantensicher, macht die Kette kleiner, aber nichts sofort. Für später beobachten |

**Unser Vorteil:** Lightning-Gruppen ([SuperScalar](https://delvingbitcoin.org/t/superscalar-an-implementation-report/2705))
laufen bisher nur auf Testnetzen, haben ein Ablaufdatum, und alle müssen dabei gemeinsam unterschreiben. Bitcoin
fehlen dafür die Regeln. Wir haben sie: feste Auszahlung, lose Unterschrift, bis zu 512 Codes. **Die
512 Codes bleiben also.** Der Rat vom selben Tag, sie zu streichen, war falsch.

**Was die Forschung über Kanäle sagt:** Kanäle zu zweit laufen im Alltag leer, das ist der Normalfall und keine
Panne. Kanäle für mehrere nutzen das Geld besser ([Pickhardt 2026](https://arxiv.org/abs/2601.04835)).

**Unsere Grenzen, nachgerechnet:**

- Einrichten und Auflösen kostet heute rund 22 kB je Nutzer. Eine Million Nutzer: 15 Tage volle Blöcke. In
  Gruppen im besten Fall 107 Bytes. Wer eigenes Geld mitbringt, zahlt dazu eine normale Zahlung.
- Ein Käufer, der im Monat das Zehnfache seines Kanals ausgibt, füllt rund zwölfmal nach.
- Ein Laden mit 5.000 Marbles am Tag und 100 je Kanal müsste 50-mal am Tag auszahlen.
- Vermittler haben am Anfang kein Geld, weil es keinen Premine gibt. Stecken 5 % aller geminten Marbles
  in Gegenkanälen zu je 20, reicht das nach drei Monaten für rund 1.900 Kunden.

**Was dafür fehlte und seit 0.6.0 eingebaut ist:**

1. ✅ Zwei Vermittler je Wallet zugleich
2. ✅ Drei Tage Wartezeit statt einem, und die beiden Vermittler bewachen sich gegenseitig
3. ✅ Empfangen bei geschlossener App
4. ✅ Gruppen, ohne Änderung an den Grundregeln
5. ✅ Plätze, die mit einem Laden mitwachsen

**Was dabei offen bleibt:** Es braucht mehrere Vermittler von verschiedenen Leuten, und Gruppen mit echten Fremden auf dem
Testnetz, bevor die Grundregeln feststehen.

## Was schwierig bleibt

- **Massenflucht:** Wollen alle gleichzeitig allein aussteigen, passen etwa 61 Kanäle in einen Block,
  also rund 88.000 am Tag. Mit festen drei Tagen Wartezeit reichte das für etwa 280.000 Kanäle. Deshalb zählen
  Fristen nicht mehr die Blöcke, sondern die Schläge einer **ruhigen Uhr**: Sind die Blöcke voll, schlägt sie nur bei
  jedem achten. So kommen rund 2,3 Millionen Kanäle rechtzeitig hinaus, also etwa 570.000 Wallets mit je vier, und halb
  so viele, wenn andere die Hälfte der Kette füllen (`sim/rush.py`). Baut ein Miner dabei nur leere Blöcke, geht die Uhr
  schneller: Mit 30 % der Rechenleistung reicht es noch für 1,1 Millionen, mit 40 % für eine halbe. Der Preis: Wer dauerhaft volle Blöcke bezahlt, kann
  Alleingänge von drei auf bis zu 24 Tage verzögern. Geld verliert dadurch niemand. Für sehr viel mehr Wallets reicht
  auch das nicht. Lightning hat [dasselbe Problem](https://bitcoinops.org/en/topics/expiration-floods/).
- **Betrugsversuche kosten nur Gebühren**, weil die Strafe wegfällt. Beim Hinhalten sind das inzwischen
  hohe, beim einfachen Versuch mit einem alten Stand bleiben sie klein. Dafür braucht es zuverlässige
  Wächter. Wie sie bezahlt werden, ist offen.
- **Gebundenes Geld:** Gastgeber müssen Marbles hinterlegen. Das begünstigt Große. Gegenmittel: Die
  Wallet nutzt immer mehrere Gastgeber, und wechseln ist billig. Ganz verhindern lässt es sich nicht.
- **Gebühr zum Ersetzen:** Wer einen alten Stand ersetzt, zahlt die Gebühr mit Geld außerhalb des
  Kanals. Die Wallet muss dafür immer etwas zurücklegen, oder ein Wächter springt ein.
- **Alte Sicherung:** Beim Verbinden gleichen beide ihren Stand ab, und wer zurückliegt, bekommt den
  neuesten samt eigener Unterschrift zurück. Verschweigt ihn die Gegenseite absichtlich, merkt man
  es nur mit einem Wächter. Dateien eines Kanals darf man deshalb nie aus einer Sicherung zurückspielen.
- **Verlorenes Gerät:** Die 24 Wörter holen alle Kanäle zurück, solange einer der Gastgeber noch da und
  bekannt ist (siehe „Verlorenes Gerät“). Sind alle weg, bleibt das Geld im Kanal liegen.
- **Kleingeld:** Unter etwa 0,0003 Marbles lohnt der Notausgang nicht.
- **Online sein:** Zum Empfangen muss die App innerhalb eines Tages einmal offen sein.
- **Verstopfen:** Jemand kann Zahlungen absichtlich hängen lassen und so Geld auf dem Weg blockieren.
  Auch Lightning hat dafür keine fertige Lösung.

## Nächste Schritte

1. ✅ Die drei Bausteine im Kern, mit Angriffstests an echten Zahlungen
2. ✅ Kanal auf „neu ersetzt alt“ umgebaut, Fristen für laufende Zahlungen geprüft
3. ✅ Kanäle auf der Platte speichern und übertragen, ausprobiert zwischen PC und Mac
4. ✅ Über andere bezahlen, Wächter
5. ✅ In die Wallets, als ein einziges Guthaben, mit öffentlichen Gastgebern
6. ✅ Gruppen, zwei Gastgeber zugleich, wachsende Plätze, Empfangen bei geschlossener App
7. Wochenlang mit Fremden auf dem Testnetz
8. Prüfung durch Fremde, erst dann echtes Geld
