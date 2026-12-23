import CoreGraphics
import SwiftUI

extension Color {
    init(rgb: UInt32) {
        self.init(red: Double(rgb >> 16 & 255) / 255, green: Double(rgb >> 8 & 255) / 255, blue: Double(rgb & 255) / 255)
    }
}

extension View {
    /// Wechselt die Sprache, entsteht alles darin neu. Datum und Uhrzeit folgen ihr auch.
    func inLanguage(_ language: Language) -> some View { id(language).environment(\.locale, language.locale) }
}

enum Theme {
    static let blue = Color(rgb: 0x2F74FF)
    static let violet = Color(rgb: 0x8B45F0)
    static let gradient = LinearGradient(colors: [blue, violet], startPoint: .topLeading, endPoint: .bottomTrailing)
    static let gold = Color(rgb: 0xD8961E)
}

/// Farben einer Murmel im Muster des Logos.
struct Paint {
    let body: (UInt32, UInt32)
    let leaves: (UInt32, UInt32)

    static let logo = Paint(body: (0x1F6BFF, 0xA020E0), leaves: (0x5FBCFF, 0xDCA4FF))
    static let teal = Paint(body: (0x0E9DB0, 0x1F5FD0), leaves: (0x9AF0E4, 0x8FC4FF))
    static let plum = Paint(body: (0x6D3DF0, 0xB82BAE), leaves: (0xB9A2FF, 0xFFB4E2))
    static let gold = Paint(body: (0xF2B83A, 0xC77A12), leaves: (0xFFE9A8, 0xFFD27A))
}

/// Das Zeichen des Logos aus den Kurven der SVG-Datei.
struct Logo: View {
    var body: some View {
        Canvas { context, size in
            let scale = min(size.width, size.height) / 400
            context.translateBy(x: size.width / 2, y: size.height / 2)
            context.scaleBy(x: scale, y: scale)
            let disc = Path(ellipseIn: CGRect(x: -200, y: -200, width: 400, height: 400))
            let edge = Color(rgb: 0x1A0B5E)
            context.fill(disc, with: .linearGradient(
                Gradient(colors: [Color(rgb: 0x1F6BFF), Color(rgb: 0x5A3DF0), Color(rgb: 0xA020E0)]),
                startPoint: CGPoint(x: -200, y: -200), endPoint: CGPoint(x: 200, y: 200)))
            context.fill(disc, with: .radialGradient(
                Gradient(stops: [.init(color: edge.opacity(0), location: 0.6), .init(color: edge.opacity(0.55), location: 1)]),
                center: CGPoint(x: -32, y: -48), startRadius: 0, endRadius: 248))
            var inner = context
            inner.rotate(by: .degrees(32))
            func leaf(_ a: CGFloat, _ b: CGFloat, _ c: CGFloat, _ d: CGFloat) -> Path {
                Path { p in
                    p.move(to: CGPoint(x: 0, y: -156))
                    p.addCurve(to: CGPoint(x: 0, y: 156), control1: CGPoint(x: a, y: -60), control2: CGPoint(x: b, y: 60))
                    p.addCurve(to: CGPoint(x: 0, y: -156), control1: CGPoint(x: c, y: 60), control2: CGPoint(x: d, y: -60))
                    p.closeSubpath()
                }
            }
            func fill(_ path: Path, _ top: UInt32, _ bottom: UInt32) {
                inner.fill(path, with: .linearGradient(
                    Gradient(colors: [Color(rgb: top), Color(rgb: bottom)]),
                    startPoint: CGPoint(x: 0, y: -156), endPoint: CGPoint(x: 0, y: 156)))
            }
            fill(leaf(-50, -215, -265, -150), 0x7FE3FF, 0x3D8BFF)
            fill(leaf(215, 50, 150, 265), 0xC58CFF, 0xF0B8FF)
            fill(leaf(150, -50, -150, 50), 0xFFFFFF, 0xFFFFFF)
            let shine = Path { p in
                p.addArc(center: .zero, radius: 180, startAngle: .degrees(201.4), endAngle: .degrees(241.4), clockwise: false)
            }
            context.stroke(shine, with: .color(.white.opacity(0.9)), style: StrokeStyle(lineWidth: 13, lineCap: .round))
        }
        .aspectRatio(1, contentMode: .fit)
        .accessibilityLabel("Marbles")
    }
}

/// Das Muster als Bild, das sich um eine Kugel legen lässt.
func marbleTexture(_ paint: Paint, width: Int = 2048) -> CGImage? {
    let height = width / 2
    typealias RGB = SIMD3<Float>
    func rgb(_ v: UInt32) -> RGB { RGB(Float(v >> 16 & 255), Float(v >> 8 & 255), Float(v & 255)) }
    /// Waagrechte Lage einer Kurve des Logos auf Höhe `y`, von oben nach unten.
    func curve(_ y: Float, _ one: Float, _ two: Float) -> Float {
        var (low, high, t) = (Float(0), Float(1), Float(0.5))
        for _ in 0..<14 {
            let s = 1 - t
            let at = 0.78 * (t * t * t - s * s * s) + 0.9 * s * t * (t - s)
            if at < y { low = t } else { high = t }
            t = (low + high) / 2
        }
        return 3 * (1 - t) * t * ((1 - t) * one + t * two)
    }
    let (from, to) = (rgb(paint.body.0), rgb(paint.body.1))
    let (left, right, white) = (rgb(paint.leaves.0), rgb(paint.leaves.1), RGB(repeating: 255))
    var pixels = [UInt8](repeating: 255, count: width * height * 4)
    for row in 0..<height {
        let lat = (0.5 - (Float(row) + 0.5) / Float(height)) * .pi
        let y = -sin(lat)
        // Drei Blätter, je zwischen zwei Kurven.
        let edges: [(Float, Float, RGB)] = abs(y) >= 0.78 ? [] : [
            (curve(y, 0.25, -0.75), curve(y, 0.75, -0.25), white),
            (curve(y, -0.75, -1.325), curve(y, -0.25, -1.075), left),
            (curve(y, 1.075, 0.25), curve(y, 1.325, 0.75), right),
        ]
        // Weicher Übergang von etwa einem Bildpunkt.
        let soft = 2 * Float.pi / Float(width) * 1.5
        for column in 0..<width {
            let lon = (Float(column) + 0.5) / Float(width) * 2 * .pi
            let x = cos(lat) * sin(lon)
            var color = from + (to - from) * min(max((x + y) / 2 + 0.5, 0), 1)
            for (a, b, leaf) in edges {
                let inside = min(max(min(x - a, b - x) / soft + 0.5, 0), 1)
                color += (leaf - color) * inside
            }
            let at = (row * width + column) * 4
            (pixels[at], pixels[at + 1], pixels[at + 2]) = (UInt8(color.x), UInt8(color.y), UInt8(color.z))
        }
    }
    guard let data = CGDataProvider(data: Data(pixels) as CFData), let space = CGColorSpace(name: CGColorSpace.sRGB) else { return nil }
    return CGImage(
        width: width, height: height, bitsPerComponent: 8, bitsPerPixel: 32, bytesPerRow: width * 4, space: space,
        bitmapInfo: CGBitmapInfo(rawValue: CGImageAlphaInfo.noneSkipLast.rawValue), provider: data, decode: nil,
        shouldInterpolate: true, intent: .defaultIntent)
}
