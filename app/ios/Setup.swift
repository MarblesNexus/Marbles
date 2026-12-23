import SwiftUI

/// Erster Start: neue Wallet oder aus 24 Wörtern wiederherstellen.
struct SetupView: View {
    let store: Store

    var body: some View {
        switch store.stage {
        case .restore: Restore(store: store)
        case .password(let words): Password(store: store, words: words)
        case .showWords(let words, let password): ShowWords(store: store, words: words, password: password)
        case .checkWords(let words, let password): CheckWords(store: store, words: words, password: password)
        default: welcome
        }
    }

    private var welcome: some View {
        VStack(spacing: 12) {
            Spacer()
            Logo().frame(width: 150).shadow(color: Theme.violet.opacity(0.35), radius: 30, y: 14).padding(.bottom, 20)
            Text(tr("Willkommen bei Marbles")).font(.title.bold())
            Text(Phrase.slogan.text).foregroundStyle(.secondary)
            Spacer()
            Button(tr("Neue Wallet anlegen")) { store.stage = .password(words: nil) }.buttonStyle(MainButton())
            Button(tr("Aus 24 Wörtern wiederherstellen")) { store.stage = .restore }.padding(.vertical, 10)
            Button(store.language.next.name) { store.language = store.language.next }.font(.footnote)
        }
        .padding(24)
    }
}

private struct Step<Content: View>: View {
    let title: String
    let text: String
    let action: String
    let ready: Bool
    let back: () -> Void
    let next: () -> Void
    @ViewBuilder let content: Content

    var body: some View {
        NavigationStack {
            ScrollView {
                VStack(alignment: .leading, spacing: 18) {
                    Text(title).font(.title.bold())
                    Text(text).foregroundStyle(.secondary)
                    content
                }
                .frame(maxWidth: .infinity, alignment: .leading).padding(24)
            }
            .scrollDismissesKeyboard(.interactively)
            .safeAreaInset(edge: .bottom) {
                Button(action, action: next).buttonStyle(MainButton()).disabled(!ready).padding(.horizontal, 24).padding(.vertical, 12)
                    .background(.background)
            }
            .toolbar { ToolbarItem(placement: .topBarLeading) { Button(tr("Zurück"), systemImage: "chevron.left", action: back) } }
        }
    }
}

private struct Password: View {
    let store: Store
    let words: String?
    @State private var one = ""
    @State private var two = ""
    /// Einwand des Kerns.
    @State private var problem: String?
    @State private var busy = false

    var body: some View {
        Step(title: tr("Wähle ein Passwort"),
             text: Phrase.password.text,
             action: tr("Weiter"), ready: ready, back: { store.stage = words == nil ? .welcome : .restore }, next: go) {
            VStack(spacing: 12) {
                SecureField(tr("Passwort"), text: $one).textContentType(.newPassword).submitLabel(.next)
                SecureField(tr("Noch einmal"), text: $two).textContentType(.newPassword).submitLabel(.done).onSubmit(go)
            }
            .field()
            if let hint { Text(hint).font(.callout).foregroundStyle(.secondary) }
        }
        .task(id: one) {
            guard !one.isEmpty else { return problem = nil }
            let answer = try? await store.core.call("check-password \(hex(one))")
            if !Task.isCancelled { problem = answer.flatMap { $0.isEmpty ? nil : $0 } }
        }
    }

    private var ready: Bool { !one.isEmpty && one == two && problem == nil && !busy }
    private var hint: String? {
        if one.isEmpty { return nil }
        if let problem { return problem }
        return two.isEmpty ? tr("Gut. Bitte zur Sicherheit noch einmal eingeben") : one == two ? tr("Passt") : tr("Die beiden Eingaben sind verschieden")
    }

    private func go() {
        guard ready else { return }
        busy = true
        Task {
            // Noch einmal: Die Prüfung beim Tippen könnte einen Buchstaben hinterherhinken.
            if let why = await store.attempt("check-password \(hex(one))"), why.isEmpty {
                if let words {
                    await store.create(words: words, password: one)
                } else if let new = await store.attempt("new-words") {
                    store.stage = .showWords(words: new, password: one)
                }
            }
            busy = false
        }
    }
}

private struct ShowWords: View {
    let store: Store
    let words: String
    let password: String
    @Environment(\.isSceneCaptured) private var isCaptured

    var body: some View {
        let list = words.split(separator: " ").map(String.init)
        Step(title: tr("Schreib diese 24 Wörter auf Papier"),
             text: Phrase.words.text,
             action: tr("Ich habe sie aufgeschrieben"), ready: !isCaptured, back: { store.stage = .welcome },
             next: { store.stage = .checkWords(words: words, password: password) }) {
            if isCaptured {
                Label(tr("Dein Bildschirm wird gerade aufgenommen oder übertragen. Beende das zuerst."), systemImage: "record.circle").foregroundStyle(.orange)
            } else {
                HStack(alignment: .top, spacing: 12) {
                    ForEach(0..<2, id: \.self) { column in
                        VStack(alignment: .leading, spacing: 8) {
                            ForEach(0..<12, id: \.self) { row in
                                let i = column * 12 + row
                                HStack(spacing: 8) {
                                    Text("\(i + 1)").foregroundStyle(.secondary).frame(width: 24, alignment: .trailing)
                                    Text(i < list.count ? list[i] : "").fontWeight(.semibold)
                                }
                                .font(.system(.callout, design: .monospaced)).lineLimit(1).minimumScaleFactor(0.7)
                            }
                        }
                        .frame(maxWidth: .infinity, alignment: .leading)
                    }
                }
                .padding(16)
                .background(.background.secondary, in: RoundedRectangle(cornerRadius: 14))
                .overlay(RoundedRectangle(cornerRadius: 14).strokeBorder(Theme.gradient, lineWidth: 1.5))
            }
        }
    }
}

private struct CheckWords: View {
    let store: Store
    let words: String
    let password: String
    /// Aus jedem Drittel ein Wort.
    @State private var asked = (0..<3).map { $0 * 8 + Int.random(in: 0..<8) }
    @State private var typed = ["", "", ""]
    @State private var wrong = false
    @State private var busy = false

    var body: some View {
        Step(title: tr("Kurz prüfen"), text: Phrase.checkWords.text,
             action: tr("Wallet anlegen"), ready: !typed.contains("") && !busy,
             back: { store.stage = .showWords(words: words, password: password) }, next: go) {
            VStack(spacing: 12) {
                ForEach(0..<3, id: \.self) { i in
                    TextField(tr("Wort {}", asked[i] + 1), text: $typed[i])
                }
            }
            .plainTyping().field()
            if wrong { Label(tr("Das stimmt nicht. Mit „Zurück“ siehst du die Wörter noch einmal"), systemImage: "exclamationmark.triangle.fill").foregroundStyle(.primary, .orange) }
        }
    }

    private func go() {
        let list = words.split(separator: " ").map(String.init)
        wrong = !zip(asked, typed).allSatisfy { list[$0] == $1.trimmingCharacters(in: .whitespaces).lowercased() }
        guard !wrong else { return }
        busy = true
        Task {
            await store.create(words: words, password: password)
            busy = false
        }
    }
}

private struct Restore: View {
    let store: Store
    @State private var words = ""

    var body: some View {
        let count = words.split(whereSeparator: \.isWhitespace).count
        Step(title: tr("Deine 24 Wörter"), text: Phrase.restore.text,
             action: tr("Weiter"), ready: count == 24, back: { store.stage = .welcome }, next: go) {
            TextField("abandon …", text: $words, axis: .vertical).lineLimit(6...10)
                .font(.system(.body, design: .monospaced)).plainTyping().field()
            Text(tr("{} von 24 Wörtern", count)).foregroundStyle(.secondary).monospacedDigit()
        }
    }

    private func go() {
        Task {
            let clean = words.split(whereSeparator: \.isWhitespace).joined(separator: " ").lowercased()
            if await store.attempt("check-words \(clean)") != nil { store.stage = .password(words: clean) }
        }
    }
}
