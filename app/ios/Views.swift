import CoreImage.CIFilterBuiltins
import SwiftUI

struct RootView: View {
    let model: Model
    @Bindable var store: Store

    var body: some View {
        Group {
            switch store.stage {
            case .wallet: WalletView(model: model, store: store)
            case .loading: VStack(spacing: 18) { Logo().frame(width: 96); ProgressView() }
            case .failed(let why):
                VStack(spacing: 14) {
                    Logo().frame(width: 80)
                    Text(tr("Das hat nicht geklappt")).font(.title2.bold())
                    Text(why).foregroundStyle(.secondary).multilineTextAlignment(.center)
                    Button(tr("Noch einmal versuchen")) { Task { await store.start() } }.buttonStyle(MainButton())
                }
                .padding(24)
            // Der Schlüsselbund überlebt das Löschen der App: Ein altes Passwort soll weg.
            default: SetupView(store: store).onAppear { Vault.remove(model.net) }
            }
        }
        .overlay(alignment: .top) {
            if let note = store.note {
                Label(note.text, systemImage: note.good ? "checkmark.circle.fill" : "exclamationmark.triangle.fill")
                    .font(.callout).foregroundStyle(.primary, note.good ? Color.green : Color.orange)
                    .padding(.horizontal, 16).padding(.vertical, 10)
                    .background(.regularMaterial, in: RoundedRectangle(cornerRadius: 20))
                    .shadow(color: .black.opacity(0.15), radius: 10, y: 4)
                    .padding(.horizontal, 20)
                    .transition(.move(edge: .top).combined(with: .opacity))
            }
        }
        .animation(.spring(duration: 0.35), value: store.note)
        .tint(Theme.blue)
        .inLanguage(store.language)
    }
}

struct MainButton: ButtonStyle {
    @Environment(\.isEnabled) private var isEnabled
    func makeBody(configuration: Configuration) -> some View {
        configuration.label
            .font(.body.weight(.semibold)).foregroundStyle(.white)
            .frame(maxWidth: .infinity, minHeight: 50)
            .background(Theme.gradient, in: RoundedRectangle(cornerRadius: 14))
            .opacity(isEnabled ? (configuration.isPressed ? 0.8 : 1) : 0.4)
            .contentShape(Rectangle())
    }
}

extension View {
    /// Eingabefelder im Stil der App.
    func field() -> some View { textFieldStyle(Rounded()) }
    /// Für Adressen und Wörter: Die Tastatur soll nichts verbessern und nichts lernen.
    func plainTyping() -> some View { autocorrectionDisabled().textInputAutocapitalization(.never).keyboardType(.asciiCapable) }
}

private struct Rounded: TextFieldStyle {
    func _body(configuration: TextField<Self._Label>) -> some View {
        configuration.padding(14).background(.background.secondary, in: RoundedRectangle(cornerRadius: 12))
            .overlay(RoundedRectangle(cornerRadius: 12).strokeBorder(.separator.opacity(0.6)))
    }
}

struct Card<Content: View>: View {
    @ViewBuilder let content: Content
    var body: some View {
        content.padding(18).frame(maxWidth: .infinity, alignment: .leading)
            .background(.background.secondary, in: RoundedRectangle(cornerRadius: 18))
    }
}

/// Eine Seite mit Titel. Herunterziehen gleicht ab.
private struct Page<Content: View>: View {
    let title: String
    let store: Store
    @ViewBuilder let content: Content
    var body: some View {
        ScrollView {
            VStack(alignment: .leading, spacing: 16) { content }.padding(.horizontal, 20).padding(.bottom, 24)
        }
        .scrollDismissesKeyboard(.interactively)
        .refreshable { await store.sync() }
        .navigationTitle(title)
    }
}

struct WalletView: View {
    let model: Model
    @Bindable var store: Store

    var body: some View {
        TabView(selection: $store.tab) {
            page(.overview) { Overview(model: model, store: store) }
            page(.receive) { Receive(store: store) }
            page(.send) { Send(model: model, store: store) }
            page(.contacts) { Contacts(store: store) }
        }
        .sheet(item: $store.asking) { Approve(model: model, store: store, title: $0.title, text: $0.text, action: $0.action, line: $0.line) { _ in } }
    }

    private func page(_ tab: Store.Tab, @ViewBuilder _ content: () -> some View) -> some View {
        NavigationStack { content() }.tabItem { Label(tab.title, systemImage: tab.icon) }.tag(tab)
    }
}

// MARK: - Übersicht

struct Overview: View {
    let model: Model
    let store: Store
    @State private var speedUp: Entry?
    @State private var isSettings = false
    @State private var isRefilling = false

    var body: some View {
        let v = store.view
        Page(title: "Marbles", store: store) {
            status
            VStack(alignment: .leading, spacing: 4) {
                Text(tr("Verfügbar")).font(.subheadline).opacity(0.85)
                Text(Money.text(v.spendable, short: true)).font(.system(size: 46, weight: .bold, design: .rounded)).monospacedDigit()
                    .lineLimit(1).minimumScaleFactor(0.5)
                Text("Marbles").font(.headline)
            }
            .foregroundStyle(.white).padding(22).frame(maxWidth: .infinity, alignment: .leading)
            .background(Theme.gradient, in: RoundedRectangle(cornerRadius: 24))
            .accessibilityElement(children: .combine)
            HStack(spacing: 12) {
                shortcut(tr("Senden"), "arrow.up", .send).disabled(v.spendable == 0)
                shortcut(tr("Empfangen"), "arrow.down", .receive)
            }
            if v.instant.state != .none {
                Card {
                    VStack(alignment: .leading, spacing: 10) {
                        Text("Marble Run").font(.headline)
                        Text(v.run.says).font(.callout).foregroundStyle(.secondary)
                        if v.instant.state == .locked { Button(tr("Entsperren")) { store.asking = .unlock }.buttonStyle(.bordered) }
                    }
                }
            }
            // Neue Versionen bringt hier der App Store.
            ForEach(v.hints.filter { $0.remark.level == .info && $0.name != "update" }) {
                Text($0.remark.text).font(.callout).foregroundStyle(.secondary)
            }
            Text(tr("Letzte Zahlungen")).font(.title3.bold()).padding(.top, 8)
            if v.entries.isEmpty {
                Text(tr("Noch leer. Lass dir Marbles schicken.")).foregroundStyle(.secondary)
            } else {
                LazyVStack(spacing: 0) {
                    ForEach(v.entries.prefix(200)) { e in
                        Row(entry: e, tip: v.height) { speedUp = e }
                        Divider().opacity(0.5)
                    }
                }
            }
        }
        .toolbar { Button(tr("Einstellungen"), systemImage: "gearshape") { isSettings = true } }
        .sheet(isPresented: $isSettings) { Settings(model: model, store: store) }
        .sheet(item: $speedUp) { e in
            Approve(model: model, store: store, title: tr("Zahlung beschleunigen"),
                    text: Phrase.speedUp.text, action: tr("Beschleunigen"),
                    line: "speedup \(e.txid)") { _ in store.say(Phrase.spedUp.text) }
        }
        .sheet(isPresented: $isRefilling) {
            Approve(model: model, store: store, title: tr("Adressvorrat auffüllen"), text: Phrase.refill.text,
                    action: tr("Auffüllen"), line: "wallet-refill") { _ in store.say(Phrase.refilled.text) }
        }
    }

    private func shortcut(_ name: String, _ icon: String, _ tab: Store.Tab) -> some View {
        Button { store.tab = tab } label: { Label(name, systemImage: icon).frame(maxWidth: .infinity, minHeight: 34) }
            .buttonStyle(.bordered).buttonBorderShape(.roundedRectangle(radius: 14)).fontWeight(.semibold)
    }

    @ViewBuilder private var status: some View {
        let v = store.view
        if let problem = store.syncProblem {
            notice(problem, "wifi.exclamationmark", .orange)
        }
        ForEach(v.hints.filter { $0.remark.level != .info }) { hint in
            notice(hint.remark.text, "exclamationmark.triangle", hint.remark.level == .bad ? .red : .orange)
            if hint.name == "tor" { Button(tr("Direkt senden")) { Task { await store.sendOpenly() } }.buttonStyle(.bordered) }
            if hint.name == "low" { Button(tr("Adressvorrat auffüllen")) { isRefilling = true }.buttonStyle(MainButton()) }
        }
        HStack(spacing: 6) {
            if store.isSyncing {
                ProgressView().controlSize(.mini)
                Text(tr("Gleiche ab …"))
            } else if let synced = v.synced {
                Image(systemName: "checkmark.circle").foregroundStyle(.green)
                Text(tr("Geprüft um {}, Block {}", synced.formatted(Date.FormatStyle(locale: store.language.locale).hour().minute()), v.height))
            } else if v.height > 0 {
                Image(systemName: "clock")
                Text(tr("Letzter bekannter Stand: Block {}", v.height))
            }
            if store.network != mark("Marbles-Netz") {
                Spacer()
                Text(tr(store.network)).padding(.horizontal, 8).padding(.vertical, 3).background(.quaternary, in: Capsule())
            }
        }
        .font(.footnote).foregroundStyle(.secondary)
    }
}

private func notice(_ text: String, _ icon: String, _ color: Color) -> some View {
    Label(text, systemImage: icon).font(.callout).foregroundStyle(.primary, color)
        .padding(14).frame(maxWidth: .infinity, alignment: .leading)
        .background(color.opacity(0.12), in: RoundedRectangle(cornerRadius: 14))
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
                .frame(width: 38, height: 38).background(color.opacity(0.14), in: Circle())
            VStack(alignment: .leading, spacing: 2) {
                Text(name).fontWeight(.medium)
                if let time = entry.time {
                    Text(time, format: .relative(presentation: .named)).font(.caption).foregroundStyle(.secondary)
                } else if entry.canSpeedUp {
                    Button(tr("Beschleunigen"), action: speedUp).font(.caption)
                }
            }
            Spacer()
            VStack(alignment: .trailing, spacing: 2) {
                Text(sign + Money.text(entry.amount, short: true)).fontWeight(.semibold).monospacedDigit()
                HStack(spacing: 4) {
                    entry.state.line.multilineTextAlignment(.trailing)
                    if entry.state.level != .good { Image(systemName: "info.circle").accessibilityHidden(true) }
                }
                .font(.caption).foregroundStyle(entry.state.level == .good || entry.state.level == .info ? Color.secondary : .orange)
            }
        }
        .padding(.vertical, 10)
        .contentShape(Rectangle())
        .onTapGesture { isOpen = true }
        .accessibilityAddTraits(.isButton).accessibilityAction { isOpen = true }
        .popover(isPresented: $isOpen, arrowEdge: .top) { About(entry: entry, tip: tip).presentationCompactAdaptation(.popover) }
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
private struct About: View {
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

/// Eine Adresse zum Vergleichen: drei Zeilen in Viererblöcken. Von selbst umbrochen bekäme sie
/// falsche Bindestriche.
struct AddressText: View {
    let address: String

    var body: some View {
        let letters = Array(address)
        let blocks = stride(from: 0, to: letters.count, by: 4).map { String(letters[$0..<min($0 + 4, letters.count)]) }
        let lines = stride(from: 0, to: blocks.count, by: 7).map { blocks[$0..<min($0 + 7, blocks.count)].joined(separator: " ") }
        Text(lines.joined(separator: "\n")).font(.system(.footnote, design: .monospaced)).lineSpacing(3)
            .fixedSize(horizontal: false, vertical: true).minimumScaleFactor(0.8).accessibilityLabel(address)
    }
}

// MARK: - Empfangen

struct Receive: View {
    let store: Store
    @State private var amount = ""

    var body: some View {
        let bill = store.bill
        let address = bill?.code ?? store.view.address
        Page(title: tr("Empfangen"), store: store) {
            Text(bill == nil ? Phrase.receive.text : Phrase.bill.text).foregroundStyle(.secondary)
            Card {
                VStack(spacing: 18) {
                    if let code = Self.qr(address) {
                        Image(decorative: code, scale: 1).interpolation(.none).resizable().scaledToFit()
                            .padding(14).background(.white, in: RoundedRectangle(cornerRadius: 16)).frame(maxWidth: 270)
                            .accessibilityLabel(tr("QR-Code deiner Adresse"))
                    }
                    if let bill {
                        Text(tr("Rechnung über {} Marbles", Money.text(bill.units))).font(.title3.bold())
                    } else {
                        AddressText(address: address)
                    }
                }
                .frame(maxWidth: .infinity)
            }
            Button { copy(address, store) } label: {
                Label(bill == nil ? tr("Adresse kopieren") : tr("Rechnung kopieren"), systemImage: "doc.on.doc")
            }
            .buttonStyle(MainButton())
            HStack {
                ShareLink(tr("Teilen"), item: address).frame(maxWidth: .infinity)
                if bill != nil {
                    Button(tr("Zurück zur Adresse")) { store.bill = nil }.frame(maxWidth: .infinity)
                } else {
                    Button(tr("Neue Adresse"), systemImage: "arrow.clockwise") {
                        Task {
                            if await store.attempt("address new") != nil { store.say(tr("Neue Adresse. Die alte gehört weiter dir")) }
                            await store.refresh()
                        }
                    }
                    .frame(maxWidth: .infinity)
                }
            }
            if store.view.instant.state == .ready, bill == nil {
                Text(tr("Bestimmten Betrag anfordern")).font(.headline).padding(.top, 8)
                HStack {
                    TextField(tr("0,00"), text: $amount).keyboardType(.decimalPad).font(.title2.monospacedDigit()).field()
                    Button(tr("Rechnung")) { Task { if await store.request(amount) { amount = "" } } }
                        .buttonStyle(.bordered).controlSize(.large).disabled(amount.isEmpty)
                }
            }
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

@MainActor func copy(_ text: String, _ store: Store) {
    UIPasteboard.general.string = text
    store.say(Bill.fits(text) ? tr("Rechnung kopiert") : tr("Adresse kopiert"))
}

// MARK: - Senden

/// Adresse eintippen, einfügen oder scannen.
private struct AddressField: View {
    let prompt: String
    @Binding var text: String
    @State private var isScanning = false

    var body: some View {
        VStack(alignment: .leading, spacing: 10) {
            TextField(prompt, text: $text, axis: .vertical).lineLimit(1...4)
                .font(text.isEmpty ? .body : .system(.footnote, design: .monospaced)).plainTyping().field()
            HStack(spacing: 12) {
                PasteButton(payloadType: String.self) { if let first = $0.first { text = clean(first) } }.labelStyle(.titleAndIcon)
                if Scanner.isPossible { Button(tr("Scannen"), systemImage: "qrcode.viewfinder") { isScanning = true }.buttonStyle(.bordered) }
            }
            .buttonBorderShape(.capsule)
        }
        .fullScreenCover(isPresented: $isScanning) { Scanner { text = clean($0) } }
    }
}

private func clean(_ text: String) -> String { text.filter { !$0.isWhitespace } }

struct Send: View {
    let model: Model
    @Bindable var store: Store
    @State private var amount = ""
    @State private var isSaving = false
    @State private var name = ""
    @State private var problem: String?
    @State private var payment: Payment?
    @State private var bill: Bill?

    struct Payment: Identifiable {
        let id = UUID()
        let address: String
        let units: UInt64
        let way: Way
        let contact: String?
        /// Unter diesem Namen speichern.
        let save: String
        let isFirst: Bool
    }

    var body: some View {
        Page(title: tr("Senden"), store: store) {
            Text(tr("An wen?")).font(.headline)
            if !store.contacts.isEmpty {
                ScrollView(.horizontal, showsIndicators: false) {
                    HStack {
                        ForEach(store.contacts) { c in
                            Button(c.name) { store.recipient = c.address }.buttonStyle(.plain)
                                .padding(.horizontal, 16).padding(.vertical, 9)
                                .foregroundStyle(c.address == address ? Color.white : .primary)
                                .background(c.address == address ? AnyShapeStyle(Theme.gradient) : AnyShapeStyle(.quaternary), in: Capsule())
                        }
                    }
                }
            }
            AddressField(prompt: tr("Adresse oder Rechnung"), text: $store.recipient)
            if !address.isEmpty, known == nil, !Bill.fits(address) {
                Toggle(tr("In den Kontakten speichern"), isOn: $isSaving)
                if isSaving { TextField(tr("Name"), text: $name).field() }
            }
            if !Bill.fits(address) {
                Text(tr("Wie viel?")).font(.headline).padding(.top, 6)
                HStack {
                    TextField(tr("0,00"), text: $amount).keyboardType(.decimalPad).font(.title.monospacedDigit()).field()
                    Text("Marbles").foregroundStyle(.secondary)
            }
            Text(tr("Verfügbar: {}", Money.text(store.view.spendable))).font(.footnote).foregroundStyle(.secondary)
            }
            if let problem { Label(problem, systemImage: "exclamationmark.triangle.fill").foregroundStyle(.primary, .orange) }
            Button(tr("Weiter"), action: check).buttonStyle(MainButton()).disabled(address.isEmpty || amount.isEmpty && !Bill.fits(address))
        }
        .sheet(item: $payment) { p in
            Approve(model: model, store: store, title: tr("{} Marbles senden?", Money.text(p.units)), text: explain(p), address: p.address,
                    action: tr("Jetzt senden"), line: "send \(p.address) \(Money.plain(p.units))") { _ in
                (store.recipient, amount, name, isSaving) = ("", "", "", false)
                store.tab = .overview
                store.say(Phrase.sent.text)
                if !p.save.isEmpty {
                    Task {
                        await store.attempt("contact-add \(p.address) \(p.save)")
                        await store.refresh()
                    }
                }
            }
        }
        .sheet(item: $bill) { b in
            Approve(model: model, store: store, title: tr("{} Marbles senden?", Money.text(b.units)), text: b.way.text, action: tr("Jetzt senden"),
                    line: "pay \(b.code)", asks: b.asks(free: store.view.instant.free)) { store.paid($0) }
        }
    }

    private func explain(_ p: Payment) -> String {
        var text = tr("An {}", p.contact ?? tr("diese Adresse")) + ". " + p.way.text + " " + Phrase.final.text
        if p.isFirst { text += " " + Phrase.firstPayment.text }
        if !p.save.isEmpty { text += " " + tr("Wird als „{}“ in den Kontakten gespeichert.", p.save) }
        return text
    }

    private var address: String { clean(store.recipient) }
    private var known: Contact? { store.contacts.first { $0.address == address } }

    private func check() {
        let (address, known) = (address, known)
        let save = isSaving && known == nil ? name.trimmingCharacters(in: .whitespaces) : ""
        Task {
            problem = nil
            do {
                let found = try await store.check(address, amount)
                if let new = found.bill { return bill = new }
                payment = Payment(address: address, units: found.units, way: found.way, contact: known?.name, save: save, isFirst: store.view.unpaid.contains(address))
            } catch {
                problem = error.localizedDescription
            }
        }
    }
}

/// Freigabe mit Face ID oder Passwort. Das Passwort hängt es an `line` an.
struct Approve: View {
    let model: Model
    let store: Store
    let title: String
    let text: String
    var address: String?
    let action: String
    let line: String
    /// Kleine Beträge gehen sofort ohne Freigabe.
    var asks = true
    /// Bekommt die Antwort des Kerns.
    let done: (String) -> Void
    @Environment(\.dismiss) private var dismiss
    @State private var password = ""
    @State private var remember = false
    @State private var typing = false
    @State private var problem: String?
    @State private var busy = false
    /// Sofort ging es doch nicht.
    @State private var isNeeded = false

    var body: some View {
        let isFree = !asks && !isNeeded
        let kind = Vault.kind
        let quick = !isFree && kind != nil && Vault.has(model.net) && !typing
        NavigationStack {
            ScrollView {
                VStack(alignment: .leading, spacing: 16) {
                    Text(title).font(.title2.bold())
                    Text(text).foregroundStyle(.secondary)
                    if let address { AddressText(address: address).frame(maxWidth: .infinity).padding(14).background(.background.secondary, in: RoundedRectangle(cornerRadius: 12)) }
                    if !quick, !isFree {
                        SecureField(tr("Passwort"), text: $password).textContentType(.password).submitLabel(.go).onSubmit(typed).field()
                        if let kind { Toggle(tr("Künftig mit {} freigeben", kind), isOn: $remember) }
                    }
                    if let problem { Label(problem, systemImage: "exclamationmark.triangle.fill").foregroundStyle(.primary, .orange) }
                    Button { if isFree { Task { await go(nil) } } else if quick { face() } else { typed() } } label: {
                        if busy { ProgressView().tint(.white) } else { Label(action, systemImage: quick ? (kind == "Touch ID" ? "touchid" : "faceid") : "checkmark") }
                    }
                    .buttonStyle(MainButton()).disabled(busy || !quick && !isFree && password.isEmpty)
                    if quick { Button(tr("Passwort eingeben")) { typing = true }.frame(maxWidth: .infinity) }
                }
                .padding(24)
            }
            .toolbar { ToolbarItem(placement: .cancellationAction) { Button(tr("Abbrechen")) { dismiss() }.disabled(busy) } }
        }
        .presentationDetents([.medium, .large])
        .interactiveDismissDisabled(busy)
    }

    private func face() {
        Task {
            guard let saved = await Vault.read(model.net, reason: action) else { return typing = true }
            await go(saved)
        }
    }

    private func typed() {
        guard !password.isEmpty, !busy else { return }
        Task { await go(password) }
    }

    /// `nil`: ohne Freigabe.
    private func go(_ secret: String?) async {
        (busy, problem) = (true, nil)
        do {
            let answer = try await store.core.call(secret.map { "\(line) \(hex($0))" } ?? line)
            if let secret, remember, !Vault.save(secret, model.net) { store.say(tr("Das Passwort ließ sich nicht im Schlüsselbund ablegen"), good: false) }
            password = ""
            if answer == "password" {
                (isNeeded, problem) = (true, Phrase.notInstant.text)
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

// MARK: - Kontakte

struct Contacts: View {
    let store: Store
    @State private var isAdding = false

    var body: some View {
        List {
            ForEach(store.contacts) { c in
                Button { (store.recipient, store.tab) = (c.address, .send) } label: {
                    HStack(spacing: 12) {
                        Text(c.name.prefix(1).uppercased()).font(.headline).foregroundStyle(.white)
                            .frame(width: 40, height: 40).background(Theme.gradient, in: Circle())
                        VStack(alignment: .leading, spacing: 2) {
                            Text(c.name).fontWeight(.medium).foregroundStyle(Color.primary)
                            Text("\(c.address.prefix(14)) … \(c.address.suffix(8))").font(.caption).foregroundStyle(Color.secondary)
                        }
                    }
                }
                .swipeActions {
                    Button(tr("Löschen"), role: .destructive) { remove(c) }
                    Button(tr("Kopieren")) { copy(c.address, store) }
                }
            }
        }
        .overlay {
            if store.contacts.isEmpty {
                ContentUnavailableView(tr("Noch keine Kontakte"), systemImage: "person.crop.circle.badge.plus",
                                       description: Text(Phrase.contacts.text))
            }
        }
        .navigationTitle(tr("Kontakte"))
        .toolbar { Button(tr("Neuer Kontakt"), systemImage: "plus") { isAdding = true } }
        .sheet(isPresented: $isAdding) { NewContact(store: store) }
    }

    private func remove(_ c: Contact) {
        Task {
            if await store.attempt("contact-remove \(c.address)") != nil { store.say(tr("Kontakt gelöscht")) }
            await store.refresh()
        }
    }
}

private struct NewContact: View {
    let store: Store
    @Environment(\.dismiss) private var dismiss
    @State private var name = ""
    @State private var address = ""
    @State private var problem: String?

    var body: some View {
        NavigationStack {
            ScrollView {
                VStack(alignment: .leading, spacing: 16) {
                    TextField(tr("Name"), text: $name).field()
                    AddressField(prompt: tr("Adresse"), text: $address)
                    if let problem { Label(problem, systemImage: "exclamationmark.triangle.fill").foregroundStyle(.primary, .orange) }
                    Button(tr("Speichern"), action: save).buttonStyle(MainButton()).disabled(name.isEmpty || address.isEmpty)
                }
                .padding(24)
            }
            .navigationTitle(tr("Neuer Kontakt")).navigationBarTitleDisplayMode(.inline)
            .toolbar { ToolbarItem(placement: .cancellationAction) { Button(tr("Abbrechen")) { dismiss() } } }
        }
        .presentationDetents([.medium, .large])
    }

    private func save() {
        Task {
            do {
                _ = try await store.core.call("contact-add \(clean(address)) \(name)")
                await store.refresh()
                dismiss()
            } catch { problem = error.localizedDescription }
        }
    }
}

// MARK: - Einstellungen

struct Settings: View {
    let model: Model
    @Bindable var store: Store
    @Environment(\.dismiss) private var dismiss
    @State private var peers = ""
    @State private var hasFace = false

    var body: some View {
        NavigationStack {
            Form {
                Section {
                    TextField(tr("Adresse einer Node"), text: $peers, axis: .vertical).plainTyping()
                    Button(tr("Übernehmen")) {
                        let all = peers.split(whereSeparator: { $0.isWhitespace || $0 == "," }).joined(separator: " ")
                        dismiss()
                        model.peers = all
                    }
                    .disabled(peers == model.peers)
                } header: { Text(tr("Diese Nodes fragen")) } footer: {
                    Text(tr("Marbles fragt mehrere Nodes und prüft ihre Antworten. Sie erfahren dabei, welche Adressen zusammengehören. Mehrere trennst du mit Leerzeichen."))
                }
                if let kind = Vault.kind {
                    Section {
                        if hasFace {
                            Button(tr("Zahlungen nicht mehr mit {} freigeben", kind), role: .destructive) {
                                Vault.remove(model.net)
                                hasFace = false
                            }
                        } else {
                            Text(tr("{} schaltest du bei der nächsten Zahlung ein.", kind)).foregroundStyle(.secondary)
                        }
                    } header: { Text(tr("Sicherheit")) }
                }
                if let hidden = store.view.hidden {
                    Section {
                        Toggle(tr("Internetadresse verbergen"), isOn: Binding(get: { hidden }, set: { on in Task { await store.hide(on) } }))
                    } footer: { Text(Phrase.hidden.text) }
                }
                Section {
                    Picker(tr("Sprache"), selection: $store.language) {
                        ForEach(Language.allCases) { Text($0.name).tag($0) }
                    }
                }
                Section {
                    LabeledContent(tr("Netz"), value: tr(store.network))
                    LabeledContent(tr("Version"), value: Bundle.main.infoDictionary?["CFBundleShortVersionString"] as? String ?? "–")
                    LabeledContent(tr("Block"), value: "\(store.view.height)")
                    LabeledContent(tr("Nodes beim letzten Abgleich"), value: "\(store.view.peers)")
                }
            }
            .navigationTitle(tr("Einstellungen")).navigationBarTitleDisplayMode(.inline)
            .toolbar { ToolbarItem(placement: .confirmationAction) { Button(tr("Fertig")) { dismiss() } } }
        }
        .onAppear { (peers, hasFace) = (model.peers, Vault.has(model.net)) }
    }
}
