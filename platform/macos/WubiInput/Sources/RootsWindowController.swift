import Cocoa

/// Window showing the Wubi roots chart (`wubi-roots.jpg`), the macOS
/// counterpart of the Windows status-bar root-chart button.
final class RootsWindowController: NSObject {
    static let shared = RootsWindowController()
    private var window: NSWindow?

    private func locateImage() -> URL? {
        let fm = FileManager.default
        var candidates: [URL] = []
        if let bundled = Bundle.main.url(forResource: "wubi-roots", withExtension: "jpg") {
            candidates.append(bundled)
        }
        if let env = ProcessInfo.processInfo.environment["WUBI_ROOTS"], !env.isEmpty {
            candidates.append(URL(fileURLWithPath: env))
        }
        candidates.append(LexiconStore.supportDirectory().appendingPathComponent("wubi-roots.jpg"))
        return candidates.first { fm.fileExists(atPath: $0.path) }
    }

    func show() {
        if window == nil {
            buildWindow()
        }
        NSApp.activate(ignoringOtherApps: true)
        window?.makeKeyAndOrderFront(nil)
    }

    private func buildWindow() {
        let contentSize = NSSize(width: 960, height: 620)
        let contentView = NSView(frame: NSRect(origin: .zero, size: contentSize))

        if let url = locateImage(), let image = NSImage(contentsOf: url) {
            let imageView = NSImageView(frame: contentView.bounds)
            imageView.image = image
            imageView.imageScaling = .scaleProportionallyUpOrDown
            imageView.imageAlignment = .alignCenter
            imageView.autoresizingMask = [.width, .height]
            contentView.addSubview(imageView)
        } else {
            let label = NSTextField(labelWithString: "找不到 wubi-roots.jpg。\n请把它放到 ~/Library/Application Support/WubiInput/ 下。")
            label.alignment = .center
            label.frame = NSRect(x: 20, y: 260, width: 920, height: 80)
            contentView.addSubview(label)
        }

        let window = NSWindow(
            contentRect: NSRect(origin: .zero, size: contentSize),
            styleMask: [.titled, .closable, .miniaturizable, .resizable],
            backing: .buffered, defer: false)
        window.title = "五笔字型字根表"
        window.isReleasedWhenClosed = false
        window.contentView = contentView
        window.minSize = NSSize(width: 480, height: 320)
        window.center()
        self.window = window
    }
}
