import SceneKit
import simd
import SwiftUI

/// Die Blockchain als Kette von Kästchen, wie `app/desktop/src/marbles.rs`: Mit jedem neuen Block
/// fällt eine Glasmurmel ins freie Kästchen, mit einem eigenen eine goldene. Beim Minen dreht sich
/// die nächste schon darüber.
final class MarbleScene: NSObject, SCNSceneRendererDelegate, @unchecked Sendable {
    let scene = SCNScene()
    let camera = SCNNode()

    private final class Marble {
        let node = SCNNode()
        let shadow: SCNNode
        /// Kästchen und Linie zum vorigen.
        let frame: SCNNode
        let slot: Int
        var high: Float
        var speed: Float = 0
        var spin = SIMD3<Float>()

        init(slot: Int, high: Float, shadow: SCNNode, frame: SCNNode) {
            (self.slot, self.high, self.shadow, self.frame) = (slot, high, shadow, frame)
        }
    }

    private static let count = 16, most = 3
    private static let radius: Float = 0.5, pitch: Float = 1.75, box: Float = 0.62
    private static let hover: Float = 1.55, above: Float = 5, gravity: Float = 16

    /// Alles hier gehört dem Zeichenthread. `lock` schützt nur, was von außen kommt.
    private var chain: [Marble] = []
    private var next: Marble?
    private var free = 0
    private var shown: Float = 0
    private var isFalling = false
    private var settled: Float = 0
    private var clock: Float = 0
    private var last: TimeInterval?
    private var rest: Float = 0
    private let openFrame: SCNNode

    private let lock = NSLock()
    private var isMining = false
    private var due: [Bool] = []
    private var half: Float = 5
    private var ink = CGColor(gray: 0.5, alpha: 1)

    private static let textures = [Paint.logo, .teal, .plum, .gold].map { marbleTexture($0) }

    override init() {
        openFrame = Self.flat(Self.outline, width: 2 * Self.box, height: 2 * Self.box)
        super.init()
        let lens = SCNCamera()
        lens.fieldOfView = 14
        lens.projectionDirection = .vertical
        lens.wantsHDR = true
        lens.wantsExposureAdaptation = false
        camera.camera = lens
        camera.position = SCNVector3(0, 8.6, 12.4)
        camera.look(at: SCNVector3(0, 1, 0))
        scene.rootNode.addChildNode(camera)

        scene.lightingEnvironment.contents = Self.studio()
        scene.lightingEnvironment.intensity = 1.25
        let sun = SCNLight()
        sun.type = .directional
        sun.intensity = 650
        let light = SCNNode()
        light.light = sun
        light.position = SCNVector3(-3, 9, 5)
        light.look(at: SCNVector3(0, 0, 0))
        scene.rootNode.addChildNode(light)
        scene.rootNode.addChildNode(openFrame)

        for slot in 0..<Self.count { chain.append(make(slot: slot, high: Self.radius)) }
        free = Self.count
        shown = Float(free)
        arrange()
    }

    /// Breite des Bildes im Verhältnis zur Höhe.
    func fit(aspect: CGFloat) { lock.withLock { half = Float(15 * tan(7 * .pi / 180) * aspect) } }

    /// Farbe der Linien, hell oder dunkel wie das Fenster.
    func set(ink: CGColor) { lock.withLock { self.ink = ink } }

    func set(mining: Bool) { lock.withLock { isMining = mining } }

    /// Ein neuer Block, `own`: selbst gefunden. Kommen viele auf einmal, fallen nur die letzten,
    /// eigene gehen dabei nicht verloren.
    func block(own: Bool) {
        lock.withLock {
            due.append(own)
            while due.count > Self.most { due.remove(at: due.firstIndex(of: false) ?? 0) }
        }
    }

    /// Eine flache Zeichnung auf dem Boden.
    private static func flat(_ image: CGImage?, width: Float, height: Float) -> SCNNode {
        let node = SCNNode(geometry: SCNPlane(width: CGFloat(width), height: CGFloat(height)))
        node.eulerAngles.x = -.pi / 2
        node.renderingOrder = -2
        let paint = node.geometry?.firstMaterial
        paint?.lightingModel = .constant
        paint?.diffuse.contents = image
        paint?.diffuse.mipFilter = .linear
        paint?.diffuse.maxAnisotropy = 8
        paint?.writesToDepthBuffer = false
        return node
    }

    private func make(slot: Int, high: Float) -> Marble {
        let shadow = Self.flat(Self.shade, width: Self.radius * 3, height: Self.radius * 2.6)
        shadow.renderingOrder = -1
        let frame = Self.flat(Self.outline, width: 2 * Self.box, height: 2 * Self.box)
        let link = SCNNode(geometry: SCNPlane(width: CGFloat(Self.pitch - 2 * Self.box), height: 0.028))
        link.geometry?.firstMaterial?.lightingModel = .constant
        link.geometry?.firstMaterial?.diffuse.contents = CGColor(gray: 1, alpha: 1)
        link.geometry?.firstMaterial?.writesToDepthBuffer = false
        link.renderingOrder = -2
        link.position.x = CGFloat(-Self.pitch / 2)
        frame.addChildNode(link)

        let m = Marble(slot: slot, high: high, shadow: shadow, frame: frame)
        let ball = SCNSphere(radius: CGFloat(Self.radius))
        ball.segmentCount = 96
        let glass = SCNMaterial()
        glass.lightingModel = .physicallyBased
        glass.diffuse.contents = Self.textures[slot % 3]
        glass.diffuse.mipFilter = .linear
        glass.diffuse.maxAnisotropy = 8
        glass.metalness.contents = 0.0
        glass.roughness.contents = 0.22
        glass.clearCoat.contents = 1.0
        glass.clearCoatRoughness.contents = 0.03
        ball.materials = [glass]
        m.node.geometry = ball
        // Jede liegt etwas anders, das Muster schaut aber immer nach vorn.
        let lean = CGFloat(slot) * 2.4
        m.node.eulerAngles = SCNVector3(0.1, -CGFloat.pi / 2 + 0.25 + 0.5 * sin(lean), -0.56 + 1.6 * cos(lean))
        frame.isHidden = high > Self.radius
        for node in [m.node, shadow, frame] { scene.rootNode.addChildNode(node) }
        return m
    }

    /// Nur im Zeichenthread, sonst könnten sich die Schlösser gegenseitig blockieren.
    func renderer(_ renderer: SCNSceneRenderer, updateAtTime time: TimeInterval) {
        rest += Float(min(time - (last ?? time), 0.1))
        last = time
        let step: Float = 1 / 240
        while rest > step {
            rest -= step
            advance(step)
        }
        arrange()
    }

    private static func turn(_ m: Marble, _ time: Float) {
        let rate = simd_length(m.spin)
        guard rate * time > 1e-6 else { return }
        m.node.simdOrientation = simd_normalize(simd_quatf(angle: rate * time, axis: m.spin / rate) * m.node.simdOrientation)
    }

    private func advance(_ step: Float) {
        clock += step
        shown += (Float(free) - shown) * 7 * step
        for m in chain {
            // Nach dem Aufprall dreht sie aus.
            m.spin *= 1 - 3 * step
            Self.turn(m, step)
        }
        let isCalm = Float(free) - shown < 0.15
        let (mining, own): (Bool, Bool?) = lock.withLock {
            let wanted = next == nil && isCalm && (isMining || !due.isEmpty)
            if wanted { return (isMining, nil) }
            return (isMining, next != nil && !isFalling && isCalm && !due.isEmpty ? due.removeFirst() : nil)
        }
        let isWaiting = lock.withLock { !due.isEmpty }
        if next == nil, isCalm, mining || isWaiting { next = make(slot: free, high: Self.above) }
        guard let m = next else { return }
        if let own {
            (isFalling, settled) = (true, 0)
            if own { m.node.geometry?.firstMaterial?.diffuse.contents = Self.textures[3] }
        }
        if isFalling {
            m.speed -= Self.gravity * step
            m.high += m.speed * step
            if m.high < Self.radius {
                m.high = Self.radius
                m.speed = m.speed < -0.8 ? -m.speed * 0.32 : 0
                m.spin *= 0.55
            }
            settled = m.high == Self.radius && m.speed == 0 ? settled + step : 0
            Self.turn(m, step)
            if settled > 0.12 {
                m.frame.isHidden = false
                chain.append(m)
                remove(chain.removeFirst())
                (next, isFalling) = (nil, false)
                free += 1
            }
        } else if mining {
            // Weich auf ihren Platz, dort schwebt und dreht sie sich.
            m.high += (Self.hover + 0.07 * sin(clock * 2.6) - m.high) * 9 * step
            m.spin += (SIMD3(2.2, 5.5, 0.8) - m.spin) * 3 * step
            Self.turn(m, step)
        } else if !isWaiting {
            m.high += 9 * step
            if m.high > Self.above {
                remove(m)
                next = nil
            }
        }
    }

    private func remove(_ m: Marble) {
        for node in [m.node, m.shadow, m.frame] { node.removeFromParentNode() }
    }

    /// Setzt alles an seinen Platz. Das freie Kästchen steht rechts von der Mitte.
    private func arrange() {
        let (half, ink) = lock.withLock { (self.half, self.ink) }
        let place = { [shown] (slot: Int) in half * 0.5 + (Float(slot) - shown) * Self.pitch }
        for m in chain + (next.map { [$0] } ?? []) {
            let x = place(m.slot), rise = m.high - Self.radius
            m.node.simdPosition = SIMD3(x, m.high, 0)
            m.shadow.simdPosition = SIMD3(x + 0.08 + rise * 0.33, 0.01, 0.06 - rise * 0.5)
            m.shadow.opacity = CGFloat(max(0, 1 - rise / 3.5))
            m.frame.simdPosition = SIMD3(x, 0, 0)
            m.frame.geometry?.firstMaterial?.multiply.contents = ink
            m.frame.childNodes.first?.geometry?.firstMaterial?.multiply.contents = ink
            m.frame.opacity = 0.8
        }
        openFrame.simdPosition = SIMD3(place(free), 0, 0)
        openFrame.geometry?.firstMaterial?.multiply.contents = ink
        openFrame.opacity = CGFloat(0.35 * min(max(1 - (Float(free) - shown), 0), 1))
    }

    /// Ein leeres Kästchen, weiß auf durchsichtig. Die Farbe kommt später dazu.
    private static let outline: CGImage? = {
        let size = 256
        guard let c = CGContext(data: nil, width: size, height: size, bitsPerComponent: 8, bytesPerRow: 0,
                                space: CGColorSpaceCreateDeviceRGB(), bitmapInfo: CGImageAlphaInfo.premultipliedLast.rawValue)
        else { return nil }
        c.setStrokeColor(CGColor(gray: 1, alpha: 1))
        c.setLineWidth(6)
        c.addPath(CGPath(roundedRect: CGRect(x: 4, y: 4, width: size - 8, height: size - 8), cornerWidth: 31, cornerHeight: 31, transform: nil))
        c.strokePath()
        return c.makeImage()
    }()

    private static let shade: CGImage? = {
        let size = 256
        let colors = [0.62, 0.30, 0.08, 0].map { CGColor(gray: 0, alpha: $0) }
        guard let c = CGContext(data: nil, width: size, height: size, bitsPerComponent: 8, bytesPerRow: 0,
                                space: CGColorSpaceCreateDeviceRGB(), bitmapInfo: CGImageAlphaInfo.premultipliedLast.rawValue),
            let fade = CGGradient(colorsSpace: nil, colors: colors as CFArray, locations: [0, 0.35, 0.7, 1])
        else { return nil }
        let middle = CGPoint(x: size / 2, y: size / 2)
        c.drawRadialGradient(fade, startCenter: middle, startRadius: 0, endCenter: middle, endRadius: CGFloat(size / 2), options: [])
        return c.makeImage()
    }()

    /// Umgebung wie in einem Fotostudio: große weiche Lampen, die sich im Glas spiegeln.
    private static func studio() -> CGImage? {
        let (w, h) = (1024, 512)
        guard let space = CGColorSpace(name: CGColorSpace.sRGB),
            let c = CGContext(data: nil, width: w, height: h, bitsPerComponent: 8, bytesPerRow: 0, space: space,
                              bitmapInfo: CGImageAlphaInfo.noneSkipLast.rawValue)
        else { return nil }
        let colors = [CGColor(srgbRed: 0.30, green: 0.32, blue: 0.42, alpha: 1), CGColor(srgbRed: 0.72, green: 0.75, blue: 0.86, alpha: 1)]
        if let sky = CGGradient(colorsSpace: space, colors: colors as CFArray, locations: [0.35, 1]) {
            c.drawLinearGradient(sky, start: .zero, end: CGPoint(x: 0, y: h), options: [.drawsBeforeStartLocation])
        }
        c.setFillColor(CGColor(gray: 1, alpha: 1))
        for lamp in [CGRect(x: 640, y: 330, width: 130, height: 95), CGRect(x: 330, y: 350, width: 46, height: 110), CGRect(x: 60, y: 380, width: 160, height: 60)] {
            c.addPath(CGPath(roundedRect: lamp, cornerWidth: 18, cornerHeight: 18, transform: nil))
        }
        c.fillPath()
        return c.makeImage()
    }
}

/// Die Bühne auf der Mining-Seite.
struct MarbleStage: View {
    let mining: Bool
    let blocks: Int
    let rewards: Int
    @Environment(\.colorScheme) private var scheme
    @Environment(\.accessibilityReduceMotion) private var still

    var body: some View {
        if let picture = Preview.marbles {
            Image(decorative: picture, scale: 2).resizable().scaledToFill()
        } else {
            Stage3D(mining: mining, blocks: blocks, rewards: rewards, isDark: scheme == .dark, still: still).accessibilityHidden(true)
        }
    }
}

private struct Stage3D: NSViewRepresentable {
    let mining: Bool
    let blocks: Int
    let rewards: Int
    let isDark: Bool
    let still: Bool

    final class Coordinator {
        let marbles = MarbleScene()
        var blocks = 0
        var rewards = 0
    }

    /// Meldet Größenänderungen, damit die Kette am Rand hinausläuft.
    final class View: SCNView {
        weak var marbles: MarbleScene?
        override func layout() {
            super.layout()
            if bounds.height > 0 { marbles?.fit(aspect: bounds.width / bounds.height) }
        }
        // Klicks und Scrollen gehören dem Fenster.
        override func hitTest(_ point: NSPoint) -> NSView? { nil }
    }

    func makeCoordinator() -> Coordinator {
        let c = Coordinator()
        (c.blocks, c.rewards) = (blocks, rewards)
        return c
    }

    func makeNSView(context: Context) -> View {
        let view = View()
        let marbles = context.coordinator.marbles
        view.marbles = marbles
        view.scene = marbles.scene
        view.pointOfView = marbles.camera
        view.delegate = marbles
        view.backgroundColor = .clear
        view.antialiasingMode = .multisampling4X
        view.preferredFramesPerSecond = 60
        view.rendersContinuously = !still
        view.isPlaying = !still
        marbles.scene.isPaused = still
        return view
    }

    func updateNSView(_ view: View, context: Context) {
        let c = context.coordinator
        c.marbles.set(mining: mining)
        c.marbles.set(ink: isDark ? CGColor(gray: 0.9, alpha: 1) : CGColor(gray: 0.12, alpha: 1))
        let new = min(blocks - c.blocks, 4), isOwn = rewards > c.rewards
        // Von mehreren auf einmal fällt die eigene zuletzt.
        if new > 0, !still { for i in 1...new { c.marbles.block(own: isOwn && i == new) } }
        (c.blocks, c.rewards) = (blocks, rewards)
    }

    static func dismantleNSView(_ view: View, coordinator: Coordinator) {
        view.isPlaying = false
        view.scene = nil
    }
}
