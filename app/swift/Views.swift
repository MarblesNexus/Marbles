import Charts
import CoreImage.CIFilterBuiltins
import SwiftUI

struct RootView: View {
    @Bindable var store: Store

    var body: some View {
        ZStack(alignment: .bottom) {
            switch store.stage {
            case .wallet: WalletView(store: store)
            case .loading:
                VStack(spacing: 18) {
                    Logo().frame(width: 96)
                    ProgressView().controlSize(.small)
                    Text(tr("Kette wird geladen …")).foregroundStyle(.secondary)
                }
                .frame(maxWidth: .infinity, maxHeight: .infinity)
            case .failed(let why):
                VStack(spacing: 14) {
                    Logo().frame(width: 96)
                    Text(tr("Das hat nicht geklappt")).font(.title2.bold())
                    Text(why).foregroundStyle(.secondary).multilineTextAlignment(.center).textSelection(.enabled)
                    Button(tr("Noch einmal versuchen")) { Task { await store.start() } }.buttonStyle(MainButton())
                }
                .frame(maxWidth: 420, maxHeight: .infinity)
                .frame(maxWidth: .infinity)
            default: SetupView(store: store)
            }
            if let note = store.note {
                Label(note.text, systemImage: note.good ? "checkmark.circle.fill" : "exclamationmark.triangle.fill")
                    .foregroundStyle(.primary, note.good ? Color.green : Color.orange)
                    .padding(.horizontal, 16).padding(.vertical, 10)
                    .background(.regularMaterial, in: Capsule())
                    .shadow(color: .black.opacity(0.15), radius: 10, y: 4)
                    .padding(20)
                    .transition(.move(edge: .bottom).combined(with: .opacity))
            }
        }
        .animation(.spring(duration: 0.35), value: store.note)
        .tint(Theme.blue)
        .inLanguage(store.language)
    }
}

/// Umschalter mit dem Namen der anderen Sprache.
struct LanguageButton: View {
    let store: Store
    var body: some View {
        Button(store.language.next.name) { store.language = store.language.next }.buttonStyle(.link).font(.caption)
    }
}

struct MainButton: ButtonStyle {
    @Environment(\.isEnabled) private var isEnabled
    var wide = false
    func makeBody(configuration: Configuration) -> some View {
        configuration.label
            .font(.body.weight(.semibold))
            .foregroundStyle(.white)
            .padding(.horizontal, 22).padding(.vertical, 10)
            .frame(maxWidth: wide ? .infinity : nil)
            .background(Theme.gradient, in: RoundedRectangle(cornerRadius: 10))
            .opacity(isEnabled ? (configuration.isPressed ? 0.8 : 1) : 0.4)
            .contentShape(Rectangle())
    }
}

/// Eingabefeld, überall gleich: Der Text steht immer in der Mitte, das Feld wächst mit ihm.
/// Den Hinweis zeichnet es selbst, macOS macht ihn sonst so dunkel wie eine Eingabe.
private struct Field: ViewModifier {
    let hint: String?
    let width: CGFloat?
    @FocusState private var isFocused: Bool

    func body(content: Content) -> some View {
        let shape = RoundedRectangle(cornerRadius: 10)
        content.textFieldStyle(.plain).focused($isFocused)
            .overlay(alignment: .leading) {
                if let hint { Text(hint).foregroundStyle(.secondary).allowsHitTesting(false).accessibilityHidden(true) }
            }
            .padding(.horizontal, 12).padding(.vertical, 9)
            .frame(minHeight: 40).frame(width: width)
            .background(Color(nsColor: .textBackgroundColor), in: shape)
            .overlay(shape.strokeBorder(isFocused ? AnyShapeStyle(Theme.blue) : AnyShapeStyle(.separator), lineWidth: isFocused ? 1.5 : 1))
            .contentShape(shape).onTapGesture { isFocused = true }
    }
}

extension View {
    /// `hint` steht im Feld, solange `text` leer ist.
    func field(_ hint: String = "", text: String = "", width: CGFloat? = nil) -> some View {
        modifier(Field(hint: text.isEmpty && !hint.isEmpty ? hint : nil, width: width))
    }

    /// Schrift für eine Adresse im Eingabefeld: So passt sie in eine Zeile.
    func code(_ text: String) -> some View { font(text.isEmpty ? .body : .system(.callout, design: .monospaced)) }
}

struct Card<Content: View>: View {
    @ViewBuilder let content: Content
    var body: some View {
        content
            .padding(20)
            .frame(maxWidth: .infinity, alignment: .leading)
            .background(.background.secondary, in: RoundedRectangle(cornerRadius: 16))
            .overlay(RoundedRectangle(cornerRadius: 16).strokeBorder(.separator.opacity(0.5)))
    }
}

// MARK: - Wallet

struct WalletView: View {
    @Bindable var store: Store

    var body: some View {
        HStack(spacing: 0) {
            sidebar.frame(width: 190)
            Divider()
            Group {
                switch store.tab {
                case .overview: Overview(store: store)
                case .receive: Receive(store: store)
                case .send: Send(store: store)
                case .contacts: Contacts(store: store)
                case .mining: Mining(store: store)
                }
            }
            .frame(maxWidth: .infinity, maxHeight: .infinity, alignment: .top)
        }
        .ignoresSafeArea(edges: .top)
        .sheet(item: $store.asking) { PasswordSheet(store: store, title: $0.title, text: $0.text, action: $0.action, line: $0.line) { _ in store.shift = nil } }
    }

    private var sidebar: some View {
        VStack(alignment: .leading, spacing: 4) {
            HStack(spacing: 10) {
                Logo().frame(width: 30)
                Text("Marbles").font(.title3.bold())
            }
            .padding(.top, 48).padding(.bottom, 20).padding(.leading, 10)
            ForEach(Store.Tab.allCases) { tab in
                Button { store.tab = tab } label: {
                    HStack {
                        Image(systemName: tab.icon).frame(width: 20)
                        Text(tab.title)
                        Spacer()
                        if tab == .mining, store.view.threads > 0 {
                            Circle().fill(.green).frame(width: 7).accessibilityLabel(tr("läuft"))
                        }
                    }
                    .padding(.horizontal, 10).padding(.vertical, 8)
                    .foregroundStyle(store.tab == tab ? AnyShapeStyle(Color.white) : AnyShapeStyle(.primary))
                    .background {
                        if store.tab == tab { RoundedRectangle(cornerRadius: 9).fill(Theme.gradient) }
                    }
                    .contentShape(Rectangle())
                }
                .buttonStyle(.plain)
                .accessibilityAddTraits(store.tab == tab ? .isSelected : [])
            }
            Spacer()
            network.padding(10)
            LanguageButton(store: store).padding(.leading, 25).padding(.bottom, 6)
        }
        .padding(12)
        .background(.background.secondary)
    }

    private var network: some View {
        let v = store.view
        return HStack(alignment: .firstTextBaseline, spacing: 7) {
            Circle().fill(v.peers > 0 ? Color.green : .orange).frame(width: 8)
            VStack(alignment: .leading, spacing: 2) {
                Text(v.peers == 0 ? tr("Suche das Netz …") : v.peers == 1 ? tr("Mit 1 Node verbunden") : tr("Mit {} Nodes verbunden", v.peers))
                Text(tr("Block {} · {}", v.height, tr(store.network))).foregroundStyle(.secondary)
            }
        }
        .font(.caption)
    }
}

private struct Page<Content: View>: View {
    let title: String
    @ViewBuilder let content: Content
    var body: some View {
        ScrollView {
            VStack(alignment: .leading, spacing: 18) {
                Text(title).font(.largeTitle.bold()).padding(.top, 34)
                content
            }
            .padding(.horizontal, 28).padding(.bottom, 28)
            .frame(maxWidth: 820, alignment: .leading)
            .frame(maxWidth: .infinity)
        }
    }
}

private struct Warnings: View {
    let store: Store
    @State private var refill = false
    var body: some View {
        if store.isAlone {
            HStack {
                line(tr("Keine Verbindung. Hat dich macOS nach dem lokalen Netzwerk gefragt, wähle „Erlauben“. Sonst schalte Marbles dort ein."), .orange)
                Button(tr("Einstellungen")) {
                    if let url = URL(string: "x-apple.systempreferences:com.apple.preference.security?Privacy_LocalNetwork") { NSWorkspace.shared.open(url) }
                }
                .controlSize(.large)
            }
        }
        // Für frisch Gemintes gibt es einen Balken, siehe `coming`.
        ForEach(store.view.hints.filter { $0.name != "maturing" }) { hint in
            HStack {
                switch hint.remark.level {
                case .bad: line(hint.remark.text, .red)
                case .warn: line(hint.remark.text, .orange)
                case .info, .good: Text(hint.remark.text).foregroundStyle(.secondary).fixedSize(horizontal: false, vertical: true)
                }
                if hint.name == "update" {
                    if store.isUpdating {
                        ProgressView().controlSize(.small)
                        Text(Phrase.updating.text).foregroundStyle(.secondary)
                    } else {
                        Button(tr("Jetzt aktualisieren")) { Task { if await store.update() { restart() } } }.controlSize(.large)
                        if store.updateFailed {
                            Button(tr("Herunterladen")) { NSWorkspace.shared.open(site) }.controlSize(.large)
                        }
                    }
                }
                if hint.name == "tor" { Button(tr("Direkt senden")) { Task { await store.sendOpenly() } }.controlSize(.large) }
                if hint.name == "low" { Button(tr("Auffüllen")) { refill = true }.controlSize(.large) }
            }
        }
        .sheet(isPresented: $refill) {
            PasswordSheet(store: store, title: tr("Adressvorrat auffüllen"), text: Phrase.refill.text,
                          action: tr("Auffüllen"), line: "wallet-refill") { _ in store.say(Phrase.refilled.text) }
        }
    }
    private func line(_ text: String, _ color: Color) -> some View {
        Label(text, systemImage: "exclamationmark.triangle.fill")
            .foregroundStyle(.primary, color)
            .padding(12).frame(maxWidth: .infinity, alignment: .leading)
            .background(color.opacity(0.12), in: RoundedRectangle(cornerRadius: 10))
    }
}

struct Overview: View {
    let store: Store
    @State private var speedUp: Entry?

    var body: some View {
        let v = store.view
        Page(title: tr("Übersicht")) {
            Warnings(store: store)
            ForEach(v.orders) { OrderCard(store: store, order: $0) }
            if let note = v.run.note { RunNote(store: store, note: note) }
            Card {
                VStack(alignment: .leading, spacing: 18) {
                    HStack(alignment: .top, spacing: 28) {
                        VStack(alignment: .leading, spacing: 6) {
                            Text(tr("Zusammen")).foregroundStyle(.secondary)
                            Text(Money.text(v.run.together, short: true))
                                .font(.system(size: 44, weight: .bold, design: .rounded)).monospacedDigit()
                                .lineLimit(1).minimumScaleFactor(0.5)
                                .foregroundStyle(Theme.gradient).textSelection(.enabled)
                                .help(Money.text(v.run.together) + " Marbles")
                            Text("Marbles").font(.headline)
                            HStack {
                                Button(tr("Senden")) { store.tab = .send }.buttonStyle(MainButton()).disabled(v.spendable == 0)
                                Button(tr("Empfangen")) { store.tab = .receive }.controlSize(.large)
                            }
                            .fixedSize()
                            .padding(.top, 10)
                        }
                        .fixedSize(horizontal: true, vertical: false)
                        if v.history.count > 2 { Curve(points: v.history).frame(height: 170) } else { Spacer(minLength: 0) }
                    }
                    if v.instant.state != .none { Sides(store: store) }
                }
            }
            if v.maturing > 0 { Card { coming } }
            Text(tr("Letzte Zahlungen")).font(.title3.bold()).padding(.top, 4)
            if v.entries.isEmpty {
                Text(tr("Noch leer. Lass dir Marbles schicken oder starte dein eigenes Mining.")).foregroundStyle(.secondary)
            } else {
                LazyVStack(spacing: 0) {
                    ForEach(v.entries.prefix(200)) { e in
                        Row(entry: e, tip: v.height) { speedUp = e }
                        Divider().opacity(0.5)
                    }
                }
            }
        }
        .sheet(item: $speedUp) { e in
            PasswordSheet(store: store, title: tr("Zahlung beschleunigen"),
                          text: Phrase.speedUp.text, action: tr("Beschleunigen"),
                          line: "speedup \(e.txid)") { _ in store.say(Phrase.spedUp.text) }
        }
    }

    @ViewBuilder private var coming: some View {
        let v = store.view
        VStack(alignment: .leading, spacing: 10) {
            if v.maturing > 0 {
                HStack(alignment: .firstTextBaseline) {
                    Text(tr("+ {} Marbles gemint", Money.text(v.maturing, short: true))).font(.headline)
                    Spacer()
                    if let next = store.nextReward {
                        let blocks = next.blocks == 1 ? tr("1 Block") : tr("{} Blöcken", next.blocks)
                        Text(tr("die ersten {} in {}", Money.text(next.amount, short: true), v.mined.wait > 0 ? tr("etwa {}", store.duration(seconds: v.mined.wait)) : blocks))
                            .foregroundStyle(.secondary)
                    }
                }
                if let next = store.nextReward {
                    GeometryReader { g in
                        Capsule().fill(.quaternary)
                        Capsule().fill(Theme.gradient)
                            .frame(width: max(6, g.size.width * Double(store.maturity - next.blocks) / Double(max(1, store.maturity))))
                    }
                    .frame(height: 6)
                    Text(tr("Jede Belohnung wird nach {} Blöcken frei, auch wenn dein Mining aus ist.", store.maturity)).font(.caption).foregroundStyle(.secondary)
                }
            }
        }
    }
}

/// Tresor, Marble Run und dazwischen die Murmel. Groß steht vom Klick an der Endstand, was dafür noch läuft, steht hinter der Uhr.
private struct Sides: View {
    @Bindable var store: Store
    @State private var showsClock = false

    var body: some View {
        let run = store.view.run
        let isLocked = store.view.instant.state == .locked
        VStack(alignment: .leading, spacing: 10) {
            HStack(spacing: 0) {
                pot(tr("Tresor"), Money.text(run.goal[0], short: true), Phrase.vault.text)
                VStack(spacing: 10) {
                    Track(run: run).frame(width: 130, height: 24)
                    if !run.clock.isEmpty { clock }
                }
                .padding(.horizontal, 10)
                pot("Marble Run", isLocked ? "–" : Money.text(run.goal[1], short: true), run.says)
            }
            .fixedSize(horizontal: false, vertical: true)
            if showsClock { ForEach(run.clock, id: \.self) { Text($0).fixedSize(horizontal: false, vertical: true) } }
            if let next = run.next {
                HStack {
                    Text(next).foregroundStyle(.secondary)
                    Button(tr("Zurücknehmen")) { Task { await store.undo() } }.buttonStyle(.link)
                }
            }
            // Läuft noch etwas, kommt der nächste Auftrag danach.
            HStack {
                if isLocked {
                    Button(tr("Entsperren")) { store.asking = .unlock }.buttonStyle(MainButton())
                } else {
                    Button(tr("Aufladen")) { store.shift = .init(isDown: false, units: min(run.most, 10 * Money.coin), isAuto: run.isAuto) }
                        .buttonStyle(MainButton()).disabled(run.next != nil || run.most < Money.coin)
                    Button(tr("Auszahlen")) { store.shift = .init(isDown: true, units: run.goal[1]) }
                        .controlSize(.large).disabled(run.next != nil || run.goal[1] == 0)
                }
            }
            .fixedSize()
            // Geht das Feld zu, liest SwiftUI es noch einmal. `Binding($store.shift)` beendete dabei die App.
            if let shift = store.shift, run.next == nil {
                ShiftPanel(store: store, shift: Binding(get: { store.shift ?? shift }, set: { if store.shift != nil { store.shift = $0 } }))
            }
        }
    }

    /// Solange im Hintergrund noch etwas läuft. Ein Klick sagt, was jetzt schon frei ist.
    private var clock: some View {
        Button { showsClock.toggle() } label: { Image(systemName: showsClock ? "clock.fill" : "clock") }
            .buttonStyle(.borderless)
            .help(Phrase.runClock.text)
            .accessibilityLabel(Phrase.runClock.text)
    }

    private func pot(_ title: String, _ amount: String, _ says: String) -> some View {
        VStack(alignment: .leading, spacing: 4) {
            Text(title).font(.headline)
            Text(amount).font(.system(size: 24, weight: .bold, design: .rounded)).monospacedDigit().lineLimit(1).minimumScaleFactor(0.5)
            Text(says).font(.callout).foregroundStyle(.secondary).fixedSize(horizontal: false, vertical: true)
        }
        .padding(12).frame(maxWidth: .infinity, maxHeight: .infinity, alignment: .topLeading)
        .background(.background, in: RoundedRectangle(cornerRadius: 12))
        .overlay(RoundedRectangle(cornerRadius: 12).strokeBorder(.separator))
    }
}

/// Eine dünne Linie. Ist etwas unterwegs, liegt die Murmel so weit auf ihr, wie der Weg wirklich geschafft ist.
private struct Track: View {
    let run: Run
    @State private var at: Double?

    var body: some View {
        let size = 24.0
        GeometryReader { g in
            let way = g.size.width - size
            Rectangle().fill(.quaternary).frame(height: 2).offset(y: size)
            if run.moving > 0 {
                let x = way * (at ?? (run.isDown ? 1 : 0))
                Logo().frame(width: size, height: size).rotationEffect(.radians(x / (size / 2))).offset(x: x)
            }
        }
        .onAppear(perform: roll)
        .onChange(of: run) { old, new in
            if old.isDown != new.isDown || new.moving == 0 { at = nil }
            roll()
        }
        .accessibilityHidden(true)
    }

    private func roll() {
        guard run.moving > 0 else { return }
        if at == nil { at = run.isDown ? 1 : 0 }
        withAnimation(.easeInOut(duration: 1.5)) { at = run.isDown ? 1 - run.part : run.part }
    }
}

/// Wie viel, wie lange, was es kostet. Danach fragt das übliche Fenster nach dem Passwort.
private struct ShiftPanel: View {
    let store: Store
    @Binding var shift: Store.Shift
    /// Der getippte Betrag, gelesen vom Kern. `nil`: nicht lesbar.
    @State private var units: UInt64?

    var body: some View {
        let run = store.view.run
        let most = shift.isDown ? run.goal[1] : run.most
        let fits = units.map { $0 > 0 && $0 <= most && (shift.isDown || $0 >= Money.coin) } ?? false
        let about = about(units, most, fits)
        VStack(alignment: .leading, spacing: 10) {
            Divider()
            Text(shift.isDown ? tr("In den Tresor auszahlen") : tr("Marble Run aufladen")).font(.headline)
            HStack {
                TextField(tr("Betrag"), text: $shift.amount, prompt: Text(verbatim: "")).field(tr("Betrag"), text: shift.amount, width: 130).font(.title3.monospacedDigit())
                Text("Marbles")
                ForEach([5, 10, 20].filter { UInt64($0) * Money.coin < most }, id: \.self) { n in
                    Button("\(n)") { shift.amount = Money.text(UInt64(n) * Money.coin) }
                }
                Button(shift.isDown ? tr("Alles") : tr("So viel wie geht")) { shift.amount = Money.text(most) }
            }
            Text(about).foregroundStyle(.secondary).fixedSize(horizontal: false, vertical: true)
            if !shift.isDown { Toggle(Phrase.loadAuto.text, isOn: $shift.isAuto) }
            HStack {
                Button(shift.isDown ? tr("Auszahlen") : tr("Aufladen")) { ask(units ?? 0, most, about) }.buttonStyle(MainButton()).disabled(!fits)
                if !shift.isDown, shift.isAuto != run.isAuto, [.ready, .offline].contains(store.view.instant.state) {
                    Button(tr("Nur das Nachladen ändern")) { Task { await store.reload(shift.isAuto) } }.controlSize(.large)
                }
                Button(tr("Abbrechen")) { store.shift = nil }.controlSize(.large)
            }
            .fixedSize()
        }
        .task(id: shift.amount) { units = (try? await store.core.call("parse-amount \(shift.amount)")).flatMap(UInt64.init) }
    }

    private func about(_ units: UInt64?, _ most: UInt64, _ fits: Bool) -> String {
        if !fits { return tr("Hier gehen bis zu {} Marbles.", Money.text(most)) }
        if !shift.isDown { return Phrase.load.text }
        if store.view.instant.state == .offline { return Phrase.unloadAlone.text }
        return units == most ? Phrase.unload.text : Phrase.unloadPart.text
    }

    private func ask(_ units: UInt64, _ most: UInt64, _ about: String) {
        store.asking = if shift.isDown {
            Ask(title: tr("{} Marbles in den Tresor?", Money.text(units)), text: about, action: tr("Auszahlen"),
                line: "instant-unload \(units == most ? "all" : Money.plain(units))")
        } else {
            Ask(title: tr("{} Marbles aufladen?", Money.text(units)), text: about, action: tr("Aufladen"),
                line: "instant-load \(Money.plain(units)) \(shift.isAuto ? "on" : "off")")
        }
    }
}

/// Eine Zahlung an eine Adresse, die nicht einfach ankam. Was daraus wird, entscheidet der Nutzer.
private struct OrderCard: View {
    let store: Store
    let order: Order
    /// Was das Senden kostet. Steht es fest, geht das Fenster auf.
    @State private var fee: UInt64?

    var body: some View {
        Card {
            VStack(alignment: .leading, spacing: 10) {
                Text(order.text).fixedSize(horizontal: false, vertical: true)
                HStack {
                    if order.state != .unclear { Button(tr("Aus dem Tresor senden")) { Task { fee = await store.attempt("order-fee \(order.id)").flatMap(UInt64.init) } } }
                    if order.state != .stuck {
                        Button(order.state == .back ? tr("Verwerfen") : tr("Verstanden")) { Task { await store.drop(order) } }
                    }
                }
                .controlSize(.large).fixedSize()
            }
        }
        .sheet(isPresented: Binding(get: { fee != nil }, set: { if !$0 { fee = nil } })) {
            PasswordSheet(store: store, title: tr("Aus dem Tresor senden"), text: order.text + "\n\n" + Phrase.resend.text(Money.text(fee ?? 0)), action: tr("Jetzt senden"),
                          line: "order-send \(order.id)", most: fee ?? 0) { store.sent($0) }
        }
    }
}

/// Ein Hinweis zu Marble Run: aufladen, zu viel, nicht erreichbar oder gescheitert.
private struct RunNote: View {
    let store: Store
    let note: Run.Note

    var body: some View {
        Card {
            VStack(alignment: .leading, spacing: 10) {
                Text(note.text).fixedSize(horizontal: false, vertical: true)
                HStack {
                    if note.units > 0 {
                        Button(note.name == "offer" ? tr("Aufladen") : tr("In den Tresor holen")) { store.shift = .init(isDown: note.name != "offer", units: note.units) }
                    }
                    Button(done) { Task { await store.noted() } }
                }
                .controlSize(.large).fixedSize()
            }
        }
    }

    private var done: String {
        switch note.name {
        case "much": tr("So lassen")
        case "away": tr("Noch warten")
        case "offer": tr("Nicht jetzt")
        default: tr("Verstanden")
        }
    }
}

/// Verlauf des Guthabens. Zwischen zwei Zahlungen ändert sich nichts, daher Stufen.
struct Curve: View {
    let points: [(time: Date, total: UInt64)]
    @State private var picked: Date?

    var body: some View {
        let now = max(Date(), points.last!.time)
        let all = (points + [(now, points.last!.total)]).enumerated().map { (id: $0.offset, time: $0.element.time, value: Double($0.element.total) / Double(Money.coin)) }
        VStack(alignment: .leading, spacing: 4) {
            HStack(spacing: 6) {
                Text(tr("Gesamt")).foregroundStyle(.secondary)
                Text(Money.text(points.last!.total, short: true)).fontWeight(.semibold).monospacedDigit()
            }
            .font(.callout)
            Chart {
                ForEach(all, id: \.id) { p in
                    AreaMark(x: .value(tr("Zeit"), p.time), yStart: .value(tr("Anfang"), 0), yEnd: .value("Marbles", p.value))
                        .interpolationMethod(.stepEnd)
                        .foregroundStyle(LinearGradient(colors: [Theme.blue.opacity(0.22), Theme.blue.opacity(0.02)], startPoint: .top, endPoint: .bottom))
                    LineMark(x: .value(tr("Zeit"), p.time), y: .value("Marbles", p.value))
                        .interpolationMethod(.stepEnd)
                        .lineStyle(StrokeStyle(lineWidth: 2, lineCap: .round, lineJoin: .round))
                        .foregroundStyle(Theme.blue)
                }
                if let picked, let at = points.last(where: { $0.time <= picked }) {
                    RuleMark(x: .value(tr("Zeit"), picked)).foregroundStyle(.secondary.opacity(0.5))
                        .annotation(position: .top, overflowResolution: .init(x: .fit(to: .chart), y: .fit(to: .chart))) {
                            VStack(alignment: .leading) {
                                Text(Money.text(at.total, short: true)).fontWeight(.semibold)
                                Text(picked, format: .dateTime.day().month().hour().minute()).foregroundStyle(.secondary)
                            }
                            .font(.caption).padding(6).background(.regularMaterial, in: RoundedRectangle(cornerRadius: 6))
                        }
                }
            }
            .chartXSelection(value: $picked)
            .chartXScale(domain: points[0].time...max(now, points[0].time.addingTimeInterval(1)))
            .chartXAxis { AxisMarks(values: .automatic(desiredCount: 3)) { _ in AxisValueLabel() } }
            .chartYAxis { AxisMarks(values: .automatic(desiredCount: 3)) { _ in AxisGridLine().foregroundStyle(.secondary.opacity(0.18)); AxisValueLabel(format: Language.current.numbers) } }
            .accessibilityLabel(tr("Verlauf deines Guthabens"))
        }
        .frame(maxWidth: .infinity)
    }
}

private struct Row: View {
    let entry: Entry
    let tip: Int
    let speedUp: () -> Void
    @State private var isOpen = false

    var body: some View {
        let (icon, name, color, sign): (String, String, Color, String) = switch entry.kind {
        case .mined: ("hammer.fill", entry.minedName, Theme.violet, "+")
        case .received: ("arrow.down", entry.height == nil ? tr("Kommt gerade an") : tr("Erhalten"), .green, "+")
        case .sent: ("arrow.up", entry.height == nil ? tr("Wird gesendet") : tr("Gesendet"), .orange, "−")
        case .own: ("arrow.triangle.2.circlepath", tr("An dich selbst"), .secondary, "")
        }
        HStack(spacing: 12) {
            Image(systemName: icon).font(.callout.bold()).foregroundStyle(color)
                .frame(width: 32, height: 32).background(color.opacity(0.14), in: Circle())
            VStack(alignment: .leading, spacing: 2) {
                Text(name).fontWeight(.medium)
                if let time = entry.time {
                    (Text(time, format: .relative(presentation: .named)) + Text(entry.isQuick ? " · Marble Run" : "")).font(.caption).foregroundStyle(.secondary)
                } else {
                    Text(entry.waitsFor).font(.caption).foregroundStyle(.secondary)
                }
            }
            Spacer()
            if entry.canSpeedUp { Button(tr("Beschleunigen"), action: speedUp).controlSize(.small) }
            VStack(alignment: .trailing, spacing: 2) {
                Text(sign + Money.text(entry.amount, short: true)).fontWeight(.semibold).monospacedDigit().help(Money.text(entry.amount) + " Marbles")
                HStack(spacing: 4) {
                    entry.state.line
                    if entry.state.level != .good { Image(systemName: "info.circle").accessibilityHidden(true) }
                }
                .font(.caption).foregroundStyle(entry.state.level == .good || entry.state.level == .info ? Color.secondary : .orange)
            }
        }
        .padding(.vertical, 9)
        .contentShape(Rectangle())
        .onTapGesture { isOpen = true }
        .accessibilityAddTraits(.isButton).accessibilityAction { isOpen = true }
        .popover(isPresented: $isOpen, arrowEdge: .trailing) { About(entry: entry, tip: tip) }
    }
}

private extension Remark {
    /// Ein Haken ist grau, zwei sind violett. Die Worte davor bleiben ruhig.
    var line: Text {
        let (words, checks, _) = parts
        if checks.isEmpty { return Text(words) }
        let mark = Text(verbatim: checks).bold()
        return Text(words + " ") + (level == .good ? mark.foregroundStyle(Theme.violet) : mark)
    }
}

/// Erklärt eine Zahlung, wenn man sie antippt.
struct About: View {
    let entry: Entry
    let tip: Int

    var body: some View {
        VStack(alignment: .leading, spacing: 8) {
            Text(Money.text(entry.amount) + " Marbles").font(.headline).monospacedDigit()
            Text(entry.about.text).fixedSize(horizontal: false, vertical: true)
            if !entry.state.parts.more.isEmpty { Text(entry.state.parts.more) }
            if let depth = entry.depth(tip) { Text(depth).font(.caption).foregroundStyle(.secondary) }
        }
        .padding(16).frame(width: 300, alignment: .leading)
    }
}

struct Receive: View {
    let store: Store
    @State private var amount = ""

    var body: some View {
        let bill = store.bill
        let short = bill == nil ? store.view.short : nil
        let isNow = short != nil && !store.wantsShort
        let code = bill?.code ?? (isNow ? nil : short) ?? store.view.address
        let about = bill != nil ? Phrase.bill.text : isNow ? Phrase.receiveNow.text(Money.text(store.view.instant.room, short: true)) : (short == nil ? Phrase.receive : .receiveShort).text
        Page(title: tr("Empfangen")) {
            Text(about).foregroundStyle(.secondary).fixedSize(horizontal: false, vertical: true)
            Card {
                VStack(spacing: 18) {
                    if let image = Self.qr(code) {
                        Image(decorative: image, scale: 1).interpolation(.none).resizable().scaledToFit()
                            .frame(width: 220, height: 220).padding(14)
                            .background(.white, in: RoundedRectangle(cornerRadius: 14))
                            .accessibilityLabel(tr("QR-Code deiner Adresse"))
                    }
                    if let bill {
                        Text(tr("Rechnung über {} Marbles", Money.text(bill.units))).font(.title3.bold())
                    } else {
                        Text(twoLines(code)).font(.system(.callout, design: .monospaced)).multilineTextAlignment(.center)
                            .textSelection(.enabled).frame(maxWidth: 480)
                    }
                    HStack {
                        Button {
                            NSPasteboard.general.clearContents()
                            NSPasteboard.general.setString(code, forType: .string)
                            store.say(bill == nil ? tr("Adresse kopiert") : tr("Rechnung kopiert"))
                        } label: { Label(bill == nil ? tr("Adresse kopieren") : tr("Rechnung kopieren"), systemImage: "doc.on.doc") }
                            .buttonStyle(MainButton())
                        if bill != nil {
                            Button(tr("Zurück zur Adresse")) { store.bill = nil }.controlSize(.large)
                        } else {
                            Button(tr("Neue Adresse")) {
                                Task {
                                    if await store.attempt("address new") != nil { store.say(tr("Neue Adresse. Die alte gehört weiter dir")) }
                                    await store.refresh()
                                }
                            }
                            .controlSize(.large)
                            if short != nil { Button(isNow ? tr("Kurze Adresse") : tr("Sofort-Adresse")) { store.wantsShort = isNow }.buttonStyle(.link) }
                        }
                    }
                }
                .frame(maxWidth: .infinity)
            }
            if store.view.instant.state != .none, store.view.instant.state != .ready { Text(Phrase.noRoom.text).font(.callout).foregroundStyle(.secondary) }
            if store.view.instant.state == .ready, bill == nil {
                Card {
                    VStack(alignment: .leading, spacing: 8) {
                        if short == nil { Text(Phrase.room.text(Money.text(store.view.instant.room, short: true))).foregroundStyle(.secondary) }
                        Text(tr("Bestimmten Betrag anfordern")).font(.headline)
                        HStack {
                            TextField(tr("0,00"), text: $amount, prompt: Text(verbatim: "")).field(tr("0,00"), text: amount, width: 200).font(.title2.monospacedDigit())
                                .onSubmit(request)
                            Text("Marbles")
                            Button(tr("Rechnung"), action: request).controlSize(.large).disabled(amount.isEmpty)
                        }
                    }
                }
            }
            if bill == nil, let reach = store.view.reach {
                VStack(alignment: .leading, spacing: 4) {
                    Toggle(tr("Geld sofort empfangen"), isOn: Binding(get: { reach }, set: { on in Task { await store.reach(on) } }))
                    Text(Phrase.receiveSwitch.text).font(.callout).foregroundStyle(.secondary).fixedSize(horizontal: false, vertical: true)
                }
            }
            if bill == nil {
                Button(tr("Für deinen Vermittler: 30 Adressen kopieren"), action: copyMany).buttonStyle(.link).font(.callout)
            }
        }
    }

    private func request() {
        Task { if await store.request(amount) { amount = "" } }
    }

    private func copyMany() {
        Task {
            guard let list = await store.attempt("address list") else { return }
            NSPasteboard.general.clearContents()
            NSPasteboard.general.setString(list, forType: .string)
            store.say(tr("30 Adressen kopiert. Füge sie auf deinem Server ein"))
        }
    }

    static func qr(_ text: String) -> CGImage? {
        let filter = CIFilter.qrCodeGenerator()
        filter.message = Data(text.utf8)
        filter.correctionLevel = "M"
        let sharp = filter.outputImage?.samplingNearest().transformed(by: CGAffineTransform(scaleX: 12, y: 12))
        return sharp.flatMap { CIContext().createCGImage($0, from: $0.extent) }
    }
}

struct Send: View {
    @Bindable var store: Store
    @State private var amount = ""
    @State private var isSaving = false
    @State private var name = ""
    @State private var problem: String?
    @State private var target: Target?
    @State private var bill: Bill?

    var body: some View {
        Page(title: tr("Senden")) {
            Card {
                VStack(alignment: .leading, spacing: 16) {
                    VStack(alignment: .leading, spacing: 8) {
                        Text(tr("Empfänger")).font(.headline)
                        if !store.contacts.isEmpty {
                            ScrollView(.horizontal, showsIndicators: false) {
                                HStack {
                                    ForEach(store.contacts) { c in
                                        Button(c.name) { store.recipient = c.address }
                                            .buttonStyle(.plain)
                                            .padding(.horizontal, 14).padding(.vertical, 7)
                                            .foregroundStyle(c.address == clean ? Color.white : .primary)
                                            .background(c.address == clean ? AnyShapeStyle(Theme.gradient) : AnyShapeStyle(.quaternary), in: Capsule())
                                    }
                                }
                            }
                        }
                        TextField(tr("Adresse oder Rechnung"), text: $store.recipient, prompt: Text(verbatim: ""), axis: .vertical).lineLimit(1...4)
                            .code(store.recipient).autocorrectionDisabled().field(tr("Adresse oder Rechnung"), text: store.recipient)
                        if !clean.isEmpty, known == nil, !Bill.fits(clean) {
                            HStack {
                                Toggle(tr("In den Kontakten speichern"), isOn: $isSaving)
                                if isSaving { TextField(tr("Name"), text: $name, prompt: Text(verbatim: "")).field(tr("Name"), text: name, width: 200) }
                            }
                        }
                    }
                    if !Bill.fits(clean) {
                        VStack(alignment: .leading, spacing: 6) {
                            Text(tr("Betrag")).font(.headline)
                            HStack {
                                TextField(tr("0,00"), text: $amount, prompt: Text(verbatim: "")).field(tr("0,00"), text: amount, width: 200).font(.title2.monospacedDigit())
                                    .onSubmit(check)
                                Text("Marbles")
                            }
                            Text(tr("Verfügbar: {}", Money.text(store.view.spendable))).font(.caption).foregroundStyle(.secondary)
                        }
                    }
                    if let problem { Label(problem, systemImage: "exclamationmark.triangle.fill").foregroundStyle(.primary, .orange) }
                    Button(tr("Weiter"), action: check).buttonStyle(MainButton()).disabled(clean.isEmpty || amount.isEmpty && !Bill.fits(clean))
                }
            }
            Text(Phrase.final.text).font(.callout).foregroundStyle(.secondary)
            if let hidden = store.view.hidden {
                VStack(alignment: .leading, spacing: 4) {
                    Toggle(tr("Internetadresse verbergen"), isOn: Binding(get: { hidden }, set: { on in Task { await store.hide(on) } }))
                    Text(Phrase.hidden.text).font(.callout).foregroundStyle(.secondary).fixedSize(horizontal: false, vertical: true)
                }
                .padding(.top, 10)
            }
        }
        .sheet(item: $target) { to in
            let address = to.address
            let save = isSaving && known == nil ? name.trimmingCharacters(in: .whitespaces) : ""
            let name = known?.name ?? tr("diese Adresse")
            let more = (store.view.unpaid.contains(address) ? "\n\n" + Phrase.firstPayment.text : "") + (save.isEmpty ? "" : "\n\n" + tr("Wird als „{}“ in den Kontakten gespeichert.", save))
            PasswordSheet(store: store, to: to, name: name, more: more) { answer in
                (store.recipient, amount, self.name, isSaving) = ("", "", "", false)
                store.tab = .overview
                store.sent(answer)
                if !save.isEmpty { Task { await store.attempt("contact-add \(address) \(save)") } }
            }
        }
        .sheet(item: $bill) { b in
            PasswordSheet(store: store, title: tr("{} Marbles senden?", Money.text(b.units)), text: b.way.text, action: tr("Jetzt senden"),
                          line: "pay \(b.code)", asks: b.asks(free: store.view.instant.free)) { store.paid($0) }
        }
    }

    private var clean: String { store.recipient.filter { !$0.isWhitespace } }
    private var known: Contact? { store.contacts.first { $0.address == clean } }

    private func check() {
        Task {
            problem = nil
            do {
                let found = try await store.check(clean, amount)
                (bill, target) = (found.bill, found.target)
            } catch {
                problem = error.localizedDescription
            }
        }
    }
}

extension PasswordSheet {
    /// Eine Zahlung an eine Adresse.
    init(store: Store, to: Target, name: String, more: String, done: @escaping (String) -> Void) {
        let head = tr("An {}", name) + ":\n\(twoLines(to.address))\n\n"
        let other = to.isInstant ? to.vaultAbout.map { (line: to.vaultLine, text: head + $0 + more) } : nil
        self.init(store: store, title: tr("{} Marbles senden?", Money.text(to.units)), text: head + to.about + more, action: tr("Jetzt senden"),
                  line: to.line, most: to.most, asks: to.asks(free: store.view.instant.free), other: other, done: done)
    }
}

struct Contacts: View {
    let store: Store
    @State private var name = ""
    @State private var address = ""
    @State private var removing: Contact?

    var body: some View {
        Page(title: tr("Kontakte")) {
            Text(Phrase.contacts.text)
                .foregroundStyle(.secondary)
            Card {
                VStack(alignment: .leading, spacing: 12) {
                    Text(tr("Neuer Kontakt")).font(.headline)
                    TextField(tr("Name"), text: $name, prompt: Text(verbatim: "")).field(tr("Name"), text: name, width: 260)
                    TextField(tr("Adresse"), text: $address, prompt: Text(verbatim: ""), axis: .vertical).lineLimit(1...4)
                        .code(address).autocorrectionDisabled().field(tr("Adresse"), text: address)
                    Button(tr("Speichern"), action: save).buttonStyle(MainButton()).disabled(name.isEmpty || address.isEmpty)
                }
            }
            LazyVStack(spacing: 0) {
                ForEach(store.contacts) { c in
                    HStack(spacing: 12) {
                        Text(c.name.prefix(1).uppercased()).font(.headline).foregroundStyle(.white)
                            .frame(width: 36, height: 36).background(Theme.gradient, in: Circle())
                        VStack(alignment: .leading, spacing: 2) {
                            Text(c.name).fontWeight(.medium)
                            Text("\(c.address.prefix(14)) … \(c.address.suffix(8))").font(.caption).foregroundStyle(.secondary).help(c.address)
                        }
                        Spacer()
                        Button(tr("Senden")) { (store.recipient, store.tab) = (c.address, .send) }
                        Button(tr("Kopieren")) {
                            NSPasteboard.general.clearContents()
                            NSPasteboard.general.setString(c.address, forType: .string)
                            store.say(tr("Adresse kopiert"))
                        }
                        Button(tr("Löschen")) { removing = c }
                    }
                    .padding(.vertical, 9)
                    Divider().opacity(0.5)
                }
            }
        }
        .confirmationDialog(tr("{} aus den Kontakten löschen?", removing?.name ?? ""), isPresented: Binding(get: { removing != nil }, set: { if !$0 { removing = nil } })) {
            Button(tr("Löschen"), role: .destructive) {
                if let c = removing { run("contact-remove \(c.address)", tr("Kontakt gelöscht")) {} }
            }
        }
    }

    private func save() {
        run("contact-add \(address.filter { !$0.isWhitespace }) \(name)", tr("Kontakt gespeichert")) { (name, address) = ("", "") }
    }

    private func run(_ line: String, _ good: String, then: @escaping () -> Void) {
        Task {
            guard await store.attempt(line) != nil else { return }
            await store.refresh()
            then()
            store.say(good)
        }
    }
}

/// Fragt das Passwort ab und hängt es an `line` an.
struct PasswordSheet: View {
    let store: Store
    let title: String
    let text: String
    let action: String
    let line: String
    /// So viel Netzgebühr steht im Fenster. Kommt im Befehl vor dem Passwort. `nil`: Der Befehl braucht das nicht.
    var most: UInt64?
    /// Kleine Beträge gehen sofort ohne Passwort.
    var asks = true
    /// Statt sofort gleich aus dem Tresor: der Befehl und was dann dasteht.
    var other: (line: String, text: String)?
    /// Bekommt die Antwort des Kerns.
    let done: (String) -> Void
    @Environment(\.dismiss) private var dismiss
    @State private var password = ""
    @State private var problem: String?
    @State private var busy = false
    /// Sofort ging es doch nicht.
    @State private var isNeeded = false
    /// Der Kern nannte eine höhere Netzgebühr. Der nächste Druck stimmt ihr zu.
    @State private var raised: UInt64?
    /// Aus dem Tresor gewählt, und: Es ist schon etwas hinausgegangen. Ein zweiter Weg daneben könnte zweimal zahlen.
    @State private var isOther = false
    @State private var hasTried = false

    var body: some View {
        VStack(alignment: .leading, spacing: 14) {
            Text(title).font(.title2.bold())
            Text(chosen?.text ?? text).foregroundStyle(.secondary).textSelection(.enabled).fixedSize(horizontal: false, vertical: true)
            if other != nil, !isOther, !hasTried { Button(tr("Lieber gleich aus dem Tresor")) { isOther = true }.buttonStyle(.link) }
            if needsPassword { SecureField(tr("Passwort"), text: $password, prompt: Text(verbatim: "")).onSubmit(go).field(tr("Passwort"), text: password) }
            if let problem { Label(problem, systemImage: "exclamationmark.triangle.fill").foregroundStyle(.primary, .orange) }
            HStack {
                if busy { ProgressView().controlSize(.small) }
                Spacer()
                Button(tr("Abbrechen"), role: .cancel) { dismiss() }.controlSize(.large).keyboardShortcut(.cancelAction)
                Button(action, action: go).buttonStyle(MainButton()).disabled(needsPassword && password.isEmpty || busy)
            }
        }
        .padding(24).frame(width: 440)
        .interactiveDismissDisabled(busy)
    }

    private var chosen: (line: String, text: String)? { isOther ? other : nil }
    private var needsPassword: Bool { asks || isNeeded || isOther }

    private func go() {
        guard !needsPassword || !password.isEmpty, !busy else { return }
        (busy, problem, hasTried) = (true, nil, true)
        let line = chosen?.line ?? (raised ?? most).map { "\(line) \($0)" } ?? line
        Task {
            do {
                let answer = try await store.core.call(needsPassword ? "\(line) \(hex(password))" : line)
                password = ""
                if answer == "password" {
                    (isNeeded, problem) = (true, Phrase.notInstant.text)
                } else if answer.hasPrefix("fee "), let fee = UInt64(answer.dropFirst(4)) {
                    (raised, problem) = (fee, Phrase.feeNow.text(Money.text(fee)))
                } else {
                    await store.refresh()
                    dismiss()
                    done(answer)
                }
            } catch {
                (problem, password) = (error.localizedDescription, "")
            }
            busy = false
        }
    }
}

struct Mining: View {
    @Bindable var store: Store
    private let cores = ProcessInfo.processInfo.activeProcessorCount

    var body: some View {
        let v = store.view
        let running = v.threads > 0
        Page(title: tr("Mining")) {
            Card {
                VStack(spacing: 0) {
                    MarbleStage(mining: running, blocks: store.blocks, rewards: store.rewards).frame(height: 170).frame(maxWidth: .infinity).clipped()
                        .padding(.horizontal, -20).padding(.top, -20)
                    HStack(spacing: 18) {
                        VStack(alignment: .leading, spacing: 3) {
                            Text(running ? (v.rate == 0 ? tr("Speicher wird gefüllt …") : tr("Mining läuft")) : tr("Mining ist aus")).font(.title3.bold())
                            Text(running ? tr("Du kannst das Fenster schließen, es mint weiter.") : tr("Hilf dem Netz und verdiene Marbles."))
                                .foregroundStyle(.secondary)
                        }
                        Spacer()
                        Button(running ? tr("Anhalten") : tr("Mining starten")) { Task { await store.mine(running ? 0 : store.threads) } }
                            .buttonStyle(MainButton())
                    }
                    .padding(.top, 14)
                }
            }
            HStack(spacing: 14) {
                figure(tr("Tempo"), running ? "\(v.rate)" : "–", tr("Hashes pro Sekunde"))
                figure(tr("Gefunden"), "\(v.mined.count)", v.mined.count == 1 ? tr("Block") : tr("Blöcke"))
                figure(tr("Verdient"), Money.text(v.mined.sum, short: true), "Marbles")
            }
            Card {
                VStack(alignment: .leading, spacing: 8) {
                    HStack {
                        Text(tr("Leistung")).font(.headline)
                        Spacer()
                        Text(tr("{} von {} Kernen", store.threads, cores)).foregroundStyle(.secondary).monospacedDigit()
                    }
                    Slider(value: Binding(get: { Double(store.threads) }, set: { store.threads = Int($0.rounded()) }),
                           in: 1...Double(max(2, cores)), step: 1) {
                        Text(tr("Leistung"))
                    } minimumValueLabel: { Image(systemName: "tortoise") } maximumValueLabel: { Image(systemName: "hare") } onEditingChanged: { editing in
                        if !editing, store.view.threads > 0 { Task { await store.mine(store.threads) } }
                    }
                    .labelsHidden()
                    Text(tr("Mehr Kerne finden öfter Blöcke, brauchen aber mehr Strom und machen das Gerät wärmer. Dazu kommen etwa 2,6 GB Arbeitsspeicher."))
                        .font(.caption).foregroundStyle(.secondary)
                }
            }
            Warnings(store: store)
        }
    }

    private func figure(_ name: String, _ value: String, _ unit: String) -> some View {
        Card {
            VStack(alignment: .leading, spacing: 4) {
                Text(name).font(.callout).foregroundStyle(.secondary)
                Text(value).font(.title2.bold()).monospacedDigit().lineLimit(1).minimumScaleFactor(0.6)
                Text(unit).font(.caption).foregroundStyle(.secondary)
            }
        }
    }
}
