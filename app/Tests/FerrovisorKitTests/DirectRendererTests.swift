import CoreGraphics
import Foundation
import IOSurface
import ImageIO
import Testing

@testable import FerrovisorKit

/// Mémoire d'une image, comme le segment partagé d'une VM.
private final class Pixels: @unchecked Sendable {
    let base: UnsafeMutableRawPointer
    let length: Int
    init(length: Int) {
        self.length = (length + 16383) / 16384 * 16384
        base = mmap(nil, self.length, PROT_READ | PROT_WRITE, MAP_ANON | MAP_SHARED, -1, 0)
    }
    deinit { munmap(base, length) }
}

@MainActor
@Suite struct DirectRendererTests {
    /// Dessine et attend la surface.
    private func drawn(_ r: DirectRenderer, _ l: DirectLayout, _ owner: any Sendable) async -> IOSurface? {
        await withCheckedContinuation { c in
            if r.draw(l, owner: owner, present: { c.resume(returning: $0) }) != .drawn {
                c.resume(returning: nil)
            }
        }
    }

    @Test func chaqueFormatDonneLaBonneCouleur() async throws {
        guard let renderer = DirectRenderer() else { return }  // pas de carte graphique (CI)
        // Orange : rouge plein, vert à moitié, bleu nul.
        let ten: UInt32 = 1023 | 512 << 10
        let cases: [(UInt32, [UInt8])] = [
            (1, [0, 128, 255, 0]),
            (67, [255, 128, 0, 0]),
            (8, withUnsafeBytes(of: ten.littleEndian) { Array($0) }),
            (131, withUnsafeBytes(of: (UInt32(1023) << 20 | 512 << 10).littleEndian) { Array($0) }),
            // 1,0 et 0,2158 en lumière linéaire : 128 en sRGB.
            (94, [0x00, 0x3c, 0xe8, 0x32, 0, 0, 0, 0]),
        ]
        for (n, (format, pixel)) in cases.enumerated() {
            let (w, h, stride) = (40, 24, 512)
            let p = Pixels(length: stride * (h + 1))
            for y in 0..<h {
                for x in 0..<w {
                    // Un seul pixel différent (noir), en (3, 5) : l'image n'est ni retournée ni décalée.
                    let black = x == 3 && y == 5
                    let at = p.base + stride * (y + 1) + x * pixel.count
                    for (i, b) in pixel.enumerated() {
                        at.storeBytes(of: black ? 0 : b, toByteOffset: i, as: UInt8.self)
                    }
                }
            }
            let l = DirectLayout(
                id: UInt64(n + 1), width: UInt32(w), height: UInt32(h), stride: UInt32(stride),
                format: format, offset: UInt64(stride), address: UInt64(UInt(bitPattern: p.base)),
                length: UInt64(p.length))
            let s = try #require(await drawn(renderer, l, p))
            s.lock(options: .readOnly, seed: nil)
            defer { s.unlock(options: .readOnly, seed: nil) }
            let read = { (x: Int, y: Int) in
                (0..<4).map {
                    Int(s.baseAddress.load(fromByteOffset: y * s.bytesPerRow + x * 4 + $0, as: UInt8.self))
                }
            }
            let c = read(39, 23)
            #expect(c[0] == 0 && abs(c[1] - 128) <= 1 && c[2] == 255 && c[3] == 255, "format \(format) : \(c)")
            #expect(read(3, 5) == [0, 0, 0, 255], "format \(format)")
        }
    }

    @Test func imageIllisibleRefusee() {
        guard let renderer = DirectRenderer() else { return }
        let p = Pixels(length: 16384)
        let l = DirectLayout(
            id: 1, width: 8, height: 8, stride: 64, format: 9999, offset: 0,
            address: UInt64(UInt(bitPattern: p.base)), length: UInt64(p.length))
        #expect(renderer.draw(l, owner: p, present: { _ in }) == .failed)
    }

    /// Essai sur une VM en marche : `FV_TEST_DIRECT=<nom>` ; écrit la dernière image dans `FV_TEST_DIRECT_PNG`.
    @Test(.enabled(if: ProcessInfo.processInfo.environment["FV_TEST_DIRECT"] != nil))
    func machineEnMarche() async throws {
        let env = ProcessInfo.processInfo.environment
        let display = try VMDisplay.open(env["FV_TEST_DIRECT"]!)
        let renderer = try #require(DirectRenderer())
        display.setDirect(true)
        var (shown, busy, unsettled, changes, last) = (0, 0, 0, 0, UInt64(0))
        var latest: IOSurface?
        var delays: [Double] = []
        let start = ContinuousClock.now
        while ContinuousClock.now - start < .seconds(5) {
            if let s = display.directState, s.image != last {
                last = s.image
                changes += 1
                if let f = display.directFrame {
                    if !f.settled() { unsettled += 1 }
                    let t = ContinuousClock.now
                    switch renderer.draw(f.layout(), owner: f, present: {
                        latest = $0
                        shown += 1
                        delays.append((ContinuousClock.now - t) / .milliseconds(1))
                    }) {
                    case .drawn: break
                    case .busy: busy += 1
                    case .failed: Issue.record("image refusée : \(f.layout())")
                    }
                }
            }
            try await Task.sleep(for: .microseconds(500))
        }
        // Pendant ce temps, aucun pixel n'est passé par le chemin ordinaire ; il reprend à la demande.
        let generation = { display.withFrame { $0.generation } ?? 0 }
        let during = generation()
        try await Task.sleep(for: .milliseconds(300))
        #expect(generation() == during)
        display.setDirect(false)
        try await Task.sleep(for: .milliseconds(500))
        #expect(generation() != during)
        delays.sort()
        let median = delays.isEmpty ? 0 : delays[delays.count / 2]
        print("direct : \(changes / 5) images/s, \(shown) montrées, \(busy) sans surface, \(unsettled) en cours, copie \(median) ms")
        if let out = env["FV_TEST_DIRECT_PNG"], let s = latest {
            s.lock(options: .readOnly, seed: nil)
            let info = CGImageAlphaInfo.noneSkipFirst.rawValue | CGBitmapInfo.byteOrder32Little.rawValue
            let c = CGContext(
                data: s.baseAddress, width: s.width, height: s.height, bitsPerComponent: 8,
                bytesPerRow: s.bytesPerRow, space: CGColorSpaceCreateDeviceRGB(), bitmapInfo: info)
            let d = CGImageDestinationCreateWithURL(
                URL(fileURLWithPath: out) as CFURL, "public.png" as CFString, 1, nil)
            if let i = c?.makeImage(), let d {
                CGImageDestinationAddImage(d, i, nil)
                CGImageDestinationFinalize(d)
            }
            s.unlock(options: .readOnly, seed: nil)
        }
        #expect(shown > 0)
    }
}
