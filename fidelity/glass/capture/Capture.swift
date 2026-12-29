// The camera of the glass harness: one window of one process, as the
// window server composed it, written as a PNG.
//
// Both sides of the harness are captured by this program, so whatever
// the capture does to a pixel it does to both. It asks for sRGB, leaves
// the cursor and the window's shadow out, and takes the window at the
// scale of the screen it is on.
//
//   glass-capture --pid 1234 --out shot.png [--steady 20]
//   glass-capture --probe screen
//
// A material may still be settling when the window comes up, so the
// capture repeats until two frames in a row hold the same bytes, `--steady`
// tries at most. It prints one line of tab-separated `key=value` pairs:
// the size, the scale, how many frames it took and, when the picture
// never settled, the largest channel difference between the last two.
//
// `--probe screen` captures nothing: it says what the main screen is and
// which settings of the system change how its glass is drawn.
//
// The process that runs it needs the Screen Recording permission.

import AppKit
import ScreenCaptureKit

struct Failure: Error, CustomStringConvertible {
    let description: String
    init(_ description: String) { self.description = description }
}

func arguments() -> [String: String] {
    var table: [String: String] = [:]
    var rest = CommandLine.arguments.dropFirst().makeIterator()
    while let name = rest.next() {
        guard name.hasPrefix("--"), let value = rest.next() else {
            fputs("glass-capture: `\(name)` wants a value\n", stderr)
            exit(2)
        }
        table[String(name.dropFirst(2))] = value
    }
    return table
}

/// The frame as straight RGBA bytes, top row first — what the PNG holds.
func bytes(of image: CGImage) throws -> [UInt8] {
    guard let space = CGColorSpace(name: CGColorSpace.sRGB) else { throw Failure("no sRGB") }
    var pixels = [UInt8](repeating: 0, count: image.width * image.height * 4)
    let drawn = pixels.withUnsafeMutableBytes { buffer -> Bool in
        guard let context = CGContext(
            data: buffer.baseAddress,
            width: image.width,
            height: image.height,
            bitsPerComponent: 8,
            bytesPerRow: image.width * 4,
            space: space,
            bitmapInfo: CGImageAlphaInfo.premultipliedLast.rawValue
        ) else { return false }
        context.interpolationQuality = .none
        context.setBlendMode(.copy)
        context.draw(image, in: CGRect(x: 0, y: 0, width: image.width, height: image.height))
        return true
    }
    guard drawn else { throw Failure("could not read the frame") }
    return pixels
}

@main
struct Capture {
    static func main() async {
        do {
            try await run()
        } catch {
            fputs("glass-capture: \(error)\n", stderr)
            exit(1)
        }
    }

    static func run() async throws {
        let asked = arguments()
        // a command-line program has no connection to the window server
        // until something asks for one, and the capture asserts on it
        let app = await MainActor.run { NSApplication.shared }
        _ = app
        if asked["probe"] != nil {
            try await probe()
            return
        }
        guard let pidText = asked["pid"], let pid = Int32(pidText), let out = asked["out"] else {
            throw Failure("usage: glass-capture --pid PID --out FILE [--steady TRIES]")
        }
        let tries = max(Int(asked["steady"] ?? "20") ?? 20, 2)

        // a program may say it is ready a moment before the window server
        // has its window, so the camera looks for a while before giving up
        // — and a window grows into place as it opens, so the one it takes is
        // the one whose frame has stopped moving
        var found: SCWindow?
        var still = 0
        for _ in 0..<20 {
            let content = try await SCShareableContent.excludingDesktopWindows(false, onScreenWindowsOnly: true)
            let owned = content.windows.filter {
                $0.owningApplication?.processID == pid && $0.windowLayer == 0 && $0.frame.width > 40
            }
            let largest = owned.max(by: { $0.frame.width * $0.frame.height < $1.frame.width * $1.frame.height })
            still = (largest != nil && largest?.frame == found?.frame) ? still + 1 : 0
            found = largest
            if still >= 2 { break }
            try await Task.sleep(nanoseconds: 200_000_000)
        }
        guard let window = found else {
            throw Failure("process \(pid) has no window on screen")
        }
        let filter = SCContentFilter(desktopIndependentWindow: window)
        let scale = CGFloat(filter.pointPixelScale)
        let config = SCStreamConfiguration()
        config.width = Int((filter.contentRect.width * scale).rounded())
        config.height = Int((filter.contentRect.height * scale).rounded())
        config.showsCursor = false
        config.ignoreShadowsSingleWindow = true
        config.scalesToFit = false
        config.colorSpaceName = CGColorSpace.sRGB
        config.pixelFormat = kCVPixelFormatType_32BGRA

        var last: (image: CGImage, pixels: [UInt8])?
        var taken = 0
        var settled = false
        var noise = 0
        while taken < tries {
            let image = try await SCScreenshotManager.captureImage(contentFilter: filter, configuration: config)
            let pixels = try bytes(of: image)
            taken += 1
            if let before = last, before.pixels.count == pixels.count {
                if before.pixels == pixels {
                    settled = true
                    last = (image, pixels)
                    break
                }
                noise = zip(before.pixels, pixels).reduce(0) { max($0, abs(Int($1.0) - Int($1.1))) }
            }
            last = (image, pixels)
            try await Task.sleep(nanoseconds: 120_000_000)
        }
        guard let frame = last else { throw Failure("no frame") }

        let url = URL(fileURLWithPath: out) as CFURL
        guard let destination = CGImageDestinationCreateWithURL(url, "public.png" as CFString, 1, nil) else {
            throw Failure("cannot write \(out)")
        }
        CGImageDestinationAddImage(destination, frame.image, nil)
        guard CGImageDestinationFinalize(destination) else { throw Failure("cannot write \(out)") }

        let space = (frame.image.colorSpace?.name as String?) ?? "?"
        let fields = [
            "width=\(frame.image.width)",
            "height=\(frame.image.height)",
            "scale=\(scale)",
            "frames=\(taken)",
            "settled=\(settled)",
            "noise=\(settled ? 0 : noise)",
            "space=\(space)",
        ]
        print(fields.joined(separator: "\t"))
    }

    /// The main screen, and the settings that change the system's glass.
    @MainActor
    static func probe() throws {
        guard let screen = NSScreen.screens.first else { throw Failure("no screen") }
        let workspace = NSWorkspace.shared
        let fields = [
            "scale=\(screen.backingScaleFactor)",
            "screen=\(screen.localizedName)",
            "space=\(screen.colorSpace?.localizedName ?? "?")",
            "reduce_transparency=\(workspace.accessibilityDisplayShouldReduceTransparency)",
            "increase_contrast=\(workspace.accessibilityDisplayShouldIncreaseContrast)",
            "macos=\(ProcessInfo.processInfo.operatingSystemVersionString)",
        ]
        print(fields.joined(separator: "\t"))
    }
}
