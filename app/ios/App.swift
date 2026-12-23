import SwiftUI

/// Einstellungen stehen in Info.plist. Zum Testen gehen auch Startargumente wie `-MarblesNet regtest`.
func setting(_ key: String) -> String? {
    UserDefaults.standard.string(forKey: key) ?? Bundle.main.object(forInfoDictionaryKey: key) as? String
}

/// Hält die Wallet und öffnet sie neu, wenn sich die Nodes ändern.
@MainActor @Observable
final class Model {
    let net = setting("MarblesNet") ?? "testnet3"
    private(set) var store: Store?

    var peers: String {
        get { setting("MarblesPeers") ?? "" }
        set {
            UserDefaults.standard.set(newValue, forKey: "MarblesPeers")
            reopen()
        }
    }

    init() {
        Language.start()
        reopen()
    }

    private func reopen() {
        store?.shutDown()
        store = nil
        guard let dir = folder() else { return }
        store = RustCore(net: net, dir: dir, peers: peers, light: true).map { Store(core: $0, isLight: true) }
        #if targetEnvironment(simulator)
        // Nur für Bildschirmfotos: gleich eine bestimmte Seite öffnen.
        if let tab = setting("MarblesTab").flatMap(Store.Tab.init) { store?.tab = tab }
        #endif
    }

    /// Bei gesperrtem Gerät nicht lesbar und nicht im Cloud-Backup: Dafür gibt es die 24 Wörter.
    private func folder() -> String? {
        let files = FileManager.default
        guard var url = files.urls(for: .applicationSupportDirectory, in: .userDomainMask).first else { return nil }
        url.append(path: "marbles/" + net)
        do {
            try files.createDirectory(at: url, withIntermediateDirectories: true, attributes: [.protectionKey: FileProtectionType.complete])
            var values = URLResourceValues()
            values.isExcludedFromBackup = true
            try url.setResourceValues(values)
        } catch { return nil }
        return url.path(percentEncoded: false)
    }
}

@main
struct MarblesApp: App {
    @State private var model = Model()
    @Environment(\.scenePhase) private var phase

    var body: some Scene {
        WindowGroup {
            Group {
                if let store = model.store {
                    RootView(model: model, store: store).id(ObjectIdentifier(store))
                        .task { if store.stage == .loading { await store.start() } }
                } else {
                    ContentUnavailableView(tr("Der Datenordner lässt sich nicht öffnen"), systemImage: "externaldrive.badge.exclamationmark")
                }
            }
            // In der App-Übersicht soll niemand Guthaben oder Wörter sehen.
            .overlay { if phase != .active { Cover() } }
        }
        .onChange(of: phase) { _, now in
            if now == .active { model.store?.resume() } else if now == .background { model.store?.pause() }
        }
    }
}

private struct Cover: View {
    var body: some View {
        ZStack {
            Rectangle().fill(.background)
            Logo().frame(width: 96)
        }
        .ignoresSafeArea()
    }
}
