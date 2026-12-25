// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT
//
// Shows a non-blocking floating setup guide beside Rex or macOS System Settings.
// Vapor launches this helper when a setting must be turned on in another window,
// writes one-line JSON orders to stdin (`done`, `close`), and closes stdin when
// the step ends or Vapor exits so the card never lingers.

import AVFoundation
import AppKit
import CoreGraphics

private let accentOrange = NSColor(srgbRed: 232.0 / 255.0, green: 93.0 / 255.0, blue: 42.0 / 255.0, alpha: 1.0)
private let switchGreen = NSColor(srgbRed: 52.0 / 255.0, green: 199.0 / 255.0, blue: 89.0 / 255.0, alpha: 1.0)
private let cardWidth: CGFloat = 324.0
private let maxLifetimeSeconds: TimeInterval = 300.0

struct GuideSpec {
    let id: String
    let eyebrow: String
    let title: String
    let why: String
    let breadcrumb: String
    let settingName: String
    let keycap: String?
    let steps: [String]
    let doneTitle: String
    let doneSubtitle: String
    let targetBundleIds: [String]
    let targetNames: [String]
    let activateTargetOnLaunch: Bool
    let watchMicrophoneAuth: Bool

    static func forTopic(_ topic: String) -> GuideSpec? {
        switch topic {
        case "rex-remote-control":
            return GuideSpec(
                id: topic,
                eyebrow: "Vapor setup",
                title: "Turn on Remote Control in Rex",
                why: "Vapor opens each session and mission in its own Rex group. Remote Control lets Vapor switch straight to it.",
                breadcrumb: "Settings › General",
                settingName: "Remote Control",
                keycap: "⌘,",
                steps: [
                    "Press ⌘, in Rex to open Settings.",
                    "Open General and switch on Remote Control.",
                    "This card closes automatically once it is on.",
                ],
                doneTitle: "Remote Control is on",
                doneSubtitle: "Vapor can switch straight to sessions you open in Rex.",
                targetBundleIds: ["com.superlogical.rex"],
                targetNames: ["Rex"],
                activateTargetOnLaunch: true,
                watchMicrophoneAuth: false
            )
        case "macos-microphone":
            return GuideSpec(
                id: topic,
                eyebrow: "Vapor voice",
                title: "Allow microphone for Vapor",
                why: "Vapor runs inside Rex Server, so macOS lists microphone access under Rex Server.",
                breadcrumb: "Privacy & Security › Microphone",
                settingName: "Rex Server",
                keycap: nil,
                steps: [
                    "Find Rex Server in System Settings.",
                    "Turn the switch on to allow the microphone.",
                    "Return to Vapor and press F2 to speak.",
                ],
                doneTitle: "Microphone is allowed",
                doneSubtitle: "Return to Vapor and press F2 to speak.",
                targetBundleIds: ["com.apple.systempreferences"],
                targetNames: ["System Settings", "System Preferences"],
                activateTargetOnLaunch: false,
                watchMicrophoneAuth: true
            )
        default:
            return nil
        }
    }
}

/// Computes a non-overlapping placement beside `target` inside `visible`.
/// Returns an origin that never overlaps `target` when room exists on any side,
/// and falls back to the bottom-right corner of `visible` for fullscreen windows.
func computeAnchorOrigin(
    cardSize: CGSize,
    target: CGRect?,
    visible: CGRect,
    gap: CGFloat = 14.0,
    margin: CGFloat = 16.0
) -> CGPoint {
    let clamped = { (pt: CGPoint) -> CGPoint in
        let minX = visible.minX + margin
        let maxX = max(minX, visible.maxX - cardSize.width - margin)
        let minY = visible.minY + margin
        let maxY = max(minY, visible.maxY - cardSize.height - margin)
        return CGPoint(
            x: min(max(pt.x, minX), maxX),
            y: min(max(pt.y, minY), maxY)
        )
    }

    guard let target else {
        return clamped(CGPoint(
            x: visible.maxX - cardSize.width - margin,
            y: visible.minY + margin
        ))
    }

    let topAlignedY = min(
        max(target.maxY - cardSize.height, visible.minY + margin),
        visible.maxY - cardSize.height - margin
    )

    // 1. Right of target window
    let rightX = target.maxX + gap
    if rightX + cardSize.width <= visible.maxX - margin {
        return clamped(CGPoint(x: rightX, y: topAlignedY))
    }

    // 2. Left of target window
    let leftX = target.minX - gap - cardSize.width
    if leftX >= visible.minX + margin {
        return clamped(CGPoint(x: leftX, y: topAlignedY))
    }

    // 3. Above target window
    let aboveY = target.maxY + gap
    if aboveY + cardSize.height <= visible.maxY - margin {
        return clamped(CGPoint(x: target.maxX - cardSize.width, y: aboveY))
    }

    // 4. Below target window
    let belowY = target.minY - gap - cardSize.height
    if belowY >= visible.minY + margin {
        return clamped(CGPoint(x: target.maxX - cardSize.width, y: belowY))
    }

    // 5. Fullscreen or maximized fallback: bottom-right corner keeps central toggles clear.
    return clamped(CGPoint(
        x: visible.maxX - cardSize.width - margin,
        y: visible.minY + margin
    ))
}

enum Order: Equatable {
    case close
    case done(String?)
}

func parseOrder(_ data: Data) -> Order? {
    guard let text = String(data: data, encoding: .utf8)?.trimmingCharacters(in: .whitespacesAndNewlines),
          !text.isEmpty
    else { return nil }
    if text == "close" { return .close }
    if text == "done" { return .done(nil) }
    if let json = try? JSONSerialization.jsonObject(with: data) as? [String: Any],
       let kind = json["is"] as? String
    {
        switch kind {
        case "done": return .done(json["summary"] as? String)
        case "close": return .close
        default: return nil
        }
    }
    return nil
}

func runSelfTest() -> Int32 {
    guard GuideSpec.forTopic("rex-remote-control") != nil,
          GuideSpec.forTopic("macos-microphone") != nil,
          GuideSpec.forTopic("unknown") == nil
    else {
        return 1
    }
    guard parseOrder(Data("close".utf8)) == .close,
          parseOrder(Data("done".utf8)) == .done(nil),
          parseOrder(Data("{\"is\":\"done\",\"summary\":\"Remote Control is on\"}".utf8))
              == .done("Remote Control is on"),
          parseOrder(Data("{\"is\":\"close\"}".utf8)) == .close,
          parseOrder(Data("garbage".utf8)) == nil
    else {
        return 6
    }
    let visible = CGRect(x: 0, y: 0, width: 1440, height: 875)
    let card = CGSize(width: cardWidth, height: 260)

    // Window in center: places to the right without overlapping.
    let center = CGRect(x: 200, y: 200, width: 700, height: 500)
    let right = computeAnchorOrigin(cardSize: card, target: center, visible: visible)
    guard right.x >= center.maxX, !CGRect(origin: right, size: card).intersects(center) else {
        return 2
    }

    // Window flush right: flips to the left without overlapping.
    let flushRight = CGRect(x: 740, y: 200, width: 700, height: 500)
    let left = computeAnchorOrigin(cardSize: card, target: flushRight, visible: visible)
    guard left.x + card.width <= flushRight.minX, !CGRect(origin: left, size: card).intersects(flushRight) else {
        return 3
    }

    // Fullscreen window: lands inside visible bottom-right margin.
    let full = computeAnchorOrigin(cardSize: card, target: visible, visible: visible)
    guard full.x >= visible.minX, full.x + card.width <= visible.maxX,
          full.y >= visible.minY, full.y + card.height <= visible.maxY
    else {
        return 4
    }

    // Nil target: still inside visible bounds.
    let fallback = computeAnchorOrigin(cardSize: card, target: nil, visible: visible)
    guard fallback.x >= visible.minX, fallback.x + card.width <= visible.maxX else {
        return 5
    }

    let msg = "{\"is\":\"ok\"}\n"
    msg.utf8CString.withUnsafeBufferPointer { buf in
        if let base = buf.baseAddress {
            _ = write(1, base, max(0, buf.count - 1))
        }
    }
    return 0
}

private let stdoutLock = NSLock()
private func emit(_ what: String) {
    let line = "{\"is\":\"\(what)\"}\n"
    stdoutLock.withLock {
        let bytes = Array(line.utf8)
        bytes.withUnsafeBufferPointer { buf in
            if let base = buf.baseAddress {
                _ = write(1, base, buf.count)
            }
        }
    }
}

/// Visual effect surface whose border color tracks Dark/Light Mode changes live.
final class CardSurfaceView: NSVisualEffectView {
    override func viewDidChangeEffectiveAppearance() {
        super.viewDidChangeEffectiveAppearance()
        updateBorder()
    }

    func updateBorder() {
        effectiveAppearance.performAsCurrentDrawingAppearance {
            layer?.borderColor = NSColor.separatorColor.withAlphaComponent(0.55).cgColor
        }
    }
}

/// Non-activating floating panel that never steals focus or keyboard shortcuts.
final class GuidePanel: NSPanel {
    override var canBecomeKey: Bool { false }
    override var canBecomeMain: Bool { false }
}

/// Close button that responds to the first click even while the panel is non-activating.
final class FirstClickButton: NSButton {
    override func acceptsFirstMouse(for event: NSEvent?) -> Bool { true }
}

private func makeSpacer() -> NSView {
    let view = NSView()
    view.setContentHuggingPriority(.init(1), for: .horizontal)
    view.setContentHuggingPriority(.init(1), for: .vertical)
    view.setContentCompressionResistancePriority(.init(1), for: .horizontal)
    return view
}

/// Native vector macOS toggle switch (ON state) with a subtle Vapor orange ring.
final class ToggleGraphicView: NSView {
    override init(frame frameRect: NSRect) {
        super.init(frame: frameRect)
        translatesAutoresizingMaskIntoConstraints = false
        setContentHuggingPriority(.required, for: .horizontal)
        setContentHuggingPriority(.required, for: .vertical)
        setContentCompressionResistancePriority(.required, for: .horizontal)
        setContentCompressionResistancePriority(.required, for: .vertical)
        NSLayoutConstraint.activate([
            widthAnchor.constraint(equalToConstant: 40),
            heightAnchor.constraint(equalToConstant: 24),
        ])
    }

    required init?(coder: NSCoder) { fatalError() }

    override var intrinsicContentSize: NSSize { NSSize(width: 40, height: 24) }

    override func draw(_ dirtyRect: NSRect) {
        let trackRect = NSRect(x: 2, y: 2, width: bounds.width - 4, height: bounds.height - 4)
        let radius = trackRect.height / 2.0

        // Subtle focus ring around the switch to draw the eye to the target control.
        let ringRect = trackRect.insetBy(dx: -1.5, dy: -1.5)
        let ringPath = NSBezierPath(roundedRect: ringRect, xRadius: radius + 1.5, yRadius: radius + 1.5)
        accentOrange.withAlphaComponent(0.35).setStroke()
        ringPath.lineWidth = 1.5
        ringPath.stroke()

        // Green ON capsule.
        let trackPath = NSBezierPath(roundedRect: trackRect, xRadius: radius, yRadius: radius)
        switchGreen.setFill()
        trackPath.fill()

        // White knob on the right with subtle shadow.
        let knobInset: CGFloat = 2.0
        let knobDia = trackRect.height - knobInset * 2.0
        let knobRect = NSRect(
            x: trackRect.maxX - knobInset - knobDia,
            y: trackRect.minY + knobInset,
            width: knobDia,
            height: knobDia
        )
        NSGraphicsContext.saveGraphicsState()
        let shadow = NSShadow()
        shadow.shadowColor = NSColor.black.withAlphaComponent(0.24)
        shadow.shadowOffset = NSSize(width: 0, height: -1)
        shadow.shadowBlurRadius = 2.0
        shadow.set()
        NSColor.white.setFill()
        NSBezierPath(ovalIn: knobRect).fill()
        NSGraphicsContext.restoreGraphicsState()
    }
}

/// Small orange status dot in the card header.
final class DotView: NSView {
    var color: NSColor {
        didSet { needsDisplay = true }
    }

    init(color: NSColor) {
        self.color = color
        super.init(frame: NSRect(x: 0, y: 0, width: 8, height: 8))
        translatesAutoresizingMaskIntoConstraints = false
        setContentHuggingPriority(.required, for: .horizontal)
        setContentHuggingPriority(.required, for: .vertical)
        setContentCompressionResistancePriority(.required, for: .horizontal)
        setContentCompressionResistancePriority(.required, for: .vertical)
        NSLayoutConstraint.activate([
            widthAnchor.constraint(equalToConstant: 8),
            heightAnchor.constraint(equalToConstant: 8),
        ])
    }

    required init?(coder: NSCoder) { fatalError() }

    override var intrinsicContentSize: NSSize { NSSize(width: 8, height: 8) }

    override func draw(_ dirtyRect: NSRect) {
        color.setFill()
        NSBezierPath(ovalIn: bounds).fill()
    }
}

/// Crisp rounded keycap badge for shortcuts like `⌘,`.
final class KeycapView: NSView {
    private let label: NSTextField

    init(text: String) {
        label = NSTextField(labelWithString: text)
        super.init(frame: .zero)
        wantsLayer = true
        translatesAutoresizingMaskIntoConstraints = false
        setContentHuggingPriority(.required, for: .horizontal)
        setContentHuggingPriority(.required, for: .vertical)
        setContentCompressionResistancePriority(.required, for: .horizontal)
        setContentCompressionResistancePriority(.required, for: .vertical)
        layer?.cornerRadius = 5
        layer?.borderWidth = 1
        label.font = .monospacedSystemFont(ofSize: 11, weight: .semibold)
        label.textColor = .labelColor
        label.translatesAutoresizingMaskIntoConstraints = false
        addSubview(label)
        NSLayoutConstraint.activate([
            label.leadingAnchor.constraint(equalTo: leadingAnchor, constant: 6),
            label.trailingAnchor.constraint(equalTo: trailingAnchor, constant: -6),
            label.topAnchor.constraint(equalTo: topAnchor, constant: 2),
            label.bottomAnchor.constraint(equalTo: bottomAnchor, constant: -2),
        ])
        updateColors()
    }

    required init?(coder: NSCoder) { fatalError() }

    override func viewDidChangeEffectiveAppearance() {
        super.viewDidChangeEffectiveAppearance()
        updateColors()
    }

    private func updateColors() {
        effectiveAppearance.performAsCurrentDrawingAppearance {
            layer?.backgroundColor = NSColor.controlBackgroundColor.withAlphaComponent(0.9).cgColor
            layer?.borderColor = NSColor.separatorColor.cgColor
        }
    }
}

/// Rounded inset settings preview card showing the exact toggle row to flip.
final class PreviewBoxView: NSView {
    init(breadcrumb: String, settingName: String, keycap: String?) {
        super.init(frame: .zero)
        wantsLayer = true
        layer?.cornerRadius = 9
        layer?.borderWidth = 1

        let crumb = NSTextField(labelWithString: breadcrumb)
        crumb.font = .systemFont(ofSize: 11, weight: .medium)
        crumb.textColor = .secondaryLabelColor
        crumb.translatesAutoresizingMaskIntoConstraints = false

        let name = NSTextField(labelWithString: settingName)
        name.font = .systemFont(ofSize: 13, weight: .semibold)
        name.textColor = .labelColor
        name.translatesAutoresizingMaskIntoConstraints = false

        let toggle = ToggleGraphicView()
        toggle.translatesAutoresizingMaskIntoConstraints = false

        let topRow = NSStackView(views: [crumb])
        topRow.orientation = .horizontal
        topRow.alignment = .centerY
        topRow.spacing = 6
        topRow.translatesAutoresizingMaskIntoConstraints = false
        if let keycap {
            topRow.addArrangedSubview(makeSpacer())
            topRow.addArrangedSubview(KeycapView(text: keycap))
        }

        let toggleRow = NSStackView(views: [name, makeSpacer(), toggle])
        toggleRow.orientation = .horizontal
        toggleRow.alignment = .centerY
        toggleRow.translatesAutoresizingMaskIntoConstraints = false

        let stack = NSStackView(views: [topRow, toggleRow])
        stack.orientation = .vertical
        stack.alignment = .leading
        stack.spacing = 8
        stack.translatesAutoresizingMaskIntoConstraints = false
        addSubview(stack)

        NSLayoutConstraint.activate([
            stack.leadingAnchor.constraint(equalTo: leadingAnchor, constant: 12),
            stack.trailingAnchor.constraint(equalTo: trailingAnchor, constant: -12),
            stack.topAnchor.constraint(equalTo: topAnchor, constant: 10),
            stack.bottomAnchor.constraint(equalTo: bottomAnchor, constant: -10),
            topRow.widthAnchor.constraint(equalTo: stack.widthAnchor),
            toggleRow.widthAnchor.constraint(equalTo: stack.widthAnchor),
        ])
        updateColors()
    }

    required init?(coder: NSCoder) { fatalError() }

    override func viewDidChangeEffectiveAppearance() {
        super.viewDidChangeEffectiveAppearance()
        updateColors()
    }

    private func updateColors() {
        effectiveAppearance.performAsCurrentDrawingAppearance {
            layer?.backgroundColor = NSColor.quaternaryLabelColor.withAlphaComponent(0.14).cgColor
            layer?.borderColor = NSColor.separatorColor.withAlphaComponent(0.55).cgColor
        }
    }
}

final class GuideController: NSObject, NSApplicationDelegate, NSWindowDelegate {
    private let spec: GuideSpec
    private var panel: GuidePanel?
    private var contentStack: NSStackView?
    private var dotView: DotView?
    private var trackTimer: Timer?
    private var timeoutTimer: Timer?
    private var userDragged = false
    private var programmaticMoves = 0
    private var finishing = false
    private var closing = false
    private var initialMicStatus: AVAuthorizationStatus = .notDetermined

    init(spec: GuideSpec) {
        self.spec = spec
        super.init()
    }

    func applicationDidFinishLaunching(_ notification: Notification) {
        if spec.watchMicrophoneAuth {
            initialMicStatus = AVCaptureDevice.authorizationStatus(for: .audio)
        }
        if spec.activateTargetOnLaunch {
            activateTargetIfNeeded()
        }
        buildPanel()
        positionPanel(animated: false)
        showPanel()
        startStdinWatcher()
        startTrackingTimer()
        timeoutTimer = Timer.scheduledTimer(withTimeInterval: maxLifetimeSeconds, repeats: false) { [weak self] _ in
            self?.fadeOutAndExit()
        }
    }

    private func activateTargetIfNeeded() {
        guard let target = findTargetApp() else { return }
        if !target.isActive {
            target.activate()
        }
    }

    private func findTargetApp() -> NSRunningApplication? {
        for bundleId in spec.targetBundleIds {
            if let app = NSRunningApplication.runningApplications(withBundleIdentifier: bundleId).first {
                return app
            }
        }
        for app in NSWorkspace.shared.runningApplications {
            if let name = app.localizedName, spec.targetNames.contains(name) {
                return app
            }
        }
        return nil
    }

    /// Reads the target app's frontmost layer-0 window frame in AppKit screen coordinates.
    /// Uses CGWindowListCopyWindowInfo with owner PID only, which requires no special macOS permissions.
    private func targetWindowRect() -> (CGRect, NSScreen)? {
        guard let app = findTargetApp(),
              let primaryScreen = NSScreen.screens.first,
              let list = CGWindowListCopyWindowInfo([.optionOnScreenOnly, .excludeDesktopElements], kCGNullWindowID) as? [[String: Any]]
        else {
            return nil
        }
        let pid = app.processIdentifier
        let primaryMaxY = primaryScreen.frame.maxY
        for info in list {
            guard let ownerPid = info[kCGWindowOwnerPID as String] as? pid_t, ownerPid == pid,
                  let layer = info[kCGWindowLayer as String] as? Int, layer == 0,
                  let alpha = info[kCGWindowAlpha as String] as? Double, alpha > 0.05,
                  let boundsDict = info[kCGWindowBounds as String] as? NSDictionary,
                  let cgRect = CGRect(dictionaryRepresentation: boundsDict),
                  cgRect.width >= 200, cgRect.height >= 150
            else {
                continue
            }
            let appKitRect = CGRect(
                x: cgRect.origin.x,
                y: primaryMaxY - cgRect.origin.y - cgRect.height,
                width: cgRect.width,
                height: cgRect.height
            )
            let center = CGPoint(x: appKitRect.midX, y: appKitRect.midY)
            let screen = NSScreen.screens.first(where: { $0.frame.contains(center) })
                ?? NSScreen.screens.max(by: { lhs, rhs in
                    let la = lhs.frame.intersection(appKitRect)
                    let ra = rhs.frame.intersection(appKitRect)
                    return (la.width * la.height) < (ra.width * ra.height)
                })
                ?? primaryScreen
            return (appKitRect, screen)
        }
        return nil
    }

    private func buildPanel() {
        let panel = GuidePanel(
            contentRect: NSRect(x: 0, y: 0, width: cardWidth, height: 240),
            styleMask: [.nonactivatingPanel, .borderless, .fullSizeContentView],
            backing: .buffered,
            defer: false
        )
        panel.delegate = self
        panel.level = .floating
        panel.isFloatingPanel = true
        panel.hidesOnDeactivate = false
        panel.becomesKeyOnlyIfNeeded = true
        panel.isOpaque = false
        panel.backgroundColor = .clear
        panel.hasShadow = true
        panel.isMovableByWindowBackground = true
        panel.collectionBehavior = [.canJoinAllSpaces, .fullScreenAuxiliary, .transient, .ignoresCycle]

        let surface = CardSurfaceView()
        surface.material = .popover
        surface.blendingMode = .behindWindow
        surface.state = .active
        surface.wantsLayer = true
        surface.layer?.cornerRadius = 14
        surface.layer?.masksToBounds = true
        surface.layer?.borderWidth = 1
        surface.updateBorder()

        let dot = DotView(color: accentOrange)
        dotView = dot

        let eyebrow = NSTextField(labelWithString: spec.eyebrow)
        eyebrow.font = .systemFont(ofSize: 11, weight: .semibold)
        eyebrow.textColor = .secondaryLabelColor

        let closeButton = FirstClickButton(title: "×", target: self, action: #selector(dismissClicked))
        closeButton.isBordered = false
        closeButton.font = .systemFont(ofSize: 16, weight: .medium)
        closeButton.contentTintColor = .secondaryLabelColor
        closeButton.setAccessibilityLabel("Close guide")
        closeButton.translatesAutoresizingMaskIntoConstraints = false
        NSLayoutConstraint.activate([
            closeButton.widthAnchor.constraint(equalToConstant: 22),
            closeButton.heightAnchor.constraint(equalToConstant: 22),
        ])

        let header = NSStackView(views: [dot, eyebrow, makeSpacer(), closeButton])
        header.orientation = .horizontal
        header.alignment = .centerY
        header.spacing = 6

        let body = NSStackView()
        body.orientation = .vertical
        body.alignment = .leading
        body.spacing = 10
        contentStack = body
        populateGuideBody(into: body)

        let root = NSStackView(views: [header, body])
        root.orientation = .vertical
        root.alignment = .leading
        root.spacing = 10
        root.translatesAutoresizingMaskIntoConstraints = false
        surface.addSubview(root)

        NSLayoutConstraint.activate([
            surface.widthAnchor.constraint(equalToConstant: cardWidth),
            root.leadingAnchor.constraint(equalTo: surface.leadingAnchor, constant: 16),
            root.trailingAnchor.constraint(equalTo: surface.trailingAnchor, constant: -16),
            root.topAnchor.constraint(equalTo: surface.topAnchor, constant: 13),
            root.bottomAnchor.constraint(equalTo: surface.bottomAnchor, constant: -14),
            header.widthAnchor.constraint(equalTo: root.widthAnchor),
            body.widthAnchor.constraint(equalTo: root.widthAnchor),
        ])

        panel.contentView = surface
        surface.layoutSubtreeIfNeeded()
        let fitting = surface.fittingSize
        panel.setContentSize(NSSize(width: cardWidth, height: fitting.height))
        self.panel = panel
    }

    private func populateGuideBody(into body: NSStackView) {
        let title = NSTextField(wrappingLabelWithString: spec.title)
        title.font = .systemFont(ofSize: 14, weight: .semibold)
        title.textColor = .labelColor
        title.preferredMaxLayoutWidth = cardWidth - 32

        let why = NSTextField(wrappingLabelWithString: spec.why)
        why.font = .systemFont(ofSize: 12)
        why.textColor = .secondaryLabelColor
        why.preferredMaxLayoutWidth = cardWidth - 32

        let preview = PreviewBoxView(
            breadcrumb: spec.breadcrumb,
            settingName: spec.settingName,
            keycap: spec.keycap
        )
        preview.translatesAutoresizingMaskIntoConstraints = false

        let stepsStack = NSStackView()
        stepsStack.orientation = .vertical
        stepsStack.alignment = .leading
        stepsStack.spacing = 5
        for (index, text) in spec.steps.enumerated() {
            let num = NSTextField(labelWithString: "\(index + 1).")
            num.font = .monospacedDigitSystemFont(ofSize: 12, weight: .semibold)
            num.textColor = accentOrange
            num.setContentHuggingPriority(.required, for: .horizontal)

            let step = NSTextField(wrappingLabelWithString: text)
            step.font = .systemFont(ofSize: 12)
            step.textColor = .labelColor
            step.preferredMaxLayoutWidth = cardWidth - 52

            let row = NSStackView(views: [num, step])
            row.orientation = .horizontal
            row.alignment = .top
            row.spacing = 6
            stepsStack.addArrangedSubview(row)
        }

        let foot = NSTextField(labelWithString: "Drag to move")
        foot.font = .systemFont(ofSize: 10.5)
        foot.textColor = .tertiaryLabelColor

        body.addArrangedSubview(title)
        body.addArrangedSubview(why)
        body.addArrangedSubview(preview)
        body.addArrangedSubview(stepsStack)
        body.addArrangedSubview(foot)
        preview.widthAnchor.constraint(equalTo: body.widthAnchor).isActive = true
    }

    private func showDoneState(summary: String?) {
        guard !finishing, !closing, let panel, let body = contentStack else { return }
        finishing = true
        trackTimer?.invalidate()
        timeoutTimer?.invalidate()

        dotView?.color = switchGreen
        for view in body.arrangedSubviews {
            body.removeArrangedSubview(view)
            view.removeFromSuperview()
        }

        let check = NSTextField(labelWithString: "✓")
        check.font = .systemFont(ofSize: 18, weight: .bold)
        check.textColor = switchGreen

        let title = NSTextField(wrappingLabelWithString: summary?.isEmpty == false ? summary! : spec.doneTitle)
        title.font = .systemFont(ofSize: 14, weight: .semibold)
        title.textColor = .labelColor
        title.preferredMaxLayoutWidth = cardWidth - 62

        let top = NSStackView(views: [check, title])
        top.orientation = .horizontal
        top.alignment = .centerY
        top.spacing = 8

        let sub = NSTextField(wrappingLabelWithString: spec.doneSubtitle)
        sub.font = .systemFont(ofSize: 12)
        sub.textColor = .secondaryLabelColor
        sub.preferredMaxLayoutWidth = cardWidth - 32

        body.addArrangedSubview(top)
        body.addArrangedSubview(sub)

        if let surface = panel.contentView {
            surface.layoutSubtreeIfNeeded()
            let newHeight = surface.fittingSize.height
            let frame = panel.frame
            let updated = NSRect(
                x: frame.origin.x,
                y: frame.maxY - newHeight,
                width: cardWidth,
                height: newHeight
            )
            programmaticMoves += 1
            if reduceMotion() {
                panel.setFrame(updated, display: true, animate: false)
                programmaticMoves = max(0, programmaticMoves - 1)
            } else {
                NSAnimationContext.runAnimationGroup { ctx in
                    ctx.duration = 0.18
                    panel.animator().setFrame(updated, display: true)
                } completionHandler: { [weak self] in
                    guard let self else { return }
                    self.programmaticMoves = max(0, self.programmaticMoves - 1)
                }
            }
        }

        DispatchQueue.main.asyncAfter(deadline: .now() + 1.3) { [weak self] in
            self?.fadeOutAndExit()
        }
    }

    private func showPanel() {
        guard let panel else { return }
        if reduceMotion() {
            panel.alphaValue = 1.0
            panel.orderFrontRegardless()
            return
        }
        panel.alphaValue = 0.0
        panel.orderFrontRegardless()
        NSAnimationContext.runAnimationGroup { ctx in
            ctx.duration = 0.16
            panel.animator().alphaValue = 1.0
        }
    }

    private func positionPanel(animated: Bool) {
        guard let panel, !userDragged, !finishing else { return }
        let targetInfo = targetWindowRect()
        let screen = targetInfo?.1 ?? NSScreen.main ?? NSScreen.screens.first
        guard let visible = screen?.visibleFrame else { return }
        let origin = computeAnchorOrigin(
            cardSize: panel.frame.size,
            target: targetInfo?.0,
            visible: visible
        )
        let current = panel.frame.origin
        if animated && hypot(origin.x - current.x, origin.y - current.y) < 24.0 {
            return
        }
        let nextFrame = NSRect(origin: origin, size: panel.frame.size)
        programmaticMoves += 1
        if animated && !reduceMotion() {
            NSAnimationContext.runAnimationGroup { ctx in
                ctx.duration = 0.18
                panel.animator().setFrame(nextFrame, display: true)
            } completionHandler: { [weak self] in
                guard let self else { return }
                self.programmaticMoves = max(0, self.programmaticMoves - 1)
            }
        } else {
            panel.setFrame(nextFrame, display: true)
            programmaticMoves = max(0, programmaticMoves - 1)
        }
    }

    private func startTrackingTimer() {
        trackTimer = Timer.scheduledTimer(withTimeInterval: 0.35, repeats: true) { [weak self] _ in
            guard let self else { return }
            self.positionPanel(animated: true)
            if self.spec.watchMicrophoneAuth, !self.finishing {
                let status = AVCaptureDevice.authorizationStatus(for: .audio)
                if status == .authorized && self.initialMicStatus != .authorized {
                    self.showDoneState(summary: nil)
                }
            }
        }
    }

    private func startStdinWatcher() {
        DispatchQueue.global(qos: .utility).async { [weak self] in
            var pending = Data()
            var chunk = [UInt8](repeating: 0, count: 512)
            while true {
                let count = read(0, &chunk, chunk.count)
                if count < 0 && errno == EINTR {
                    continue
                }
                if count <= 0 {
                    DispatchQueue.main.async { [weak self] in
                        guard let self, !self.finishing, !self.closing else { return }
                        self.panel?.orderOut(nil)
                        NSApp.terminate(nil)
                    }
                    return
                }
                pending.append(contentsOf: chunk[0..<count])
                while let nl = pending.firstIndex(of: 10) {
                    let line = pending.prefix(upTo: nl)
                    pending.removeSubrange(...nl)
                    self?.handleOrder(line)
                }
            }
        }
    }

    private func handleOrder(_ data: Data) {
        guard let order = parseOrder(data) else { return }
        switch order {
        case .close:
            DispatchQueue.main.async { [weak self] in self?.fadeOutAndExit() }
        case .done(let summary):
            DispatchQueue.main.async { [weak self] in self?.showDoneState(summary: summary) }
        }
    }

    @objc private func dismissClicked() {
        guard !closing else { return }
        emit("dismissed")
        fadeOutAndExit()
    }

    private func fadeOutAndExit() {
        guard !closing else { return }
        closing = true
        finishing = true
        trackTimer?.invalidate()
        timeoutTimer?.invalidate()
        guard let panel else {
            NSApp.terminate(nil)
            return
        }
        if reduceMotion() {
            panel.orderOut(nil)
            NSApp.terminate(nil)
            return
        }
        NSAnimationContext.runAnimationGroup { ctx in
            ctx.duration = 0.2
            panel.animator().alphaValue = 0.0
        } completionHandler: {
            panel.orderOut(nil)
            NSApp.terminate(nil)
        }
    }

    private func reduceMotion() -> Bool {
        NSWorkspace.shared.accessibilityDisplayShouldReduceMotion
    }

    func windowDidMove(_ notification: Notification) {
        if programmaticMoves == 0 && NSEvent.pressedMouseButtons != 0 {
            userDragged = true
        }
    }
}

var topicArg: String?
var selfTest = false
var index = 1
let args = CommandLine.arguments
while index < args.count {
    switch args[index] {
    case "--self-test":
        selfTest = true
        index += 1
    case "--topic":
        if index + 1 < args.count {
            topicArg = args[index + 1]
        }
        index += 2
    default:
        index += 1
    }
}

if selfTest {
    exit(runSelfTest())
}

guard let topic = topicArg, let spec = GuideSpec.forTopic(topic) else {
    exit(2)
}

let app = NSApplication.shared
app.setActivationPolicy(.accessory)
let controller = GuideController(spec: spec)
app.delegate = controller
app.run()
