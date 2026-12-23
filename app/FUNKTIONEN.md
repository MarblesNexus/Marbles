# Was welche App kann

Neue Funktionen kommen zuerst in diese Liste, dann in den Kern, dann in alle Apps.
`cargo test --test apps` vergleicht sie mit dem Quelltext und schlägt an, wenn eine App etwas
nicht hat oder ein Befehl des Kerns hier fehlt.

- **ja**: Das Merkmal steht im Quelltext der App. Heißt es dort anders, folgt es in Klammern.
- **Befehl**: im Terminal als eigener Befehl von `marbles`
- **nein**: mit Grund. Ohne Grund ist es eine Lücke, und der Test schlägt an

**Die iPhone-App ruht seit 0.6.2.** Der Code bleibt, zuletzt lief er im Simulator. Neues braucht sie nicht mehr:
Dann steht in ihrer Spalte `nein: ruht`. Mit `MARBLES_IPHONE=1` baut und prüft `app/alle.sh` sie wieder.

| Funktion | Merkmal | Mac | iPhone | Linux/Windows | Terminal |
|---|---|---|---|---|---|
| Wallet anlegen | `new-words` | ja | ja | ja | ja (`WalletFile::new_words`) |
| Aus 24 Wörtern wiederherstellen | `check-words` | ja | ja | ja | ja (`WalletFile::check_words`) |
| Schwaches Passwort ablehnen | `check-password` | ja | ja | ja (`password_problem`) | ja (`passwords::check`) |
| Senden | `send ` | ja | ja | ja | ja |
| Empfänger vor dem Senden prüfen | `check-pay` | ja | ja | ja | ja |
| Mit einem Passwort entsperren, der Rest richtet sich selbst ein | `unlock` | ja | ja | ja | ja |
| Tresor und Marble Run als zwei Beträge zeigen | `VAULT` | ja (`Phrase.vault`) | nein: ruht | ja | ja (`fn sides`) |
| Marble Run aufladen | `instant-load` | ja | nein: ruht | ja | ja |
| In den Tresor auszahlen, ganz oder teilweise | `instant-unload` | ja | nein: ruht | ja | ja |
| Von selbst nachladen, nur auf Wunsch | `LOAD_AUTO` | ja (`Phrase.loadAuto`) | nein: ruht | ja | nein: im Terminal lädt man von Hand |
| Murmel zeigt, wie weit das Geld unterwegs ist | `run.part` | ja | nein: ruht | ja | ja (`run.done`) |
| Endstand vom Klick an, eine Uhr sagt, was schon frei ist | `run.clock` | ja | nein: ruht | ja | ja |
| Nächsten Auftrag vormerken und zurücknehmen | `instant-undo` | ja | nein: ruht (`RunNext`) | ja | ja |
| Hinweise zu Marble Run lesen und wegklicken | `instant-noted` | ja | nein: ruht (`RunNote`) | ja | ja |
| Vor dem Senden sagen, wie lange es dauert | `BY_BLOCK` | ja (`way.text`) | ja (`way.text`) | ja (`way.text`) | ja |
| Sagen, dass es mit einer Rechnung sofort ginge | `ASK_BILL` | ja (`to.about`) | nein: ruht | ja | ja |
| Netzgebühr vor dem Senden zeigen, auch wenn sie bei Andrang höher ist | `BUSY` | ja (`way.text`) | ja (`way.text`) | ja (`way.text`) | ja |
| Sagen, was mit Marble Run gerade ist, auch die Suche nach Guthaben von früher | `.says` | ja | ja | ja | ja |
| Beim Öffnen einmal danach fragen | `hasAsked` | ja | ja | ja (`has_asked`) | ja (`has_asked`) |
| Internetadresse beim Bezahlen verbergen | `tor-off` | ja | ja | ja | ja |
| Fragen, ob es auch direkt sein darf, wenn Tor nicht antwortet | `tor-open` | ja | ja | ja | ja |
| Rechnung ausstellen | `bill \(` | ja | ja | ja (`bill {`) | ja (`bill {`) |
| Rechnung bezahlen, sofort oder über die Kette | `pay \(` | ja | ja | ja (`pay {`) | ja (`pay {`) |
| Sagen, dass eine Zahlung auf den Empfänger wartet | `HELD` | ja (`? .held`) | ja (`store.paid(`) | ja (`words::paid`) | ja (`words::paid`) |
| Sofort an eine Adresse zahlen, sonst mit Ansage aus dem Tresor | `send-now` | ja (`to.line`) | nein: ruht | ja | ja |
| Vorher sagen, was geschieht, wenn der Empfänger nicht erreichbar ist | `OR_NOTHING` | ja (`to.about`) | nein: ruht | ja | ja |
| Lieber gleich aus dem Tresor senden | `Lieber gleich` | ja | nein: ruht | ja | ja |
| Zurückgekommene Zahlung aus dem Tresor senden | `order-send` | ja | nein: ruht | ja | ja |
| Vorher sagen, was das kostet | `order-fee` | ja | nein: ruht (`OrderCard`) | ja | ja |
| Nachfragen, wenn die Netzgebühr höher wäre als angezeigt | `FEE_NOW` | ja (`.feeNow`) | nein: ruht (`OrderCard`) | ja | ja |
| Zurückgekommene Zahlung verwerfen, ungeklärte zur Kenntnis nehmen | `order-drop` | ja | nein: ruht (`OrderCard`) | ja | ja |
| Geld an die eigene Adresse sofort empfangen, mit Schalter | `instant-receive` | ja | nein: ruht (`OrderCard`) | ja | ja |
| Kurze Adresse für ältere Versionen | `RECEIVE_SHORT` | ja (`.receiveShort`) | nein: ruht | ja | ja |
| Beim ersten Geld einmal fragen, ob Marble Run aufgeladen werden soll | `instant-later` | ja | nein: ruht (`OrderCard`) | ja | ja |
| Neue Empfangsadresse | `address new` | ja | ja | ja | ja |
| Viele Adressen auf einmal, für den eigenen Vermittler | `address list` | ja | nein: ruht | ja | ja |
| Empfangen mit QR-Code | `RECEIVE` | ja (`Phrase.receive`) | ja (`Phrase.receive`) | ja | ja (`qr(`) |
| QR-Code scannen | `DataScannerViewController` | nein: am Rechner kopiert man | ja | nein: am Rechner kopiert man | nein: am Rechner kopiert man |
| Kontakte ansehen | `contacts` | ja | ja | ja | ja |
| Kontakt speichern | `contact-add` | ja | ja | ja | Befehl |
| Kontakt löschen (mit Name oder Adresse) | `contact-remove` | ja | ja | ja | Befehl |
| Warnung vor der ersten Zahlung | `FIRST_PAYMENT` | ja (`Phrase.firstPayment`) | ja (`Phrase.firstPayment`) | ja | ja |
| Zahlung beschleunigen | `speedup` | ja | ja | ja | ja |
| Adressvorrat auffüllen | `wallet-refill` | ja | ja | ja | Befehl |
| Hinweise des Kerns | `hints` | ja | ja | ja | ja |
| Auf Knopfdruck aktualisieren | `Jetzt aktualisieren` | ja | nein: neue Versionen bringt der App Store | ja | ja |
| Hinweis auf eine neue Version | `Herunterladen` | ja | nein: neue Versionen bringt der App Store | ja | ja (`"update"`) |
| Urteil zu jeder Zahlung | `.state` | ja | ja | ja | ja |
| Ein Haken für unterwegs, zwei für fertig | `.checks` | ja (`parts`) | ja (`parts`) | ja (`split_state`) | ja (`split_state`) |
| Zahlung antippen und erklären | `.about` | ja | ja | ja | ja |
| Wartezeit nach dem echten Tempo der Blöcke | `mined.wait > 0` | ja | nein: das Handy mint nicht | ja | ja |
| Verlauf als Kurve | `curve(` | ja (`Curve(`) | nein: auf dem kleinen Schirm zählt die Liste | ja | ja |
| Gefundene Blöcke zählen, in der Liste eine Zeile je Tag | `mined.count` | ja | nein: das Handy mint nicht | ja (`words::mined`) | ja (`words::mined`) |
| Mining | `store.mine(` | ja | nein: kostet Akku, Apple erlaubt es vermutlich nicht | ja (`mine fast`) | ja (`mine {mode}`) |
| Freigabe mit Face ID | `Vault.read` | nein: das Passwort genügt | ja | nein: das Passwort genügt | nein: das Passwort genügt |
| Nodes selbst wählen | `model.peers` | nein: findet sie selbst | ja | nein: findet sie selbst | Befehl (`peers`) |
| Sprache wählen | `language` | ja (`LanguageButton`) | ja (`Picker(`) | ja (`language(`) | ja (`self.language()`) |
| Gemeinsame Konten | `"shared` | nein: noch zu umständlich | nein: noch zu umständlich | nein: noch zu umständlich | ja |

## Sprachen

Jeder Text steht genau einmal in `src/words/table.rs`, Deutsch und Englisch nebeneinander. Kern
und Node antworten immer auf Deutsch, übersetzt wird erst vor der Anzeige.

- Rust: `tr("Senden")`, mit Lücken `trf!("Block {}", h)`. Swift: `tr("Senden")`, `tr("Block {}", h)`
- Ein neuer Satz im Kern kommt nur in die Tabelle, `words::reply` übersetzt ihn
- `cargo test --test words` nennt jeden Text ohne Übersetzung und jeden Eintrag, den niemand braucht
- Eine weitere Sprache: Eintrag in `Lang` (`src/words/lang.rs`) und `Language` (`app/swift/Core.swift`), eine Spalte in der Tabelle

Die App nimmt die Sprache des Geräts: Deutsch bei Deutsch, sonst Englisch. Umschalten geht in
jeder App.

## Befehle ohne Knopf

Diese Befehle des Kerns braucht keine App als Funktion.

- Austausch zwischen App und Kern: `view` `sync` `listen` `connect` `create` `params` `update` `leave` `wallet-exists` `parse-amount`
- Fragen beim Unterschreiben: `funds` `funds-now` `utxos` `change` `pending` `submit` `stock-more` `stock-new`
- Weg für Sofortzahlungen: `tor`, Einstellung zum Nachladen allein: `instant-auto`
- Kanäle auf der Kette verfolgen: `spends` `updates` `rival` `insist`
- Eine neue Version ankündigen, nur mit dem Schlüssel dafür: `release`
- Nur im Terminal: `address` `balance` `coins` `contact` `status` `waiting` `peers` `stop` `generate` `rescue`
- Gemeinsame Konten im Einzelnen: `shared` `shared-key` `shared-new` `shared-send` `shared-rescue` `shared-show` `shared-sign`
