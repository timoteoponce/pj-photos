// Draws the PJ Photos app icon and writes apps/macos/Resources/AppIcon.icns.
// Run: scripts/make-icon.sh (needs only the Xcode command line tools).
import AppKit

let out = CommandLine.arguments.dropFirst().first ?? "AppIcon.iconset"

func rgb(_ r: CGFloat, _ g: CGFloat, _ b: CGFloat, _ a: CGFloat = 1) -> CGColor {
    CGColor(srgbRed: r / 255, green: g / 255, blue: b / 255, alpha: a)
}

/// Draws the icon on a 1024×1024 canvas (macOS grid: 824pt tile, 100pt margin).
func draw(_ ctx: CGContext) {
    let space = CGColorSpace(name: CGColorSpace.sRGB)!
    let tile = CGRect(x: 100, y: 100, width: 824, height: 824)
    let tilePath = CGPath(roundedRect: tile, cornerWidth: 185, cornerHeight: 185, transform: nil)

    // Tile: soft drop shadow, then a dusk gradient.
    ctx.saveGState()
    ctx.setShadow(offset: CGSize(width: 0, height: -10), blur: 28, color: rgb(0, 0, 0, 0.35))
    ctx.addPath(tilePath); ctx.setFillColor(rgb(40, 30, 60)); ctx.fillPath()
    ctx.restoreGState()

    ctx.saveGState()
    ctx.addPath(tilePath); ctx.clip()
    let bg = CGGradient(colorsSpace: space, colors: [rgb(255, 176, 92), rgb(238, 92, 110), rgb(112, 70, 170)] as CFArray,
                        locations: [0, 0.55, 1])!
    ctx.drawLinearGradient(bg, start: CGPoint(x: 512, y: 924), end: CGPoint(x: 512, y: 100), options: [])
    ctx.restoreGState()

    // A print: white border, inset picture of hills under a sun.
    func photo(center: CGPoint, size: CGSize, angle: CGFloat, picture: Bool) {
        ctx.saveGState()
        ctx.translateBy(x: center.x, y: center.y)
        ctx.rotate(by: angle * .pi / 180)
        let card = CGRect(x: -size.width / 2, y: -size.height / 2, width: size.width, height: size.height)
        ctx.setShadow(offset: CGSize(width: 0, height: -14), blur: 30, color: rgb(40, 10, 50, 0.45))
        ctx.addPath(CGPath(roundedRect: card, cornerWidth: 30, cornerHeight: 30, transform: nil))
        ctx.setFillColor(rgb(255, 252, 246)); ctx.fillPath()
        ctx.setShadow(offset: .zero, blur: 0, color: nil)

        let pic = card.insetBy(dx: 30, dy: 30)
        let picPath = CGPath(roundedRect: pic, cornerWidth: 12, cornerHeight: 12, transform: nil)
        ctx.addPath(picPath); ctx.clip()
        if picture {
            let sky = CGGradient(colorsSpace: space, colors: [rgb(120, 196, 255), rgb(255, 214, 170)] as CFArray, locations: [0, 1])!
            ctx.drawLinearGradient(sky, start: CGPoint(x: 0, y: pic.maxY), end: CGPoint(x: 0, y: pic.minY), options: [])
            // Sun
            ctx.setFillColor(rgb(255, 230, 120))
            ctx.fillEllipse(in: CGRect(x: pic.maxX - 150, y: pic.maxY - 150, width: 92, height: 92))
            // Far hill
            let far = CGMutablePath()
            far.move(to: CGPoint(x: pic.minX, y: pic.minY + 120))
            far.addCurve(to: CGPoint(x: pic.maxX, y: pic.minY + 170),
                         control1: CGPoint(x: pic.minX + 140, y: pic.minY + 290),
                         control2: CGPoint(x: pic.maxX - 160, y: pic.minY + 60))
            far.addLine(to: CGPoint(x: pic.maxX, y: pic.minY)); far.addLine(to: CGPoint(x: pic.minX, y: pic.minY)); far.closeSubpath()
            ctx.addPath(far); ctx.setFillColor(rgb(96, 170, 120)); ctx.fillPath()
            // Near hill
            let near = CGMutablePath()
            near.move(to: CGPoint(x: pic.minX, y: pic.minY + 40))
            near.addCurve(to: CGPoint(x: pic.maxX, y: pic.minY + 110),
                          control1: CGPoint(x: pic.minX + 200, y: pic.minY + 40),
                          control2: CGPoint(x: pic.maxX - 120, y: pic.minY + 210))
            near.addLine(to: CGPoint(x: pic.maxX, y: pic.minY)); near.addLine(to: CGPoint(x: pic.minX, y: pic.minY)); near.closeSubpath()
            ctx.addPath(near); ctx.setFillColor(rgb(46, 128, 98)); ctx.fillPath()
        } else {
            let fill = CGGradient(colorsSpace: space, colors: [rgb(200, 170, 230), rgb(250, 190, 170)] as CFArray, locations: [0, 1])!
            ctx.drawLinearGradient(fill, start: CGPoint(x: 0, y: pic.maxY), end: CGPoint(x: 0, y: pic.minY), options: [])
        }
        ctx.restoreGState()
    }

    photo(center: CGPoint(x: 560, y: 560), size: CGSize(width: 480, height: 400), angle: 11, picture: false)
    photo(center: CGPoint(x: 484, y: 470), size: CGSize(width: 520, height: 440), angle: -6, picture: true)
}

func png(_ px: Int) -> Data {
    let rep = NSBitmapImageRep(bitmapDataPlanes: nil, pixelsWide: px, pixelsHigh: px, bitsPerSample: 8,
                               samplesPerPixel: 4, hasAlpha: true, isPlanar: false,
                               colorSpaceName: .deviceRGB, bytesPerRow: 0, bitsPerPixel: 0)!
    let g = NSGraphicsContext(bitmapImageRep: rep)!
    let ctx = g.cgContext
    ctx.scaleBy(x: CGFloat(px) / 1024, y: CGFloat(px) / 1024)
    ctx.interpolationQuality = .high
    draw(ctx)
    g.flushGraphics()
    return rep.representation(using: .png, properties: [:])!
}

try FileManager.default.createDirectory(atPath: out, withIntermediateDirectories: true)
for base in [16, 32, 128, 256, 512] {
    try png(base).write(to: URL(fileURLWithPath: "\(out)/icon_\(base)x\(base).png"))
    try png(base * 2).write(to: URL(fileURLWithPath: "\(out)/icon_\(base)x\(base)@2x.png"))
}
