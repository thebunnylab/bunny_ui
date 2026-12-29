// The reference side of the glass harness: the system's own Liquid Glass
// over a picture.
//
// It opens one window whose content is the picture, a device pixel for
// each pixel of the file, and lays one pane of `glassEffect` over it for
// each line of the scene. There is no text and no control: a pane is the
// material and nothing else, so what a capture differs by is the
// material.
//
//   glass-reference --scene shapes.tsv --background grid@2x.png \
//       --variant regular --scheme light [--screen 0] [--origin 120,120] \
//       [--focus take|leave]
//
// It prints one `ready` line of tab-separated `key=value` pairs once the
// window is up and then runs until it is killed.
//
// The system draws its glass in two ways: as a lens in the front window,
// and as a flat frosted sheet in every other. So the window takes the
// focus when it opens, says in its `ready` line whether it got it, and
// prints `resigned` the moment it loses it. `--focus leave` opens it
// behind, to look at the other material.

import AppKit
import SwiftUI

struct PaneSpec: Identifiable {
    let id: Int
    let name: String
    let x: CGFloat
    let y: CGFloat
    let width: CGFloat
    let height: CGFloat
    let radius: CGFloat
    let shape: String
}

struct SceneSpec {
    var width: CGFloat = 0
    var height: CGFloat = 0
    var panes: [PaneSpec] = []

    init(path: String) throws {
        let text = try String(contentsOfFile: path, encoding: .utf8)
        for line in text.split(separator: "\n") {
            let fields = line.split(separator: "\t", omittingEmptySubsequences: false).map(String.init)
            guard let kind = fields.first, !kind.isEmpty, !kind.hasPrefix("#") else { continue }
            func number(_ index: Int) throws -> CGFloat {
                guard index < fields.count, let value = Double(fields[index]) else {
                    throw Failure("scene: `\(line)` wants a number in column \(index + 1)")
                }
                return CGFloat(value)
            }
            switch kind {
            case "window":
                width = try number(1)
                height = try number(2)
            case "pane":
                guard fields.count == 8 else { throw Failure("scene: `\(line)` wants 8 columns") }
                panes.append(PaneSpec(
                    id: panes.count,
                    name: fields[1],
                    x: try number(2),
                    y: try number(3),
                    width: try number(4),
                    height: try number(5),
                    radius: try number(6),
                    shape: fields[7]
                ))
            default:
                throw Failure("scene: unknown line `\(line)`")
            }
        }
        guard width > 0, height > 0 else { throw Failure("scene: no `window` line") }
    }
}

struct Failure: Error, CustomStringConvertible {
    let description: String
    init(_ description: String) { self.description = description }
}

/// The pane's outline. Circular arcs everywhere: the harness measures the
/// material, and a continuous corner is a difference of shape.
func outline(_ pane: PaneSpec) -> AnyShape {
    switch pane.shape {
    case "capsule": return AnyShape(Capsule(style: .circular))
    case "circle": return AnyShape(Circle())
    default: return AnyShape(RoundedRectangle(cornerRadius: pane.radius, style: .circular))
    }
}

struct SceneView: View {
    let scene: SceneSpec
    let picture: CGImage
    let scale: CGFloat
    let glass: Glass?

    var body: some View {
        ZStack(alignment: .topLeading) {
            Image(decorative: picture, scale: scale)
                .interpolation(.none)
                .frame(width: scene.width, height: scene.height, alignment: .topLeading)
            if let glass {
                ForEach(scene.panes) { pane in
                    Color.clear
                        .frame(width: pane.width, height: pane.height)
                        .glassEffect(glass, in: outline(pane))
                        .offset(x: pane.x, y: pane.y)
                }
            }
        }
        .frame(width: scene.width, height: scene.height, alignment: .topLeading)
        .ignoresSafeArea()
    }
}

/// `--name value` pairs, as a table.
func arguments() -> [String: String] {
    var table: [String: String] = [:]
    var rest = CommandLine.arguments.dropFirst().makeIterator()
    while let name = rest.next() {
        guard name.hasPrefix("--"), let value = rest.next() else {
            fputs("glass-reference: `\(name)` wants a value\n", stderr)
            exit(2)
        }
        table[String(name.dropFirst(2))] = value
    }
    return table
}

func picture(at path: String) throws -> CGImage {
    let url = URL(fileURLWithPath: path) as CFURL
    guard let source = CGImageSourceCreateWithURL(url, nil),
          let image = CGImageSourceCreateImageAtIndex(source, 0, nil)
    else { throw Failure("background: \(path) is not a picture") }
    return image
}

@main
struct Reference {
    static func main() {
        do {
            try run()
        } catch {
            fputs("glass-reference: \(error)\n", stderr)
            exit(1)
        }
    }

    static func run() throws {
        let asked = arguments()
        guard let scenePath = asked["scene"], let backgroundPath = asked["background"] else {
            throw Failure("usage: glass-reference --scene FILE --background FILE [--variant regular|clear|none] [--scheme light|dark] [--screen N] [--origin X,Y] [--focus take|leave]")
        }
        let scene = try SceneSpec(path: scenePath)
        let image = try picture(at: backgroundPath)
        let glass: Glass? = switch asked["variant"] ?? "regular" {
        case "regular": .regular
        case "clear": .clear
        case "none": nil
        case let other: throw Failure("unknown variant `\(other)`")
        }
        let dark = (asked["scheme"] ?? "light") == "dark"
        // the system draws another material in a window that is not the
        // front one: its glass is measured in focus, and `leave` is there to
        // look at the other
        let takesFocus = (asked["focus"] ?? "take") == "take"

        let app = NSApplication.shared
        app.setActivationPolicy(.regular)
        app.appearance = NSAppearance(named: dark ? .darkAqua : .aqua)

        let screens = NSScreen.screens
        let index = Int(asked["screen"] ?? "0") ?? 0
        guard index < screens.count else { throw Failure("no screen \(index): there are \(screens.count)") }
        let screen = screens[index]
        let scale = screen.backingScaleFactor
        guard CGFloat(image.width) == scene.width * scale, CGFloat(image.height) == scene.height * scale else {
            throw Failure("background is \(image.width)x\(image.height) px, the scene wants \(Int(scene.width * scale))x\(Int(scene.height * scale)) at \(scale)x")
        }

        // the content's top left, from the screen's visible top left
        let origin = (asked["origin"] ?? "120,120").split(separator: ",").compactMap { Double($0) }
        guard origin.count == 2 else { throw Failure("--origin wants X,Y") }
        let visible = screen.visibleFrame
        let content = NSRect(
            x: visible.minX + origin[0],
            y: visible.maxY - origin[1] - scene.height,
            width: scene.width,
            height: scene.height
        )
        let window = NSWindow(contentRect: content, styleMask: [.titled], backing: .buffered, defer: false)
        window.title = "glass reference"
        window.isRestorable = false
        window.animationBehavior = .none
        window.isReleasedWhenClosed = false
        let host = NSHostingView(rootView: SceneView(scene: scene, picture: image, scale: scale, glass: glass))
        host.sizingOptions = []
        window.contentView = host
        window.setFrame(window.frameRect(forContentRect: content), display: true)
        if takesFocus {
            window.makeKeyAndOrderFront(nil)
            window.orderFrontRegardless()
            app.activate(ignoringOtherApps: true)
        } else {
            window.orderFrontRegardless()
        }

        // whoever captures the window must know the moment it stops being
        // the front one: from then on the picture is of another material
        let center = NotificationCenter.default
        let resigned: (Notification) -> Void = { _ in
            print("resigned")
            fflush(stdout)
        }
        _ = center.addObserver(forName: NSApplication.didResignActiveNotification, object: app, queue: .main, using: resigned)
        _ = center.addObserver(forName: NSWindow.didResignKeyNotification, object: window, queue: .main, using: resigned)

        DispatchQueue.main.asyncAfter(deadline: .now() + 0.4) {
            let layout = window.contentLayoutRect
            let space = window.screen?.colorSpace?.localizedName ?? "?"
            let fields = [
                "pid=\(ProcessInfo.processInfo.processIdentifier)",
                "scale=\(window.backingScaleFactor)",
                "content=\(Int(layout.width))x\(Int(layout.height))",
                "key=\(window.isKeyWindow)",
                "active=\(app.isActive)",
                "screen=\(window.screen?.localizedName ?? "?")",
                "space=\(space)",
            ]
            print("ready\t" + fields.joined(separator: "\t"))
            fflush(stdout)
        }
        app.run()
    }
}
