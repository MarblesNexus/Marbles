import SwiftUI

/// Erster Start: neue Wallet oder aus 24 Wörtern wiederherstellen.
struct SetupView: View {
    let store: Store

    var body: some View {
        Group {
            switch store.stage {
            case .restore: Restore(store: store)
            case .password(let words): Password(store: store, words: words)
            case .showWords(let words, let password): ShowWords(store: store, words: words, password: password)
            case .checkWords(let words, let password): CheckWords(store: store, words: words, password: password)
            default: welcome
            }
        }
        .frame(maxWidth: 560, maxHeight: .infinity)
        .frame(maxWidth: .infinity)
        .padding(30)
    }

    private var welcome: some View {
        VStack(spacing: 14) {
            Logo().frame(width: 170).shadow(color: Theme.violet.opacity(0.35), radius: 30, y: 14).padding(.bottom, 14)
            Text(tr("Willkommen bei Marbles")).font(.largeTitle.bold())
            Text(Phrase.slogan.text).font(.title3).foregroundStyle(.secondary)
            VStack(spacing: 12) {
                Button(tr("Neue Wallet anlegen")) { store.stage = .password(words: nil) }.buttonStyle(MainButton(wide: true)).keyboardShortcut(.defaultAction)
                Button(tr("Aus 24 Wörtern wiederherstellen")) { store.stage = .restore }.buttonStyle(.link)
                LanguageButton(store: store).padding(.top, 20)
            }
            .frame(width: 300).padding(.top, 22)
        }
    }
}

private struct Step<Content: View>: View {
    let title: String
    let text: String
    let back: () -> Void
    @ViewBuilder let content: Content
    var body: some View {
        VStack(alignment: .leading, spacing: 18) {
            Text(title).font(.largeTitle.bold())
            Text(text).foregroundStyle(.secondary).fixedSize(horizontal: false, vertical: true)
            content
            Button(tr("Zurück"), action: back).buttonStyle(.link)
        }
        .frame(maxWidth: .infinity, alignment: .leading)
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
             back: { store.stage = words == nil ? .welcome : .restore }) {
            SecureField(tr("Passwort"), text: $one, prompt: Text(verbatim: "")).field(tr("Passwort"), text: one)
            SecureField(tr("Noch einmal"), text: $two, prompt: Text(verbatim: "")).onSubmit(go).field(tr("Noch einmal"), text: two)
            if let hint { Text(hint).font(.callout).foregroundStyle(.secondary) }
            Button(tr("Weiter"), action: go).buttonStyle(MainButton()).disabled(hint != nil || one.isEmpty || busy)
        }
        .controlSize(.large)
        .task(id: one) {
            guard !one.isEmpty else { return problem = nil }
            let answer = try? await store.core.call("check-password \(hex(one))")
            if !Task.isCancelled { problem = answer.flatMap { $0.isEmpty ? nil : $0 } }
        }
    }

    private var hint: String? {
        if one.isEmpty { return nil }
        if let problem { return problem }
        return !two.isEmpty && one == two ? nil : two.isEmpty ? tr("Bitte zur Sicherheit noch einmal eingeben") : tr("Die beiden Eingaben sind verschieden")
    }

    private func go() {
        guard hint == nil, !one.isEmpty, !busy else { return }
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

    var body: some View {
        let list = words.split(separator: " ").map(String.init)
        Step(title: tr("Schreib diese 24 Wörter auf Papier"),
             text: Phrase.words.text,
             back: { store.stage = .welcome }) {
            HStack(alignment: .top, spacing: 0) {
                // Spaltenweise, so wie man es abschreibt.
                ForEach(0..<4, id: \.self) { column in
                    VStack(alignment: .leading, spacing: 9) {
                        ForEach(0..<6, id: \.self) { row in
                            let i = column * 6 + row
                            HStack(spacing: 6) {
                                Text("\(i + 1)").foregroundStyle(.secondary).frame(width: 22, alignment: .trailing)
                                Text(i < list.count ? list[i] : "").fontWeight(.semibold)
                            }
                            .font(.system(.body, design: .monospaced))
                        }
                    }
                    .frame(maxWidth: .infinity, alignment: .leading)
                }
            }
            .padding(18)
            .background(.background.secondary, in: RoundedRectangle(cornerRadius: 14))
            .overlay(RoundedRectangle(cornerRadius: 14).strokeBorder(Theme.gradient, lineWidth: 1.5))
            Button(tr("Ich habe sie aufgeschrieben")) { store.stage = .checkWords(words: words, password: password) }.buttonStyle(MainButton())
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
             back: { store.stage = .showWords(words: words, password: password) }) {
            ForEach(0..<3, id: \.self) { i in
                HStack {
                    Text(tr("Wort {}", asked[i] + 1)).frame(width: 70, alignment: .leading)
                    TextField("", text: $typed[i]).autocorrectionDisabled().onSubmit(go).field(width: 220)
                }
            }
            if wrong { Label(tr("Das stimmt nicht. Mit „Zurück“ siehst du die Wörter noch einmal"), systemImage: "exclamationmark.triangle.fill").foregroundStyle(.primary, .orange) }
            Button(tr("Wallet anlegen"), action: go).buttonStyle(MainButton()).disabled(typed.contains("") || busy)
        }
        .controlSize(.large)
    }

    private func go() {
        guard !typed.contains(""), !busy else { return }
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
             back: { store.stage = .welcome }) {
            TextEditor(text: $words).font(.system(.body, design: .monospaced)).autocorrectionDisabled()
                .scrollContentBackground(.hidden).padding(.horizontal, 8).padding(.vertical, 10).frame(height: 120)
                .background(Color(nsColor: .textBackgroundColor), in: RoundedRectangle(cornerRadius: 10))
                .overlay(RoundedRectangle(cornerRadius: 10).strokeBorder(.separator))
            Text(tr("{} von 24 Wörtern", count)).foregroundStyle(.secondary).monospacedDigit()
            Button(tr("Weiter")) {
                Task {
                    let clean = words.split(whereSeparator: \.isWhitespace).joined(separator: " ").lowercased()
                    if await store.attempt("check-words \(clean)") != nil { store.stage = .password(words: clean) }
                }
            }
            .buttonStyle(MainButton()).disabled(count != 24)
        }
    }
}
