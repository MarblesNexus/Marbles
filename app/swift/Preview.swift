import SceneKit
import SwiftUI

/// Zeichnet alle Schirme mit erfundenen Daten in Bilddateien: `Marbles --preview ORDNER`.
/// So lässt sich das Aussehen prüfen, ohne eine echte Wallet zu öffnen. Auf Englisch mit
/// `-AppleLanguages "(en)"` dahinter.
@MainActor
enum Preview {
    /// Standbild statt der 3D-Bühne, die sich nicht mit abfotografieren lässt.
    nonisolated(unsafe) static var marbles: CGImage?

    private final class DemoCore: Core, @unchecked Sendable {
        func call(_ line: String) async throws -> String {
            guard line.hasPrefix("parse-amount "), let units = Double(line.dropFirst(13).replacingOccurrences(of: ",", with: ".")) else { return "" }
            return String(UInt64(units * Double(Money.coin)))
        }
        func close() {}
    }

    static func run(folder: String) {
        Language.start()
        let app = NSApplication.shared
        app.setActivationPolicy(.accessory)
        app.finishLaunching()
        let started = Date()
        marbles = picture()
        print("Murmeln: \(marbles == nil ? "fehlen" : "ok") nach \(Date().timeIntervalSince(started)) s")
        let words = "abandon ability able about above absent absorb abstract absurd abuse access accident account accuse achieve acid acoustic acquire across act action actor actress actual"
        let stages: [(String, Store.Stage, Store.Tab)] = [
            ("welcome", .welcome, .overview), ("password", .password(words: nil), .overview), ("restore", .restore, .overview), ("check", .checkWords(words: words, password: ""), .overview), ("send-full", .wallet, .send),
            ("words", .showWords(words: words, password: ""), .overview),
            ("overview", .wallet, .overview), ("receive", .wallet, .receive), ("send", .wallet, .send), ("mining", .wallet, .mining), ("contacts", .wallet, .contacts),
            ("run-empty", .wallet, .overview), ("run-ready", .wallet, .overview), ("run-moving", .wallet, .overview), ("run-load", .wallet, .overview), ("run-unload", .wallet, .overview), ("run-note", .wallet, .overview), ("run-locked", .wallet, .overview), ("request", .wallet, .receive), ("bill", .wallet, .receive), ("tor", .wallet, .overview),
            ("now", .wallet, .send), ("short", .wallet, .receive), ("offer", .wallet, .overview), ("order", .wallet, .overview), ("lost", .wallet, .overview),
        ]
        for dark in [false, true] {
            let fresh = Snapshot("entry in 134 1 5000000000 0 e info x").entries[0]
            save(About(entry: fresh, tip: 137).background(.background), dark: dark, to: "\(folder)/about-\(dark ? "dunkel" : "hell").png")
            for (name, stage, tab) in stages {
                let store = Store(core: DemoCore())
                (store.view, store.stage, store.tab) = (demo(), stage, tab)
                store.contacts = ["Bäckerei Süd", "Mama", "Oma Erna"].enumerated().map { Contact(name: $1, address: store.view.address + "\($0)") }
                switch name {
                case "short", "receive":
                    store.view.instant = Instant(state: .ready, balance: 950_000_000, room: 1_200_000_000, free: 100_000_000)
                    (store.view.short, store.view.address, store.view.reach, store.wantsShort) = (store.view.address, long, true, name == "short")
                case "offer":
                    store.view.instant.state = .off
                    (store.view.hints, store.view.run.says) = ([], Phrase.runEmpty.text)
                    store.view.run.note = .init(name: "offer", units: 1_000_000_000, text: tr("Für Sofortzahlungen aufladen? Mit {} Marbles in Marble Run bezahlst und empfängst du in Sekunden. Das Aufladen dauert etwa 10 Minuten und kostet weniger als 0,001 Marbles Netzgebühr.", "10,00"))
                case "order":
                    store.view.hints = []
                    store.view.orders = [
                        Order(id: "a", state: .back, text: tr("{} Marbles an {} wurden nicht gesendet. Das Geld gehört weiter dir.", "15,00", "Oma Erna")),
                        Order(id: "b", state: .stuck, text: tr("{} Marbles an {} hängen fest, denn ein Teil des Geldes dafür fehlt gerade in der Blockchain. Sende sie nur hier noch einmal, dann kommen sie sicher nur einmal an.", "15,00", "Oma Erna")),
                        Order(id: "c", state: .unclear, text: tr("Ob {} Marbles an {} ankamen, ist unklar. Frag nach, bevor du noch einmal zahlst.", "15,00", "Oma Erna")),
                    ]
                case "lost":
                    store.view.hints = []
                    let extra = Snapshot("wait out 1500000000 500000 lock-a info \(tr("noch unterwegs ✓ · Spätestens in {} Tagen ist das Geld zurück", 6))\nentry out 134 \(Int(Date().timeIntervalSince1970) - 400) 200000000 100000 lost-a warn \(tr("ungeklärt, frag den Empfänger"))")
                    store.view.entries.insert(contentsOf: extra.entries, at: 0)
                case "send", "request", "bill": store.view.instant = Instant(state: .ready, balance: 950_000_000, room: 1_200_000_000, free: 100_000_000)
                case let run where run.hasPrefix("run-"):
                    let state: Instant.State = ["run-empty": .off, "run-locked": .locked, "run-moving": .opening][run] ?? .ready
                    store.view.instant = Instant(state: state, balance: state == .ready ? 950_000_000 : 0, room: 0, free: 100_000_000)
                    store.view.hints = []
                    store.view.run = Run(vault: 23_280_000_000, inside: state == .ready ? 950_000_000 : 0, most: 1_550_000_000, says: (state == .ready ? Phrase.runReady : state == .locked ? .instantLocked : state == .opening ? .runComing : .runEmpty).text)
                    store.view.available = store.view.run.vault
                    store.view.run.goal = [store.view.run.vault, store.view.run.inside]
                    if run == "run-moving" {
                        (store.view.run.moving, store.view.run.part, store.view.run.goal[1]) = (950_000_000, 0.6, 950_000_000)
                        store.view.run.clock = [tr("Jetzt schon frei: {} Marbles im Tresor und {} in Marble Run.", "232,80", "0,00"), tr("Der Rest folgt in etwa {} Minuten.", 4)]
                        store.view.run.next = tr("Danach werden {} Marbles aufgeladen.", "5,00")
                    }
                    if run == "run-load" { store.shift = .init(isDown: false, units: 1_000_000_000) }
                    if run == "run-unload" { store.shift = .init(isDown: true, units: 950_000_000) }
                    if run == "run-note" { store.view.run.note = .init(name: "manual", units: 950_000_000, text: tr("Neu: Du bestimmst, was in Marble Run liegt. Deine {} Marbles bleiben dort. Von selbst nachgeladen wird nicht mehr.", "9,50")) }
                case "tor": store.view.hints = [Hint(name: "tor", remark: Remark(["warn", tr("Deine Internetadresse lässt sich gerade nicht verbergen, denn Tor antwortet nicht. Zahlungen warten deshalb. Darf Marbles sie direkt senden? Dann ist deine Internetadresse für die Gegenseite sichtbar.")]))]
                default: break
                }
                if name == "send-full" { store.recipient = "tmarble101\(String(repeating: "3fa94c07", count: 8))a1b2c3d5" }
                if name == "bill" { store.bill = Bill(code: "marbles-pay-" + String(repeating: "3fa94c07", count: 35), units: 350_000_000) }
                let view = RootView(store: store).frame(width: 940, height: 660).background(.background)
                let path = "\(folder)/\(name)-\(dark ? "dunkel" : "hell").png"
                if name == "now", let to = Target(address: long, answer: "address 80000000 40000 tag:aa vault:chain:40000 again") {
                    store.view.instant.free = 100_000_000
                    save(PasswordSheet(store: store, to: to, name: "Oma Erna", more: "") { _ in }.background(.background), dark: dark, to: path)
                } else {
                    // Das Feld zum Aufladen geht danach auch zu, wie nach jedem Auftrag. Daran stürzte die App bis 0.8.3 ab.
                    save(view, dark: dark, to: path) { store.shift = nil }
                }
            }
        }
    }

    /// Eine Adresse, an der Geld sofort ankommt.
    private static let long = "tmarble101" + String(repeating: "3fa94c07", count: 21)

    private static func demo() -> Snapshot {
        let now = Int(Date().timeIntervalSince1970)
        var text = "chain 137 \(now - 20) 240\nbalance 24230000000 59604644700 0\nrun 24230000000 0 0 up 0 0 0 - 0\nreceive tmarble101\(String(repeating: "3fa94c07", count: 8))a1b2c3d4\npeers 3\ntor on\nmining 2 1390\nhint info update \(tr("Version {} ist da. Deine Wallet bleibt beim Aktualisieren erhalten.", "0.5.0"))\nhint warn low \(tr("Der Adressvorrat wird knapp."))\nhint info pending \(tr("2,50 Marbles sind kurz gebunden und mit dem nächsten Block wieder verfügbar."))\nwait out 250000000 4100 w1 info \(tr("unterwegs ✓"))"
        for i in 0..<60 {
            let (h, time) = (137 - i, now - 60 * i - 20)
            let state = i < 10 ? "info " + tr("fast fertig ✓ · Zwei Haken in etwa {} Min.", (10 - i) * 4) : "good " + tr("gehört dir ✓✓")
            let line = switch i {
            case 7: "\nentry out \(h) \(time) 1550000000 4100 e\(i) \(state)"
            case 19: "\nentry in \(h) \(time) 4200000000 0 e\(i) \(state)"
            case 0: "\nmined 58 34570693926 137 596046447 78 596046447 3840\nentry mined \(h) \(time) 34570693926 0 mined-58-1 info \(tr("noch nicht alles frei · Alles frei in etwa {} Std. {} Min.", 2, 3))\nmove mined \(h) \(time) 596046447 0 -"
            default: "\nmove mined \(h) \(time) 596046447 0 -"
            }
            text += line
        }
        return Snapshot(text)
    }

    private static func picture() -> CGImage? {
        let marbles = MarbleScene()
        let renderer = SCNRenderer(device: MTLCreateSystemDefaultDevice(), options: nil)
        renderer.scene = marbles.scene
        renderer.pointOfView = marbles.camera
        renderer.delegate = marbles
        marbles.fit(aspect: 4)
        marbles.set(mining: true)
        let size = CGSize(width: 1400, height: 350)
        // Erst ein eigener Block, dann ein fremder. Danach schwebt schon die nächste Murmel.
        var last: NSImage?
        for frame in 0..<420 {
            if frame == 120 || frame == 240 { marbles.block(own: frame == 120) }
            let time = Double(frame) / 60
            if frame % 20 == 0 || frame > 410 {
                last = renderer.snapshot(atTime: time, with: size, antialiasingMode: .multisampling4X)
            } else {
                renderer.update(atTime: time)
            }
        }
        return last?.cgImage(forProposedRect: nil, context: nil, hints: nil)
    }

    private static func save(_ view: some View, dark: Bool, to path: String, then: () -> Void = {}) {
        let host = NSHostingView(rootView: view)
        host.frame = CGRect(x: 0, y: 0, width: 940, height: 660)
        let window = NSWindow(contentRect: host.frame, styleMask: [.borderless], backing: .buffered, defer: false)
        window.isReleasedWhenClosed = false
        window.appearance = NSAppearance(named: dark ? .darkAqua : .aqua)
        window.contentView = host
        host.layoutSubtreeIfNeeded()
        RunLoop.main.run(until: Date().addingTimeInterval(0.4))
        guard let image = host.bitmapImageRepForCachingDisplay(in: host.bounds) else { return print("kein Bild für \(path)") }
        host.cacheDisplay(in: host.bounds, to: image)
        do {
            try image.representation(using: .png, properties: [:])?.write(to: URL(fileURLWithPath: path))
        } catch {
            print(error)
        }
        then()
        host.layoutSubtreeIfNeeded()
        RunLoop.main.run(until: Date().addingTimeInterval(0.1))
        window.close()
    }
}
