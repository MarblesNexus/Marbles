import SwiftUI
import VisionKit

/// Kamera für den QR-Code einer Adresse.
struct Scanner: View {
    let found: (String) -> Void
    @Environment(\.dismiss) private var dismiss

    /// Im Simulator und auf sehr alten Geräten nicht verfügbar.
    @MainActor static var isPossible: Bool { DataScannerViewController.isSupported }

    var body: some View {
        NavigationStack {
            Camera { text in
                found(text)
                dismiss()
            }
            .ignoresSafeArea()
            .overlay {
                if !DataScannerViewController.isAvailable {
                    ContentUnavailableView(tr("Kein Zugriff auf die Kamera"), systemImage: "camera", description: Text(tr("Erlaube ihn in den Einstellungen unter Marbles.")))
                }
            }
            .navigationTitle(tr("Code scannen")).navigationBarTitleDisplayMode(.inline)
            .toolbar { ToolbarItem(placement: .cancellationAction) { Button(tr("Abbrechen")) { dismiss() } } }
        }
    }
}

private struct Camera: UIViewControllerRepresentable {
    let found: (String) -> Void

    func makeUIViewController(context: Context) -> DataScannerViewController {
        let scanner = DataScannerViewController(recognizedDataTypes: [.barcode(symbologies: [.qr])], isHighlightingEnabled: true)
        scanner.delegate = context.coordinator
        return scanner
    }
    func updateUIViewController(_ scanner: DataScannerViewController, context: Context) { try? scanner.startScanning() }
    static func dismantleUIViewController(_ scanner: DataScannerViewController, coordinator: Coordinator) { scanner.stopScanning() }
    func makeCoordinator() -> Coordinator { Coordinator(found: found) }

    final class Coordinator: NSObject, DataScannerViewControllerDelegate {
        private var found: ((String) -> Void)?
        init(found: @escaping (String) -> Void) { self.found = found }

        func dataScanner(_ scanner: DataScannerViewController, didAdd items: [RecognizedItem], allItems: [RecognizedItem]) {
            for case .barcode(let code) in items {
                guard let text = code.payloadStringValue else { continue }
                found?(text)
                found = nil // nur der erste zählt
            }
        }
    }
}
