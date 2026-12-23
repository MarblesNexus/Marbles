# Marbles

[English](README.md)

Eine von Grund auf in Rust geschriebene Proof-of-Work-Währung mit
quantensicheren Signaturen, die man mit normalen CPUs minen kann.

*Marbles is a proof-of-work currency written from scratch in Rust, with post-quantum signatures,
mineable on ordinary CPUs. The [whitepaper](WHITEPAPER.pdf) is in English; code comments and the
documents here are in German. The programs speak both.*

> **Testnetz.** Es gibt noch kein Sicherheitsaudit. Coins haben keinen Wert. Regeln können sich
> jederzeit ändern, dann beginnt die Kette neu.

**Mit KI gebaut.** Ein Mensch hat Marbles begonnen und entscheidet, wohin es geht. Den größten Teil von Code, Tests und
Texten hat ein KI-Modell geschrieben. Auch geprüft haben bisher nur KI-Modelle, deshalb zählt das nicht als
unabhängige Prüfung.

Worum es geht und wie es funktioniert, steht im [Whitepaper](WHITEPAPER.pdf) (Entwurf,
Englisch). Das PDF
baut `paper/build.py PFAD_ZU_CHROMIUM` aus `paper/text.html`. Was sich je Version geändert hat,
steht in [AENDERUNGEN.md](AENDERUNGEN.md).
Wer Marbles prüfen oder seine KI darauf ansetzen will, findet alles Nötige in [REVIEW.md](REVIEW.md) (Englisch).

## Eigenschaften

- **Signaturen:** ML-DSA-65 (NIST FIPS 204), ohne Zustand und daher backupsicher
- **Ersatzschlüssel:** Jede Adresse enthält verborgen einen zweiten Schlüssel nach
  SLH-DSA (FIPS 205), falls ML-DSA je gebrochen wird (Befehl `rescue`). Der Plan für diesen Tag: [EMERGENCY.md](EMERGENCY.md)
- **Bedingungen:** mehrere Unterschriften (m von n), Zeitsperren und Geheimcodes, siehe
  `src/conditions.rs`. Die Wallet kann davon bisher gemeinsame Konten.
  Für Zeitsperren und Geheimcodes fehlen noch Befehle
- **Mining:** eigene RandomX-Variante, für CPUs optimiert (siehe `vendor/README.md`)
- **Schwierigkeit:** Anpassung nach jedem Block gegen einen festen Zeitplan (ASERT,
  Halbwertszeit 2 Stunden). Vergleich unter Angriffen: `python3 sim/difficulty.py`
- **Blöcke:** jede Minute, bis 1 MB, etwa 4 Zahlungen pro Sekunde
- **Sparsam:** Guthaben liegen auf der Platte statt im RAM, neue Blöcke nennen nur die
  Nummern schon bekannter Zahlungen, und `--prune` löscht alte Signaturen
- **Netzwerk:** Peer-to-Peer ohne zentralen Server
- **Geldmenge:** höchstens 50 Mio. MRBLS, kein Premine, keine Entwicklersteuer.
  Jeder Block schüttet 1/2^23 des Restvorrats aus, anfangs rund 5,96 MRBLS.
  Die Belohnung sinkt gleitend und halbiert sich etwa alle 11 Jahre.
- **Fingerabdrücke:** Jeder Block-Kopf legt den gesamten Verlauf und alle offenen
  Guthaben fest. Eine leichte Wallet braucht dadurch nur Beweise von etwa 1 kB
- **Schutz vor Datenmüll:** Ein Block vergrößert den Bestand um höchstens 1.000 Guthaben
- **Modell:** UTXO wie Bitcoin, Kette mit der meisten Arbeit gewinnt
- **Bremse gegen Umschreibungen:** Würde eine stärkere Kette mehr als 10 Blöcke
  ersetzen, muss sie erst dreimal so lange öffentlich vorne liegen. Solange warnt
  die Wallet. Begründung und Zahlen: `python3 sim/reorg.py`
- **Wallet:** mit Passwort verschlüsselt (Argon2id, XChaCha20-Poly1305), 24 Backup-Wörter,
  neue Adresse für jede Zahlung, hängende Zahlungen lassen sich beschleunigen. Leicht zu
  erratende Passwörter lehnt sie ab
- **Zahlungen in einfachen Worten:** Jede sagt, in wie vielen Minuten sie sicher ist, danach steht
  dort ein Haken. Antippen erklärt sie, die Zahl der Bestätigungen steht klein darunter
- **Tresor und Marble Run:** Der Tresor liegt auf der Blockchain, dafür genügen immer die 24 Wörter. Marble Run lädst
  du selbst auf und bezahlst damit in Sekunden. Den schnellsten Weg wählt die Wallet selbst. Die Technik heißt Marble Run (Murmelbahn) und steht in [ZWEITE-EBENE.md](ZWEITE-EBENE.md)
- **Passwort getrennt vom Netzwerk:** Die Node spricht mit Fremden und läuft in einem eigenen
  Prozess. Passwort und Schlüssel bekommt sie nie zu sehen, nur fertig unterschriebene
  Zahlungen. Eine übernommene Node kann deine Zahlungen nicht
  umleiten. Sie könnte dir aber eine fremde Empfangsadresse zeigen
- **Kontakte:** Bei der ersten Zahlung bittet die Wallet, die Adresse zu vergleichen, und
  versiegelt sie. Tauscht ein Schadprogramm sie danach aus, wird nichts gesendet
- **Gemeinsame Konten:** N von M Teilnehmern müssen unterschreiben. Den Entwurf gebt ihr
  als Datei weiter. Die Codes aller Teilnehmer müssen zusätzlich gesichert werden

## Bauen und testen

Benötigt Rust, CMake und einen C++-Compiler.

```bash
cargo build --release
cargo test
```

Gründlicher, dafür länger: `MARBLES_ROUNDS=20 cargo test --release --test random`. Den
Dauerbetrieb mit fünf Nodes startet `tools/chaos.py PROGRAMM LEERER_ORDNER MINUTEN`, den für
Sofortzahlungen mit einem Vermittler und vier Kunden `tools/chaos-instant.py`.

## Lokal ausprobieren

```bash
./target/release/marbles --net regtest --light
```

öffnet die Wallet in einem Spielnetz nur auf diesem Rechner. Dort entstehen Blöcke auf
Knopfdruck. Ohne `--net regtest` geht es ins Testnetz, `--peer HOST` nennt eine bekannte
Node, `--mine` startet gleich das Mining. Läuft schon eine Node mit denselben Daten,
benutzt die Wallet sie mit.

Gemeinsame Konten und `rescue` gibt es bisher nur als Befehle, siehe `--help`.

## Node betreiben

```bash
./target/release/marbles wallet-new
./target/release/marbles run --mine --peer HOST   # HOST: eine bekannte Node
./target/release/marbles status                   # in einem zweiten Terminal
```

`run` nimmt auf Port 17555 Verbindungen auf allen Netzwerkadressen an.
`--no-listen` schaltet das ab. Eine bekannte Node genügt zum Einstieg, weitere
findet Marbles selbst.

**Wer erfährt deine IP-Adresse?** Jede Node, mit der du verbunden bist, denn Blöcke kommen direkt.
Sie sieht, dass du Marbles nutzt, aber nicht, was du bezahlst. Weitergesagt wird deine Adresse nur mit
`--public` oder wenn du ausdrücklich auf einer öffentlichen Adresse lauschst.

**Zahlungen gehen über Tor.** Das gilt für alle Apps von Haus aus, installieren musst du nichts:
Marbles bringt mit [Arti](https://arti.torproject.org) ein eigenes Tor mit. Es läuft als eigener
Prozess, sieht weder Wallet noch Schlüssel, leitet nichts für Fremde weiter und lässt kein anderes
Programm hindurch.

- Eine eigene Zahlung behält die Node für sich, bis sie über Tor bei einer Einstiegs-Node angekommen
  und von dort zurückgekehrt ist. Dann ist sie eine von vielen
- Auch der Vermittler für Sofortzahlungen sieht deine IP-Adresse nicht
- Antwortet Tor nicht, warten Zahlungen, und die App fragt, ob sie direkt senden darf
- Abschalten: „Internetadresse verbergen“ in der App oder `marbles tor-off`
- Mit `--only-peers` bekommen die genannten Nodes deine Zahlungen direkt, ihnen vertraust du ja

- **Node im Internet:** `run --public`, damit andere sie finden. Sie nimmt bis zu 256
  Verbindungen an, `--max-peers` ändert das
- **Node zu Hause:** `run --only-peers --peer HOST` spricht nur mit `HOST`, sucht niemanden
  sonst und nimmt keine Verbindungen an. `HOST` sieht deine IP-Adresse trotzdem, dagegen hilft
  Tor

**Einstiegs-Nodes** helfen Neuen, die ersten Adressen zu finden. Sie haben keine Sonderrechte:
Marbles fragt sie, solange es sonst zu wenige Nodes findet, und schaut später nur noch kurz
vorbei, um die Ketten zu vergleichen.
`--entry HOST` nennt eine weitere, `--no-entries` verzichtet auf die mitgelieferten. Namen
werden bei jeder Verbindung neu aufgelöst, eine Einstiegs-Node darf also umziehen.

**Alles über Tor, auch Blöcke:** Läuft Tor auf dem Rechner, schickt `--tor` alles ins Internet dort hindurch,
auch die Auflösung von Namen. Nur Adressen im eigenen Netz erreicht Marbles direkt. Antwortet
Tor nicht, gibt es keine Verbindung. Am sichersten ist eine Onion-Adresse als Ziel, viele
Tor-Ausgänge lassen Port 17555 nicht zu:

```bash
./target/release/marbles run --tor --only-peers --peer ADRESSE.onion
```

Damit deine Node selbst eine Onion-Adresse bekommt, starte sie mit `--onion-port 17600` und
trage in Tors `torrc` ein:

```
HiddenServiceDir /var/lib/tor/marbles/
HiddenServicePort 17555 127.0.0.1:17600
```

In `marbles-nodes.txt` der Fenster-App bewirken die Zeilen `nur-diese` und `tor` dasselbe wie
`--only-peers` und `--tor`. `sh tools/tor/test.sh` prüft das Zusammenspiel mit dem echten Tor
in einem abgeschotteten Netz.

**Öffentliche Node auf einem gemieteten Server:** `curl -fsSL https://marbles.nexus/node.sh | sudo sh`.
Mit selbst gebautem Programm: `marbles`, `marbles.service` und `public.sh` aus `tools/server` in
einen Ordner legen und dort `sudo sh public.sh` aufrufen. Das richtet eine Node ohne Wallet und Mining ein, erreichbar über IPv4, IPv6 und Onion.

**Vermittler für Marble Run:** `curl -fsSL https://marbles.nexus/node.sh | sudo sh -s host` richtet auf dem
Server beides ein, Node und Vermittler. Vorher kommen drei Fragen: wohin die Einnahmen sollen, wie viel auf dem
Server bleibt (Vorgabe 400 Marbles) und ob er seine ersten Marbles selbst minen soll. Enter nimmt immer die Vorgabe.
Ohne Fragen geht es mit `-s host [NAME] [--to ADRESSE,ADRESSE] [--keep BETRAG] [--mine]`.

- Am besten kopierst du in deiner App unter „Empfangen“ die 30 Adressen für einen Vermittler. Dann zahlt er jedes Mal
  an eine andere
- Zuerst kommt eine kleine Probe an. `sudo marbles-host` fragt nach dem Betrag, erst danach zahlt der Server einmal am Tag
  von selbst aus, was über der Grenze frei ist, ab 5 Marbles
- `sudo marbles-host` zeigt, wie es läuft, `settings` ändert die Antworten, `check` prüft, ob andere ihn erreichen, und
  `stop` zahlt alles aus
- Seine Wallet ist auf dem Server offen: nur so viel darauf legen, wie man verschmerzen kann. Wer den Server hat, hat auch
  das Geld darauf. Die Auszahlung begrenzt den Schaden, sie verhindert ihn nicht
- Viele Anbieter verbieten Mining und sperren dafür Server. Vorher in den Vertrag schauen

Vermittler, die alle Apps kennen, stehen unter `hosts` in `src/params.rs`.

**Heimnetz über eine Brücke anschließen:** `tools/tor/bruecke.sh` startet zu Hause eine Node, die
nur mit einer Heim-Node und über Tor mit der Onion-Adresse einer öffentlichen Node spricht. Die
öffentliche sieht die Heim-Adresse nicht. Alle anderen Nodes zu Hause brauchen `--only-peers`,
sonst wählen sie die Einstiegs-Nodes direkt an, sobald sie zu wenige andere kennen.

**Neue Version ankündigen:** `cargo run --release --example release sign SCHLÜSSELDATEI VERSION`
unterschreibt den Hinweis, `marbles release MELDUNG` gibt ihn einer laufenden Node, und die reicht ihn
weiter. Erst ankündigen, wenn die Version auf der Webseite steht. Der Schlüssel liegt nie in diesem
Projekt.

**Aktualisieren auf Knopfdruck:** Neben den Paketen liegt `update.txt` mit ihren Prüfsummen,
unterschrieben von `cargo run --release --example release packages SCHLÜSSELDATEI ORDNER`. Die Apps setzen nach einem Klick nur ein, was
darin steht und neuer ist, siehe `src/update.rs`. Wer Schlüssel **und** Webseite hat, könnte darüber ein
falsches Programm verteilen. Vor echtem Geld sollten deshalb mehrere Leute unterschreiben müssen und der
Schlüssel nicht auf einem Alltagsrechner liegen.

## Bekannte Grenzen

- Die Oberfläche braucht mindestens 80 x 24 Zeichen, sonst fehlen Teile
- Die Liste der Einstiegs-Nodes (`entries` in `src/params.rs`) enthält erst eine einzige. Ist sie
  weg, muss der erste Peer von Hand angegeben werden. Zum Start sollen es mindestens fünf von
  verschiedenen Leuten sein
- Verbindungen sind nicht verschlüsselt, Blöcke und Zahlungen sind ohnehin öffentlich
- Umzingelt jemand eine Node, hilft ihr eine einzige ehrliche: Alle paar Minuten besucht sie
  kurz eine zufällige andere und vergleicht die Ketten. Kennt sie gar keine ehrliche, merkt sie
  es nur daran, dass zu wenige Blöcke kommen
- Belohnungen landen immer auf derselben Adresse und sind einander zuzuordnen
- Die leichte Wallet (`marbles light …`) verrät den gefragten Nodes, welche Adressen
  zusammengehören. Sie ist nur sicher, solange mindestens eine davon ehrlich ist, und
  verlässt sich darauf, dass die Miner nur gültige Zahlungen aufnehmen. Ihren Verlauf führt
  sie selbst: Nach dem Wiederherstellen fehlt, was vorher schon ausgegeben war
- Wartende Zahlungen an uns zeigt die leichte Wallet nach Sekunden, wenn die Mehrheit der
  gefragten Nodes sie kennt. Das bleibt eine Ankündigung: Bis zum Block kann der Absender
  dasselbe Geld anders ausgeben. Solange sie zuhört, lädt sie alle neuen Zahlungen im Netz
- Mit `--prune` kann eine Node neuen Teilnehmern nicht beim Einstieg helfen. Es braucht
  immer genug Nodes, die alles behalten
- Zahlt man aus mehreren Adressen zugleich, ist erkennbar, dass sie zusammengehören
- Wechselgeld ist erst nach der nächsten Bestätigung wieder verfügbar
- Ein fertig gebautes Programm braucht auf dem Zielrechner eine mindestens so neue
  glibc wie beim Bau. Für ältere Systeme dort oder in einem passenden Container bauen
- Alle Block-Köpfe liegen im RAM
- Die Signaturverfahren stammen aus den Rust-Paketen `fips204` und `fips205`. Uns ist keine
  unabhängige Prüfung der beiden bekannt (gesucht im Dezember 2026), auch Marbles selbst hat noch niemand
  Außenstehendes geprüft
- Die getrennte Node läuft unter demselben Benutzer. Gegen ein Schadprogramm, das dessen
  Rechte schon hat und etwa Tastatureingaben mitliest, hilft die Trennung nicht
- Die iPhone-App ruht. Sie lief bisher nur im Simulator. Kamera, Face ID und das Tippen durch die
  Einrichtung sind auf keinem echten Gerät erprobt
- Löscht ein Schadprogramm `contacts.known`, meldet die Wallet nur wieder eine erste Zahlung.
  Steht der Hinweis bei jemandem, den du schon bezahlt hast, vergleiche die Adresse
- Eine Zahlung belegt rund 5,5 kB, mehr als das Zehnfache einer Bitcoin-Zahlung
- Wenig Rechenleistung im Netz heißt: 51-%-Angriffe sind billig

## Schwächen melden

Fehler in Regeln, Kryptografie oder Code bitte an <marbles.nexus@protonmail.com>: was schiefgeht und wie man es
nachstellt. Ernste Lücken bitte erst melden und dann veröffentlichen, damit sie vorher
behoben werden können.

## Aufbau

| Datei | Inhalt |
|---|---|
| `src/chain.rs` | Konsensregeln, Kettenauswahl, Reorganisation |
| `src/types.rs`, `src/codec.rs` | Transaktionen, Blöcke, Binärformat |
| `src/crypto.rs`, `src/conditions.rs` | Hashes, Adressen, Signaturen, wer ausgeben darf |
| `src/channel.rs` | Kanal der zweiten Ebene: sofort bezahlen ohne Block |
| `src/instant.rs` | Kanäle speichern und zwischen zwei Wallets abgleichen |
| `src/instant/route.rs`, `src/instant/watch.rs` | Zahlungen über andere weiterleiten, Wächter für die Zeit offline |
| `src/instant/roster.rs`, `src/instant/wire.rs`, `src/instant/post.rs` | Viele Kanäle und Leitungen, ohne alle durchzugehen |
| `src/instant/safe.rs` | Kanäle aus den 24 Wörtern zurückholen |
| `src/instant/host.rs`, `src/instant/desk.rs` | Öffentliche Vermittler, Senden und Empfangen für alle Oberflächen |
| `src/light/trail.rs` | Kanäle verfolgen ohne eigene Kette, für Handys |
| `src/words/` | Alle Texte auf Deutsch und Englisch, Umschalten der Sprache |
| `src/light/` | Leichte Wallet: Nodes gegeneinander prüfen, Guthaben beweisen lassen |
| `src/coins.rs`, `src/history.rs` | Guthaben und Verlauf mit Fingerabdruck und Beweisen |
| `src/difficulty.rs`, `src/pow.rs`, `src/miner.rs` | Schwierigkeit, RandomX, Miner |
| `src/mempool.rs` | wartende Zahlungen |
| `src/store.rs`, `src/state.rs` | Blockdatei und daraus berechneter Stand auf der Platte |
| `src/wallet.rs`, `src/book.rs`, `src/shared.rs` | Wallet, Adressbuch, gemeinsame Konten |
| `src/signer.rs`, `src/helper.rs` | Unterschreiben getrennt von der Node, Node als eigener Prozess |
| `src/mailbox.rs` | Lange Adressen mit Postfach, noch ohne Funktion in den Apps |
| `src/instant/direct.rs`, `src/instant/cards.rs` | Sofort an eine solche Adresse zahlen, bisher nur im Terminal |
| `src/passwords.rs`, `src/contacts.rs` | Welche Passwörter taugen, Kontakte und ihr Siegel |
| `src/release.rs`, `src/update.rs` | Hinweis auf eine neue Version, Aktualisieren auf Knopfdruck |
| `src/net.rs`, `src/node.rs` | Nachrichten, Verbindungen, Abgleich, Steuerung |
| `src/ledger.rs`, `src/main.rs` | Zusammenspiel, Kommandozeile |
| `src/tui/`, `src/activity.rs` | Wallet-Oberfläche im Terminal, Zahlungsverlauf |
| `src/words.rs` | Hinweise und Sätze, die alle Apps gleich zeigen |
| `app/swift/`, `app/ios/`, `app/desktop/` | Apps für Mac, iPhone sowie Linux und Windows, `app/core` verbindet sie mit dem Kern |
| `app/FUNKTIONEN.md` | was welche App kann, `tests/apps.rs` vergleicht es mit dem Quelltext |
| `app/alle.sh` | baut und prüft alle Apps auf einmal |
| `tests/` | Angriffe auf Konsens und Netzwerk, Wallet-Befehle |

## Lizenz

[MIT](LICENSE). `vendor/randomx-rs` und die übrigen fremden Pakete haben eigene Lizenzen,
`tools/lizenzen.py` sammelt ihre Texte.
