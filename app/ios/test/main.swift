// Prüft App-Zustand und Kern im Simulator gegen eine echte Node im Spielnetz: app/ios/test.sh
import Foundation

var failed = false
func check(_ ok: Bool, _ what: String) {
    print(ok ? "ok      \(what)" : "FEHLER  \(what)")
    if !ok { failed = true }
}

@MainActor func run() async throws {
    let (nodeDir, base, peer) = (CommandLine.arguments[1], CommandLine.arguments[2], CommandLine.arguments[3])
    // Hängt sich an die laufende Node, als wäre es deren Fenster.
    let node = RustCore(net: "regtest", dir: nodeDir, peers: "")!
    check(try await node.call("connect") == "other", "Node läuft")
    let payer = hex("nur zum Testen")
    func open(_ name: String) -> Store {
        Store(core: RustCore(net: "regtest", dir: base + "/" + name, peers: peer, light: true)!, isLight: true)
    }

    let phone = open("eins")
    await phone.start()
    check(phone.stage == .welcome, "ohne Wallet zeigt die App den Anfang")
    check(try await phone.core.call("check-password \(hex("Sommer2026!!"))") != "", "schwaches Passwort fällt auf")
    let password = "lampe tiger wölke rad"
    check(try await phone.core.call("check-password \(hex(password))") == "", "gutes Passwort geht")
    let words = try await phone.core.call("new-words")
    await phone.create(words: words, password: password)
    check(phone.stage == .wallet && phone.isLight, "Wallet angelegt")
    await phone.sync()
    check(phone.syncProblem == nil && phone.view.synced != nil && phone.view.peers == 1, "abgeglichen")

    let first = phone.view.address
    phone.resume()
    // Ohne eigenes Zutun, nur durch Zuhören.
    func wait(_ what: String, _ ok: () -> Bool) async {
        let start = Date()
        while !ok(), Date().timeIntervalSince(start) < 30 { try? await Task.sleep(for: .milliseconds(100)) }
        check(ok(), "\(what) nach \(String(format: "%.1f", Date().timeIntervalSince(start))) s")
    }
    _ = try await node.call("send \(first) 25.5 \(payer)")
    await wait("Zahlung angekündigt") { phone.view.announced == 2_550_000_000 }
    check(phone.view.available == 0 && phone.view.total == 0, "zählt noch nicht zum Guthaben")
    _ = try await node.call("generate 1")
    await wait("nach einem Block verfügbar") { phone.view.available == 2_550_000_000 }
    check(phone.view.announced == 0 && phone.view.entries.count == 1, "nicht doppelt im Verlauf")
    phone.pause()
    check(phone.view.available == 2_550_000_000 && phone.view.entries.first?.kind == .received, "Zahlung kommt an")
    check(phone.view.address != first, "danach eine neue Adresse")
    check(phone.view.entries.first?.time.map { abs($0.timeIntervalSinceNow) < 86_400 * 365 * 3 } ?? false, "mit Uhrzeit")

    Language.set("en")
    await phone.refresh()
    let english = phone.view.entries.first?.state.parts
    check(english?.words == "almost done" && english?.checks == "✓" && english?.more == "Two check marks in 10 blocks", "Urteile auf Englisch")
    Language.set("de")

    let shop = try await node.call("address")
    _ = try await phone.core.call("contact-add \(shop) Bäckerei Süd")
    await phone.refresh()
    check(phone.contacts.first?.name == "Bäckerei Süd" && phone.view.unpaid == [shop], "neuer Kontakt noch nie bezahlt")
    check(await phone.attempt("send \(shop) 3 \(hex("falsch geraten"))") == nil, "falsches Passwort zahlt nicht")
    let reply = try await phone.core.call("send \(shop) 3 \(hex(password))")
    check(reply.contains("angenommen von 1 Nodes"), "Node nimmt die Zahlung an")
    await phone.refresh()
    check(phone.view.entries.first?.height == nil && phone.view.pending == 2_550_000_000 && phone.view.unpaid.isEmpty, "Zahlung wartet")
    _ = try await phone.core.call("speedup \(phone.view.entries.first?.txid ?? "") \(hex(password))")
    _ = try await node.call("generate 2")
    await phone.sync()
    let sent = phone.view.entries.first { $0.kind == .sent }
    check(sent?.amount == 300_000_000 && sent?.height != nil && phone.view.entries.count == 2, "beschleunigt und bestätigt")
    check(phone.view.total == 2_550_000_000 - 300_000_000 - (sent?.fee ?? 0), "Betrag und Gebühr genau abgezogen")
    let left = phone.view.total
    phone.shutDown()

    let again = open("eins")
    await again.start()
    check(again.view.total == left || again.view.available == left, "Stand bleibt nach dem Neustart")
    again.shutDown()
    let restored = open("zwei")
    await restored.start()
    await restored.create(words: words, password: password)
    await restored.sync()
    check(restored.view.total == left, "24 Wörter bringen alles zurück")
    restored.shutDown()
    let alone = Store(core: RustCore(net: "regtest", dir: base + "/eins", peers: "nur-diese 127.0.0.1:1", light: true)!, isLight: true)
    await alone.start()
    await alone.sync()
    check(alone.syncProblem != nil && alone.view.total == left, "ohne Netz bleibt der letzte Stand sichtbar")
    alone.shutDown()
}

Task { @MainActor in
    do { try await run() } catch { check(false, "\(error.localizedDescription)") }
    exit(failed ? 1 : 0)
}
RunLoop.main.run()
