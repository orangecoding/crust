// Draws the app icon. Only needed after changing it:
//   swift scripts/icon.swift && iconutil -c icns icon.iconset -o resources/icon.icns && rm -r icon.iconset
import AppKit

func draw(_ size: CGFloat) -> Data {
    let rep = NSBitmapImageRep(
        bitmapDataPlanes: nil, pixelsWide: Int(size), pixelsHigh: Int(size), bitsPerSample: 8,
        samplesPerPixel: 4, hasAlpha: true, isPlanar: false, colorSpaceName: .deviceRGB,
        bytesPerRow: 0, bitsPerPixel: 0)!
    NSGraphicsContext.current = NSGraphicsContext(bitmapImageRep: rep)
    let u = size / 1024
    func color(_ hex: Int, _ a: CGFloat = 1) -> NSColor {
        NSColor(srgbRed: CGFloat(hex >> 16 & 255) / 255, green: CGFloat(hex >> 8 & 255) / 255,
                blue: CGFloat(hex & 255) / 255, alpha: a)
    }

    let body = NSBezierPath(roundedRect: NSRect(x: 100 * u, y: 100 * u, width: 824 * u, height: 824 * u),
                            xRadius: 186 * u, yRadius: 186 * u)
    NSGradient(colors: [color(0x2f5866), color(0x1f282e)])!.draw(in: body, angle: -70)
    color(0xffffff, 0.14).setStroke()
    body.lineWidth = 6 * u
    body.stroke()

    for (i, hex) in [0xf09083, 0xfce58d, 0xc5f5cc].enumerated() {
        let x = (262 + CGFloat(i) * 170) * u
        let arrow = NSBezierPath()
        arrow.move(to: NSPoint(x: x, y: 668 * u))
        arrow.line(to: NSPoint(x: x + 150 * u, y: 512 * u))
        arrow.line(to: NSPoint(x: x, y: 356 * u))
        arrow.lineWidth = 62 * u
        arrow.lineCapStyle = .round
        arrow.lineJoinStyle = .round
        color(hex).setStroke()
        arrow.stroke()
    }
    return rep.representation(using: .png, properties: [:])!
}

let folder = URL(fileURLWithPath: "icon.iconset")
try! FileManager.default.createDirectory(at: folder, withIntermediateDirectories: true)
for points in [16, 32, 128, 256, 512] {
    for scale in [1, 2] {
        let name = "icon_\(points)x\(points)\(scale == 2 ? "@2x" : "").png"
        try! draw(CGFloat(points * scale)).write(to: folder.appendingPathComponent(name))
    }
}
