import SwiftUI

@main
enum Main {
    static func main() {
        // Vor allem anderen: Dieser Prozess soll dann nichts von der Wallet wissen.
        if marbles_tor_helper() { return }
        if let at = CommandLine.arguments.firstIndex(of: "--preview"), at + 1 < CommandLine.arguments.count {
            Preview.run(folder: CommandLine.arguments[at + 1])
        } else if CommandLine.arguments.last == "--node-helper" {
            openCore(helper: false)?.serve()
        } else {
            MarblesApp.main()
        }
    }
}

/// Einstellungen stehen in Info.plist. Zum Testen gehen auch Startargumente wie `-MarblesNet regtest`.
private func setting(_ key: String) -> String? {
    UserDefaults.standard.string(forKey: key) ?? Bundle.main.object(forInfoDictionaryKey: key) as? String
}

private let net = setting("MarblesNet") ?? String(cString: marbles_net())

private func openCore(helper: Bool) -> RustCore? {
    // Derselbe Ordner wie bei der Terminal-Wallet, beide zeigen also dieselbe Wallet.
    let dir = setting("MarblesDir") ?? NSHomeDirectory() + "/.marbles/" + net
    return RustCore(net: net, dir: dir, peers: setting("MarblesPeers") ?? "", helper: helper)
}

/// Beendet die App. Hat sie alles gespeichert, öffnet eine kleine Shell die neue.
@MainActor func restart() {
    let shell = Process()
    shell.executableURL = URL(fileURLWithPath: "/bin/sh")
    let script = "while kill -0 \"$1\" 2>/dev/null; do sleep 0.2; done; exec open \"$2\""
    shell.arguments = ["-c", script, "sh", "\(getpid())", Bundle.main.bundlePath]
    try? shell.run()
    NSApp.terminate(nil)
}

final class Delegate: NSObject, NSApplicationDelegate {
    @MainActor static var store: Store?

    /// Beim Minen läuft die App ohne Fenster weiter, ein Klick im Dock holt es zurück.
    func applicationShouldTerminateAfterLastWindowClosed(_ sender: NSApplication) -> Bool {
        (Self.store?.view.threads ?? 0) == 0
    }

    func applicationWillTerminate(_ notification: Notification) { Self.store?.shutDown() }
}

struct MarblesApp: App {
    @NSApplicationDelegateAdaptor(Delegate.self) private var delegate
    @State private var store: Store?

    init() {
        Language.start()
        let made = openCore(helper: true).map { Store(core: $0) }
        // Nur zum Testen: gleich eine bestimmte Seite öffnen.
        if let tab = setting("MarblesTab").flatMap(Store.Tab.init) { made?.tab = tab }
        _store = State(initialValue: made)
        Delegate.store = made
    }

    var body: some Scene {
        Window("Marbles", id: "main") {
            Group {
                if let store {
                    RootView(store: store).task { if store.stage == .loading { await store.start() } }
                } else {
                    Text(tr("Der Datenordner lässt sich nicht öffnen")).padding(40)
                }
            }
            .frame(minWidth: 780, minHeight: 560)
        }
        .windowStyle(.hiddenTitleBar)
        .defaultSize(width: 940, height: 660)
        .commands { CommandGroup(replacing: .newItem) {} }
    }
}
