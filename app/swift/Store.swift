import Foundation
import Observation

/// Zustand der App. Rechnet nichts selbst aus, was den Kern angeht.
@MainActor @Observable
final class Store {
    enum Stage: Equatable {
        case loading
        case welcome
        /// Mit Wörtern beim Wiederherstellen.
        case password(words: String?)
        case restore
        case showWords(words: String, password: String)
        case checkWords(words: String, password: String)
        case wallet
        case failed(String)
    }
    enum Tab: String, CaseIterable, Identifiable {
        case overview, receive, send, contacts, mining
        var id: String { rawValue }
        var title: String {
            switch self {
            case .overview: tr("Übersicht")
            case .receive: tr("Empfangen")
            case .send: tr("Senden")
            case .contacts: tr("Kontakte")
            case .mining: tr("Mining")
            }
        }
        var icon: String {
            switch self {
            case .overview: "circle.grid.2x2"
            case .receive: "arrow.down"
            case .send: "arrow.up"
            case .contacts: "person"
            case .mining: "hammer"
            }
        }
    }

    var stage = Stage.loading
    var tab = Tab.overview
    var view = Snapshot()
    var contacts: [Contact] = []
    /// Empfänger im Formular, auch aus den Kontakten gesetzt.
    var recipient = ""
    var note: Note?
    /// Rechnung, die unter Empfangen steht.
    var bill: Bill?
    /// Holt gerade die neue Version, und ob das schon einmal scheiterte.
    private(set) var isUpdating = false
    private(set) var updateFailed = false
    /// Fragt nach dem Passwort für Marble Run. Beim Öffnen einmal von selbst.
    var asking: Ask?
    /// Aufladen oder auszahlen, aufgeklappt unter den beiden Beträgen.
    var shift: Shift?
    struct Shift: Equatable {
        var isDown: Bool
        var amount: String
        var isAuto = false
        init(isDown: Bool, units: UInt64, isAuto: Bool = false) { (self.isDown, amount, self.isAuto) = (isDown, Money.text(units), isAuto) }
    }
    /// Zeigt unter „Empfangen“ die kurze Adresse statt der für sofort.
    var wantsShort = false
    private var hasAsked = false
    /// Zählt neue eigene Blöcke, damit eine goldene Murmel fällt.
    var rewards = 0
    /// Neue Blöcke seit dem Start, für die Kette auf der Mining-Seite.
    var blocks = 0
    private var lastHeight = 0
    var threads: Int
    private(set) var maturity = 100
    private(set) var network = mark("Testnetz")
    /// Der Wechsel gilt sofort und bleibt gemerkt.
    var language = Language.current {
        didSet {
            Language.choose(language)
            if stage == .wallet { Task { await refresh() } }
        }
    }

    struct Note: Equatable {
        let text: String
        let good: Bool
        let id = UUID()
    }

    let core: Core
    /// Leichte Wallet: gleicht von Zeit zu Zeit ab, statt immer verbunden zu sein.
    let isLight: Bool
    private(set) var isSyncing = false
    /// Warum der letzte Abgleich scheiterte.
    private(set) var syncProblem: String?
    private var polling: Task<Void, Never>?
    private var lastMined: Int?
    private var aloneSince: Date?
    /// Länger ohne Verbindung: Oft fehlt nur die Erlaubnis von macOS.
    private(set) var isAlone = false
    private var activity: NSObjectProtocol?

    init(core: Core, isLight: Bool = false) {
        (self.core, self.isLight) = (core, isLight)
        threads = min(2, ProcessInfo.processInfo.activeProcessorCount)
    }

    func start() async {
        do {
            let words = try await core.call("params").split(separator: " ")
            if words.count == 3 {
                maturity = Int(words[0]) ?? 100
                network = words[2] == "tmarble" ? mark("Testnetz") : words[2] == "rmarble" ? mark("Spielnetz") : mark("Marbles-Netz")
            }
            if try await core.call("wallet-exists") == "yes" { await open() } else { stage = .welcome }
        } catch {
            stage = .failed(error.localizedDescription)
        }
    }

    /// Startet die Node und hält die Anzeige aktuell.
    func open() async {
        stage = .loading
        do {
            _ = try await core.call("connect")
        } catch {
            stage = .failed(error.localizedDescription)
            return
        }
        await refresh()
        stage = .wallet
        resume()
    }

    func resume() {
        guard stage == .wallet else { return }
        polling?.cancel()
        polling = Task { [weak self, isLight] in
            if isLight { await self?.sync() }
            while !Task.isCancelled {
                // Ohne Netz seltener fragen, das schont den Akku.
                try? await Task.sleep(for: .seconds(!isLight ? 1 : self?.syncProblem == nil ? 3 : 20))
                if Task.isCancelled { return }
                if isLight { await self?.listen() } else { await self?.refresh() }
            }
        }
    }

    /// Im Hintergrund soll das Handy nichts tun.
    func pause() { polling?.cancel() }

    func sync() async {
        guard !isSyncing, stage == .wallet else { return }
        isSyncing = true
        do {
            _ = try await core.call("sync")
            syncProblem = nil
        } catch {
            syncProblem = error.localizedDescription
        }
        await refresh()
        isSyncing = false
    }

    /// Hört auf angekündigte Zahlungen und neue Blöcke.
    func listen() async {
        guard !isSyncing, stage == .wallet else { return }
        do {
            _ = try await core.call("listen")
            syncProblem = nil
        } catch {
            syncProblem = error.localizedDescription
        }
        await refresh()
    }

    func refresh() async {
        do {
            let new = Snapshot(try await core.call("view"))
            if new != view { view = new }
            if new.instant.state == .locked, !hasAsked { (hasAsked, asking) = (true, .unlock) }
            if let text = try? await core.call("contacts") {
                let all = Contact.list(text)
                if all != contacts { contacts = all }
            }
            celebrate()
            aloneSince = new.peers > 0 ? nil : aloneSince ?? Date()
            let alone = aloneSince.map { Date().timeIntervalSince($0) > 15 } ?? false
            if alone != isAlone { isAlone = alone }
            stayAwake(new.threads > 0)
        } catch {
            view.fail(error.localizedDescription)
            // Eine fremde Node wurde beendet: selbst weitermachen.
            _ = try? await core.call("connect")
        }
    }

    private func celebrate() {
        let newest = view.mined.height
        let isOwn = lastMined.map { newest > $0 } ?? false
        if isOwn || lastHeight > 0 && view.height > lastHeight { blocks += max(1, view.height - lastHeight) }
        lastHeight = view.height
        if isOwn {
            rewards += 1
            say(tr("Block gefunden: + {} Marbles", Money.text(view.mined.amount, short: true)))
        }
        lastMined = newest
    }

    /// macOS bremst Apps ohne sichtbares Fenster. Beim Minen soll es das nicht.
    private func stayAwake(_ on: Bool) {
        if on, activity == nil {
            activity = ProcessInfo.processInfo.beginActivity(options: .userInitiatedAllowingIdleSystemSleep, reason: tr("Mining"))
        } else if !on, let old = activity {
            ProcessInfo.processInfo.endActivity(old)
            activity = nil
        }
    }

    func say(_ text: String, good: Bool = true) {
        let new = Note(text: text, good: good)
        note = new
        Task {
            try? await Task.sleep(for: .seconds(4 + text.count / 20))
            if note == new { note = nil }
        }
    }

    /// Führt aus und zeigt nur Fehler. `nil` heißt gescheitert.
    @discardableResult
    func attempt(_ line: String) async -> String? {
        do {
            return try await core.call(line)
        } catch {
            say(error.localizedDescription, good: false)
            return nil
        }
    }

    /// Prüft Empfänger und Betrag. Bei einer Rechnung steht der Betrag schon fest.
    /// `faster`: Mit einer Rechnung ginge es sofort. `target`: alles zu einer Adresse.
    func check(_ to: String, _ amount: String) async throws -> (bill: Bill?, units: UInt64, way: Way, faster: Bool, target: Target?) {
        if Bill.fits(to) {
            guard let bill = Bill(code: to, answer: try await core.call("check-pay \(to)")) else { throw CoreError(text: tr("Betrag nicht lesbar")) }
            return (bill, bill.units, bill.way, false, nil)
        }
        let units = UInt64(try await core.call("parse-amount \(amount)")) ?? 0
        guard let target = Target(address: to, answer: try await core.call("check-pay \(to) \(Money.plain(units))")) else { throw CoreError(text: tr("Betrag nicht lesbar")) }
        return (nil, target.units, target.way, target.isFaster, target)
    }

    /// Hinweis zu Marble Run gelesen, oder: jetzt nicht aufladen.
    func noted() async {
        let line = view.run.note?.name == "offer" ? "instant-later" : "instant-noted"
        view.run.note = nil
        await attempt(line)
        await refresh()
    }

    /// Eine zurückgekommene Zahlung nicht mehr senden, oder: gelesen, dass sie ungeklärt ist.
    func drop(_ order: Order) async {
        view.orders.removeAll { $0.id == order.id }
        await attempt("order-drop \(order.id)")
        await refresh()
    }

    /// Soll Geld an die eigene Adresse sofort ankommen?
    func reach(_ on: Bool) async {
        view.reach = on
        await attempt("instant-receive \(on ? "on" : "off")")
        await refresh()
    }

    /// Den vorgemerkten Auftrag zurücknehmen.
    func undo() async {
        view.run.next = nil
        await attempt("instant-undo")
        await refresh()
    }

    /// Von selbst nachladen oder nicht, ohne jetzt etwas aufzuladen.
    func reload(_ on: Bool) async {
        if await attempt("instant-auto \(on ? "on" : "off")") != nil { shift = nil }
        await refresh()
    }

    /// Internetadresse beim Bezahlen verbergen oder nicht.
    func hide(_ on: Bool) async {
        // Gleich zeigen, der Kern bestätigt es mit der nächsten Antwort.
        view.hidden = on
        await attempt(on ? "tor-on" : "tor-off")
        await refresh()
    }

    /// Nur auf ausdrücklichen Wunsch, wenn Tor nicht antwortet. Gilt bis zum nächsten Start.
    func sendOpenly() async {
        await attempt("tor-open")
        if isLight { await sync() } else { await refresh() }
    }

    /// Neue Rechnung über diesen Betrag, so wie er getippt wurde.
    func request(_ amount: String) async -> Bool {
        guard let units = await attempt("parse-amount \(amount)").flatMap(UInt64.init),
              let code = await attempt("bill \(Money.plain(units))") else { return false }
        bill = Bill(code: code, units: units)
        return true
    }

    /// Eine Rechnung ist bezahlt, sofort oder über die Kette.
    func paid(_ answer: String) {
        (recipient, tab) = ("", .overview)
        say((answer == "paid" ? Phrase.paid : answer == "waits" ? .held : .sent).text)
    }

    /// Was nach dem Senden an eine Adresse dasteht. Wie `words::sent` im Kern.
    func sent(_ answer: String) {
        if answer.hasPrefix("vault "), let fee = UInt64(answer.dropFirst(6)) { return say(Phrase.moved.text(Money.text(fee))) }
        let (phrase, good): (Phrase, Bool) = switch answer {
        case "paid": (.paid, true)
        case "waits": (.still, false)
        case "back": (.notSent, false)
        case "unclear": (.aboutUnclear, false)
        case "unknown": (.unknown, false)
        default: (.sent, true)
        }
        say(phrase.text, good: good)
    }

    func mine(_ threads: Int) async {
        await attempt("mine fast \(threads)")
        await refresh()
    }

    /// Die Datei entsteht erst, wenn die Wörter geprüft sind.
    func create(words: String, password: String) async {
        guard await attempt("create \(hex(password)) \(words)") != nil else { return }
        await open()
        if stage == .wallet { say(Phrase.ready.text) }
    }

    /// Lädt, prüft und tauscht die App aus. Danach muss sie neu starten.
    func update() async -> Bool {
        isUpdating = true
        let done = await attempt("update") != nil
        (isUpdating, updateFailed) = (done, !done)
        return done
    }

    func shutDown() {
        polling?.cancel()
        core.close()
    }

    /// Wann die erste gesperrte Belohnung frei wird.
    var nextReward: (blocks: Int, amount: UInt64)? {
        let left = view.mined.nextHeight + maturity - 1 - view.height
        return view.mined.nextHeight > 0 && left > 0 ? (left, view.mined.nextAmount) : nil
    }

    func duration(seconds: Int) -> String {
        let minutes = max(1, (seconds + 59) / 60)
        return minutes < 60 ? tr("{} Min.", minutes) : tr("{} Std. {} Min.", minutes / 60, minutes % 60)
    }
}
