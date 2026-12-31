// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

import AppKit
import CoreGraphics
import CoreText
import Foundation
import GhosttyVt

/// One signal per PTY. Dispatch merges bursts before the main queue sees them,
/// then AppKit coalesces invalidations until its next display pass.
@MainActor
final class TerminalRedraw {
    private let changes = DispatchSource.makeUserDataOrSource(queue: .main)
    private let invalidate: () -> Void
    private(set) var holdFallbackTimer: DispatchSourceTimer?

    init(engine: GhosttyTerminalEngine, invalidate: @escaping () -> Void) {
        self.invalidate = invalidate
        changes.setEventHandler { [weak self, weak engine] in
            // The reader may have started a synchronized update since the last signal.
            guard let engine else { return }
            self?.update(renderHeld: engine.isRenderHeld)
        }
        changes.activate()
    }

    deinit {
        changes.cancel()
        holdFallbackTimer?.cancel()
    }

    /// The reader keeps only the source. Dropping the owner cancels queued callbacks.
    var signal: () -> Void {
        { [changes] in changes.or(data: 1) }
    }

    func update(renderHeld: Bool) {
        if !renderHeld {
            holdFallbackTimer?.cancel()
            holdFallbackTimer = nil
            invalidate()
            return
        }
        guard holdFallbackTimer == nil else { return }
        let timer = DispatchSource.makeTimerSource(queue: .main)
        timer.schedule(deadline: .now() + 0.05)
        timer.setEventHandler { [weak self, weak timer] in
            guard let timer else { return }
            self?.expireRenderHold(timer)
        }
        holdFallbackTimer = timer
        timer.activate()
    }

    func expireRenderHold(_ timer: DispatchSourceTimer) {
        guard holdFallbackTimer === timer else { return }
        timer.cancel()
        holdFallbackTimer = nil
        invalidate()
    }
}

/// Retina CoreGraphics + CoreText terminal view backed by `GhosttyTerminalEngine`.
///
/// Renders 24-bit color, bold/italic/faint/underline/strikethrough styles, Kitty graphics
/// placements across all three z-layers, cursor shapes, mouse tracking, and IME keyboard input.
public final class TerminalCanvasView: NSView, NSTextInputClient, NSMenuItemValidation {
    public struct CellMetrics: Equatable {
        public let widthPt: CGFloat
        public let rawAdvancePt: CGFloat
        public let heightPt: CGFloat
        public let baselineOffsetPt: CGFloat
        public let scaleFactor: CGFloat

        public var widthPx: UInt32 {
            UInt32(max(1, (widthPt * scaleFactor).rounded()))
        }

        public var heightPx: UInt32 {
            UInt32(max(1, (heightPt * scaleFactor).rounded()))
        }

        public var batchKernPt: CGFloat {
            widthPt - rawAdvancePt
        }
    }

    public var onResizeGrid: ((UInt16, UInt16, UInt32, UInt32) -> Void)?
    public var onWriteInput: ((Data) -> Void)?
    public var onRequestOpenInRex: (() -> Void)?
    var onRequestMove: (() -> Void)?
    var onCompositionChange: ((Bool) -> Void)?
    var movingBetweenHosts = false
    /// Tests replace it, because the general pasteboard belongs to the person at this Mac.
    var pasteboard = NSPasteboard.general
    public var onRequestClosePopover: (() -> Void)?
    public var onRequestSizePreset: ((Int) -> Void)?
    public var onRequestQuit: (() -> Void)?

    public private(set) var metrics: CellMetrics
    public let contentPadding = CGPoint(x: 6, y: 4)

    private weak var engine: GhosttyTerminalEngine?
    private var imageCache: [KittyImageCacheKey: CGImage] = [:]
    private var regularFont: CTFont
    private var boldFont: CTFont
    private var italicFont: CTFont
    private var boldItalicFont: CTFont
    private var trackingArea: NSTrackingArea?

    private var scrollAccumulatorY: CGFloat = 0
    private var drawnFrame: UInt64?
    /// The latest event of a left press, set until the program has the release.
    private var drag: NSEvent?
    private var lastGridCols: UInt16 = 0
    private var lastGridRows: UInt16 = 0
    private var lastCursorCell: (x: UInt16, y: UInt16) = (0, 0)
    private var markedTextStorage = NSMutableAttributedString() {
        didSet {
            if (oldValue.length > 0) != hasMarkedText() { onCompositionChange?(hasMarkedText()) }
        }
    }
    private var markedSelection = NSRange(location: NSNotFound, length: 0)
    private var keyDownHandledByIME = false
    private var utf8Scratch = [UInt8](repeating: 0, count: 64)

    public init(frame frameRect: NSRect = .zero, fontSize: CGFloat = 12.5) {
        let fonts = Self.makeFonts(size: fontSize)
        self.regularFont = fonts.regular
        self.boldFont = fonts.bold
        self.italicFont = fonts.italic
        self.boldItalicFont = fonts.boldItalic
        self.metrics = Self.measureMetrics(font: fonts.regular, scaleFactor: 2.0)
        super.init(frame: frameRect)
        // AppKit can include the header in the dirty rect on macOS 14 and later.
        clipsToBounds = true
        wantsLayer = true
    }

    @available(*, unavailable)
    public required init?(coder: NSCoder) {
        fatalError("init(coder:) has not been implemented")
    }

    deinit {
        imageCache.removeAll(keepingCapacity: false)
    }

    public override var isFlipped: Bool { true }
    public override var acceptsFirstResponder: Bool { true }
    public override var isOpaque: Bool { true }

    public func attach(engine: GhosttyTerminalEngine) {
        resetPointer()
        drag = nil
        self.engine = engine
        imageCache.removeAll(keepingCapacity: false)
        let metricsChanged = refreshMetricsIfNeeded()
        engine.setAppearance(isDark: effectiveAppearanceIsDark)
        let grid = computeGridSize(for: bounds.size)
        let gridChanged = (grid.cols != lastGridCols || grid.rows != lastGridRows)
        lastGridCols = grid.cols
        lastGridRows = grid.rows
        engine.resize(
            cols: grid.cols,
            rows: grid.rows,
            cellWidthPx: metrics.widthPx,
            cellHeightPx: metrics.heightPx
        )
        if metricsChanged || gridChanged {
            onResizeGrid?(grid.cols, grid.rows, metrics.widthPx, metrics.heightPx)
        }
        needsDisplay = true
    }

    public func detach() {
        engine = nil
        imageCache.removeAll(keepingCapacity: false)
        resetPointer()
        unmarkText()
        needsDisplay = true
    }

    public func computeGridSize(for size: CGSize) -> (cols: UInt16, rows: UInt16) {
        let usableW = max(metrics.widthPt, size.width - contentPadding.x * 2)
        let usableH = max(metrics.heightPt, size.height - contentPadding.y * 2)
        let cols = UInt16(clamping: max(10, Int(floor(usableW / metrics.widthPt))))
        let rows = UInt16(clamping: max(5, Int(floor(usableH / metrics.heightPt))))
        return (cols, rows)
    }

    // MARK: - View Lifecycle & Appearance

    public override func viewWillMove(toWindow newWindow: NSWindow?) {
        // The rest of the drag would arrive in the coordinates of the old window.
        endDrag()
        super.viewWillMove(toWindow: newWindow)
    }

    public override func viewDidMoveToWindow() {
        super.viewDidMoveToWindow()
        resetPointer()
        guard window != nil else { return }
        let changed = refreshMetricsIfNeeded()
        notifyGridSizeIfChanged(force: changed)
        needsDisplay = true
    }

    public override func viewDidChangeBackingProperties() {
        super.viewDidChangeBackingProperties()
        _ = refreshMetricsIfNeeded()
        notifyGridSizeIfChanged(force: true)
    }

    public override func viewDidChangeEffectiveAppearance() {
        super.viewDidChangeEffectiveAppearance()
        engine?.setAppearance(isDark: effectiveAppearanceIsDark)
        needsDisplay = true
    }

    public override func setFrameSize(_ newSize: NSSize) {
        super.setFrameSize(newSize)
        notifyGridSizeIfChanged()
    }

    public override func updateTrackingAreas() {
        super.updateTrackingAreas()
        if let existing = trackingArea {
            removeTrackingArea(existing)
        }
        let area = NSTrackingArea(
            rect: bounds,
            options: [.mouseMoved, .activeInKeyWindow, .inVisibleRect],
            owner: self,
            userInfo: nil
        )
        addTrackingArea(area)
        trackingArea = area
    }

    public override func becomeFirstResponder() -> Bool {
        let accepted = super.becomeFirstResponder()
        if accepted && hasMarkedText() { inputContext?.invalidateCharacterCoordinates() }
        if accepted, !movingBetweenHosts, let bytes = engine?.encodeFocus(gained: true), !bytes.isEmpty {
            onWriteInput?(bytes)
        }
        needsDisplay = true
        return accepted
    }

    public override func resignFirstResponder() -> Bool {
        let resigned = super.resignFirstResponder()
        if resigned, !movingBetweenHosts, let bytes = engine?.encodeFocus(gained: false), !bytes.isEmpty {
            onWriteInput?(bytes)
        }
        needsDisplay = true
        return resigned
    }

    private var effectiveAppearanceIsDark: Bool {
        effectiveAppearance.bestMatch(from: [.darkAqua, .aqua]) == .darkAqua
    }

    @discardableResult
    private func refreshMetricsIfNeeded() -> Bool {
        let scale = window?.backingScaleFactor ?? NSScreen.main?.backingScaleFactor ?? 2.0
        if abs(scale - metrics.scaleFactor) > 0.01 {
            metrics = Self.measureMetrics(font: regularFont, scaleFactor: scale)
            return true
        }
        return false
    }

    private func notifyGridSizeIfChanged(force: Bool = false) {
        let grid = computeGridSize(for: bounds.size)
        guard force || grid.cols != lastGridCols || grid.rows != lastGridRows else { return }
        resetPointer()
        lastGridCols = grid.cols
        lastGridRows = grid.rows
        engine?.resize(
            cols: grid.cols,
            rows: grid.rows,
            cellWidthPx: metrics.widthPx,
            cellHeightPx: metrics.heightPx
        )
        onResizeGrid?(grid.cols, grid.rows, metrics.widthPx, metrics.heightPx)
        needsDisplay = true
    }

    // MARK: - Drawing

    public override func draw(_ dirtyRect: NSRect) {
        guard let ctx = NSGraphicsContext.current?.cgContext else { return }

        guard let engine else {
            let fallback = effectiveAppearanceIsDark ? TerminalPalette.dark.background : TerminalPalette.light.background
            ctx.setFillColor(cgColor(fallback))
            ctx.fill(dirtyRect)
            return
        }

        let cellW = metrics.widthPt
        let cellH = metrics.heightPt
        let kernPt = metrics.batchKernPt
        let padX = contentPadding.x
        let padY = contentPadding.y
        let scale = metrics.scaleFactor
        let hasFocus = (window?.firstResponder === self)

        drawnFrame = engine.drawFrame(imageCache: &imageCache) { rstate, riter, rcells, cols, rows, defaultBg, defaultFg, cursor, placements, images, colors in
            lastCursorCell = (cursor.x, cursor.y)

            // 1. Default terminal background fill.
            ctx.setFillColor(cgColor(defaultBg))
            ctx.fill(dirtyRect)

            // 2. Kitty images below cell backgrounds.
            drawKittyLayer(
                Int32(GHOSTTY_IMAGE_LAYER_BELOW_BACKGROUND.rawValue),
                placements: placements,
                images: images,
                in: ctx,
                cellW: cellW,
                cellH: cellH,
                padX: padX,
                padY: padY,
                scale: scale
            )

            // Prepare row iterator once for background + text pass.
            var rowDataList: [(rowY: Int, cells: [RenderedCell])] = []
            rowDataList.reserveCapacity(Int(rows))

            var iterHandle = riter
            if ghostty_render_state_get(rstate, GHOSTTY_RENDER_STATE_DATA_ROW_ITERATOR, &iterHandle) == GHOSTTY_SUCCESS {
                var rowIndex = 0
                while ghostty_render_state_row_iterator_next(iterHandle) {
                    let rowTop = padY + CGFloat(rowIndex) * cellH
                    if rowTop + cellH >= dirtyRect.minY && rowTop <= dirtyRect.maxY {
                        var cellsHandle = rcells
                        if ghostty_render_state_row_get(iterHandle, GHOSTTY_RENDER_STATE_ROW_DATA_CELLS, &cellsHandle) == GHOSTTY_SUCCESS {
                            let rowCellsArray = extractRowCells(
                                cellsHandle,
                                cols: Int(cols),
                                defaultBg: defaultBg,
                                defaultFg: defaultFg,
                                colors: colors
                            )
                            rowDataList.append((rowY: rowIndex, cells: rowCellsArray))
                        }
                    }
                    rowIndex += 1
                }
            }

            // 3. Cell background fills (merged into horizontal runs per row).
            for (rowY, cells) in rowDataList {
                let y = padY + CGFloat(rowY) * cellH
                var col = 0
                while col < cells.count {
                    let bg = cells[col].bg
                    if bg == defaultBg {
                        col += 1
                        continue
                    }
                    var end = col + 1
                    while end < cells.count && cells[end].bg == bg {
                        end += 1
                    }
                    ctx.setFillColor(cgColor(bg))
                    ctx.fill(
                        CGRect(
                            x: padX + CGFloat(col) * cellW,
                            y: y,
                            width: CGFloat(end - col) * cellW,
                            height: cellH
                        )
                    )
                    col = end
                }
            }

            // 4. Kitty images above backgrounds and below text (vapor-home marks, pills, bars, curves).
            drawKittyLayer(
                Int32(GHOSTTY_IMAGE_LAYER_BELOW_TEXT.rawValue),
                placements: placements,
                images: images,
                in: ctx,
                cellW: cellW,
                cellH: cellH,
                padX: padX,
                padY: padY,
                scale: scale
            )

            // 5. Text & decorations (CoreText with flipped text matrix for right-side-up glyphs).
            // Contiguous printable ASCII cells with identical style are batched into one CTLine
            // with explicit cell kerning so glyphs stay locked to exact `col * cellW` boundaries.
            ctx.saveGState()
            ctx.setShouldAntialias(true)
            ctx.setAllowsFontSmoothing(true)
            ctx.setShouldSmoothFonts(true)
            ctx.textMatrix = CGAffineTransform(scaleX: 1, y: -1)

            for (rowY, cells) in rowDataList {
                let topY = padY + CGFloat(rowY) * cellH
                let baselineY = topY + metrics.baselineOffsetPt

                var col = 0
                while col < cells.count {
                    let cell = cells[col]
                    if cell.invisible {
                        col += 1
                        continue
                    }

                    if isBatchableASCII(cell.text) {
                        var runText = cell.text
                        var end = col + 1
                        while end < cells.count {
                            let next = cells[end]
                            guard !next.invisible,
                                  next.fg == cell.fg,
                                  next.bold == cell.bold,
                                  next.italic == cell.italic,
                                  next.faint == cell.faint,
                                  isBatchableASCII(next.text) || next.text == " " || next.text.isEmpty
                            else {
                                break
                            }
                            runText.append(next.text.isEmpty ? " " : next.text)
                            end += 1
                        }
                        while runText.last == " " && end > col + 1 {
                            runText.removeLast()
                            end -= 1
                        }
                        let x = padX + CGFloat(col) * cellW
                        let font = selectFont(bold: cell.bold, italic: cell.italic)
                        let color = cgColor(cell.fg, alpha: cell.faint ? 0.58 : 1.0)
                        var attrs: [NSAttributedString.Key: Any] = [
                            NSAttributedString.Key(kCTFontAttributeName as String): font,
                            NSAttributedString.Key(kCTForegroundColorAttributeName as String): color,
                        ]
                        if abs(kernPt) > 0.001 {
                            attrs[NSAttributedString.Key(kCTKernAttributeName as String)] = kernPt
                        }
                        let line = CTLineCreateWithAttributedString(NSAttributedString(string: runText, attributes: attrs))
                        ctx.textPosition = CGPoint(x: x, y: baselineY)
                        CTLineDraw(line, ctx)

                        for dCol in col..<end {
                            drawDecorations(for: cells[dCol], at: padX + CGFloat(dCol) * cellW, topY: topY, baselineY: baselineY, cellW: cellW, cellH: cellH, in: ctx)
                        }
                        col = end
                        continue
                    }

                    let x = padX + CGFloat(col) * cellW
                    if !cell.text.isEmpty && cell.text != " " {
                        let font = selectFont(bold: cell.bold, italic: cell.italic)
                        let color = cgColor(cell.fg, alpha: cell.faint ? 0.58 : 1.0)
                        let attrs: [NSAttributedString.Key: Any] = [
                            NSAttributedString.Key(kCTFontAttributeName as String): font,
                            NSAttributedString.Key(kCTForegroundColorAttributeName as String): color,
                        ]
                        let line = CTLineCreateWithAttributedString(NSAttributedString(string: cell.text, attributes: attrs))
                        ctx.textPosition = CGPoint(x: x, y: baselineY)
                        CTLineDraw(line, ctx)
                    }
                    drawDecorations(for: cell, at: x, topY: topY, baselineY: baselineY, cellW: cellW, cellH: cellH, in: ctx)
                    col += 1
                }
            }

            // Draw active IME preedit text inline at the cursor cell.
            if markedTextStorage.length > 0 {
                let cx = padX + CGFloat(cursor.x) * cellW
                let cy = padY + CGFloat(cursor.y) * cellH
                let preedit = markedTextStorage.string
                let attrs: [NSAttributedString.Key: Any] = [
                    NSAttributedString.Key(kCTFontAttributeName as String): regularFont,
                    NSAttributedString.Key(kCTForegroundColorAttributeName as String): cgColor(defaultFg),
                ]
                let line = CTLineCreateWithAttributedString(NSAttributedString(string: preedit, attributes: attrs))
                let preeditW = max(cellW, CGFloat(CTLineGetTypographicBounds(line, nil, nil, nil)))
                ctx.setFillColor(cgColor(defaultBg))
                ctx.fill(CGRect(x: cx, y: cy, width: preeditW, height: cellH))
                let start = CTLineGetOffsetForStringIndex(line, markedSelection.location, nil)
                let end = CTLineGetOffsetForStringIndex(line, NSMaxRange(markedSelection), nil)
                let opacity = markedSelection.length == 0 ? 1.0 : 0.3
                ctx.setFillColor(cgColor(cursor.color ?? defaultFg, alpha: opacity))
                ctx.fill(CGRect(x: cx + min(start, end), y: cy, width: max(1, abs(end - start)), height: cellH))
                ctx.textPosition = CGPoint(x: cx, y: cy + metrics.baselineOffsetPt)
                CTLineDraw(line, ctx)
                ctx.setFillColor(cgColor(cursor.color ?? defaultFg))
                ctx.fill(CGRect(x: cx, y: cy + cellH - 1.5, width: preeditW, height: 1.5))
            }
            ctx.restoreGState()

            // 6. Kitty images above text.
            drawKittyLayer(
                Int32(GHOSTTY_IMAGE_LAYER_ABOVE_TEXT.rawValue),
                placements: placements,
                images: images,
                in: ctx,
                cellW: cellW,
                cellH: cellH,
                padX: padX,
                padY: padY,
                scale: scale
            )

            // 7. Cursor.
            if cursor.visible && !hasMarkedText() {
                let cx = padX + CGFloat(cursor.x) * cellW
                let cy = padY + CGFloat(cursor.y) * cellH
                let cursorColor = cursor.color ?? defaultFg
                let alpha: CGFloat = hasFocus ? 0.92 : 0.45
                ctx.setFillColor(cgColor(cursorColor, alpha: alpha))
                ctx.setStrokeColor(cgColor(cursorColor, alpha: alpha))

                switch cursor.shape {
                case .bar:
                    ctx.fill(CGRect(x: cx, y: cy + 1, width: max(1.5, 2.0 / scale), height: max(1, cellH - 2)))
                case .underline:
                    ctx.fill(CGRect(x: cx, y: cy + cellH - 2.0, width: cellW, height: 2.0))
                case .hollowBlock:
                    ctx.setLineWidth(1.0)
                    ctx.stroke(CGRect(x: cx + 0.5, y: cy + 0.5, width: cellW - 1, height: cellH - 1))
                case .block:
                    if hasFocus {
                        ctx.setFillColor(cgColor(cursorColor, alpha: 0.42))
                        ctx.fill(CGRect(x: cx, y: cy, width: cellW, height: cellH))
                    } else {
                        ctx.setLineWidth(1.0)
                        ctx.stroke(CGRect(x: cx + 0.5, y: cy + 0.5, width: cellW - 1, height: cellH - 1))
                    }
                }
            }
        }
    }

    private struct RenderedCell {
        let text: String
        let fg: TerminalRGB
        let bg: TerminalRGB
        let underlineColor: TerminalRGB
        let bold: Bool
        let italic: Bool
        let faint: Bool
        let underline: Bool
        let strikethrough: Bool
        let invisible: Bool
    }

    private func isBatchableASCII(_ text: String) -> Bool {
        guard text.utf8.count == 1, let byte = text.utf8.first else { return false }
        return byte >= 0x21 && byte <= 0x7E
    }

    private func drawDecorations(
        for cell: RenderedCell,
        at x: CGFloat,
        topY: CGFloat,
        baselineY: CGFloat,
        cellW: CGFloat,
        cellH: CGFloat,
        in ctx: CGContext
    ) {
        let alpha: CGFloat = cell.faint ? 0.58 : 1.0
        if cell.underline {
            ctx.setFillColor(cgColor(cell.underlineColor, alpha: alpha))
            ctx.fill(CGRect(x: x, y: baselineY + 1.5, width: cellW, height: 1.0))
        }
        if cell.strikethrough {
            ctx.setFillColor(cgColor(cell.fg, alpha: alpha))
            ctx.fill(CGRect(x: x, y: topY + cellH * 0.52, width: cellW, height: 1.0))
        }
    }

    private func paletteColor(_ colors: GhosttyRenderStateColors, at index: UInt8) -> TerminalRGB {
        var copy = colors.palette
        return withUnsafeBytes(of: &copy) { raw in
            let ptr = raw.bindMemory(to: GhosttyColorRgb.self)
            let idx = Int(index)
            guard idx < ptr.count else { return TerminalRGB(colors.foreground) }
            return TerminalRGB(ptr[idx])
        }
    }

    private func extractRowCells(
        _ cellsHandle: GhosttyRenderStateRowCells,
        cols: Int,
        defaultBg: TerminalRGB,
        defaultFg: TerminalRGB,
        colors: GhosttyRenderStateColors
    ) -> [RenderedCell] {
        var result: [RenderedCell] = []
        result.reserveCapacity(cols)

        while ghostty_render_state_row_cells_next(cellsHandle) {
            var style = GhosttyStyle()
            let hasStyle = ghostty_render_state_row_cells_get(
                cellsHandle,
                GHOSTTY_RENDER_STATE_ROW_CELLS_DATA_STYLE,
                &style
            ) == GHOSTTY_SUCCESS

            var rawFg = GhosttyColorRgb(r: defaultFg.r, g: defaultFg.g, b: defaultFg.b)
            let hasFg = ghostty_render_state_row_cells_get(
                cellsHandle,
                GHOSTTY_RENDER_STATE_ROW_CELLS_DATA_FG_COLOR,
                &rawFg
            ) == GHOSTTY_SUCCESS

            var rawBg = GhosttyColorRgb(r: defaultBg.r, g: defaultBg.g, b: defaultBg.b)
            let hasBg = ghostty_render_state_row_cells_get(
                cellsHandle,
                GHOSTTY_RENDER_STATE_ROW_CELLS_DATA_BG_COLOR,
                &rawBg
            ) == GHOSTTY_SUCCESS

            // Frozen GhosttyStyleFlags bit layout from ghostty/vt/style.h.
            let styleFlagBold: UInt16 = 1 << 0
            let styleFlagItalic: UInt16 = 1 << 1
            let styleFlagFaint: UInt16 = 1 << 2
            let styleFlagInverse: UInt16 = 1 << 4
            let styleFlagInvisible: UInt16 = 1 << 5
            let styleFlagStrikethrough: UInt16 = 1 << 6

            let flags = hasStyle ? style.flags : 0
            let inverse = (flags & styleFlagInverse) != 0
            var fg = hasFg ? TerminalRGB(rawFg) : defaultFg
            var bg = hasBg ? TerminalRGB(rawBg) : defaultBg
            if inverse {
                swap(&fg, &bg)
            }

            let underlineBits = (flags & (0x7 << 8)) >> 8
            let underlineColor: TerminalRGB
            if hasStyle && style.underline_color.tag == UInt8(GHOSTTY_STYLE_COLOR_RGB.rawValue) {
                underlineColor = TerminalRGB(style.underline_color.value.rgb)
            } else if hasStyle && style.underline_color.tag == UInt8(GHOSTTY_STYLE_COLOR_PALETTE.rawValue) {
                underlineColor = paletteColor(colors, at: style.underline_color.value.palette)
            } else {
                underlineColor = fg
            }

            let text = readCellUTF8(cellsHandle, scratch: &utf8Scratch)
            result.append(
                RenderedCell(
                    text: text,
                    fg: fg,
                    bg: bg,
                    underlineColor: underlineColor,
                    bold: (flags & styleFlagBold) != 0,
                    italic: (flags & styleFlagItalic) != 0,
                    faint: (flags & styleFlagFaint) != 0,
                    underline: underlineBits != 0,
                    strikethrough: (flags & styleFlagStrikethrough) != 0,
                    invisible: (flags & styleFlagInvisible) != 0
                )
            )
        }
        return result
    }

    private func drawKittyLayer(
        _ targetLayer: Int32,
        placements: [KittyPlacement],
        images: [KittyImageCacheKey: CGImage],
        in ctx: CGContext,
        cellW: CGFloat,
        cellH: CGFloat,
        padX: CGFloat,
        padY: CGFloat,
        scale: CGFloat
    ) {
        for placement in placements where placement.layer == targetLayer {
            let key = KittyImageCacheKey(id: placement.imageID, generation: placement.imageGeneration)
            guard var cgImage = images[key] else { continue }

            let srcX = Int(placement.sourceX)
            let srcY = Int(placement.sourceY)
            let srcW = Int(placement.sourceWidth)
            let srcH = Int(placement.sourceHeight)
            if srcW > 0, srcH > 0,
               (srcX > 0 || srcY > 0 || srcW < cgImage.width || srcH < cgImage.height)
            {
                let cropRect = CGRect(x: srcX, y: srcY, width: srcW, height: srcH)
                if let cropped = cgImage.cropping(to: cropRect) {
                    cgImage = cropped
                }
            }

            let destRect = CGRect(
                x: padX + CGFloat(placement.viewportCol) * cellW + CGFloat(placement.cellOffsetX) / scale,
                y: padY + CGFloat(placement.viewportRow) * cellH + CGFloat(placement.cellOffsetY) / scale,
                width: CGFloat(placement.pixelWidth) / scale,
                height: CGFloat(placement.pixelHeight) / scale
            )
            // Flip locally because `NSView.isFlipped == true` inverts `CGContext.draw(_:in:)`.
            ctx.saveGState()
            ctx.interpolationQuality = .high
            ctx.translateBy(x: destRect.minX, y: destRect.maxY)
            ctx.scaleBy(x: 1, y: -1)
            ctx.draw(cgImage, in: CGRect(x: 0, y: 0, width: destRect.width, height: destRect.height))
            ctx.restoreGState()
        }
    }

    private func selectFont(bold: Bool, italic: Bool) -> CTFont {
        switch (bold, italic) {
        case (false, false): return regularFont
        case (true, false): return boldFont
        case (false, true): return italicFont
        case (true, true): return boldItalicFont
        }
    }

    private func cgColor(_ rgb: TerminalRGB, alpha: CGFloat = 1.0) -> CGColor {
        CGColor(
            srgbRed: CGFloat(rgb.r) / 255.0,
            green: CGFloat(rgb.g) / 255.0,
            blue: CGFloat(rgb.b) / 255.0,
            alpha: alpha
        )
    }

    // MARK: - Keyboard & Command Shortcuts

    public override func performKeyEquivalent(with event: NSEvent) -> Bool {
        guard window?.firstResponder === self else { return super.performKeyEquivalent(with: event) }
        let mods = event.modifierFlags.intersection([.command, .option, .control, .shift])
        if sendEditingKey(event, mods: mods) { return true }
        if mods == [.command] {
            // The letter that Command gives. A Russian layout has the Latin one only here, and on
            // "Dvorak - QWERTY ⌘", Command+X is Q in `charactersIgnoringModifiers`.
            switch event.characters?.lowercased() {
            case "v":
                pasteFromClipboard()
                return true
            case "o":
                onRequestOpenInRex?()
                return true
            case "\r", "\u{3}":
                if !event.isARepeat { onRequestMove?() }
                return true
            case "w":
                onRequestClosePopover?()
                return true
            case "q":
                onRequestQuit?()
                return true
            case "1":
                onRequestSizePreset?(0)
                return true
            case "2":
                onRequestSizePreset?(1)
                return true
            default:
                break
            }
        }
        return super.performKeyEquivalent(with: event)
    }

    /// The program holds the text, so it gets the Command keys that select, copy, and edit it.
    private func sendEditingKey(_ event: NSEvent, mods: NSEvent.ModifierFlags) -> Bool {
        guard mods == .command || mods == [.command, .shift] else { return false }
        let key = macOSKeyCodeToGhosttyKey(event.keyCode)
        var letter: Unicode.Scalar?
        switch key {
        case GHOSTTY_KEY_ARROW_UP, GHOSTTY_KEY_ARROW_DOWN, GHOSTTY_KEY_ARROW_LEFT, GHOSTTY_KEY_ARROW_RIGHT:
            break
        case GHOSTTY_KEY_BACKSPACE where mods == .command:
            break
        default:
            let typed = event.characters?.lowercased() ?? ""
            guard typed == "z" || (mods == .command && ["a", "c", "x"].contains(typed)) else { return false }
            letter = typed.unicodeScalars.first
        }
        return sendEdit(key, letter, mods: mods, repeated: event.isARepeat)
    }

    private var canEdit: Bool {
        window?.firstResponder === self && engine != nil && !hasMarkedText()
    }

    @discardableResult
    private func sendEdit(_ key: GhosttyKey, _ letter: Unicode.Scalar?,
                          mods: NSEvent.ModifierFlags = .command, repeated: Bool = false) -> Bool {
        guard canEdit, let engine else { return false }
        // `mods` has no Caps Lock, which would make each of these another key to the program.
        let bytes = engine.encodeKey(
            action: repeated ? GHOSTTY_KEY_ACTION_REPEAT : GHOSTTY_KEY_ACTION_PRESS,
            key: key,
            mods: ghosttyModsFrom(mods),
            unshiftedCodepoint: letter?.value ?? 0
        )
        guard !bytes.isEmpty else { return false }
        onWriteInput?(bytes)
        return true
    }

    @objc func undo(_ sender: Any?) { sendEdit(GHOSTTY_KEY_Z, "z") }
    @objc func redo(_ sender: Any?) { sendEdit(GHOSTTY_KEY_Z, "z", mods: [.command, .shift]) }
    @objc func cut(_ sender: Any?) { sendEdit(GHOSTTY_KEY_X, "x") }
    @objc func copy(_ sender: Any?) { sendEdit(GHOSTTY_KEY_C, "c") }
    @objc func paste(_ sender: Any?) { pasteFromClipboard() }
    public override func selectAll(_ sender: Any?) { sendEdit(GHOSTTY_KEY_A, "a") }

    public func validateMenuItem(_ item: NSMenuItem) -> Bool {
        canEdit && (item.action != #selector(paste(_:)) || pasteboard.availableType(from: [.string]) != nil)
    }

    public func pasteFromClipboard() {
        guard canEdit, let text = pasteboard.string(forType: .string), !text.isEmpty,
              let encoded = engine?.encodePaste(text), !encoded.isEmpty
        else {
            return
        }
        onWriteInput?(encoded)
    }

    func copyToClipboard(_ text: String) {
        pasteboard.clearContents()
        pasteboard.setString(text, forType: .string)
    }

    func previewLayout() {
        guard engine != nil, !hasMarkedText() else { return }
        onWriteInput?(Data([0x0f]))
    }

    public override func keyDown(with event: NSEvent) {
        guard let engine else { return }

        let flags = event.modifierFlags
        if flags.intersection([.command, .control, .shift, .option]) == .control,
           event.charactersIgnoringModifiers?.lowercased() == "o" {
            if hasMarkedText() {
                interpretKeyEvents([event])
            } else if !event.isARepeat {
                previewLayout()
            }
            return
        }
        let ghosttyMods = ghosttyModsFrom(flags)
        let ghosttyKey = macOSKeyCodeToGhosttyKey(event.keyCode)

        // Let Cmd shortcuts bubble to AppKit/menu bar.
        if flags.contains(.command) {
            super.keyDown(with: event)
            return
        }

        // While an IME composition is active, let the input method handle Enter, Escape,
        // Backspace, Tab, and arrows first so candidate selection and commit work properly.
        if hasMarkedText() {
            keyDownHandledByIME = false
            interpretKeyEvents([event])
            if keyDownHandledByIME {
                return
            }
        }

        let functional = isFunctionalKey(ghosttyKey)
        let isSpecialOrControl =
            flags.contains(.control) ||
            functional ||
            flags.contains(.option)

        if !isSpecialOrControl {
            keyDownHandledByIME = false
            interpretKeyEvents([event])
            if keyDownHandledByIME {
                return
            }
        }

        let utf8Text = functional ? nil : sanitizedEventText(event)
        let rawUnshifted = event.charactersIgnoringModifiers ?? ""
        let normalizedUnshifted = flags.contains(.shift) ? rawUnshifted.lowercased() : rawUnshifted
        let unshifted = normalizedUnshifted.unicodeScalars.first?.value ?? 0

        // Only mark Shift as consumed when it actually produced layout text (never on functional
        // keys such as Shift+Enter or Shift+Tab, per Kitty keyboard protocol).
        let consumed: GhosttyMods = (utf8Text != nil && !functional && !flags.contains(.control) && !flags.contains(.option) && flags.contains(.shift))
            ? GhosttyMods(GHOSTTY_MODS_SHIFT)
            : 0

        let bytes = engine.encodeKey(
            action: event.isARepeat ? GHOSTTY_KEY_ACTION_REPEAT : GHOSTTY_KEY_ACTION_PRESS,
            key: ghosttyKey,
            mods: ghosttyMods,
            consumedMods: consumed,
            utf8: utf8Text,
            unshiftedCodepoint: unshifted
        )
        if !bytes.isEmpty {
            onWriteInput?(bytes)
        }
    }

    private func sanitizedEventText(_ event: NSEvent) -> String? {
        guard let chars = event.characters, !chars.isEmpty else { return nil }
        for scalar in chars.unicodeScalars {
            // Strip C0 controls and macOS function-key PUA codepoints (U+F700-U+F8FF) per ghostty_key_event_set_utf8 docs.
            if scalar.value < 0x20 || scalar.value == 0x7F || (scalar.value >= 0xF700 && scalar.value <= 0xF8FF) {
                return nil
            }
        }
        return chars
    }

    private func isFunctionalKey(_ key: GhosttyKey) -> Bool {
        switch key {
        case GHOSTTY_KEY_ENTER, GHOSTTY_KEY_NUMPAD_ENTER, GHOSTTY_KEY_TAB,
             GHOSTTY_KEY_BACKSPACE, GHOSTTY_KEY_DELETE, GHOSTTY_KEY_ESCAPE,
             GHOSTTY_KEY_ARROW_UP, GHOSTTY_KEY_ARROW_DOWN, GHOSTTY_KEY_ARROW_LEFT, GHOSTTY_KEY_ARROW_RIGHT,
             GHOSTTY_KEY_HOME, GHOSTTY_KEY_END, GHOSTTY_KEY_PAGE_UP, GHOSTTY_KEY_PAGE_DOWN,
             GHOSTTY_KEY_F1, GHOSTTY_KEY_F2, GHOSTTY_KEY_F3, GHOSTTY_KEY_F4,
             GHOSTTY_KEY_F5, GHOSTTY_KEY_F6, GHOSTTY_KEY_F7, GHOSTTY_KEY_F8,
             GHOSTTY_KEY_F9, GHOSTTY_KEY_F10, GHOSTTY_KEY_F11, GHOSTTY_KEY_F12:
            return true
        default:
            return false
        }
    }

    // MARK: - NSTextInputClient

    public func insertText(_ string: Any, replacementRange: NSRange) {
        unmarkText()
        let plain: String
        if let attributed = string as? NSAttributedString {
            plain = attributed.string
        } else if let str = string as? String {
            plain = str
        } else {
            return
        }
        guard !plain.isEmpty else { return }
        keyDownHandledByIME = true
        onWriteInput?(Data(plain.utf8))
    }

    public override func doCommand(by selector: Selector) {
        // Leave unhandled selectors to `keyDown` so GhosttyKeyEncoder encodes them.
    }

    public func setMarkedText(_ string: Any, selectedRange: NSRange, replacementRange: NSRange) {
        if let attributed = string as? NSAttributedString {
            markedTextStorage = NSMutableAttributedString(attributedString: attributed)
        } else if let str = string as? String {
            markedTextStorage = NSMutableAttributedString(string: str)
        } else {
            markedTextStorage = NSMutableAttributedString()
        }
        let length = markedTextStorage.length
        let start = min(length, max(0, selectedRange.location))
        markedSelection = NSRange(location: start, length: min(length - start, max(0, selectedRange.length)))
        keyDownHandledByIME = true
        needsDisplay = true
    }

    public func unmarkText() {
        if markedTextStorage.length > 0 {
            markedTextStorage = NSMutableAttributedString()
            keyDownHandledByIME = true
            needsDisplay = true
        }
    }

    public func selectedRange() -> NSRange {
        hasMarkedText() ? markedSelection : NSRange(location: NSNotFound, length: 0)
    }

    public func markedRange() -> NSRange {
        markedTextStorage.length > 0
            ? NSRange(location: 0, length: markedTextStorage.length)
            : NSRange(location: NSNotFound, length: 0)
    }

    public func hasMarkedText() -> Bool {
        markedTextStorage.length > 0
    }

    /// As in other Mac apps, a click keeps the text of an open composition.
    private func endComposition(with click: NSEvent) {
        guard hasMarkedText() else { return }
        // An input method that knows clicks inserts its own text: Pinyin shows `ni hao`, and gives `nihao`.
        _ = inputContext?.handleEvent(click)
        guard hasMarkedText() else { return }
        let text = markedTextStorage.string
        // The text goes in once, even if the input method inserts it, too.
        let write = onWriteInput
        onWriteInput = nil
        inputContext?.discardMarkedText()
        onWriteInput = write
        insertText(text, replacementRange: NSRange(location: NSNotFound, length: 0))
    }

    public func attributedSubstring(forProposedRange range: NSRange, actualRange: NSRangePointer?) -> NSAttributedString? {
        guard hasMarkedText(), range.location >= 0, range.location <= markedTextStorage.length,
              range.length >= 0, range.length <= markedTextStorage.length - range.location,
              Range(range, in: markedTextStorage.string) != nil
        else { return nil }
        actualRange?.pointee = range
        return markedTextStorage.attributedSubstring(from: range)
    }

    public func validAttributesForMarkedText() -> [NSAttributedString.Key] {
        []
    }

    public func firstRect(forCharacterRange range: NSRange, actualRange: NSRangePointer?) -> NSRect {
        guard let window else { return .zero }
        let local = NSRect(
            x: contentPadding.x + CGFloat(lastCursorCell.x) * metrics.widthPt,
            y: contentPadding.y + CGFloat(lastCursorCell.y) * metrics.heightPt,
            width: metrics.widthPt,
            height: metrics.heightPt
        )
        let inWindow = convert(local, to: nil)
        return window.convertToScreen(inWindow)
    }

    public func characterIndex(for point: NSPoint) -> Int {
        NSNotFound
    }

    // MARK: - Mouse & Scroll Input

    private func resetPointer() {
        drawnFrame = nil
        scrollAccumulatorY = 0
    }

    private func clickedCell(_ event: NSEvent) -> CGPoint? {
        guard let window, event.windowNumber == window.windowNumber else { return nil }
        let point = convert(event.locationInWindow, from: nil)
        let x = floor((point.x - contentPadding.x) / metrics.widthPt)
        let y = floor((point.y - contentPadding.y) / metrics.heightPt)
        guard x >= 0, y >= 0, x < CGFloat(lastGridCols), y < CGFloat(lastGridRows) else { return nil }
        return CGPoint(x: x, y: y)
    }

    /// Whether the last paint shows the current words at this cell. A press means the text that the
    /// person sees. Other rows don't count, and neither do the words beyond a gap of three cells,
    /// because those can belong to another column. The sign of a running session turns all the time.
    private func isPainted(_ cell: CGPoint) -> Bool {
        let (row, col) = (Int(cell.y), Int(cell.x))
        guard let engine, let drawnFrame, let painted = engine.displayedRow(row, frame: drawnFrame),
              let current = engine.currentRow(row), painted.count == current.count, col < painted.count
        else { return false }
        func isBlank(_ cell: String) -> Bool { cell.allSatisfy { $0 == " " } }
        func isSign(_ cell: String) -> Bool {
            cell.unicodeScalars.allSatisfy { $0 == " " || (0x2800...0x28ff).contains($0.value) }
        }
        func isSame(_ cells: some Sequence<Int>) -> Bool {
            var (words, gap) = (false, 0)
            for cell in cells {
                let (was, now) = (painted[cell], current[cell])
                guard was == now || (isSign(was) && isSign(now)) else { return false }
                if !isBlank(was) || !isBlank(now) {
                    (words, gap) = (true, 0)
                } else {
                    gap += 1
                    if words, gap > 2 { break }
                }
            }
            return true
        }
        return isSame((0...col).reversed()) && isSame(col..<painted.count)
    }

    public override func mouseDown(with event: NSEvent) {
        endDrag()
        window?.makeFirstResponder(self)
        let cell = clickedCell(event)
        // The letters after a composition move when it ends, so a click on them only ends it.
        let moves = hasMarkedText() && cell.map {
            $0.y == CGFloat(lastCursorCell.y) && $0.x >= CGFloat(lastCursorCell.x)
        } ?? false
        endComposition(with: event)
        guard !moves, let cell, isPainted(cell) else { return }
        drag = event
        sendMouseEvent(event, action: GHOSTTY_MOUSE_ACTION_PRESS, button: GHOSTTY_MOUSE_BUTTON_LEFT)
    }

    // AppKit sends a drag here until its release, also when the pointer is outside of the view. The
    // encoder then reports the nearest cell of the grid, and it skips motion within a cell.
    public override func mouseDragged(with event: NSEvent) {
        guard drag != nil else { return }
        drag = event
        sendMouseEvent(event, action: GHOSTTY_MOUSE_ACTION_MOTION, button: GHOSTTY_MOUSE_BUTTON_LEFT)
    }

    public override func mouseUp(with event: NSEvent) {
        guard drag != nil else { return }
        drag = event
        endDrag()
    }

    private func endDrag() {
        guard let last = drag else { return }
        drag = nil
        sendMouseEvent(last, action: GHOSTTY_MOUSE_ACTION_RELEASE, button: GHOSTTY_MOUSE_BUTTON_LEFT)
    }

    public override func mouseMoved(with event: NSEvent) {
        sendMouseEvent(event, action: GHOSTTY_MOUSE_ACTION_MOTION, button: nil)
    }

    public override func menu(for event: NSEvent) -> NSMenu? {
        // Opening the menu must leave the program's selection in place.
        window?.makeFirstResponder(self)
        return VaporMainMenu.edit()
    }

    public override func scrollWheel(with event: NSEvent) {
        guard let engine else { return }
        let steps: Int
        if event.hasPreciseScrollingDeltas {
            scrollAccumulatorY += event.scrollingDeltaY
            let threshold: CGFloat = 14.0
            let ticks = Int((scrollAccumulatorY / threshold).rounded(.towardZero))
            if ticks == 0 {
                return
            }
            scrollAccumulatorY -= CGFloat(ticks) * threshold
            steps = max(-6, min(6, ticks))
        } else {
            let delta = event.scrollingDeltaY
            if abs(delta) < 0.01 { return }
            steps = delta > 0 ? 1 : -1
        }

        let button: GhosttyMouseButton = steps > 0 ? GHOSTTY_MOUSE_BUTTON_FOUR : GHOSTTY_MOUSE_BUTTON_FIVE
        let posPx = pixelPosition(for: event)
        let padPx = CGPoint(x: contentPadding.x * metrics.scaleFactor, y: contentPadding.y * metrics.scaleFactor)
        let mods = ghosttyModsFrom(event.modifierFlags)
        var payload = Data()
        for _ in 0..<abs(steps) {
            payload.append(
                engine.encodeMouse(
                    action: GHOSTTY_MOUSE_ACTION_PRESS,
                    button: button,
                    mods: mods,
                    positionPx: posPx,
                    paddingPx: padPx,
                    anyButtonPressed: drag != nil
                )
            )
        }
        if !payload.isEmpty {
            onWriteInput?(payload)
        }
    }

    private func sendMouseEvent(_ event: NSEvent, action: GhosttyMouseAction, button: GhosttyMouseButton?) {
        guard let engine else { return }
        let posPx = pixelPosition(for: event)
        let padPx = CGPoint(x: contentPadding.x * metrics.scaleFactor, y: contentPadding.y * metrics.scaleFactor)
        let bytes = engine.encodeMouse(
            action: action,
            button: button,
            mods: ghosttyModsFrom(event.modifierFlags),
            positionPx: posPx,
            paddingPx: padPx,
            anyButtonPressed: drag != nil
        )
        if !bytes.isEmpty {
            onWriteInput?(bytes)
        }
    }

    private func pixelPosition(for event: NSEvent) -> CGPoint {
        let local = convert(event.locationInWindow, from: nil)
        let scale = metrics.scaleFactor
        return CGPoint(
            x: max(0, local.x) * scale,
            y: max(0, local.y) * scale
        )
    }

    // MARK: - Font Metrics

    private static func makeFonts(size: CGFloat) -> (regular: CTFont, bold: CTFont, italic: CTFont, boldItalic: CTFont) {
        let baseNS = NSFont.monospacedSystemFont(ofSize: size, weight: .regular)
        let regular = baseNS as CTFont
        let bold = NSFont.monospacedSystemFont(ofSize: size, weight: .semibold) as CTFont
        let italic = CTFontCreateCopyWithSymbolicTraits(regular, 0, nil, .traitItalic, .traitItalic) ?? regular
        let boldItalic = CTFontCreateCopyWithSymbolicTraits(bold, 0, nil, .traitItalic, .traitItalic) ?? bold
        return (regular, bold, italic, boldItalic)
    }

    public static func measureMetrics(font: CTFont, scaleFactor: CGFloat) -> CellMetrics {
        let scale = max(1.0, scaleFactor)
        var glyph = CGGlyph()
        var ch: UniChar = 0x4D // 'M'
        var advance = CGSize.zero
        if CTFontGetGlyphsForCharacters(font, &ch, &glyph, 1) {
            CTFontGetAdvancesForGlyphs(font, .horizontal, &glyph, &advance, 1)
        }
        let ascent = CTFontGetAscent(font)
        let descent = CTFontGetDescent(font)
        let leading = CTFontGetLeading(font)

        let rawW = advance.width > 0 ? advance.width : 7.5
        let rawH = ceil(ascent + descent + max(leading, 2.0))
        let widthPt = ceil(rawW * scale) / scale
        let heightPt = ceil(rawH * scale) / scale
        let baselineOffsetPt = ceil((ascent + max(leading, 2.0) * 0.4) * scale) / scale
        return CellMetrics(
            widthPt: widthPt,
            rawAdvancePt: rawW,
            heightPt: heightPt,
            baselineOffsetPt: baselineOffsetPt,
            scaleFactor: scale
        )
    }
}

// MARK: - macOS Key & Modifier Mapping

public func ghosttyModsFrom(_ flags: NSEvent.ModifierFlags) -> GhosttyMods {
    var mods: GhosttyMods = 0
    if flags.contains(.shift) { mods |= GhosttyMods(GHOSTTY_MODS_SHIFT) }
    if flags.contains(.control) { mods |= GhosttyMods(GHOSTTY_MODS_CTRL) }
    if flags.contains(.option) { mods |= GhosttyMods(GHOSTTY_MODS_ALT) }
    if flags.contains(.command) { mods |= GhosttyMods(GHOSTTY_MODS_SUPER) }
    if flags.contains(.capsLock) { mods |= GhosttyMods(GHOSTTY_MODS_CAPS_LOCK) }
    return mods
}

/// Maps macOS virtual key codes (HIToolbox Carbon kVK_*) to W3C/Ghostty physical keys.
public func macOSKeyCodeToGhosttyKey(_ keyCode: UInt16) -> GhosttyKey {
    switch keyCode {
    case 0x00: return GHOSTTY_KEY_A
    case 0x01: return GHOSTTY_KEY_S
    case 0x02: return GHOSTTY_KEY_D
    case 0x03: return GHOSTTY_KEY_F
    case 0x04: return GHOSTTY_KEY_H
    case 0x05: return GHOSTTY_KEY_G
    case 0x06: return GHOSTTY_KEY_Z
    case 0x07: return GHOSTTY_KEY_X
    case 0x08: return GHOSTTY_KEY_C
    case 0x09: return GHOSTTY_KEY_V
    case 0x0A: return GHOSTTY_KEY_INTL_BACKSLASH
    case 0x0B: return GHOSTTY_KEY_B
    case 0x0C: return GHOSTTY_KEY_Q
    case 0x0D: return GHOSTTY_KEY_W
    case 0x0E: return GHOSTTY_KEY_E
    case 0x0F: return GHOSTTY_KEY_R
    case 0x10: return GHOSTTY_KEY_Y
    case 0x11: return GHOSTTY_KEY_T
    case 0x12: return GHOSTTY_KEY_DIGIT_1
    case 0x13: return GHOSTTY_KEY_DIGIT_2
    case 0x14: return GHOSTTY_KEY_DIGIT_3
    case 0x15: return GHOSTTY_KEY_DIGIT_4
    case 0x16: return GHOSTTY_KEY_DIGIT_6
    case 0x17: return GHOSTTY_KEY_DIGIT_5
    case 0x18: return GHOSTTY_KEY_EQUAL
    case 0x19: return GHOSTTY_KEY_DIGIT_9
    case 0x1A: return GHOSTTY_KEY_DIGIT_7
    case 0x1B: return GHOSTTY_KEY_MINUS
    case 0x1C: return GHOSTTY_KEY_DIGIT_8
    case 0x1D: return GHOSTTY_KEY_DIGIT_0
    case 0x1E: return GHOSTTY_KEY_BRACKET_RIGHT
    case 0x1F: return GHOSTTY_KEY_O
    case 0x20: return GHOSTTY_KEY_U
    case 0x21: return GHOSTTY_KEY_BRACKET_LEFT
    case 0x22: return GHOSTTY_KEY_I
    case 0x23: return GHOSTTY_KEY_P
    case 0x24: return GHOSTTY_KEY_ENTER
    case 0x25: return GHOSTTY_KEY_L
    case 0x26: return GHOSTTY_KEY_J
    case 0x27: return GHOSTTY_KEY_QUOTE
    case 0x28: return GHOSTTY_KEY_K
    case 0x29: return GHOSTTY_KEY_SEMICOLON
    case 0x2A: return GHOSTTY_KEY_BACKSLASH
    case 0x2B: return GHOSTTY_KEY_COMMA
    case 0x2C: return GHOSTTY_KEY_SLASH
    case 0x2D: return GHOSTTY_KEY_N
    case 0x2E: return GHOSTTY_KEY_M
    case 0x2F: return GHOSTTY_KEY_PERIOD
    case 0x30: return GHOSTTY_KEY_TAB
    case 0x31: return GHOSTTY_KEY_SPACE
    case 0x32: return GHOSTTY_KEY_BACKQUOTE
    case 0x33: return GHOSTTY_KEY_BACKSPACE
    case 0x35: return GHOSTTY_KEY_ESCAPE
    case 0x41: return GHOSTTY_KEY_NUMPAD_DECIMAL
    case 0x43: return GHOSTTY_KEY_NUMPAD_MULTIPLY
    case 0x45: return GHOSTTY_KEY_NUMPAD_ADD
    case 0x4B: return GHOSTTY_KEY_NUMPAD_DIVIDE
    case 0x4C: return GHOSTTY_KEY_NUMPAD_ENTER
    case 0x4E: return GHOSTTY_KEY_NUMPAD_SUBTRACT
    case 0x51: return GHOSTTY_KEY_NUMPAD_EQUAL
    case 0x52: return GHOSTTY_KEY_NUMPAD_0
    case 0x53: return GHOSTTY_KEY_NUMPAD_1
    case 0x54: return GHOSTTY_KEY_NUMPAD_2
    case 0x55: return GHOSTTY_KEY_NUMPAD_3
    case 0x56: return GHOSTTY_KEY_NUMPAD_4
    case 0x57: return GHOSTTY_KEY_NUMPAD_5
    case 0x58: return GHOSTTY_KEY_NUMPAD_6
    case 0x59: return GHOSTTY_KEY_NUMPAD_7
    case 0x5B: return GHOSTTY_KEY_NUMPAD_8
    case 0x5C: return GHOSTTY_KEY_NUMPAD_9
    case 0x60: return GHOSTTY_KEY_F5
    case 0x61: return GHOSTTY_KEY_F6
    case 0x62: return GHOSTTY_KEY_F7
    case 0x63: return GHOSTTY_KEY_F3
    case 0x64: return GHOSTTY_KEY_F8
    case 0x65: return GHOSTTY_KEY_F9
    case 0x67: return GHOSTTY_KEY_F11
    case 0x6D: return GHOSTTY_KEY_F10
    case 0x6F: return GHOSTTY_KEY_F12
    case 0x72: return GHOSTTY_KEY_INSERT
    case 0x73: return GHOSTTY_KEY_HOME
    case 0x74: return GHOSTTY_KEY_PAGE_UP
    case 0x75: return GHOSTTY_KEY_DELETE
    case 0x76: return GHOSTTY_KEY_F4
    case 0x77: return GHOSTTY_KEY_END
    case 0x78: return GHOSTTY_KEY_F2
    case 0x79: return GHOSTTY_KEY_PAGE_DOWN
    case 0x7A: return GHOSTTY_KEY_F1
    case 0x7B: return GHOSTTY_KEY_ARROW_LEFT
    case 0x7C: return GHOSTTY_KEY_ARROW_RIGHT
    case 0x7D: return GHOSTTY_KEY_ARROW_DOWN
    case 0x7E: return GHOSTTY_KEY_ARROW_UP
    default: return GHOSTTY_KEY_UNIDENTIFIED
    }
}
