import Foundation
import IOSurface
import Metal

/// Affiche les images de la carte 3D d'une VM sans que le processeur ne touche un pixel (étape 29) :
/// la carte graphique du Mac lit la mémoire où l'image a été dessinée et la recopie dans une surface
/// que Core Animation compose. Le chemin ordinaire (`VMDisplay.withFrame`) reste celui des écrans sans
/// carte 3D, de la Cohérence et de tout ce qui échoue ici.
@MainActor
public final class DirectRenderer {
    private struct Source {
        let texture: any MTLTexture
        /// Lumière linéaire (images HDR) : à convertir en sRGB.
        let linear: Bool
    }

    @MainActor private final class Target {
        let surface: IOSurface
        let texture: any MTLTexture
        var drawing = false
        init(surface: IOSurface, texture: any MTLTexture) {
            self.surface = surface
            self.texture = texture
        }
    }

    private let device: any MTLDevice
    private let queue: any MTLCommandQueue
    private let pipeline: any MTLRenderPipelineState
    private var sources: [UInt64: Source] = [:]
    private var refused: Set<UInt64> = []
    private var targets: [Target] = []
    private(set) var size = (width: 0, height: 0)
    /// Numéro de la dernière image demandée et de la dernière montrée : une image finie en retard ne
    /// remplace pas une plus récente.
    private var asked: UInt64 = 0
    private var shown: UInt64 = 0

    private static let shader = """
        #include <metal_stdlib>
        using namespace metal;
        vertex float4 v(uint i [[vertex_id]]) {
            return float4(i == 1 ? 3.0 : -1.0, i == 2 ? 3.0 : -1.0, 0.0, 1.0);
        }
        fragment float4 f(float4 p [[position]], texture2d<float, access::read> t [[texture(0)]],
                          constant bool &linear [[buffer(0)]]) {
            float3 c = saturate(t.read(uint2(p.xy)).rgb);
            if (linear) {
                c = select(1.055 * pow(c, 1.0 / 2.4) - 0.055, c * 12.92, c <= 0.0031308);
            }
            return float4(c, 1.0);
        }
        """

    public init?() {
        guard let device = MTLCreateSystemDefaultDevice(), let queue = device.makeCommandQueue(),
            let library = try? device.makeLibrary(source: Self.shader, options: nil)
        else { return nil }
        let d = MTLRenderPipelineDescriptor()
        d.vertexFunction = library.makeFunction(name: "v")
        d.fragmentFunction = library.makeFunction(name: "f")
        d.colorAttachments[0].pixelFormat = .bgra8Unorm
        guard let pipeline = try? device.makeRenderPipelineState(descriptor: d) else { return nil }
        self.device = device
        self.queue = queue
        self.pipeline = pipeline
    }

    public enum Outcome {
        /// Image envoyée à la carte graphique.
        case drawn
        /// Toutes les surfaces sont occupées : à redemander au prochain rafraîchissement.
        case busy
        /// Image impossible à lire directement.
        case failed
    }

    /// Recopie l'image `l` ; `owner` garde sa mémoire. `present` reçoit la surface prête, sur le fil principal.
    public func draw(
        _ l: DirectLayout, owner: any Sendable, present: @escaping @MainActor (IOSurface) -> Void
    ) -> Outcome {
        guard let source = source(l, owner), prepare(Int(l.width), Int(l.height)) else { return .failed }
        guard let target = targets.first(where: { !$0.drawing && !$0.surface.isInUse }) else {
            return .busy
        }
        let pass = MTLRenderPassDescriptor()
        pass.colorAttachments[0].texture = target.texture
        pass.colorAttachments[0].loadAction = .dontCare
        pass.colorAttachments[0].storeAction = .store
        guard let commands = queue.makeCommandBuffer(),
            let encoder = commands.makeRenderCommandEncoder(descriptor: pass)
        else { return .failed }
        var linear = source.linear
        encoder.setRenderPipelineState(pipeline)
        encoder.setFragmentTexture(source.texture, index: 0)
        encoder.setFragmentBytes(&linear, length: MemoryLayout<Bool>.size, index: 0)
        encoder.drawPrimitives(type: .triangle, vertexStart: 0, vertexCount: 3)
        encoder.endEncoding()
        target.drawing = true
        asked += 1
        let number = asked
        commands.addCompletedHandler { [weak self] done in
            let ok = done.status == .completed
            DispatchQueue.main.async {
                MainActor.assumeIsolated {
                    target.drawing = false
                    guard let self, ok, number > self.shown,
                        self.targets.contains(where: { $0 === target })
                    else { return }
                    self.shown = number
                    present(target.surface)
                }
            }
        }
        commands.commit()
        return .drawn
    }

    /// Libère tout : l'affichage passe par le chemin ordinaire. Une image en route n'est plus montrée.
    public func reset() {
        sources = [:]
        refused = []
        targets = []
        size = (0, 0)
    }

    private func source(_ l: DirectLayout, _ owner: any Sendable) -> Source? {
        if let s = sources[l.id] { return s }
        guard !refused.contains(l.id) else { return nil }
        // Windows alterne deux ou trois images ; les anciennes gardent leur mémoire pour rien.
        if sources.count >= 8 { sources = [:] }
        if refused.count >= 64 { refused = [] }
        guard let s = makeSource(l, owner) else {
            refused.insert(l.id)
            return nil
        }
        sources[l.id] = s
        return s
    }

    private func makeSource(_ l: DirectLayout, _ owner: any Sendable) -> Source? {
        // Numérotation virgl.
        let format: MTLPixelFormat
        switch l.format {
        case 1, 2: format = .bgra8Unorm
        case 67, 134: format = .rgba8Unorm
        case 8, 308: format = .rgb10a2Unorm
        case 131, 233: format = .bgr10a2Unorm
        case 94, 236: format = .rgba16Float
        default: return nil
        }
        let alignment = UInt64(device.minimumLinearTextureAlignment(for: format))
        guard l.offset % alignment == 0, UInt64(l.stride) % alignment == 0,
            l.length <= UInt64(device.maxBufferLength),
            let memory = UnsafeMutableRawPointer(bitPattern: UInt(l.address)),
            // Le tampon garde l'image, donc sa mémoire, jusqu'à la fin des commandes qui la lisent.
            let buffer = device.makeBuffer(
                bytesNoCopy: memory, length: Int(l.length), options: .storageModeShared,
                deallocator: { _, _ in withExtendedLifetime(owner) {} })
        else { return nil }
        let d = MTLTextureDescriptor.texture2DDescriptor(
            pixelFormat: format, width: Int(l.width), height: Int(l.height), mipmapped: false)
        d.storageMode = .shared
        d.usage = .shaderRead
        guard
            let texture = buffer.makeTexture(
                descriptor: d, offset: Int(l.offset), bytesPerRow: Int(l.stride))
        else { return nil }
        return Source(texture: texture, linear: format == .rgba16Float)
    }

    /// Surface composée par Core Animation.
    public static func makeSurface(width: Int, height: Int) -> IOSurface? {
        IOSurface(properties: [
            .width: width,
            .height: height,
            .bytesPerElement: 4,
            .pixelFormat: UInt32(0x4247_5241),  // 'BGRA'
        ])
    }

    private func prepare(_ width: Int, _ height: Int) -> Bool {
        if size == (width, height), !targets.isEmpty { return true }
        let d = MTLTextureDescriptor.texture2DDescriptor(
            pixelFormat: .bgra8Unorm, width: width, height: height, mipmapped: false)
        d.storageMode = .shared
        d.usage = .renderTarget
        // Une affichée, une en attente de composition, une en cours de dessin.
        targets = (0..<3).compactMap { _ in
            guard let s = Self.makeSurface(width: width, height: height),
                let t = device.makeTexture(descriptor: d, iosurface: s, plane: 0)
            else { return nil }
            return Target(surface: s, texture: t)
        }
        size = targets.count == 3 ? (width, height) : (0, 0)
        return targets.count == 3
    }
}
