// Prüft die App ohne Fenster gegen den echten Kern im Spielnetz: app/swift/test.sh
import Foundation

var failed = false
func check(_ ok: Bool, _ what: String) {
    print(ok ? "ok      \(what)" : "FEHLER  \(what)")
    if !ok { failed = true }
}

@MainActor func run() async throws {
    check(Money.text(0) == "0,00", "Null")
    check(Money.text(123_456_789_000_000) == "1.234.567,89", "Tausenderpunkte")
    check(Money.text(596_046_447, short: true) == "5,96", "gekürzt")
    check(Money.text(4100, short: true) == "0,000041", "Kleinstbetrag")
    check(Money.plain(150_000_001) == "1.50000001", "Betrag für den Kern")
    Language.set("en-US")
    check(Money.text(123_456_789_000_000) == "1,234,567.89" && Money.text(596_046_447, short: true) == "5.96", "Beträge auf Englisch")
    check(tr("Übersicht") == "Overview" && tr("Mit {} Nodes verbunden", 3) == "Connected to 3 nodes", "Texte auf Englisch")
    check(tr("{} von {} Kernen", 2, 8) == "2 of 8 cores" && Phrase.ready.text == "Your wallet is ready", "Lücken und gemeinsame Sätze")
    check(Language.current == .en && Language.current.locale.identifier.hasPrefix("en"), "Sprache eingestellt")
    check(1000.0.formatted(Language.current.numbers) == "1,000", "Zahlen an der Kurve auf Englisch")
    Language.set("de-AT")
    check(Language.current == .de && tr("Übersicht") == "Übersicht" && Money.text(0) == "0,00", "und zurück auf Deutsch")
    check(hex("ä b") == "c3a42062", "Passwort als Hex")
    let long = "tmarble1" + String(repeating: "ab", count: 34) + "c"
    check(twoLines(long).replacingOccurrences(of: "\n", with: "") == long && twoLines(long).split(separator: "\n").count == 2, "Adresse in zwei Zeilen vollständig")
    let full = "tmarble1" + String(repeating: "ab", count: 85)
    check(twoLines(full).replacingOccurrences(of: "\n", with: "") == full && twoLines(full).split(separator: "\n").count == 4, "lange Adresse in vier Zeilen vollständig")

    for p in Phrase.allCases { check(p.text != p.rawValue && p.text.count > 10, "Satz \(p.rawValue) kommt aus dem Kern") }
    let hint = Snapshot("hint bad rival Nimm nichts an\nhint neu etwas Neues").hints
    check(hint.map(\.remark.text) == ["Nimm nichts an", "Neues"] && hint.map(\.remark.level) == [.bad, .warn], "Hinweise kommen ganz an")

    func about(_ line: String) -> Phrase? { Snapshot(line).entries.first?.about }
    check(about("wait in 1 0 a warn x") == .aboutArriving && about("wait out 1 0 a warn x") == .aboutLeaving, "Erklärung, solange es wartet")
    check(about("entry in 3 1 1 0 a info x") == .aboutReceived && about("entry out 3 1 1 0 a info x") == .aboutSent && about("entry mined 3 1 1 0 a info x") == .aboutMined, "Erklärung in den ersten Blöcken")
    check(about("entry in 3 1 1 0 a good x") == .aboutSafe && about("entry self 3 1 1 0 a good x") == .aboutOwn && about("entry in 3 1 1 0 quick-1-0 good x") == .aboutInstant, "Erklärung danach")
    let held = Snapshot("wait out 1 0 held-0 warn x\nwait out 1 0 a warn x").entries
    check(held.first?.about == .aboutHeld && held.map(\.canSpeedUp) == [false, true], "Wartet auf den Empfänger")
    let open = Snapshot("wait out 5 1 lock-a info noch unterwegs ✓ · x\nwait out 5 1 lock-b warn x\nentry out 3 1 1 0 lost-c warn x").entries
    check(open.map(\.about) == [.aboutLocked, .aboutLeaving, .aboutUnclear] && open.map(\.canSpeedUp) == [false, false, false] && open[2].isQuick, "Zahlungen an eine Adresse, die noch offen sind")
    let shown = Snapshot("receive lang\nshort kurz\nreach off\norder id1 back Nicht gesendet.\norder id2 neu x")
    check(shown.address == "lang" && shown.short == "kurz" && shown.reach == false && shown.orders == [Order(id: "id1", state: .back, text: "Nicht gesendet.")], "lange Adresse, Schalter und offene Aufträge")
    let now = Target(address: "a", answer: "address 50 7 tag:cc vault:chain:9 again")
    check(now?.line == "send-now cc a 0.00000050 again" && now?.most == 9 && now?.vaultLine == "send a 0.00000050" && now?.vault == .fee(9, busy: false), "sofort an eine Adresse")
    check(now?.asks(free: 50) == false && now?.asks(free: 49) == true && now?.about.contains("eine zweite") == true, "Passwort nur, wenn es nötig ist")
    let alone = Target(address: "a", answer: "address 50 7"), slow = Target(address: "a", answer: "address 50 chain:9 bill")
    check(now?.vaultAbout?.contains("eine zweite") == true && alone?.most == 0 && slow?.most == nil, "Netzgebühr und Hinweis auf eine offene Zahlung")
    check(alone?.vault == nil && alone?.about.contains("wird nichts gesendet") == true, "ohne Tresor kein zweiter Weg")
    check(slow?.line == "send a 0.00000050" && slow?.asks(free: 100) == true && slow?.isFaster == true, "über die Kette immer mit Passwort")
    let moved = Snapshot("balance 90 0 0\ninstant ready 9 0 0 0 0\nrun 90 9 0 up 0 0 0 - 0\nmove self 5 50 10 1 b\nentry in 3 30 100 0 a good x")
    check(moved.entries.count == 1 && moved.entries[0].depth(5) == "3 Bestätigungen, Block 3" && moved.history.map(\.total) == [0, 100, 99], "Umbuchungen kennt nur die Kurve")
    let quick = Snapshot("balance 5 0 0\ninstant ready 7 1 2 9 100\nrun 5 7 3 up 6 10 1 much 0\nsays Bezahlen und empfangen in Sekunden.\nroad 0,00000003 Marbles unterwegs\nclock Eins.\nclock Zwei.\nnote much 4 Zu viel hier\nentry in 3 1000 4 0 quick-1000-0 good gehört dir ✓✓")
    check(quick.instant == Instant(state: .ready, balance: 7, room: 9, free: 100) && quick.spendable == 12 && quick.total == 15, "ein Guthaben aus beidem")
    check(quick.entries.first?.state.text == "gehört dir ✓✓", "Sofortzahlung steht im Verlauf")
    let state = Snapshot("entry in 3 1000 4 0 a info fast fertig ✓ · Zwei Haken in etwa 7 Min.").entries.first?.state.parts
    check(state?.words == "fast fertig" && state?.checks == "✓" && state?.more == "Zwei Haken in etwa 7 Min.", "Haken und Wartezeit getrennt")
    let run = quick.run
    check(run.together == 15 && !run.isDown && abs(run.part - 0.4) < 0.001 && run.isAuto && run.most == 0, "Tresor und Marble Run")
    check(quick.tied == 3 && run.clock == ["Eins.", "Zwei."], "gebunden ist, was zur Summe fehlt")
    check(run.says.hasSuffix("Sekunden.") && run.road.hasSuffix("unterwegs") && run.note == Run.Note(name: "much", units: 4, text: "Zu viel hier"), "Sätze zu Marble Run")
    check(Way("40000") == .instant(40000) && Way("chain") == .block && Way("collect") == .collect && Way("chain:6000") == .fee(6000, busy: false) && Way("busy:9") == .fee(9, busy: true), "Weg")
    let code = "marbles-pay-00"
    check(Bill.fits(code) && Bill(code: code, answer: "bill 50 tmarble1 7")?.way == .instant(7), "Rechnung geht sofort")
    check(Bill(code: code, answer: "bill 50 tmarble1 chain").map { $0.way == .block && $0.units == 50 && $0.asks(free: 100) } == true, "Rechnung geht über die Kette")
    check(Bill(code: code, answer: "address") == nil, "eine Adresse ist keine Rechnung")

    let base = CommandLine.arguments[1]
    func store(_ name: String) -> Store {
        Store(core: RustCore(net: "regtest", dir: base + "/" + name, peers: "")!)
    }
    let (a, b) = (store("a"), store("b"))
    let password = "ein gutes Passwört"
    for s in [a, b] {
        await s.start()
        check(s.stage == .welcome, "ohne Wallet zeigt die App den Anfang")
        await s.create(words: try await s.core.call("new-words"), password: password)
        check(s.stage == .wallet, "Wallet angelegt und offen")
    }
    check(a.maturity == 5 && a.network == "Spielnetz", "Werte des Netzes")
    _ = try await a.core.call("generate 1")
    await a.refresh()
    check(a.rewards == 1, "neuer Block löst die goldene Murmel aus")
    check(a.nextReward?.blocks == 4, "Restzeit der Belohnung")
    _ = try await a.core.call("generate 5")
    await a.refresh()
    check(a.view.height == 6 && a.view.available > 0 && a.view.maturing > 0, "Guthaben kommt an")
    check(a.view.history.last?.total == a.view.total && a.view.history.first?.total == 0, "Kurve passt zum Guthaben")
    let before = a.view.total
    _ = try await a.core.call("send \(b.view.address) \(Money.plain(150_000_001)) \(hex(password))")
    await a.refresh()
    let sent = a.view.entries.first
    check(sent?.kind == .sent && sent?.height == nil && sent?.amount == 150_000_001, "Zahlung wartet")
    check(sent?.state.text == "unterwegs ✓" && sent?.state.level == .info && a.view.hints.contains { $0.name == "pending" }, "und das steht auch da")
    check(a.view.total == before - 150_000_001 - (sent?.fee ?? 0) && a.view.pending > 0, "sofort abgezogen, das Wechselgeld bleibt sichtbar")
    check(a.view.history.dropLast().last?.total == before && a.view.history.last?.total == a.view.total, "Kurve fällt erst jetzt")
    check(a.view.instant.state == .none, "ohne Vermittler kein Angebot")
    let found = try await a.check(b.view.address, "1,5")
    var hasFee = false
    if case .fee(let fee, busy: false) = found.way { hasFee = fee > 0 && fee < 1_000_000 }
    check(found.bill == nil && found.units == 150_000_000 && hasFee, "Adresse und Betrag geprüft")
    do { _ = try await a.check(b.view.address, "999999"); check(false, "zu viel") } catch { check(error.localizedDescription == Phrase.tooMuch.text, "zu viel fällt auf") }
    _ = try await a.core.call("speedup \(sent?.txid ?? "") \(hex(password))")
    _ = try await a.core.call("generate 1")
    await a.refresh()
    let done = a.view.entries.first { $0.kind == .sent }
    let reward = a.view.mined.height == 7 ? a.view.mined.amount : 0
    check(a.view.mined.count == 7 && a.view.entries.filter { $0.kind == .mined }.map(\.minedName) == ["Gemint: 7 Blöcke"], "Gefundene Blöcke in einer Zeile, richtig gezählt")
    check(done?.height == 7 && (done?.fee ?? 0) >= 2 * (sent?.fee ?? .max), "beschleunigt und bestätigt")
    // Die Gebühr verdient hier der eigene Miner, sie steckt also in der Belohnung.
    check(a.view.total == before + reward - 150_000_001 - (done?.fee ?? 0), "Betrag und Gebühr genau abgezogen")
    check(a.view.history.last?.total == a.view.total && a.view.history.first?.total == 0, "Kurve stimmt auch nach der Zahlung")
    _ = try await a.core.call("contact-add \(b.view.address) Oma Erna")
    await a.refresh()
    check(a.contacts == [Contact(name: "Oma Erna", address: b.view.address)], "Kontakt gespeichert")
    check(await a.attempt("contact-add \(a.view.address) oma erna") == nil, "Name wechselt nie die Adresse")
    Language.set("en")
    await a.refresh()
    let english = a.view.entries.first { $0.kind == .sent }?.state.parts
    check(english?.words == "almost done" && english?.checks == "✓" && english?.more == "Two check marks in 10 blocks", "Urteile auf Englisch")
    for (typed, units) in [("1.5", "150000000"), ("1,5", "150000000")] { check(try await a.core.call("parse-amount \(typed)") == units, "Betrag \(typed)") }
    do { _ = try await a.core.call("parse-amount 1.000"); check(false, "1.000 ist zweideutig") } catch { check(error.localizedDescription == "“1.000” is ambiguous. Write 1000 or 1.0000", "1.000 ist zweideutig") }
    Language.set("de")
    let again = store("a")
    await again.start()
    check(again.stage == .wallet && again.view.height == 7, "zweites Fenster zeigt dieselbe Wallet")
    a.sent("vault 700")
    check(a.note?.text.contains("kommt jetzt aus dem Tresor") == true && a.note?.good == true, "Ansage beim Wechsel zum Tresor")
    a.sent("waits")
    check(a.note?.text == Phrase.still.text && a.note?.good == false, "noch unterwegs")
    a.sent("unknown")
    check(a.note?.text == Phrase.unknown.text && a.note?.good == false, "keine Antwort heißt nicht nicht bezahlt")
    a.shutDown()
    b.shutDown()
    // Die Anzeige allein beweist nichts, sie kann noch die alte sein. Bauen kann nur, wer eine laufende Node hat.
    var hasTaken = false
    for _ in 0..<40 where !hasTaken {
        try await Task.sleep(for: .milliseconds(500))
        hasTaken = (try? await again.core.call("generate 1")) != nil
    }
    await again.refresh()
    check(hasTaken && again.view.height == 8 && !again.view.hints.contains { $0.name == "trouble" }, "übernimmt, wenn das erste endet")
    again.shutDown()
}

Task { @MainActor in
    do { try await run() } catch { check(false, "\(error.localizedDescription)") }
    exit(failed ? 1 : 0)
}
RunLoop.main.run()
