import Foundation

/// Fehlertext aus dem Kern, schon für Menschen geschrieben.
struct CoreError: LocalizedError {
    let text: String
    var errorDescription: String? { text }
}

/// Alles, was die Oberfläche vom Kern braucht: eine Zeile hin, ein Text zurück.
protocol Core: AnyObject, Sendable {
    func call(_ line: String) async throws -> String
    /// Beendet die eigene Node und wartet, bis alles gespeichert ist.
    func close()
}

/// Der echte Kern in Rust. Aufrufe laufen nie auf dem Hauptthread und auch nebeneinander: Wartet
/// eine Zahlung auf Antwort, zeigt die App solange weiter den neuesten Stand.
final class RustCore: Core, @unchecked Sendable {
    private let queue = DispatchQueue(label: "marbles.core", qos: .userInitiated, attributes: .concurrent)
    private var session: OpaquePointer?

    /// `light`: fragt fremde Nodes, statt selbst eine zu sein.
    init?(net: String, dir: String, peers: String, light: Bool = false, helper: Bool = false) {
        guard let session = (light ? marbles_open_light : marbles_open)(net, dir, peers) else { return nil }
        if helper { marbles_use_helper(session) }
        self.session = session
    }

    func call(_ line: String) async throws -> String {
        try await withCheckedThrowingContinuation { done in
            queue.async {
                guard let session = self.session, let raw = marbles_call(session, line) else {
                    return done.resume(throwing: CoreError(text: tr("Marbles wird beendet")))
                }
                let reply = String(cString: raw)
                marbles_free(raw)
                if reply.hasPrefix("+") {
                    done.resume(returning: String(reply.dropFirst()))
                } else {
                    done.resume(throwing: CoreError(text: String(reply.dropFirst())))
                }
            }
        }
    }

    /// Nur in dem Prozess, den `helper` startet: ist die Node, bis die App endet.
    func serve() { if let session { marbles_serve(session) } }

    func close() {
        // Downloads und das Warten auf Blöcke sollen das Beenden nicht aufhalten.
        if let session, let raw = marbles_call(session, "leave") { marbles_free(raw) }
        // Wartet, bis alle anderen Aufrufe fertig sind.
        queue.sync(flags: .barrier) {
            if let session { marbles_close(session) }
            session = nil
        }
    }
}

/// Sprache der App. Die Texte stehen im Kern, in src/words/table.rs. Die Wahl liegt dort, wo auch
/// die Einstellungen des Geräts sie ablegen, so passen beide immer zusammen.
enum Language: String, CaseIterable, Identifiable {
    case de, en
    /// Vor dem ersten `start` Deutsch, wie im Kern.
    nonisolated(unsafe) private(set) static var current = Language.de

    var id: String { rawValue }
    var name: String { self == .de ? "Deutsch" : "English" }
    var next: Language { Self.allCases[(Self.allCases.firstIndex(of: self)! + 1) % Self.allCases.count] }
    /// Datum und Uhrzeit in dieser Sprache, sonst wie im Land des Nutzers.
    var locale: Locale { Locale(identifier: rawValue + "_" + (Locale.current.region?.identifier ?? "DE")) }

    /// Zahlen immer wie in den Beträgen: 1.000,5 auf Deutsch, 1,000.5 auf Englisch.
    var numbers: FloatingPointFormatStyle<Double> { .init(locale: Locale(identifier: rawValue)) }

    static func start() { set(Locale.preferredLanguages.first ?? "") }

    static func choose(_ language: Language) {
        UserDefaults.standard.set([language.rawValue], forKey: "AppleLanguages")
        set(language.rawValue)
    }

    static func set(_ tag: String) { current = allCases[Int(marbles_language(tag))] }
}

/// Ein Text der App in ihrer Sprache. `parts` kommen der Reihe nach in die Lücken `{}`.
func tr(_ text: String, _ parts: Any...) -> String {
    guard let found = marbles_say(text) else { return text }
    defer { marbles_free(found) }
    let pieces = String(cString: found).components(separatedBy: "{}")
    var out = pieces[0]
    for (i, piece) in pieces.dropFirst().enumerated() { out += (i < parts.count ? "\(parts[i])" : "") + piece }
    return out
}

/// Merkt einen Text zum Übersetzen vor, `tr` folgt erst bei der Anzeige.
func mark(_ text: String) -> String { text }

/// Eine Zahlung im Verlauf.
struct Entry: Identifiable, Equatable {
    enum Kind: String { case mined, received = "in", sent = "out", own = "self" }
    let kind: Kind
    /// `nil`: wartet noch auf einen Block.
    let height: Int?
    let time: Date?
    let amount: UInt64
    let fee: UInt64
    let txid: String
    /// Wie sicher sie ist, in Worten des Kerns.
    let state: Remark
    /// Die Tageszeile bleibt dieselbe, wenn ein Block dazukommt.
    var id: String { minedCount == nil ? txid + kind.rawValue : "mined-" + (txid.split(separator: "-").last ?? "") }

    /// So viele gefundene Blöcke fasst die Zeile zusammen, wie `words::mined_count` im Kern.
    var minedCount: Int? { txid.hasPrefix("mined-") ? Int(txid.split(separator: "-")[1]) : nil }

    /// Wie `words::mined` im Kern.
    var minedName: String {
        switch minedCount {
        case nil: tr("Gemint")
        case 1: tr("Gemint: 1 Block")
        case let n?: tr("Gemint: {} Blöcke", n)
        }
    }

    /// Was man über sie wissen sollte, gleiche Auswahl wie `words::about` im Kern.
    var about: Phrase {
        if txid.hasPrefix("quick-") { return .aboutInstant }
        if txid.hasPrefix("held-") { return .aboutHeld }
        if txid.hasPrefix("lock-") { return state.level == .warn ? .aboutLeaving : .aboutLocked }
        if txid.hasPrefix("lost-") { return .aboutUnclear }
        if height == nil { return kind == .received ? .aboutArriving : .aboutLeaving }
        if kind == .own { return .aboutOwn }
        if state.level == .good { return .aboutSafe }
        return switch kind {
        case .mined: .aboutMined
        case .received: .aboutReceived
        default: .aboutSent
        }
    }

    /// Nicht, wenn sie auf den Empfänger wartet. Wie `words::can_speed_up` im Kern.
    var canSpeedUp: Bool { height == nil && kind != .received && !isHeld }

    /// Liegt sie bei einem Vermittler oder ist sie sonst in keinem Block zu erwarten? Wie `words::is_held` im Kern.
    var isHeld: Bool { txid.hasPrefix("held-") || txid.hasPrefix("lock-") }

    /// Ging sie über Marble Run? Wie `words::is_quick` im Kern.
    var isQuick: Bool { txid.hasPrefix("quick-") || txid.hasPrefix("lost-") }

    /// Worauf sie ohne Block wartet, wie `words::waits_for` im Kern.
    var waitsFor: String {
        if txid.hasPrefix("held-") { return tr("wartet auf den Empfänger") }
        return txid.hasPrefix("lock-") ? tr("noch nicht angekommen") : tr("wartet auf den nächsten Block")
    }

    /// Für alle, die es genau wissen wollen. `tip` ist der neueste Block.
    func depth(_ tip: Int) -> String? {
        guard let height, !isQuick, minedCount == nil else { return nil }
        let n = max(1, tip + 1 - height)
        return n == 1 ? tr("1 Bestätigung, Block {}", height) : tr("{} Bestätigungen, Block {}", n, height)
    }
}

/// Sätze, die in allen Apps gleich sind. Sie stehen im Kern, in src/words.rs.
enum Phrase: String, CaseIterable {
    case slogan = "SLOGAN", password = "PASSWORD", words = "WORDS", checkWords = "CHECK_WORDS", restore = "RESTORE"
    case receive = "RECEIVE", fee = "FEE", final = "FINAL", firstPayment = "FIRST_PAYMENT", tooMuch = "TOO_MUCH", sent = "SENT"
    case speedUp = "SPEEDUP", spedUp = "SPED_UP", refill = "REFILL", refilled = "REFILLED", contacts = "CONTACTS", ready = "READY"
    case vault = "VAULT", runReady = "RUN_READY", runEmpty = "RUN_EMPTY", runComing = "RUN_COMING", runLeaving = "RUN_LEAVING", runClock = "RUN_CLOCK", runOffline = "RUN_OFFLINE", runMissing = "RUN_MISSING"
    case load = "LOAD", loadAuto = "LOAD_AUTO", unload = "UNLOAD", unloadPart = "UNLOAD_PART", unloadAlone = "UNLOAD_ALONE", room = "ROOM", noRoom = "NO_ROOM"
    case instantOpen = "INSTANT_OPEN", instantLocked = "INSTANT_LOCKED"
    case instantSearching = "INSTANT_SEARCHING", byBlock = "BY_BLOCK", askBill = "ASK_BILL", byBlockFee = "BY_BLOCK_FEE", busy = "BUSY", collect = "COLLECT", hidden = "HIDDEN", notInstant = "NOT_INSTANT", updating = "UPDATING", paid = "PAID", bill = "BILL"
    case aboutArriving = "ABOUT_ARRIVING", aboutLeaving = "ABOUT_LEAVING", aboutReceived = "ABOUT_RECEIVED", aboutSent = "ABOUT_SENT"
    case aboutOwn = "ABOUT_OWN", aboutMined = "ABOUT_MINED", aboutSafe = "ABOUT_SAFE", aboutInstant = "ABOUT_INSTANT", held = "HELD", aboutHeld = "ABOUT_HELD"
    case orVault = "OR_VAULT", orVaultAny = "OR_VAULT_ANY", orNothing = "OR_NOTHING", again = "AGAIN", moved = "MOVED", still = "STILL", notSent = "NOT_SENT", resend = "RESEND", unknown = "UNKNOWN", feeNow = "FEE_NOW"
    case receiveNow = "RECEIVE_NOW", receiveShort = "RECEIVE_SHORT", receiveSwitch = "RECEIVE_SWITCH", aboutLocked = "ABOUT_LOCKED", aboutUnclear = "ABOUT_UNCLEAR"

    var text: String {
        guard let found = marbles_words(rawValue) else { return rawValue }
        defer { marbles_free(found) }
        return String(cString: found)
    }

    /// Mit einem Betrag in der Lücke.
    func text(_ amount: String) -> String { text.replacingOccurrences(of: "{}", with: amount) }
}

/// Urteil des Kerns: Stufe und Text.
struct Remark: Equatable {
    enum Level: String { case good, info, warn, bad }
    let level: Level
    let text: String

    /// Unbekanntes gilt als Warnung.
    init(_ words: ArraySlice<String>) {
        level = Level(rawValue: words.first ?? "") ?? .warn
        text = words.dropFirst().joined(separator: " ")
    }

    /// Teilt ein Urteil über eine Zahlung in Worte, Haken und das, was erst beim Antippen
    /// erscheint. Wie `words::split_state` im Kern.
    var parts: (words: String, checks: String, more: String) {
        let cut = text.range(of: " · ")
        let line = cut.map { text[..<$0.lowerBound] } ?? text[...]
        let start = line.firstIndex(of: "✓") ?? line.endIndex
        return (line[..<start].trimmingCharacters(in: .whitespaces), String(line[start...]), cut.map { String(text[$0.upperBound...]) } ?? "")
    }
}

/// Ein Hinweis auf der Übersicht. An `name` hängt, ob es einen Knopf dazu gibt.
struct Hint: Equatable, Identifiable {
    let name: String
    let remark: Remark
    var id: String { name + remark.text }
}

/// Eine fremde Adresse mit Namen.
struct Contact: Identifiable, Equatable {
    let name: String
    let address: String
    var id: String { address }

    /// Aus der Antwort auf `contacts`.
    static func list(_ text: String) -> [Contact] {
        text.split(separator: "\n").compactMap { line in
            let parts = line.split(separator: " ", maxSplits: 1).map(String.init)
            return parts.count == 2 ? Contact(name: parts[1], address: parts[0]) : nil
        }
    }
}

/// Sofortzahlungen, siehe src/instant/desk.rs.
struct Instant: Equatable {
    enum State: String { case none, off, locked, searching, missing, opening, offline, empty, ready, closing }
    var state = State.none
    var balance: UInt64 = 0
    /// So viel lässt sich gerade empfangen.
    var room: UInt64 = 0
    /// So viel geht je Zahlung ohne Passwort.
    var free: UInt64 = 0
}

/// Tresor und Marble Run, siehe `sides` in src/instant/desk.rs.
struct Run: Equatable {
    var vault: UInt64 = 0
    var inside: UInt64 = 0
    var moving: UInt64 = 0
    /// Zurück in den Tresor?
    var isDown = false
    /// Anteil des Weges, der schon geschafft ist.
    var part = 0.0
    /// Lädt Marbles von selbst nach?
    var isAuto = false
    /// So viel lässt sich noch aufladen.
    var most: UInt64 = 0
    /// Groß zu zeigen: Tresor und Marble Run, wenn alles angekommen ist.
    var goal: [UInt64] = [0, 0]
    /// Fertiger Satz unter Marble Run.
    var says = ""
    var note: Note?
    /// Was hinter der Uhr steht. Leer: Alles ist frei.
    var clock: [String] = []
    /// Was danach vorgemerkt ist.
    var next: String?
    struct Note: Equatable {
        let name: String
        /// So viel ließe sich deshalb in den Tresor holen.
        let units: UInt64
        let text: String
    }

    /// Tresor, Marble Run und was dazwischen unterwegs ist.
    var together: UInt64 { vault + inside + moving }
}

/// Ein Befehl zu Marble Run, jedes Mal mit Passwort.
struct Ask: Identifiable {
    var title = "Marble Run"
    let text: String
    let action: String
    let line: String
    var id: String { line }

    static var unlock: Ask { Ask(text: Phrase.instantOpen.text, action: tr("Entsperren"), line: "unlock") }
}

/// Den Weg wählt der Kern, siehe src/instant/desk.rs.
enum Way: Equatable {
    case instant(UInt64), block, collect
    /// Mit dem nächsten Block und dieser Gebühr. `busy`: höher als sonst, weil viel los ist.
    case fee(UInt64, busy: Bool)

    init(_ word: Substring) {
        let parts = word.split(separator: ":")
        if parts.count == 2, let fee = UInt64(parts[1]) {
            self = .fee(fee, busy: parts[0] == "busy")
        } else {
            self = word == "collect" ? .collect : UInt64(word).map { .instant($0) } ?? .block
        }
    }

    var text: String {
        switch self {
        case .instant(let fee): tr("Kommt sofort an, über Marble Run. Maut: {} Marbles.", Money.text(fee))
        case .fee(let fee, let busy): (busy ? Phrase.busy : .byBlockFee).text(Money.text(fee))
        case .block: Phrase.byBlock.text
        case .collect: Phrase.collect.text
        }
    }
}

/// Eine geprüfte Rechnung.
struct Bill: Identifiable, Equatable {
    let code: String
    let units: UInt64
    var way = Way.block
    var id: String { code }

    /// Braucht es das Passwort? `free`: So viel geht ohne.
    func asks(free: UInt64) -> Bool { if case .instant = way { units > free } else { true } }

    /// Steht im Empfängerfeld eine Rechnung?
    static func fits(_ text: String) -> Bool { text.hasPrefix("marbles-pay-") }

    /// Aus der Antwort auf `check-pay`.
    init?(code: String, answer: String) {
        let words = answer.split(separator: " ")
        guard words.count == 4, words[0] == "bill", let units = UInt64(words[1]) else { return nil }
        (self.code, self.units, way) = (code, units, Way(words[3]))
    }

    init(code: String, units: UInt64) { (self.code, self.units) = (code, units) }
}

/// Eine geprüfte Zahlung an eine Adresse, aus der Antwort auf `check-pay`.
struct Target: Identifiable, Equatable {
    let address: String
    let units: UInt64
    let way: Way
    /// Geht es sofort: Wie käme es sonst an? `nil`: gar nicht.
    let vault: Way?
    /// Mit einer Rechnung ginge es sofort.
    let isFaster: Bool
    /// Dorthin ist noch eine Zahlung offen.
    let isAgain: Bool
    /// Kennung dieser einen Zahlung, wenn es sofort geht. Der Kern bezahlt sie nur einmal.
    let tag: String
    var id: String { "\(address) \(units) \(tag)" }

    init?(address: String, answer: String) {
        let words = answer.split(separator: " ")
        guard words.count > 2, words[0] == "address", let units = UInt64(words[1]) else { return nil }
        (self.address, self.units, way) = (address, units, Way(words[2]))
        vault = words.first { $0.hasPrefix("vault:") }.map { Way($0.dropFirst(6)) }
        (isFaster, isAgain) = (words.contains("bill"), words.contains("again"))
        tag = words.first { $0.hasPrefix("tag:") }.map { String($0.dropFirst(4)) } ?? ""
    }

    var isInstant: Bool { if case .instant = way { true } else { false } }

    /// `free`: So viel darf ohne Passwort hinaus.
    func asks(free: UInt64) -> Bool { !isInstant || units > free }

    var line: String { isInstant ? "send-now \(tag) \(address) \(Money.plain(units)) \(isAgain ? "again" : "once")" : vaultLine }
    var vaultLine: String { "send \(address) \(Money.plain(units))" }
    /// Was dasteht, wenn es gleich aus dem Tresor gehen soll.
    var vaultAbout: String? { vault.map { $0.text + (isAgain ? "\n\n" + Phrase.again.text : "") } }
    /// So viel Netzgebühr steht im Fenster. Ist sie noch nicht bekannt, fragt der Kern nach, bevor er etwas aus dem Tresor schickt.
    var most: UInt64? {
        guard isInstant else { return nil }
        if case .fee(let fee, _) = vault { return fee }
        return 0
    }

    var about: String {
        var parts = [way.text]
        if isInstant {
            switch vault {
            case .fee(let fee, _): parts.append(Phrase.orVault.text(Money.text(fee)))
            case nil: parts.append(Phrase.orNothing.text)
            default: parts.append(Phrase.orVaultAny.text)
            }
        }
        if isFaster { parts.append(Phrase.askBill.text) }
        if isAgain { parts.append(Phrase.again.text) }
        return parts.joined(separator: "\n\n")
    }
}

/// Eine Zahlung, bei der der Nutzer etwas entscheiden kann.
struct Order: Identifiable, Equatable {
    enum State: String { case back, stuck, unclear }
    let id: String
    let state: State
    let text: String
}

/// Hier gibt es neue Versionen, wie `words::SITE` im Kern.
let site = URL(string: "https://marbles.nexus")!

/// Stand der Node, aus der Antwort auf `view`.
struct Snapshot: Equatable {
    var height = 0
    var peers = 0
    var available: UInt64 = 0
    var maturing: UInt64 = 0
    var pending: UInt64 = 0
    var address = ""
    /// Kommt an `address` Geld sofort an, steht hier ihre kurze Form.
    var short: String?
    /// Soll es sofort ankommen? `nil`: Das ist hier nicht zu wählen.
    var reach: Bool?
    var orders: [Order] = []
    var entries: [Entry] = []
    /// Alles je Geminte, wie `words::Mined` im Kern. Unter `entries` steht davon eine Zeile je Tag.
    var mined = Mined()
    struct Mined: Equatable {
        var count = 0, sum: UInt64 = 0
        /// Der neueste Block und der nächste, der frei wird. Höhe 0: keiner.
        var height = 0, amount: UInt64 = 0, nextHeight = 0, nextAmount: UInt64 = 0
        /// Sekunden, bis der nächste frei wird. 0: unbekannt, dann zählen wir in Blöcken.
        var wait = 0
    }
    /// Was das Guthaben veränderte. Auch, was keine Zahlung ist.
    var steps: [Step] = []
    struct Step: Equatable { let time: Date, gain, loss: UInt64 }
    var threads = 0
    var rate = 0
    /// Adressen aus den Kontakten, an die noch nie etwas ging.
    var unpaid: Set<String> = []
    /// Letzter Abgleich der leichten Wallet, `nil`: in diesem Lauf noch keiner.
    var synced: Date?
    var hints: [Hint] = []
    var instant = Instant()
    var run = Run()
    /// Bleibt die Internetadresse beim Bezahlen verborgen? `nil`: Das ist hier nicht zu wählen.
    var hidden: Bool?

    /// Der Kern antwortet nicht mehr.
    mutating func fail(_ why: String) {
        hints.removeAll { $0.name == "trouble" }
        hints.append(Hint(name: "trouble", remark: Remark(["warn", why])))
    }

    /// Angekündigt, aber noch in keinem Block. Zählt nirgends mit.
    var announced: UInt64 { entries.filter { $0.height == nil && $0.kind == .received }.reduce(0) { $0 + $1.amount } }
    var total: UInt64 { run.together + maturing }
    /// Alles, was sich gerade ausgeben lässt, sofort oder über die Kette.
    var spendable: UInt64 { available + instant.balance }

    init() {}

    init(_ text: String) {
        for line in text.split(separator: "\n") {
            let words = line.split(separator: " ", omittingEmptySubsequences: false).map(String.init)
            func word(_ i: Int) -> String { i < words.count ? words[i] : "" }
            func int(_ i: Int) -> Int { Int(word(i)) ?? 0 }
            func units(_ i: Int) -> UInt64 { UInt64(word(i)) ?? 0 }
            func date(_ i: Int) -> Date { Date(timeIntervalSince1970: TimeInterval(int(i))) }
            // Eine Tageszeile fasst nur zusammen, was als `move` noch einmal genauer kommt.
            if ["entry", "move"].contains(words[0]), !word(6).hasPrefix("mined-"), let kind = Entry.Kind(rawValue: word(1)) {
                switch kind {
                case .mined, .received: steps.append(Step(time: date(3), gain: units(4), loss: 0))
                case .sent: steps.append(Step(time: date(3), gain: 0, loss: units(4) + units(5)))
                case .own: steps.append(Step(time: date(3), gain: 0, loss: units(5)))
                }
            }
            switch words[0] {
            case "chain": height = int(1)
            case "balance": (available, maturing, pending) = (units(1), units(2), units(3))
            case "receive": address = word(1)
            case "short": short = word(1)
            case "reach": reach = word(1) == "on"
            case "order":
                guard let state = Order.State(rawValue: word(2)) else { continue }
                orders.append(Order(id: word(1), state: state, text: words.dropFirst(3).joined(separator: " ")))
            case "mined": mined = Mined(count: int(1), sum: units(2), height: int(3), amount: units(4), nextHeight: int(5), nextAmount: units(6), wait: int(7))
            case "peers": peers = int(1)
            case "mining": (threads, rate) = (int(1), int(2))
            case "hint" where words.count > 3: hints.append(Hint(name: word(2), remark: Remark([word(1)] + words[3...])))
            case "instant": instant = Instant(state: .init(rawValue: word(1)) ?? .none, balance: units(2), room: units(5), free: units(6))
            case "run":
                let part = 1 - Double(int(5)) / Double(max(1, int(6)))
                run = Run(vault: units(1), inside: units(2), moving: units(3), isDown: word(4) == "down", part: min(1, max(0, part)), isAuto: int(7) == 1, most: units(9))
            case "says": run.says = words.dropFirst().joined(separator: " ")
            case "goal": run.goal = [units(1), units(2)]
            case "next": run.next = words.dropFirst(3).joined(separator: " ")
            case "clock": run.clock.append(words.dropFirst().joined(separator: " "))
            case "note": run.note = Run.Note(name: word(1), units: units(2), text: words.dropFirst(3).joined(separator: " "))
            case "tor": hidden = ["on", "failed"].contains(word(1))
            case "unpaid": unpaid.insert(word(1))
            case "synced": synced = int(1) > 0 ? date(1) : nil
            case "wait":
                guard let kind = Entry.Kind(rawValue: word(1)) else { continue }
                entries.append(Entry(kind: kind, height: nil, time: nil, amount: units(2), fee: units(3), txid: word(4), state: Remark(words.dropFirst(5))))
            case "entry":
                guard let kind = Entry.Kind(rawValue: word(1)) else { continue }
                entries.append(Entry(kind: kind, height: int(2), time: date(3), amount: units(4), fee: units(5), txid: word(6), state: Remark(words.dropFirst(7))))
            default: break
            }
        }
    }

    /// Guthaben samt gesperrter Beträge nach jeder bestätigten Zahlung, rückwärts gerechnet.
    var history: [(time: Date, total: UInt64)] {
        var total = total
        var points: [(time: Date, total: UInt64)] = []
        // Was noch auf seinen Block wartet, ist schon abgezogen, war vorher aber da.
        let leaving = entries.filter { $0.height == nil }.reduce(0) { $0 + ($1.kind == .sent ? $1.amount + $1.fee : $1.kind == .own ? $1.fee : 0) }
        if leaving > 0 && !steps.isEmpty {
            points.append((Date(), total))
            total += leaving
        }
        for s in steps {
            points.append((s.time, total))
            total += s.loss
            total = total > s.gain ? total - s.gain : 0
        }
        if let first = points.last { points.append((first.time, total)) }
        points.reverse()
        // Zeitstempel dürfen in der Kette ein wenig zurückspringen.
        for i in points.indices.dropFirst() where points[i].time < points[i - 1].time {
            points[i].time = points[i - 1].time
        }
        return points
    }
}

enum Money {
    static let coin: UInt64 = 100_000_000

    /// Zum Lesen, in der Schreibweise der Sprache. `short` rundet auf zwei Stellen ab. Nie genau drei Stellen, siehe `words::number`.
    static func text(_ units: UInt64, short: Bool = false) -> String {
        let (thousands, point) = Language.current == .de ? (".", ",") : (",", ".")
        let whole = String(units / coin)
        var grouped = ""
        for (i, c) in whole.enumerated() {
            if i > 0 && (whole.count - i) % 3 == 0 { grouped += thousands }
            grouped.append(c)
        }
        var digits = String(units % coin)
        digits = String(repeating: "0", count: 8 - digits.count) + digits
        // Kleinstbeträge nicht als 0,00 anzeigen.
        if short && (units == 0 || units >= coin / 100) { return grouped + point + digits.prefix(2) }
        while digits.count > 2 && digits.hasSuffix("0") { digits.removeLast() }
        if digits.count == 3 && units >= coin { digits += "0" }
        return grouped + point + digits
    }

    /// Exakt, für Befehle an den Kern.
    static func plain(_ units: UInt64) -> String {
        let digits = String(units % coin)
        return "\(units / coin)." + String(repeating: "0", count: 8 - digits.count) + digits
    }
}

/// Eine Adresse in zwei Zeilen, eine lange in vier. Von selbst umbrochen bekäme sie einen falschen Bindestrich.
func twoLines(_ address: String) -> String {
    let (all, lines) = (Array(address), address.count > 100 ? 4 : 2)
    let width = max(1, (all.count + lines - 1) / lines)
    return stride(from: 0, to: all.count, by: width).map { String(all[$0..<min($0 + width, all.count)]) }.joined(separator: "\n")
}

func hex(_ text: String) -> String {
    text.utf8.map { String(format: "%02x", $0) }.joined()
}
