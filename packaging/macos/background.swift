import AppKit
import Foundation

// Finder supplies the two draggable icons and their labels. This plate supplies
// the artwork and a direction cue at the matching logical coordinates.
let canvas = NSSize(width: 720, height: 480)
let output = URL(fileURLWithPath: CommandLine.arguments[2], isDirectory: true)
guard let photo = NSImage(contentsOfFile: CommandLine.arguments[1]) else {
    fatalError("Could not read the installer artwork")
}
let ink = NSColor(srgbRed: 0.17, green: 0.17, blue: 0.20, alpha: 1)

for scale in [1, 2] {
    guard let bitmap = CGContext(
        data: nil, width: Int(canvas.width) * scale, height: Int(canvas.height) * scale,
        bitsPerComponent: 8, bytesPerRow: 0, space: CGColorSpace(name: CGColorSpace.sRGB)!,
        bitmapInfo: CGImageAlphaInfo.noneSkipLast.rawValue
    ) else { fatalError("Could not allocate the installer background") }
    bitmap.scaleBy(x: CGFloat(scale), y: CGFloat(scale))
    NSGraphicsContext.saveGraphicsState()
    NSGraphicsContext.current = NSGraphicsContext(cgContext: bitmap, flipped: false)
    NSGraphicsContext.current?.imageInterpolation = .high
    photo.draw(in: NSRect(origin: .zero, size: canvas), from: .zero, operation: .copy, fraction: 1)

    let arrowY = canvas.height - 345
    let arrow = NSBezierPath()
    arrow.lineWidth = 2.5
    arrow.lineCapStyle = .round
    arrow.lineJoinStyle = .round
    arrow.move(to: NSPoint(x: 338, y: arrowY))
    arrow.line(to: NSPoint(x: 381, y: arrowY))
    arrow.move(to: NSPoint(x: 373, y: arrowY + 8))
    arrow.line(to: NSPoint(x: 381, y: arrowY))
    arrow.line(to: NSPoint(x: 373, y: arrowY - 8))
    ink.setStroke()
    arrow.stroke()

    let instruction = "Drag Tenure into Applications." as NSString
    let style: [NSAttributedString.Key: Any] = [
        .font: NSFont.systemFont(ofSize: 16, weight: .medium),
        .foregroundColor: ink,
    ]
    let size = instruction.size(withAttributes: style)
    // Keep the instruction above the icons, clear of Finder's optional path bar.
    instruction.draw(at: NSPoint(x: (canvas.width - size.width) / 2, y: 180), withAttributes: style)
    NSGraphicsContext.restoreGraphicsState()

    let rep = NSBitmapImageRep(cgImage: bitmap.makeImage()!)
    rep.size = canvas
    let file = scale == 1 ? "background.png" : "background@2x.png"
    try rep.representation(using: .png, properties: [:])!.write(to: output.appendingPathComponent(file))
}
