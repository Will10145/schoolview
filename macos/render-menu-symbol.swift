import AppKit
import CoreGraphics
import Foundation

let side = 44
let byteCount = side * side * 4
let pixels = UnsafeMutablePointer<UInt8>.allocate(capacity: byteCount)
defer { pixels.deallocate() }
pixels.initialize(repeating: 0, count: byteCount)

let info = CGBitmapInfo(rawValue: CGImageAlphaInfo.premultipliedLast.rawValue)
    .union(.byteOrder32Big)
guard let context = CGContext(
    data: pixels,
    width: side,
    height: side,
    bitsPerComponent: 8,
    bytesPerRow: side * 4,
    space: CGColorSpaceCreateDeviceRGB(),
    bitmapInfo: info.rawValue
), let symbol = NSImage(systemSymbolName: "graduationcap", accessibilityDescription: "Schoolview"),
   let image = symbol.cgImage(forProposedRect: nil, context: nil, hints: nil) else {
    fputs("Could not render the graduationcap SF Symbol.\n", stderr)
    exit(1)
}

context.clear(CGRect(x: 0, y: 0, width: side, height: side))
context.interpolationQuality = .high
context.draw(image, in: CGRect(x: 2, y: 2, width: side - 4, height: side - 4))

for offset in stride(from: 0, to: byteCount, by: 4) where pixels[offset + 3] != 0 {
    pixels[offset] = 255
    pixels[offset + 1] = 255
    pixels[offset + 2] = 255
}

FileHandle.standardOutput.write(Data(bytes: pixels, count: byteCount))
