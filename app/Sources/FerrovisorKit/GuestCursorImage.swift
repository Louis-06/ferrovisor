import AppKit

/// Image du curseur de l'invité, à l'échelle de l'écran affiché.
public enum GuestCursorImage {
    /// `scale` : points du Mac par pixel de l'invité. `nil` : curseur masqué ou données invalides.
    public static func make(_ c: GuestCursor, scale: Double) -> (image: NSImage, hotSpot: NSPoint)? {
        let (w, h) = (Int(c.width), Int(c.height))
        guard w > 0, h > 0, scale > 0, c.pixels.count == w * h * 4,
            let provider = CGDataProvider(data: c.pixels as CFData),
            let image = CGImage(
                width: w, height: h, bitsPerComponent: 8, bitsPerPixel: 32, bytesPerRow: w * 4,
                space: CGColorSpaceCreateDeviceRGB(),
                bitmapInfo: CGBitmapInfo(rawValue: CGImageAlphaInfo.premultipliedLast.rawValue),
                provider: provider, decode: nil, shouldInterpolate: true, intent: .defaultIntent)
        else { return nil }
        let size = NSSize(width: Double(w) * scale, height: Double(h) * scale)
        return (
            NSImage(cgImage: image, size: size),
            NSPoint(x: Double(c.hotX) * scale, y: Double(c.hotY) * scale)
        )
    }
}
