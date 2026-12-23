# Änderungen

Alle Versionen laufen im Testnetz. Coins haben keinen Wert.

## 0.8.5

- **Behoben:** Wer beim Aufladen oder Auszahlen sofort bezahlte, sah Marble Run manchmal nicht sinken. Der Betrag ging stattdessen vom Tresor
  ab. Jetzt zahlt die App zuerst aus dem neuen Platz, sobald er offen ist, und Marble Run sinkt sofort
- Solange der neue Platz noch nicht offen ist, in etwa die ersten 10 Blöcke, geht es wie bisher vom Tresor ab
- Nur für Wallets. Nodes und Vermittler mit 0.8.0 oder neuer müssen nichts tun

## 0.8.4

- **Behoben:** Die Mac-App beendete sich, sobald das Feld zum Aufladen oder Auszahlen zuging, also nach einem Auftrag oder nach „Abbrechen“
- Nur für die Mac-App. Alle anderen müssen nichts tun

## 0.8.3

- **Aufladen und Auszahlen geht jetzt, auch wenn noch etwas unterwegs ist.** Der nächste Auftrag wird vorgemerkt und beginnt von selbst,
  sobald der erste fertig ist, auch nach einem Neustart. Tresor und Marble Run zeigen gleich den Stand nach beiden. Bis er beginnt, lässt er
  sich zurücknehmen
- Vorgemerkt wird höchstens ein Auftrag. Reicht das Geld dafür später nicht mehr, entfällt er, und die App sagt es
- **Alles auszahlen geht jederzeit sofort**, auch mitten im Aufladen. Ein vorgemerkter Auftrag entfällt damit
- Nur für Wallets. Nodes und Vermittler mit 0.8.0 oder neuer müssen nichts tun

## 0.8.2

- **Nach „Aufladen“ oder „Auszahlen“ zeigen Tresor und Marble Run sofort den Endstand.** Was im Hintergrund noch läuft, steht nur
  hinter einer kleinen Uhr. Ein Klick darauf zeigt, wie viel jetzt schon frei ist und wann der Rest folgt
- **Geändert:** Ist nach einer Zahlung nur das Wechselgeld noch unterwegs, sagt die App, wie viel gerade frei ist und wann mehr geht. Bisher
  löste sie dafür Marble Run auf
- Nur für Wallets. Nodes und Vermittler mit 0.8.0 oder neuer müssen nichts tun

## 0.8.1

- **Tresor und Marble Run zeigen nur noch, was du jetzt ausgeben kannst.** Ist etwas unterwegs, steht der gebundene Betrag an einer
  Uhr dazwischen. Ein Klick darauf zeigt, wie lange es noch dauert und was danach wo liegt
- **Behoben:** „So viel wie geht“ trug manchmal einen Betrag ein, den die App selbst nicht annahm, zum Beispiel 24,995
- **Behoben:** Reichte der Tresor während des Aufladens oder Auszahlens nicht für eine Zahlung, wartete sie bis zu 20 Minuten und scheiterte
  dann. Jetzt sagt die App sofort, wie viel gerade frei ist
- Nur für Wallets. Nodes und Vermittler mit 0.8.0 müssen nichts tun

## 0.8.0

- **Sofort an eine Adresse zahlen:** Haben beide Marble Run aufgeladen und beim selben Vermittler einen Kanal, kommt eine Zahlung an eine
  Adresse in Sekunden an, ohne Rechnung. Ist der Empfänger gerade nicht erreichbar, kommt das Geld aus dem Tresor, und die App sagt es.
  Wer das nicht will, wählt „Lieber gleich aus dem Tresor“
- **Neue Adressen sind etwa doppelt so lang.** Alte bleiben gültig. Für alle mit einer älteren Version zeigt „Empfangen“ daneben die kurze
- „Geld sofort empfangen“ lässt sich unter „Empfangen“ abschalten
- Kam eine Zahlung zurück, fragt die App, ob sie aus dem Tresor gehen soll. Von selbst zahlt sie nie ein zweites Mal
- Kommt das erste Geld an, fragt die App einmal, ob ein Teil davon in Marble Run soll. Ohne Zustimmung geschieht nichts
- **Die Maut beträgt höchstens 0,005 Marbles** je Vermittler statt 0,05
- **Behoben:** Unter Windows konnte die Node anhalten, wenn ein anderes Programm gerade eine ihrer Dateien las, etwa ein Virenscanner
- **Vermittler bitte zuerst aktualisieren, Wallets danach:** Ein Vermittler mit 0.7.3 lehnt Zahlungen über 10 Marbles von neueren
  Wallets ab, weil ihm die Maut zu klein ist. Verloren geht dabei nichts
- **Zurück auf 0.7.3:** Dort ist Geld auf den neuen langen Adressen nicht zu sehen, und nach längerer Zeit fehlt vielleicht auch Wechselgeld, bis
  `marbles wallet-refill` läuft. Verloren ist nichts, mit dieser Version ist alles wieder da
- Die leichte Wallet sucht nach dem Aktualisieren einmal länger, weil sie nach beiden Arten von Adressen fragt

## 0.7.3

- **Bitte alle zügig aktualisieren, vor allem Vermittler, Miner und wer Marble Run benutzt.** Diese Version schließt mehrere
  Sicherheitslücken in der Node, in der leichten Wallet und in Marble Run. Einige davon konnten Marbles kosten. Gefunden haben sie zwei
  Prüfungen durch andere KIs vom 27. bis 29.12.2026. Einzelheiten stehen hier, sobald die meisten aktualisiert haben
- **Geändert:** Ein Vermittler schließt einen Kanal rund drei Tage früher als bisher, wenn eine weitergereichte Zahlung darin offen bleibt, weil der
  Zahlende nicht mehr antwortet. Hängt eine Zahlung, öffne die App also binnen drei Tagen einmal
- **Geändert:** Eine Einzahlung in Marble Run lässt sich nicht mehr beschleunigen
- **Geändert:** Bestätigt nur eine einzige Node das Guthaben einer leichten Wallet, sagt sie das dazu
- **Schneller und sparsamer:** Die leichte Wallet fragt nach allen Kanälen zusammen statt nach jedem einzeln, und sie hebt nur noch auf, was ihr gehört
- **Server starten die Node nach jedem Ende neu.** Gibt die Node selbst auf, etwa bei voller Festplatte, endet das Programm jetzt mit einem Fehler
- **Behoben:** Ging `state.db` verloren, startete eine Node manchmal nicht mehr
- **Behoben:** Die Prüfung, ob ein Vermittler von außen erreichbar ist (`sudo marbles-host check`), meldete in 0.7.2 immer „Tor does not
  answer yet“. Sie wollte das Tor der Node benutzen, eine öffentliche Node hat aber keins. Jetzt startet sie dafür ein eigenes
- **Berichtigt:** Um die ruhige Uhr in vollen Zeiten anzutreiben, braucht es keine Mehrheit. In einen Block passen rund 61 Kanäle, nicht 83, bei
  einer Massenflucht reicht es damit für 2,3 statt 2,9 Millionen. Mehr dazu in [KNOWN-ISSUES.md](KNOWN-ISSUES.md)
- **Mehr Prüfungen:** rund 460 Tests, darunter die Angriffe aus beiden Prüfungen und Extremwerte in jedem Feld einer Nachricht

## 0.7.2

- **Einen Vermittler richtet jetzt jeder ein:** ein Befehl, drei Fragen, und Enter ist überall eine gute Antwort. Er fragt, wohin
  die Einnahmen sollen, wie viel auf dem Server bleibt (Vorgabe 400 Marbles) und ob er seine ersten Marbles selbst minen soll
- **Auszahlung einmal am Tag:** Was über dem gewählten Betrag frei ist, geht an deine eigene Wallet, ab 5 Marbles. Zuerst kommt eine
  kleine Probe. Erst wenn du sagst, welcher Betrag ankam, zahlt der Server von selbst aus. Geld in Kanälen bleibt unberührt
- **30 Adressen auf einmal:** Alle Apps kopieren sie unter „Empfangen“ für den eigenen Vermittler. So zahlt er jedes Mal an eine andere
- Selbst minen hört von allein auf, sobald der Betrag da ist. Viele Anbieter verbieten Mining, der Vertrag geht vor
- Der Server ruft sich über Tor selbst an und sagt, welcher Port beim Anbieter noch zu ist. Kennt er seine Adresse nicht, fragt er
  marbles.nexus, woher er anruft
- Neu: `sudo marbles-host settings`, `payout` und `check`
- **Behoben:** Wer über Tor viele Verbindungen zu einem Vermittler öffnete und dann schwieg, sperrte dort alle anderen aus. Jetzt muss
  gehen, wer am längsten trödelt, und Kunden behalten ihren Platz. Geld war nicht in Gefahr
- **Behoben:** Wuchs bei Marble Run der Platz für dein Guthaben, sah es einen Moment so aus, als fehlte Geld oder ginge in den Tresor
- **Zahlungen wiederfinden:** Gefundene Blöcke stehen in der Liste nur noch als eine Zeile je Tag. Die Mining-Seite zählt alle
  Blöcke, vorher war bei 500 Schluss, und auch der Verdienst war dann zu niedrig
- Die Zeit, bis Gemintes frei wird, springt nicht mehr um Stunden, wenn ein paar Minuten kein Block kommt. Das jetzige Tempo zählt
  nur noch für die nächsten 8 Blöcke, danach gilt eine Minute je Block
- Passt eine selbst eingetragene Vermittler-Adresse nicht zum Netz, etwa nach einem Neubeginn, sagt die Wallet das beim Aufladen
- Webseite: Marble Run hat einen eigenen Abschnitt mit einem kurzen Film
- **Mehr Prüfungen:** Zufallstests für alles, was über eine Leitung von Marble Run kommt, auch mit einem Kunden, mit zwei
  abgesprochenen Kunden und mit einem Vermittler, die absichtlich Unsinn schicken. Dazu echte Blöcke in falscher Reihenfolge. Und `cargo audit` sucht vor jeder Version nach bekannten Lücken in fremdem Code

## 0.7.1

- **Plan für den Tag, an dem ML-DSA fällt:** [EMERGENCY.md](EMERGENCY.md). Eine neue Version schaltet es ab einem
  angekündigten Block ab, einen Auslöser im Programm gibt es nicht
- **Kanäle haben einen Ersatzweg.** Beide Seiten zusammen können sie auch ohne ML-DSA auszahlen (Befehl `close-rescue`).
  Beim Bezahlen kostet das nichts, beim gewöhnlichen Schließen 32 Bytes. Es gilt für neue Kanäle, wenn beide Seiten 0.7.1
  haben. Alte Kanäle laufen weiter wie bisher
- **Gemeinsame Konten lassen sich mit den Ersatzschlüsseln leeren** (Befehl `shared-rescue`). Die Schlüssel steckten schon immer
  in der Adresse, es gab nur keinen Befehl dafür. Das gilt also auch für bestehende Konten
- **Dringender Update-Hinweis:** Hat eine Version eine Schwachstelle, steht das künftig in Rot ganz oben, statt nur die neue
  Nummer zu nennen. Er ist eigens unterschrieben, aus einem gewöhnlichen Hinweis kann ihn niemand machen
- **Tresor und Marble Run.** Die Apps zeigen zwei Beträge. Im Tresor genügen immer die 24 Wörter. Marble Run füllst du
  selbst mit „Aufladen“ und leerst es mit „Auszahlen“, von selbst wandert nichts mehr hinein. Eine Murmel zeigt, wie weit das Geld ist
- Wer schon Guthaben in Marble Run hat, behält es dort. Nachladen geht weiter, wenn man es beim Aufladen ankreuzt
- Auch zum Empfangen in Sekunden lädt man zuerst auf. Alle anderen bekommen ihre Marbles über die Blockchain in den Tresor
- **30 Tage Stille:** Meldet sich eine Wallet so lange nicht, zahlt der Vermittler sie von sich aus aus. Ist das Gerät verloren, genügen
  danach wieder die 24 Wörter
- Antwortet Marble Run drei Tage nicht, fragt die App, ob das Geld in den Tresor soll. Nach dem Wiederherstellen steht dort keine 0
  mehr ohne Erklärung, wenn noch niemand geantwortet hat
- **Behoben, wichtig für Vermittler:** Ein Fremder konnte einen Vermittler mit einer einzigen Nachricht zum Absturz bringen. Geld
  war dabei nicht in Gefahr. Betroffen sind alle Versionen bis 0.7.0. Umgekehrt konnte ein Vermittler so auch die App eines Kunden anhalten
- **Behoben:** Die Wallet behauptete manchmal, die Uhr des Computers gehe vor. Sie hatte alte Blöcke beim Nachladen mitgezählt
- **Behoben:** Nodes sperrten ehrliche Nachbarn, wenn öfter zwei Blöcke dicht hintereinander kamen
- **Behoben:** Kurz nach dem Aufladen zählte die Anzeige das Geld für einen Moment doppelt
- **Behoben:** Wer beim Einrichten von Marble Run im falschen Moment neu startete, wartete für immer auf sein Guthaben
- Eine gesendete Zahlung geht sofort vom Guthaben ab, nicht erst mit dem nächsten Block

## 0.7.0

- **Neues Testnetz (`testnet3`).** Eine Grundregel ändert sich, die alten Test-Marbles gelten nicht mehr. Wallet, Wörter
  und Adressen bleiben, die Kette beginnt von vorn
- Apps aus dem alten Testnetz erfahren von der neuen Version und aktualisieren sich mit einem Klick, auch wenn die Server
  schon im neuen sind
- **Ruhige Uhr:** Sind die Blöcke voll, laufen alle Fristen langsamer. Wollen sehr viele zugleich aus Marble Run
  aussteigen, reicht die Zeit jetzt für rund 2,9 Millionen Kanäle statt 360.000
- **Marble Run ist viel schneller.** Ein Vermittler sichert viele Zahlungen mit einem Schreibvorgang, gibt viele mit
  einer Unterschrift weiter, prüft auf allen Kernen und wartet nicht mehr auf die Festplatte
- Zwischen zwei Vermittlern passen 200 Zahlungen zugleich in einen Kanal statt 10
- Marble Run hält viel mehr Kunden aus: Mit 2.000 zugleich stand ein Vermittler bis zu 2,5 Sekunden still, jetzt
  bleibt er unter einer Millisekunde. Statt vier Threads je Kunde reichen ihm vier für alle, und untätige Kunden
  bremsen ihn kaum noch
- Ein Vermittler nimmt auch dann noch Kunden an, wenn seinem Server einmal die Threads ausgingen. Bisher half nur ein Neustart
- Ein Vermittler darf mehr Leitungen zugleich offen haben und auf einem großen Server mehr Speicher benutzen
- **Sicherheit:** Zwei Kanäle konnten bei einem Vermittler unter demselben Namen gespeichert werden, der eine überschrieb
  dann den anderen. Bei sehr vielen Kunden wäre das zufällig passiert, ein Angreifer konnte es herbeiführen
- Wächst der Platz eines Ladens, gelingt der Umzug in den größeren beim ersten Versuch. Bisher konnte die Wallet ihn immer
  wieder vorschnell ablehnen. Geld ging dabei nicht verloren, aber der neue Platz blieb leer
- Ein einzelner Kunde kann den Weg zwischen zwei Vermittlern nicht mehr allein verstopfen
- **Vermittler beweisen ihre Nummer.** Niemand kann sich mehr als ein anderer ausgeben oder einen Weg zu ihm erfinden und so
  dessen Zahlungen festhalten
- Vermittler werfen weg, was längst ausgezahlt ist, und werden so nicht mit der Zeit langsamer

## 0.6.2

- Haken wie im Chat: ✓ heißt unterwegs, ✓✓ heißt fertig („gehört dir“, beim Absender „angekommen“). Sofortzahlungen
  haben gleich zwei. Wie lange es noch dauert, steht beim Antippen
- Mining-Seite: Die Blockchain ist als Kette zu sehen. Mit jedem neuen Block fällt eine Murmel in ihr Kästchen, mit
  einem eigenen eine goldene. Kleiner und flotter als bisher
- Es gibt keinen festen Starttermin mehr. Das echte Netz beginnt erst nach einer Prüfung durch Fremde
- Die Startseite sagt offen, dass Marbles mit KI gebaut ist. Marble Run ist auf Englisch beschrieben
- `REVIEW.md`: eine Anleitung für alle, die Marbles prüfen oder ihre KI darauf ansetzen

## 0.6.1

- Das Kürzel ist MRBLS. Im Terminal steht es hinter jedem Betrag, in den Apps heißt es weiter „Marbles“
- Gebühr nach Andrang: Sind die Blöcke voll, bietet die Wallet von selbst etwas mehr und sagt es vor dem
  Senden. Ist Platz, bleibt es beim Mindesten. Mehr als angezeigt zahlt niemand
- Alle Apps zeigen vor dem Senden die genaue Netzgebühr
- Marble Run hält zum Start höchstens 25 Marbles bereit statt 125. Findet jemand einen Fehler, kostet er so weniger
- Das echte Netz ist vorbereitet. Es beginnt erst, wenn der Bitcoin-Block vom Startzeitpunkt eingetragen ist
- Zeigt man einer neuen Node eine viel zu kurze Kette, warnt sie und mint nicht
- Einen Vermittler für Marble Run richtet jetzt jeder mit einer Zeile auf seinem Server ein. `sudo marbles-host`
  zeigt, wie es läuft, und zahlt auf Wunsch alles wieder aus
- Webseite: Ein großer Knopf erkennt Windows, Mac und Linux und sagt nach dem Klick Schritt für Schritt, was zu tun ist
- Windows: ein Installationsprogramm. Doppelklick, und Marbles liegt im Startmenü und ist offen

## 0.6.0

**Sofort bezahlen heißt jetzt Marble Run, auf Deutsch Murmelbahn.** Vermittler müssen vor den Wallets aktualisiert
werden. Alte und neue Wallets bezahlen einander weiter.

- Jede Wallet nutzt zwei Vermittler zugleich. Fällt einer aus, geht es ohne Pause weiter, und jeder
  passt auf den anderen auf
- Drei Tage statt einem Tag Zeit, um einen Betrugsversuch zu bemerken
- Ist die App des Empfängers zu, wartet eine Zahlung bis 1 Marble bis zu einem Tag beim Vermittler. Behalten kann er sie nicht
- Gruppen: Ein Vermittler zahlt für bis zu 64 Kunden auf einmal ein, statt für jeden einzeln. Sein Teil
  braucht damit rund ein Dreißigstel des Platzes in der Blockchain
- Läden: Kommt viel herein, wächst der Platz zum Empfangen von selbst mit, ohne Umweg über die Blockchain
- Eine einzige Nachricht konnte eine Node mit Kopien derselben Zahlung füllen, bis der Speicher ausging
- Bei voller Platte hielt die nächste fremde Zahlung die Node an
- Vor der ersten Zahlung an einen Kontakt zeigt das Terminal die Adresse, bevor man das Passwort eingibt
- Bis zu 125 statt 100 Marbles bereit, davon ein Fünftel als Reserve beim zweiten Vermittler

## 0.5.6

- Zahlungen und Sofortzahlungen gehen über Tor, ohne dass jemand etwas installieren muss. Die
  Gegenseite sieht die Internetadresse nicht. Blöcke kommen weiter direkt
- Antwortet Tor nicht, warten Zahlungen, und die App fragt, ob sie direkt senden darf
- Neuer Schalter „Internetadresse verbergen“ in allen Apps, von Anfang an eingeschaltet
- Sofort bezahlen geht auch, wenn eine Wallet nur mit genannten Nodes spricht
- Nodes schreiben die Internetadressen ihrer Besucher nicht mehr ins Protokoll, nur eine Nummer
- Tausende Kleinstbeträge von Fremden konnten das Bezahlen blockieren und die Gebühr hochtreiben.
  Die Wallet nimmt jetzt die großen Beträge zuerst und räumt nur wenige kleine mit auf
- Die leichte Wallet gleicht weiter ab, wenn jemand eine ihrer Adressen verstopft
- Wer einen Kanal mit vielen alten Ständen hinhält, bis eine gesperrte Zahlung verfällt, konnte sie
  für kleine Gebühren stehlen. Die Wallet bietet jetzt mit, je mehr auf dem Spiel steht, desto höher
- Vermittler halten 32 einzelne Beträge bereit, um sich gegen viele Betrüger zugleich zu wehren
- Zwei ehrliche Nodes konnten sich gegenseitig sperren, wenn eine einen Block weiter war
- Gefälschte Köpfe mit altem Mining-Schlüssel konnten eine Node lahmlegen
- Warnung, wenn die Uhr des Computers falsch geht
- Nach einem Stromausfall startet eine Node auch dann, wenn vom letzten Block nur Nullen ankamen
- Sofortzahlungen über einen Vermittler brauchen ein Drittel weniger Zeit, und er schafft anderthalbmal
  so viele
- Nach langem Schlaf wartet das sofortige Bezahlen, bis die Blockchain wieder aktuell ist. Vorher
  konnte ein betrügerischer Vermittler eine Zahlung in einen längst geschlossenen Kanal schicken
- Ein Vermittler reicht höchstens 400 Zahlungen zugleich weiter, gerecht verteilt. Mehr brächte er im
  Ernstfall nicht rechtzeitig in die Blockchain, und Betrüger könnten sich den Rest zurückholen
- Schließen viele Kanäle zugleich, liest ein Vermittler nicht mehr für jeden dieselben Blöcke neu
- Ein Vermittler mit einer alten Sicherung zahlte weitergereichte Zahlungen womöglich selbst
- Jede Rechnung lässt sich nur einmal bezahlen. Vorher ging beim zweiten Mal derselbe Betrag noch
  einmal hinaus, und ein betrügerischer Vermittler hätte ihn behalten können
- Wächter ließen sich mit Unsinn zu einem fremden Kanal ablenken. Jetzt finden sie den echten Stand
  immer, und ablegen darf nur noch, wer eingeladen ist oder einen offenen Kanal hat
- Vermittler suchen nicht mehr ewig nach Kanälen, deren Besitzer sich nie wieder melden
- Alle wartenden Zahlungen werden weitergesagt, nicht immer nur dieselben 500
- Unterschriften gegen OpenSSL verglichen (`tools/signaturen.py`): 78.139 Fälle, kein Unterschied

## 0.5.5

- Zahlungen sagen, wann sie sicher sind („sicher in etwa 7 Min.“, danach ein grüner Haken), statt
  Bestätigungen zu zählen. Antippen erklärt jede Zahlung in ganzen Sätzen
- Geminte Marbles zeigen, wann sie frei werden
- Geld, das die Wallet für Sofortzahlungen bereitlegt oder zurückholt, steht nicht mehr als Zahlung
  „An dich selbst“ im Verlauf. Die Guthabenkurve rechnet es weiter mit
- Webseite als eine durchgehende Spalte

## 0.5.4

- Ein Vermittler hält 1.000 Kunden zugleich aus: 0,4 statt 700 Millisekunden je Nachricht
- Öffentliche Nodes nehmen 1.000 statt 256 Verbindungen an
- Lasttest (`src/instant/load.rs`) und Dauertest mit harten Abbrüchen für Sofortzahlungen
  (`tools/chaos-instant.py`)

## 0.5.3

- Sofortzahlungen bis 100 statt 10 Marbles. Ein Vermittler legt höchstens ein Zwanzigstel seines
  freien Guthabens dazu
- Die Wartezeit für geminte Marbles folgt dem echten Tempo der Blöcke
- Ohne Mining bewegen sich die Murmeln nicht mehr

## 0.5.2

- Funde einer Code-Prüfung behoben, vor allem bei Sofortzahlungen
- Öffentliche Node auf einem gemieteten Server mit einer Zeile einrichten

## 0.5.1

- Eingabefelder in allen Apps gleich
- Webseite in vier Teilen: Why, Whitepaper, Install, Contribute

## 0.5.0

- Ein Guthaben statt zwei: Die Wallet entscheidet selbst, ob eine Zahlung sofort oder über die Kette
  geht
- Gebühr für Vermittler: 0,05 Prozent, höchstens 0,05 Marbles je Vermittler
- Installieren und Entfernen mit einer Zeile

## 0.4.0

- Hinweis auf neue Versionen in allen Apps, unterschrieben und von Node zu Node weitergereicht
- Aktualisieren auf Knopfdruck, die Pakete werden vorher geprüft

## 0.3.0

- Guthaben für Sofortzahlungen kommt aus den 24 Wörtern zurück
- Erster öffentlicher Vermittler

## 0.2.0

- Alltagssignatur ist jetzt ML-DSA-65 statt ML-DSA-44. Das Testnetz hat dafür neu begonnen
  (`testnet2`), ältere Wallets öffnen nicht mehr, ihre 24 Wörter gelten weiter
- Sofort bezahlen in allen Apps, Apps auf Deutsch und Englisch, erste öffentliche Node

## 0.1.0

- Eigene Kette mit CPU-Mining, Wallet im Terminal, Apps für Mac, Linux und Windows, iPhone-App im
  Simulator
