// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

import CoreGraphics
import Foundation
import GhosttyVt
import ImageIO

public struct TerminalRGB: Equatable, Hashable, Sendable {
    public let r: UInt8
    public let g: UInt8
    public let b: UInt8

    public init(_ r: UInt8, _ g: UInt8, _ b: UInt8) {
        self.r = r
        self.g = g
        self.b = b
    }

    init(_ c: GhosttyColorRgb) {
        self.r = c.r
        self.g = c.g
        self.b = c.b
    }

    var ghostty: GhosttyColorRgb {
        GhosttyColorRgb(r: r, g: g, b: b)
    }
}

public struct TerminalPalette: Equatable, Sendable {
    public let background: TerminalRGB
    public let foreground: TerminalRGB
    public let cursor: TerminalRGB

    public static let dark = TerminalPalette(
        background: TerminalRGB(22, 22, 26),
        foreground: TerminalRGB(236, 236, 239),
        cursor: TerminalRGB(159, 114, 245)
    )

    public static let light = TerminalPalette(
        background: TerminalRGB(255, 255, 255),
        foreground: TerminalRGB(26, 26, 30),
        cursor: TerminalRGB(127, 91, 196)
    )
}

public struct KittyImageCacheKey: Hashable, Sendable {
    public let id: UInt32
    public let generation: UInt64

    public init(id: UInt32, generation: UInt64) {
        self.id = id
        self.generation = generation
    }
}

public struct KittyPlacement: Equatable, Sendable {
    public let imageID: UInt32
    public let imageGeneration: UInt64
    public let layer: Int32
    public let z: Int32
    public let viewportCol: Int32
    public let viewportRow: Int32
    public let cellOffsetX: UInt32
    public let cellOffsetY: UInt32
    public let pixelWidth: UInt32
    public let pixelHeight: UInt32
    public let sourceX: UInt32
    public let sourceY: UInt32
    public let sourceWidth: UInt32
    public let sourceHeight: UInt32
}

public enum TerminalCursorShape: Equatable, Sendable {
    case bar
    case block
    case underline
    case hollowBlock
}

public struct TerminalCursorState: Equatable, Sendable {
    public let visible: Bool
    public let x: UInt16
    public let y: UInt16
    public let wideTail: Bool
    public let shape: TerminalCursorShape
    public let color: TerminalRGB?
}

public struct TerminalGeometry: Equatable, Sendable {
    public let cols: UInt16
    public let rows: UInt16
    public let cellWidthPx: UInt32
    public let cellHeightPx: UInt32

    public init(cols: UInt16, rows: UInt16, cellWidthPx: UInt32, cellHeightPx: UInt32) {
        self.cols = max(1, cols)
        self.rows = max(1, rows)
        self.cellWidthPx = max(1, cellWidthPx)
        self.cellHeightPx = max(1, cellHeightPx)
    }

    public var widthPx: UInt32 {
        UInt32(cols) * cellWidthPx
    }

    public var heightPx: UInt32 {
        UInt32(rows) * cellHeightPx
    }
}

public enum GhosttyEngineError: Error {
    case allocationFailed(String)
}

private let modeFocusEvent: GhosttyMode = ghostty_mode_new(1004, false)
private let modeBracketedPaste: GhosttyMode = ghostty_mode_new(2004, false)
private let modeReportColorScheme: GhosttyMode = ghostty_mode_new(2031, false)
private let pngMagicBytes: [UInt8] = [0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A]
private let maxDecodedKittyDimension = 4096

/// Decodes PNG payloads for Kitty graphics (`f=100`) using macOS ImageIO into straight RGBA8
/// buffers owned by `libghostty-vt`'s allocator.
private let decodeKittyPngCallback: GhosttySysDecodePngFn = { _, allocator, dataPtr, dataLen, outPtr in
    guard let dataPtr, dataLen >= pngMagicBytes.count, let outPtr else { return false }
    for index in 0..<pngMagicBytes.count where dataPtr[index] != pngMagicBytes[index] {
        return false
    }

    return autoreleasepool {
        guard let cfData = CFDataCreateWithBytesNoCopy(
            kCFAllocatorDefault,
            dataPtr,
            dataLen,
            kCFAllocatorNull
        ) else {
            return false
        }

        let sourceOptions: [CFString: Any] = [
            kCGImageSourceShouldCache: false,
            kCGImageSourceTypeIdentifierHint: "public.png" as CFString,
        ]
        guard let source = CGImageSourceCreateWithData(cfData, sourceOptions as CFDictionary),
              let cgImage = CGImageSourceCreateImageAtIndex(source, 0, sourceOptions as CFDictionary)
        else {
            return false
        }

        let width = cgImage.width
        let height = cgImage.height
        guard width > 0, height > 0,
              width <= maxDecodedKittyDimension,
              height <= maxDecodedKittyDimension
        else {
            return false
        }

        let (pixelCount, pixelOverflow) = width.multipliedReportingOverflow(by: height)
        let (byteCount, byteOverflow) = pixelCount.multipliedReportingOverflow(by: 4)
        guard !pixelOverflow, !byteOverflow, byteCount > 0 else {
            return false
        }
        guard let dst = ghostty_alloc(allocator, byteCount) else {
            return false
        }
        memset(dst, 0, byteCount)

        guard let colorSpace = CGColorSpace(name: CGColorSpace.sRGB),
              let ctx = CGContext(
                  data: dst,
                  width: width,
                  height: height,
                  bitsPerComponent: 8,
                  bytesPerRow: width * 4,
                  space: colorSpace,
                  bitmapInfo: CGImageAlphaInfo.premultipliedLast.rawValue
              )
        else {
            ghostty_free(allocator, dst, byteCount)
            return false
        }

        ctx.draw(cgImage, in: CGRect(x: 0, y: 0, width: width, height: height))

        // Convert premultiplied RGBA to straight RGBA per GhosttySysImage contract.
        for i in 0..<pixelCount {
            let base = i * 4
            let a = Int(dst[base + 3])
            if a > 0 && a < 255 {
                dst[base] = UInt8(min(255, (Int(dst[base]) * 255 + a / 2) / a))
                dst[base + 1] = UInt8(min(255, (Int(dst[base + 1]) * 255 + a / 2) / a))
                dst[base + 2] = UInt8(min(255, (Int(dst[base + 2]) * 255 + a / 2) / a))
            }
        }

        outPtr.pointee.width = UInt32(width)
        outPtr.pointee.height = UInt32(height)
        outPtr.pointee.data = dst
        outPtr.pointee.data_len = byteCount
        return true
    }
}

/// Process-wide one-time registration of `libghostty-vt` system callbacks (`GHOSTTY_SYS_OPT_DECODE_PNG`).
private let registerGhosttySystemOnce: Void = {
    _ = ghostty_sys_set(
        GHOSTTY_SYS_OPT_DECODE_PNG,
        unsafeBitCast(decodeKittyPngCallback, to: UnsafeRawPointer.self)
    )
}()

/// Thread-safe, zero-scrollback Swift wrapper around `libghostty-vt` 1.1.0.
///
/// Lock ordering is strictly `renderLock -> lock`:
/// - `renderLock` serializes all `renderState`/`rowIterator`/`rowCells` access and blocks `close()`
///   from freeing handles while a frame draw is active.
/// - `lock` protects `terminal` mutations, encoders, and callback properties, and is released before
///   CoreText rendering runs so PTY VT writes never stall on drawing.
public final class GhosttyTerminalEngine: @unchecked Sendable {
    private let renderLock = NSLock()
    private let lock = NSLock()
    private var isClosed = false

    private var terminal: GhosttyTerminal?
    private var renderState: GhosttyRenderState?
    private var rowIterator: GhosttyRenderStateRowIterator?
    private var rowCells: GhosttyRenderStateRowCells?
    private var imageIterator: GhosttyRenderStateImageIterator?
    private var keyEncoder: GhosttyKeyEncoder?
    private var keyEvent: GhosttyKeyEvent?
    private var mouseEncoder: GhosttyMouseEncoder?
    private var mouseEvent: GhosttyMouseEvent?

    private var geometry: TerminalGeometry
    // The PTY can change a button's meaning before AppKit paints the next frame.
    private var revision: UInt64 = 0
    private var renderedRevision: UInt64?
    private var isDark: Bool
    private var renderHeld = false

    // Buffered inside C callbacks while `lock` is held, flushed immediately after `lock.unlock()`.
    private var pendingPTYWrites: [Data] = []
    private var pendingTitle: String?
    private var pendingClipboard: String?

    private var _onWritePTY: ((Data) -> Void)?
    private var _onTitleChanged: ((String) -> Void)?
    private var _onClipboardWrite: ((String) -> Void)?

    public var onWritePTY: ((Data) -> Void)? {
        get {
            lock.lock()
            defer { lock.unlock() }
            return _onWritePTY
        }
        set {
            lock.lock()
            _onWritePTY = isClosed ? nil : newValue
            lock.unlock()
        }
    }

    public var onTitleChanged: ((String) -> Void)? {
        get {
            lock.lock()
            defer { lock.unlock() }
            return _onTitleChanged
        }
        set {
            lock.lock()
            _onTitleChanged = isClosed ? nil : newValue
            lock.unlock()
        }
    }

    /// Receives text that the program copies. The program can never read the clipboard, because
    /// `GHOSTTY_TERMINAL_OPT_CLIPBOARD_READ` stays unset.
    public var onClipboardWrite: ((String) -> Void)? {
        get {
            lock.lock()
            defer { lock.unlock() }
            return _onClipboardWrite
        }
        set {
            lock.lock()
            _onClipboardWrite = isClosed ? nil : newValue
            lock.unlock()
        }
    }

    public init(
        cols: UInt16 = 80,
        rows: UInt16 = 24,
        cellWidthPx: UInt32 = 16,
        cellHeightPx: UInt32 = 34,
        isDark: Bool = true,
        kittyImageStorageLimitBytes: UInt64 = 8 * 1024 * 1024
    ) throws {
        _ = registerGhosttySystemOnce
        self.geometry = TerminalGeometry(
            cols: cols,
            rows: rows,
            cellWidthPx: cellWidthPx,
            cellHeightPx: cellHeightPx
        )
        self.isDark = isDark

        var term: GhosttyTerminal?
        guard ghostty_terminal_new(nil, &term, self.geometry.cols, self.geometry.rows) == GHOSTTY_SUCCESS,
              let term
        else {
            throw GhosttyEngineError.allocationFailed("ghostty_terminal_new")
        }
        self.terminal = term

        var rstate: GhosttyRenderState?
        var riter: GhosttyRenderStateRowIterator?
        var rcells: GhosttyRenderStateRowCells?
        var iiter: GhosttyRenderStateImageIterator?
        var kenc: GhosttyKeyEncoder?
        var kevt: GhosttyKeyEvent?
        var menc: GhosttyMouseEncoder?
        var mevt: GhosttyMouseEvent?

        guard ghostty_render_state_new(nil, &rstate) == GHOSTTY_SUCCESS,
              ghostty_render_state_row_iterator_new(nil, &riter) == GHOSTTY_SUCCESS,
              ghostty_render_state_row_cells_new(nil, &rcells) == GHOSTTY_SUCCESS,
              ghostty_render_state_image_iterator_new(nil, &iiter) == GHOSTTY_SUCCESS,
              ghostty_key_encoder_new(nil, &kenc) == GHOSTTY_SUCCESS,
              ghostty_key_event_new(nil, &kevt) == GHOSTTY_SUCCESS,
              ghostty_mouse_encoder_new(nil, &menc) == GHOSTTY_SUCCESS,
              ghostty_mouse_event_new(nil, &mevt) == GHOSTTY_SUCCESS
        else {
            ghostty_mouse_event_free(mevt)
            ghostty_mouse_encoder_free(menc)
            ghostty_key_event_free(kevt)
            ghostty_key_encoder_free(kenc)
            ghostty_render_state_image_iterator_free(iiter)
            ghostty_render_state_row_cells_free(rcells)
            ghostty_render_state_row_iterator_free(riter)
            ghostty_render_state_free(rstate)
            ghostty_terminal_free(term)
            self.terminal = nil
            throw GhosttyEngineError.allocationFailed("ghostty_vt_handles")
        }

        self.renderState = rstate
        self.rowIterator = riter
        self.rowCells = rcells
        self.imageIterator = iiter
        self.keyEncoder = kenc
        self.keyEvent = kevt
        self.mouseEncoder = menc
        self.mouseEvent = mevt

        var trackLastCell = true
        _ = ghostty_mouse_encoder_set(menc, GHOSTTY_MOUSE_ENCODER_OPT_TRACK_LAST_CELL, &trackLastCell)

        // Zero scrollback: `vapor --here` renders on the alternate screen, so retaining
        // scrollback pages only wastes memory.
        var zeroScrollback: Int = 0
        _ = ghostty_terminal_set(term, GHOSTTY_TERMINAL_OPT_SCROLLBACK_MAX_BYTES, &zeroScrollback)

        var kittyLimit = kittyImageStorageLimitBytes
        _ = ghostty_terminal_set(term, GHOSTTY_TERMINAL_OPT_KITTY_IMAGE_STORAGE_LIMIT, &kittyLimit)

        let terminfo = "xterm-256color"
        terminfo.utf8CString.withUnsafeBufferPointer { buf in
            if let base = buf.baseAddress {
                base.withMemoryRebound(to: UInt8.self, capacity: max(0, buf.count - 1)) { ptr in
                    var gs = GhosttyString(ptr: ptr, len: max(0, buf.count - 1))
                    _ = ghostty_terminal_set(term, GHOSTTY_TERMINAL_OPT_TERMINFO_NAME, &gs)
                }
            }
        }

        _ = ghostty_terminal_resize(
            term,
            self.geometry.cols,
            self.geometry.rows,
            self.geometry.cellWidthPx,
            self.geometry.cellHeightPx
        )

        applyThemeLocked(term, isDark: isDark)
        installCallbacksLocked(term)
    }

    deinit {
        close()
    }

    /// Deterministically releases all `libghostty-vt` memory after any active `drawFrame` completes.
    public func close() {
        renderLock.lock()
        defer { renderLock.unlock() }
        lock.lock()
        guard !isClosed else {
            lock.unlock()
            return
        }
        isClosed = true

        if let term = terminal {
            _ = ghostty_terminal_set(term, GHOSTTY_TERMINAL_OPT_WRITE_PTY, nil)
            _ = ghostty_terminal_set(term, GHOSTTY_TERMINAL_OPT_COLOR_SCHEME, nil)
            _ = ghostty_terminal_set(term, GHOSTTY_TERMINAL_OPT_SIZE, nil)
            _ = ghostty_terminal_set(term, GHOSTTY_TERMINAL_OPT_RENDER_HOLD, nil)
            _ = ghostty_terminal_set(term, GHOSTTY_TERMINAL_OPT_TITLE_CHANGED, nil)
            _ = ghostty_terminal_set(term, GHOSTTY_TERMINAL_OPT_CLIPBOARD_WRITE, nil)
            _ = ghostty_terminal_set(term, GHOSTTY_TERMINAL_OPT_USERDATA, nil)
        }

        ghostty_mouse_event_free(mouseEvent)
        ghostty_mouse_encoder_free(mouseEncoder)
        ghostty_key_event_free(keyEvent)
        ghostty_key_encoder_free(keyEncoder)
        ghostty_render_state_image_iterator_free(imageIterator)
        ghostty_render_state_row_cells_free(rowCells)
        ghostty_render_state_row_iterator_free(rowIterator)
        ghostty_render_state_free(renderState)
        ghostty_terminal_free(terminal)

        mouseEvent = nil
        mouseEncoder = nil
        keyEvent = nil
        keyEncoder = nil
        imageIterator = nil
        rowCells = nil
        rowIterator = nil
        renderState = nil
        terminal = nil
        pendingPTYWrites.removeAll(keepingCapacity: false)
        pendingTitle = nil
        pendingClipboard = nil
        _onWritePTY = nil
        _onTitleChanged = nil
        _onClipboardWrite = nil
        lock.unlock()
    }

    public var currentGeometry: TerminalGeometry {
        lock.lock()
        defer { lock.unlock() }
        return geometry
    }

    public var isRenderHeld: Bool {
        lock.lock()
        defer { lock.unlock() }
        return renderHeld
    }

    /// Feeds raw VT output bytes from the PTY. Returns `true` when the view should redraw
    /// (false while synchronized output mode 2026 holds rendering).
    @discardableResult
    public func writeVT(_ data: Data) -> Bool {
        guard !data.isEmpty else { return false }
        var replies: [Data] = []
        var titleUpdate: String?
        var copiedText: String?
        let shouldRedraw: Bool
        let writeHandler: ((Data) -> Void)?
        let titleHandler: ((String) -> Void)?
        let clipboardHandler: ((String) -> Void)?

        lock.lock()
        if !isClosed, let term = terminal {
            revision &+= 1
            data.withUnsafeBytes { raw in
                if let ptr = raw.bindMemory(to: UInt8.self).baseAddress {
                    ghostty_terminal_vt_write(term, ptr, raw.count)
                }
            }
            replies = pendingPTYWrites
            pendingPTYWrites.removeAll(keepingCapacity: true)
            titleUpdate = pendingTitle
            pendingTitle = nil
            copiedText = pendingClipboard
            pendingClipboard = nil
            shouldRedraw = !renderHeld
        } else {
            shouldRedraw = false
        }
        writeHandler = _onWritePTY
        titleHandler = _onTitleChanged
        clipboardHandler = _onClipboardWrite
        lock.unlock()

        for reply in replies {
            writeHandler?(reply)
        }
        if let titleUpdate {
            titleHandler?(titleUpdate)
        }
        if let copiedText {
            clipboardHandler?(copiedText)
        }
        return shouldRedraw
    }

    public func resize(cols: UInt16, rows: UInt16, cellWidthPx: UInt32, cellHeightPx: UInt32) {
        var replies: [Data] = []
        let writeHandler: ((Data) -> Void)?

        lock.lock()
        guard !isClosed, let term = terminal else {
            lock.unlock()
            return
        }
        revision &+= 1
        geometry = TerminalGeometry(
            cols: cols,
            rows: rows,
            cellWidthPx: cellWidthPx,
            cellHeightPx: cellHeightPx
        )
        _ = ghostty_terminal_resize(
            term,
            geometry.cols,
            geometry.rows,
            geometry.cellWidthPx,
            geometry.cellHeightPx
        )
        replies = pendingPTYWrites
        pendingPTYWrites.removeAll(keepingCapacity: true)
        writeHandler = _onWritePTY
        lock.unlock()

        for reply in replies {
            writeHandler?(reply)
        }
    }

    /// Updates default foreground/background colors for macOS Light/Dark Mode and sends
    /// an unsolicited color-scheme report (`CSI ? 997 ; 1/2 n`) if mode 2031 is active.
    public func setAppearance(isDark newDark: Bool) {
        var schemeReport: Data?
        let writeHandler: ((Data) -> Void)?

        lock.lock()
        guard !isClosed, let term = terminal else {
            lock.unlock()
            return
        }
        let changed = (isDark != newDark)
        isDark = newDark
        applyThemeLocked(term, isDark: newDark)

        if changed {
            var modeConfig = GhosttyTerminalModeConfig(mode: modeReportColorScheme, value: false)
            if ghostty_terminal_get(term, GHOSTTY_TERMINAL_DATA_MODE, &modeConfig) == GHOSTTY_SUCCESS,
               modeConfig.value
            {
                let scheme: GhosttyColorScheme = newDark ? GHOSTTY_COLOR_SCHEME_DARK : GHOSTTY_COLOR_SCHEME_LIGHT
                var buf = [UInt8](repeating: 0, count: 32)
                var written: Int = 0
                if ghostty_color_scheme_report_encode(scheme, &buf, buf.count, &written) == GHOSTTY_SUCCESS,
                   written > 0
                {
                    schemeReport = Data(buf[0..<written])
                }
            }
        }
        writeHandler = _onWritePTY
        lock.unlock()

        if let schemeReport {
            writeHandler?(schemeReport)
        }
    }

    // MARK: - Input Encoding

    public func encodeKey(
        action: GhosttyKeyAction = GHOSTTY_KEY_ACTION_PRESS,
        key: GhosttyKey,
        mods: GhosttyMods,
        consumedMods: GhosttyMods = 0,
        utf8: String? = nil,
        unshiftedCodepoint: UInt32 = 0,
        optionAsAlt: GhosttyOptionAsAlt = GHOSTTY_OPTION_AS_ALT_TRUE
    ) -> Data {
        lock.lock()
        defer { lock.unlock() }
        guard !isClosed,
              let term = terminal,
              let encoder = keyEncoder,
              let event = keyEvent
        else {
            return Data()
        }

        _ = ghostty_key_encoder_set_from_terminal(encoder, term)
        var optAlt = optionAsAlt
        _ = ghostty_key_encoder_set(encoder, GHOSTTY_KEY_ENCODER_OPT_MACOS_OPTION_AS_ALT, &optAlt)

        _ = ghostty_key_event_set_action(event, action)
        _ = ghostty_key_event_set_key(event, key)
        _ = ghostty_key_event_set_mods(event, mods)
        _ = ghostty_key_event_set_consumed_mods(event, consumedMods)
        _ = ghostty_key_event_set_composing(event, false)
        _ = ghostty_key_event_set_unshifted_codepoint(event, unshiftedCodepoint)

        let encodeNow: () -> Data = {
            var out = [UInt8](repeating: 0, count: 128)
            var written: Int = 0
            let rc = ghostty_key_encoder_encode(encoder, event, &out, out.count, &written)
            if rc == GHOSTTY_SUCCESS, written > 0 {
                return Data(out[0..<written])
            }
            if rc == GHOSTTY_OUT_OF_SPACE, written > 0 {
                var dynamic = [UInt8](repeating: 0, count: written)
                var w2: Int = 0
                if ghostty_key_encoder_encode(encoder, event, &dynamic, dynamic.count, &w2) == GHOSTTY_SUCCESS,
                   w2 > 0
                {
                    return Data(dynamic[0..<w2])
                }
            }
            return Data()
        }

        if let utf8, !utf8.isEmpty {
            let bytes = Array(utf8.utf8)
            return bytes.withUnsafeBufferPointer { buf in
                _ = ghostty_key_event_set_utf8(event, GhosttyString(ptr: buf.baseAddress, len: buf.count))
                defer {
                    _ = ghostty_key_event_set_utf8(event, GhosttyString(ptr: nil, len: 0))
                }
                return encodeNow()
            }
        } else {
            _ = ghostty_key_event_set_utf8(event, GhosttyString(ptr: nil, len: 0))
            return encodeNow()
        }
    }

    public func encodeMouse(
        action: GhosttyMouseAction,
        button: GhosttyMouseButton?,
        mods: GhosttyMods,
        positionPx: CGPoint,
        paddingPx: CGPoint = .zero,
        anyButtonPressed: Bool
    ) -> Data {
        lock.lock()
        defer { lock.unlock() }
        guard !isClosed,
              let term = terminal,
              let encoder = mouseEncoder,
              let event = mouseEvent
        else {
            return Data()
        }

        _ = ghostty_mouse_encoder_set_from_terminal(encoder, term)

        var size = GhosttyMouseEncoderSize()
        ghostty_sized_init(&size, MemoryLayout<GhosttyMouseEncoderSize>.size)
        let padX = UInt32(max(0, paddingPx.x.rounded()))
        let padY = UInt32(max(0, paddingPx.y.rounded()))
        size.screen_width = geometry.widthPx + padX * 2
        size.screen_height = geometry.heightPx + padY * 2
        size.cell_width = geometry.cellWidthPx
        size.cell_height = geometry.cellHeightPx
        size.padding_left = padX
        size.padding_right = padX
        size.padding_top = padY
        size.padding_bottom = padY
        _ = ghostty_mouse_encoder_set(encoder, GHOSTTY_MOUSE_ENCODER_OPT_SIZE, &size)

        var anyPressed = anyButtonPressed
        _ = ghostty_mouse_encoder_set(encoder, GHOSTTY_MOUSE_ENCODER_OPT_ANY_BUTTON_PRESSED, &anyPressed)

        _ = ghostty_mouse_event_set_action(event, action)
        if let button {
            _ = ghostty_mouse_event_set_button(event, button)
        } else {
            _ = ghostty_mouse_event_clear_button(event)
        }
        _ = ghostty_mouse_event_set_mods(event, mods)
        _ = ghostty_mouse_event_set_position(
            event,
            GhosttyMousePosition(x: Float(positionPx.x), y: Float(positionPx.y))
        )

        var out = [UInt8](repeating: 0, count: 128)
        var written: Int = 0
        if ghostty_mouse_encoder_encode(encoder, event, &out, out.count, &written) == GHOSTTY_SUCCESS,
           written > 0
        {
            return Data(out[0..<written])
        }
        return Data()
    }

    public func encodePaste(_ text: String) -> Data {
        guard !text.isEmpty else { return Data() }
        lock.lock()
        var bracketed = false
        if !isClosed, let term = terminal {
            var modeConfig = GhosttyTerminalModeConfig(mode: modeBracketedPaste, value: false)
            if ghostty_terminal_get(term, GHOSTTY_TERMINAL_DATA_MODE, &modeConfig) == GHOSTTY_SUCCESS {
                bracketed = modeConfig.value
            }
        }
        lock.unlock()

        var mutableInput = Array(text.utf8).map { CChar(bitPattern: $0) }
        return mutableInput.withUnsafeMutableBufferPointer { inputBuf in
            guard let base = inputBuf.baseAddress else { return Data() }
            var needed: Int = 0
            let probe = ghostty_paste_encode(base, inputBuf.count, bracketed, nil, 0, &needed)
            guard (probe == GHOSTTY_OUT_OF_SPACE || probe == GHOSTTY_SUCCESS), needed > 0 else {
                return Data()
            }
            var out = [UInt8](repeating: 0, count: needed)
            var written: Int = 0
            if ghostty_paste_encode(base, inputBuf.count, bracketed, &out, out.count, &written) == GHOSTTY_SUCCESS,
               written > 0
            {
                return Data(out[0..<written])
            }
            return Data()
        }
    }

    public func encodeFocus(gained: Bool) -> Data {
        lock.lock()
        var enabled = false
        if !isClosed, let term = terminal {
            var modeConfig = GhosttyTerminalModeConfig(mode: modeFocusEvent, value: false)
            if ghostty_terminal_get(term, GHOSTTY_TERMINAL_DATA_MODE, &modeConfig) == GHOSTTY_SUCCESS {
                enabled = modeConfig.value
            }
        }
        lock.unlock()
        guard enabled else { return Data() }

        let event: GhosttyFocusEvent = gained ? GHOSTTY_FOCUS_GAINED : GHOSTTY_FOCUS_LOST
        var out = [UInt8](repeating: 0, count: 16)
        var written: Int = 0
        if ghostty_focus_encode(event, &out, out.count, &written) == GHOSTTY_SUCCESS, written > 0 {
            return Data(out[0..<written])
        }
        return Data()
    }

    // MARK: - Rendering Snapshot

    /// Updates `renderState` and syncs Kitty graphics pixels under `lock`, then releases `lock`
    /// while holding `renderLock` so `body` can iterate rows and draw without blocking PTY VT writes
    /// and without racing against `close()`.
    @discardableResult
    public func drawFrame(
        imageCache: inout [KittyImageCacheKey: CGImage],
        body: (
            _ renderState: GhosttyRenderState,
            _ rowIterator: GhosttyRenderStateRowIterator,
            _ rowCells: GhosttyRenderStateRowCells,
            _ cols: UInt16,
            _ rows: UInt16,
            _ defaultBg: TerminalRGB,
            _ defaultFg: TerminalRGB,
            _ cursor: TerminalCursorState,
            _ placements: [KittyPlacement],
            _ images: [KittyImageCacheKey: CGImage],
            _ colors: GhosttyRenderStateColors
        ) -> Void
    ) -> UInt64? {
        renderLock.lock()
        defer { renderLock.unlock() }

        var rstateRef: GhosttyRenderState?
        var riterRef: GhosttyRenderStateRowIterator?
        var rcellsRef: GhosttyRenderStateRowCells?
        var placements: [KittyPlacement] = []

        lock.lock()
        let frame = revision
        if !isClosed,
           let term = terminal,
           let rstate = renderState,
           let riter = rowIterator,
           let rcells = rowCells,
           let iiter = imageIterator
        {
            if ghostty_render_state_begin_update(rstate, term) == GHOSTTY_SUCCESS,
               ghostty_render_state_end_update(rstate) == GHOSTTY_SUCCESS
            {
                placements = collectPlacementsAndSyncImagesLocked(
                    term: term,
                    renderState: rstate,
                    imageIterator: iiter,
                    imageCache: &imageCache
                )
                rstateRef = rstate
                riterRef = riter
                rcellsRef = rcells
            }
        }
        lock.unlock()

        guard let rstate = rstateRef,
              let riter = riterRef,
              let rcells = rcellsRef
        else {
            return nil
        }

        var cols: UInt16 = 0
        var rows: UInt16 = 0
        _ = ghostty_render_state_get(rstate, GHOSTTY_RENDER_STATE_DATA_COLS, &cols)
        _ = ghostty_render_state_get(rstate, GHOSTTY_RENDER_STATE_DATA_ROWS, &rows)

        var colors = GhosttyRenderStateColors()
        ghostty_sized_init(&colors, MemoryLayout<GhosttyRenderStateColors>.size)
        _ = ghostty_render_state_get(rstate, GHOSTTY_RENDER_STATE_DATA_COLORS, &colors)

        var cursorRaw = GhosttyRenderStateCursor()
        ghostty_sized_init(&cursorRaw, MemoryLayout<GhosttyRenderStateCursor>.size)
        _ = ghostty_render_state_get(rstate, GHOSTTY_RENDER_STATE_DATA_CURSOR, &cursorRaw)

        let shape: TerminalCursorShape
        switch cursorRaw.visual_style {
        case GHOSTTY_CURSOR_STYLE_BAR: shape = .bar
        case GHOSTTY_CURSOR_STYLE_UNDERLINE: shape = .underline
        case GHOSTTY_CURSOR_STYLE_BLOCK_HOLLOW: shape = .hollowBlock
        default: shape = .block
        }

        let cursor = TerminalCursorState(
            visible: cursorRaw.visible && cursorRaw.viewport_has_value,
            x: cursorRaw.viewport_x,
            y: cursorRaw.viewport_y,
            wideTail: cursorRaw.wide_tail,
            shape: shape,
            color: colors.cursor_has_value ? TerminalRGB(colors.cursor) : nil
        )

        body(
            rstate,
            riter,
            rcells,
            cols,
            rows,
            TerminalRGB(colors.background),
            TerminalRGB(colors.foreground),
            cursor,
            placements,
            imageCache,
            colors
        )

        _ = ghostty_render_state_clean(rstate)
        renderedRevision = frame
        return frame
    }

    /// Read one row of the last rendered snapshot without copying the grid on every frame.
    func displayedRow(_ row: Int, frame: UInt64) -> [String]? {
        renderLock.lock()
        defer { renderLock.unlock() }
        guard frame == renderedRevision, let state = renderState,
              var iterator = rowIterator, var cells = rowCells,
              ghostty_render_state_get(state, GHOSTTY_RENDER_STATE_DATA_ROW_ITERATOR, &iterator) == GHOSTTY_SUCCESS
        else { return nil }
        var index = 0
        while ghostty_render_state_row_iterator_next(iterator) {
            defer { index += 1 }
            guard index == row else { continue }
            guard ghostty_render_state_row_get(iterator, GHOSTTY_RENDER_STATE_ROW_DATA_CELLS, &cells) == GHOSTTY_SUCCESS
            else { return nil }
            var result: [String] = []
            var scratch = [UInt8](repeating: 0, count: 64)
            while ghostty_render_state_row_cells_next(cells) {
                result.append(readCellUTF8(cells, scratch: &scratch))
            }
            return result
        }
        return nil
    }

    /// Read one row as the program has it by now. The last rendered snapshot stays as it is.
    func currentRow(_ row: Int) -> [String]? {
        lock.lock()
        defer { lock.unlock() }
        guard !isClosed, let term = terminal, let y = UInt32(exactly: row) else { return nil }
        var point = GhosttyPoint()
        point.tag = GHOSTTY_POINT_TAG_VIEWPORT
        var scalars = [UInt32](repeating: 0, count: 8)
        var result: [String] = []
        for x in 0..<geometry.cols {
            point.value.coordinate = GhosttyPointCoordinate(x: x, y: y)
            var cell = GhosttyGridRef()
            guard ghostty_terminal_grid_ref(term, point, &cell) == GHOSTTY_SUCCESS else { return nil }
            var count = 0
            var read = ghostty_grid_ref_graphemes(&cell, &scalars, scalars.count, &count)
            if read == GHOSTTY_OUT_OF_SPACE {
                scalars = [UInt32](repeating: 0, count: count)
                read = ghostty_grid_ref_graphemes(&cell, &scalars, scalars.count, &count)
            }
            guard read == GHOSTTY_SUCCESS else { return nil }
            var text = ""
            text.unicodeScalars.append(contentsOf: scalars[..<count].compactMap(Unicode.Scalar.init))
            result.append(text)
        }
        return result
    }

    // MARK: - Diagnostics & Testing Helpers

    public func plainTextLines() -> [String] {
        var cache: [KittyImageCacheKey: CGImage] = [:]
        var lines: [String] = []
        drawFrame(imageCache: &cache) { rstate, riter, rcells, _, _, _, _, _, _, _, _ in
            var iterHandle = riter
            guard ghostty_render_state_get(rstate, GHOSTTY_RENDER_STATE_DATA_ROW_ITERATOR, &iterHandle) == GHOSTTY_SUCCESS
            else {
                return
            }
            var utf8Scratch = [UInt8](repeating: 0, count: 64)
            while ghostty_render_state_row_iterator_next(iterHandle) {
                var cellsHandle = rcells
                guard ghostty_render_state_row_get(iterHandle, GHOSTTY_RENDER_STATE_ROW_DATA_CELLS, &cellsHandle) == GHOSTTY_SUCCESS
                else {
                    continue
                }
                var rowString = ""
                while ghostty_render_state_row_cells_next(cellsHandle) {
                    let grapheme = readCellUTF8(cellsHandle, scratch: &utf8Scratch)
                    rowString.append(grapheme.isEmpty ? " " : grapheme)
                }
                while rowString.last == " " {
                    rowString.removeLast()
                }
                lines.append(rowString)
            }
        }
        return lines
    }

    public func scrollbackRowCount() -> Int {
        lock.lock()
        defer { lock.unlock() }
        guard !isClosed, let term = terminal else { return 0 }
        var count: Int = 0
        if ghostty_terminal_get(term, GHOSTTY_TERMINAL_DATA_SCROLLBACK_ROWS, &count) == GHOSTTY_SUCCESS {
            return count
        }
        return 0
    }

    public func kittyPlacementCount() -> Int {
        var cache: [KittyImageCacheKey: CGImage] = [:]
        var count = 0
        drawFrame(imageCache: &cache) { _, _, _, _, _, _, _, _, placements, _, _ in
            count = placements.count
        }
        return count
    }

    // MARK: - Internal Helpers

    private func applyThemeLocked(_ term: GhosttyTerminal, isDark: Bool) {
        let palette = isDark ? TerminalPalette.dark : TerminalPalette.light
        var fg = palette.foreground.ghostty
        var bg = palette.background.ghostty
        var cur = palette.cursor.ghostty
        _ = ghostty_terminal_set(term, GHOSTTY_TERMINAL_OPT_COLOR_FOREGROUND, &fg)
        _ = ghostty_terminal_set(term, GHOSTTY_TERMINAL_OPT_COLOR_BACKGROUND, &bg)
        _ = ghostty_terminal_set(term, GHOSTTY_TERMINAL_OPT_COLOR_CURSOR, &cur)
    }

    private func installCallbacksLocked(_ term: GhosttyTerminal) {
        let userdata = Unmanaged.passUnretained(self).toOpaque()
        _ = ghostty_terminal_set(term, GHOSTTY_TERMINAL_OPT_USERDATA, userdata)

        let writePtyFn: GhosttyTerminalWritePtyFn = { _, ud, dataPtr, len in
            guard let ud, let dataPtr, len > 0 else { return }
            let engine = Unmanaged<GhosttyTerminalEngine>.fromOpaque(ud).takeUnretainedValue()
            engine.pendingPTYWrites.append(Data(bytes: dataPtr, count: len))
        }
        let colorSchemeFn: GhosttyTerminalColorSchemeFn = { _, ud, outScheme in
            guard let ud, let outScheme else { return false }
            let engine = Unmanaged<GhosttyTerminalEngine>.fromOpaque(ud).takeUnretainedValue()
            outScheme.pointee = engine.isDark ? GHOSTTY_COLOR_SCHEME_DARK : GHOSTTY_COLOR_SCHEME_LIGHT
            return true
        }
        let sizeFn: GhosttyTerminalSizeFn = { _, ud, outSize in
            guard let ud, let outSize else { return false }
            let engine = Unmanaged<GhosttyTerminalEngine>.fromOpaque(ud).takeUnretainedValue()
            outSize.pointee.rows = engine.geometry.rows
            outSize.pointee.columns = engine.geometry.cols
            outSize.pointee.cell_width = engine.geometry.cellWidthPx
            outSize.pointee.cell_height = engine.geometry.cellHeightPx
            return true
        }
        let renderHoldFn: GhosttyTerminalRenderHoldFn = { _, ud, held in
            guard let ud else { return }
            let engine = Unmanaged<GhosttyTerminalEngine>.fromOpaque(ud).takeUnretainedValue()
            engine.renderHeld = held
        }
        let titleChangedFn: GhosttyTerminalTitleChangedFn = { term, ud in
            guard let term, let ud else { return }
            let engine = Unmanaged<GhosttyTerminalEngine>.fromOpaque(ud).takeUnretainedValue()
            var gs = GhosttyString(ptr: nil, len: 0)
            if ghostty_terminal_get(term, GHOSTTY_TERMINAL_DATA_TITLE, &gs) == GHOSTTY_SUCCESS,
               let ptr = gs.ptr, gs.len > 0
            {
                let data = Data(bytes: ptr, count: gs.len)
                engine.pendingTitle = String(decoding: data, as: UTF8.self)
            } else {
                engine.pendingTitle = ""
            }
        }
        // A request to clear it, broken text, and anything besides text leave the clipboard as it is.
        let clipboardWriteFn: GhosttyTerminalClipboardWriteFn = { _, ud, write in
            guard let ud, let write else { return }
            let engine = Unmanaged<GhosttyTerminalEngine>.fromOpaque(ud).takeUnretainedValue()
            let request = write.pointee
            var reply = GhosttyClipboardWriteReply()
            ghostty_sized_init(&reply, MemoryLayout<GhosttyClipboardWriteReply>.size)
            reply.result = GHOSTTY_CLIPBOARD_WRITE_RESULT_UNSUPPORTED
            if request.location == GHOSTTY_CLIPBOARD_LOCATION_STANDARD, request.contents_len == 1,
               let content = request.contents?.pointee, ownedText(content.mime) == "text/plain"
            {
                if let text = ownedText(content.data), !text.isEmpty {
                    engine.pendingClipboard = text
                    reply.result = GHOSTTY_CLIPBOARD_WRITE_RESULT_SUCCESS
                } else {
                    reply.result = GHOSTTY_CLIPBOARD_WRITE_RESULT_INVALID_DATA
                }
            }
            request.reply(write, &reply)
        }

        _ = ghostty_terminal_set(term, GHOSTTY_TERMINAL_OPT_WRITE_PTY, unsafeBitCast(writePtyFn, to: UnsafeRawPointer.self))
        _ = ghostty_terminal_set(term, GHOSTTY_TERMINAL_OPT_COLOR_SCHEME, unsafeBitCast(colorSchemeFn, to: UnsafeRawPointer.self))
        _ = ghostty_terminal_set(term, GHOSTTY_TERMINAL_OPT_SIZE, unsafeBitCast(sizeFn, to: UnsafeRawPointer.self))
        _ = ghostty_terminal_set(term, GHOSTTY_TERMINAL_OPT_RENDER_HOLD, unsafeBitCast(renderHoldFn, to: UnsafeRawPointer.self))
        _ = ghostty_terminal_set(term, GHOSTTY_TERMINAL_OPT_TITLE_CHANGED, unsafeBitCast(titleChangedFn, to: UnsafeRawPointer.self))
        _ = ghostty_terminal_set(term, GHOSTTY_TERMINAL_OPT_CLIPBOARD_WRITE, unsafeBitCast(clipboardWriteFn, to: UnsafeRawPointer.self))
    }

    private func collectPlacementsAndSyncImagesLocked(
        term: GhosttyTerminal,
        renderState: GhosttyRenderState,
        imageIterator: GhosttyRenderStateImageIterator,
        imageCache: inout [KittyImageCacheKey: CGImage]
    ) -> [KittyPlacement] {
        var iter = imageIterator
        guard ghostty_render_state_get(renderState, GHOSTTY_RENDER_STATE_DATA_IMAGE_ITERATOR, &iter) == GHOSTTY_SUCCESS
        else {
            imageCache.removeAll(keepingCapacity: false)
            return []
        }

        var placements: [KittyPlacement] = []
        var referencedKeys = Set<KittyImageCacheKey>()

        while ghostty_render_state_image_iterator_next(iter) {
            var proto = GHOSTTY_IMAGE_PROTOCOL_KITTY
            guard ghostty_render_state_image_get(iter, GHOSTTY_RENDER_STATE_IMAGE_DATA_PROTOCOL, &proto) == GHOSTTY_SUCCESS,
                  proto == GHOSTTY_IMAGE_PROTOCOL_KITTY
            else {
                continue
            }
            var imageID: UInt32 = 0
            var imageGen: UInt64 = 0
            var layer = GHOSTTY_IMAGE_LAYER_BELOW_TEXT
            var z: Int32 = 0
            var col: Int32 = 0
            var row: Int32 = 0
            var offX: UInt32 = 0
            var offY: UInt32 = 0
            var pixW: UInt32 = 0
            var pixH: UInt32 = 0
            var srcX: UInt32 = 0
            var srcY: UInt32 = 0
            var srcW: UInt32 = 0
            var srcH: UInt32 = 0

            _ = ghostty_render_state_image_get(iter, GHOSTTY_RENDER_STATE_IMAGE_DATA_IMAGE_ID, &imageID)
            _ = ghostty_render_state_image_get(iter, GHOSTTY_RENDER_STATE_IMAGE_DATA_IMAGE_GENERATION, &imageGen)
            _ = ghostty_render_state_image_get(iter, GHOSTTY_RENDER_STATE_IMAGE_DATA_LAYER, &layer)
            _ = ghostty_render_state_image_get(iter, GHOSTTY_RENDER_STATE_IMAGE_DATA_Z, &z)
            _ = ghostty_render_state_image_get(iter, GHOSTTY_RENDER_STATE_IMAGE_DATA_VIEWPORT_COL, &col)
            _ = ghostty_render_state_image_get(iter, GHOSTTY_RENDER_STATE_IMAGE_DATA_VIEWPORT_ROW, &row)
            _ = ghostty_render_state_image_get(iter, GHOSTTY_RENDER_STATE_IMAGE_DATA_CELL_OFFSET_X, &offX)
            _ = ghostty_render_state_image_get(iter, GHOSTTY_RENDER_STATE_IMAGE_DATA_CELL_OFFSET_Y, &offY)
            _ = ghostty_render_state_image_get(iter, GHOSTTY_RENDER_STATE_IMAGE_DATA_PIXEL_WIDTH, &pixW)
            _ = ghostty_render_state_image_get(iter, GHOSTTY_RENDER_STATE_IMAGE_DATA_PIXEL_HEIGHT, &pixH)
            _ = ghostty_render_state_image_get(iter, GHOSTTY_RENDER_STATE_IMAGE_DATA_SOURCE_X, &srcX)
            _ = ghostty_render_state_image_get(iter, GHOSTTY_RENDER_STATE_IMAGE_DATA_SOURCE_Y, &srcY)
            _ = ghostty_render_state_image_get(iter, GHOSTTY_RENDER_STATE_IMAGE_DATA_SOURCE_WIDTH, &srcW)
            _ = ghostty_render_state_image_get(iter, GHOSTTY_RENDER_STATE_IMAGE_DATA_SOURCE_HEIGHT, &srcH)

            guard pixW > 0, pixH > 0 else { continue }
            let key = KittyImageCacheKey(id: imageID, generation: imageGen)
            referencedKeys.insert(key)
            placements.append(
                KittyPlacement(
                    imageID: imageID,
                    imageGeneration: imageGen,
                    layer: Int32(layer.rawValue),
                    z: z,
                    viewportCol: col,
                    viewportRow: row,
                    cellOffsetX: offX,
                    cellOffsetY: offY,
                    pixelWidth: pixW,
                    pixelHeight: pixH,
                    sourceX: srcX,
                    sourceY: srcY,
                    sourceWidth: srcW,
                    sourceHeight: srcH
                )
            )
        }

        // Evict stale CGImages immediately so removed Kitty pictures never linger in memory.
        if !imageCache.isEmpty {
            for key in Array(imageCache.keys) where !referencedKeys.contains(key) {
                imageCache.removeValue(forKey: key)
            }
        }

        let missingKeys = referencedKeys.filter { imageCache[$0] == nil }
        if !missingKeys.isEmpty {
            var graphics: GhosttyKittyGraphics?
            if ghostty_terminal_get(term, GHOSTTY_TERMINAL_DATA_KITTY_GRAPHICS, &graphics) == GHOSTTY_SUCCESS,
               let graphics
            {
                for key in missingKeys {
                    if let cgImage = buildKittyCGImage(graphics: graphics, imageID: key.id) {
                        imageCache[key] = cgImage
                    }
                }
            }
        }

        placements.sort { lhs, rhs in
            if lhs.layer != rhs.layer { return lhs.layer < rhs.layer }
            return lhs.z < rhs.z
        }
        return placements
    }

    private func buildKittyCGImage(graphics: GhosttyKittyGraphics, imageID: UInt32) -> CGImage? {
        guard let image = ghostty_kitty_graphics_image(graphics, imageID) else { return nil }
        var width: UInt32 = 0
        var height: UInt32 = 0
        var format = GHOSTTY_KITTY_IMAGE_FORMAT_RGBA
        var pixels = GhosttyString(ptr: nil, len: 0)

        guard ghostty_kitty_graphics_image_get(image, GHOSTTY_KITTY_GRAPHICS_IMAGE_DATA_WIDTH, &width) == GHOSTTY_SUCCESS,
              ghostty_kitty_graphics_image_get(image, GHOSTTY_KITTY_GRAPHICS_IMAGE_DATA_HEIGHT, &height) == GHOSTTY_SUCCESS,
              ghostty_kitty_graphics_image_get(image, GHOSTTY_KITTY_GRAPHICS_IMAGE_DATA_FORMAT, &format) == GHOSTTY_SUCCESS,
              ghostty_kitty_graphics_image_get(image, GHOSTTY_KITTY_GRAPHICS_IMAGE_DATA_PIXELS, &pixels) == GHOSTTY_SUCCESS,
              let srcPtr = pixels.ptr,
              width > 0, height > 0,
              width <= UInt32(maxDecodedKittyDimension),
              height <= UInt32(maxDecodedKittyDimension)
        else {
            return nil
        }

        let w = Int(width)
        let h = Int(height)
        let (pixelCount, pixelOverflow) = w.multipliedReportingOverflow(by: h)
        let (byteCount, byteOverflow) = pixelCount.multipliedReportingOverflow(by: 4)
        guard !pixelOverflow, !byteOverflow, pixelCount > 0 else { return nil }

        // Copy & normalize to 32-bit premultiplied RGBA so CoreGraphics owns its bytes
        // independently of `libghostty-vt` storage mutations.
        var rgba = Data(count: byteCount)
        let converted: Bool = rgba.withUnsafeMutableBytes { dstRaw in
            guard let dst = dstRaw.bindMemory(to: UInt8.self).baseAddress else { return false }
            switch format {
            case GHOSTTY_KITTY_IMAGE_FORMAT_RGBA:
                guard pixels.len >= byteCount else { return false }
                for i in 0..<pixelCount {
                    let s = i * 4
                    let a = UInt16(srcPtr[s + 3])
                    if a == 255 {
                        dst[s] = srcPtr[s]
                        dst[s + 1] = srcPtr[s + 1]
                        dst[s + 2] = srcPtr[s + 2]
                        dst[s + 3] = 255
                    } else if a == 0 {
                        dst[s] = 0
                        dst[s + 1] = 0
                        dst[s + 2] = 0
                        dst[s + 3] = 0
                    } else {
                        dst[s] = UInt8((UInt16(srcPtr[s]) * a + 127) / 255)
                        dst[s + 1] = UInt8((UInt16(srcPtr[s + 1]) * a + 127) / 255)
                        dst[s + 2] = UInt8((UInt16(srcPtr[s + 2]) * a + 127) / 255)
                        dst[s + 3] = UInt8(a)
                    }
                }
                return true
            case GHOSTTY_KITTY_IMAGE_FORMAT_RGB:
                guard pixels.len >= pixelCount * 3 else { return false }
                for i in 0..<pixelCount {
                    let s = i * 3
                    let d = i * 4
                    dst[d] = srcPtr[s]
                    dst[d + 1] = srcPtr[s + 1]
                    dst[d + 2] = srcPtr[s + 2]
                    dst[d + 3] = 255
                }
                return true
            case GHOSTTY_KITTY_IMAGE_FORMAT_GRAY_ALPHA:
                guard pixels.len >= pixelCount * 2 else { return false }
                for i in 0..<pixelCount {
                    let g = UInt16(srcPtr[i * 2])
                    let a = UInt16(srcPtr[i * 2 + 1])
                    let premul = UInt8((g * a + 127) / 255)
                    let d = i * 4
                    dst[d] = premul
                    dst[d + 1] = premul
                    dst[d + 2] = premul
                    dst[d + 3] = UInt8(a)
                }
                return true
            case GHOSTTY_KITTY_IMAGE_FORMAT_GRAY:
                guard pixels.len >= pixelCount else { return false }
                for i in 0..<pixelCount {
                    let g = srcPtr[i]
                    let d = i * 4
                    dst[d] = g
                    dst[d + 1] = g
                    dst[d + 2] = g
                    dst[d + 3] = 255
                }
                return true
            default:
                return false
            }
        }
        guard converted,
              let provider = CGDataProvider(data: rgba as CFData),
              let space = CGColorSpace(name: CGColorSpace.sRGB)
        else {
            return nil
        }

        let bitmapInfo = CGBitmapInfo(rawValue: CGImageAlphaInfo.premultipliedLast.rawValue)
        return CGImage(
            width: w,
            height: h,
            bitsPerComponent: 8,
            bitsPerPixel: 32,
            bytesPerRow: w * 4,
            space: space,
            bitmapInfo: bitmapInfo,
            provider: provider,
            decode: nil,
            shouldInterpolate: true,
            intent: .defaultIntent
        )
    }
}

/// Copies a string that `libghostty-vt` only lends to a callback. Returns nil unless it is UTF-8.
private func ownedText(_ borrowed: GhosttyString) -> String? {
    String(bytes: UnsafeBufferPointer(start: borrowed.ptr, count: borrowed.len), encoding: .utf8)
}

/// Reads the current cell's UTF-8 grapheme cluster into a caller-owned reusable scratch buffer.
func readCellUTF8(_ cells: GhosttyRenderStateRowCells, scratch: inout [UInt8]) -> String {
    var result: GhosttyResult = GHOSTTY_SUCCESS
    var writtenLen: Int = 0
    scratch.withUnsafeMutableBufferPointer { buf in
        var gbuf = GhosttyBuffer(ptr: buf.baseAddress, cap: buf.count, len: 0)
        result = ghostty_render_state_row_cells_get(
            cells,
            GHOSTTY_RENDER_STATE_ROW_CELLS_DATA_GRAPHEMES_UTF8,
            &gbuf
        )
        writtenLen = gbuf.len
    }
    if result == GHOSTTY_OUT_OF_SPACE, writtenLen > 0 {
        scratch = [UInt8](repeating: 0, count: writtenLen)
        scratch.withUnsafeMutableBufferPointer { buf in
            var gbuf = GhosttyBuffer(ptr: buf.baseAddress, cap: buf.count, len: 0)
            result = ghostty_render_state_row_cells_get(
                cells,
                GHOSTTY_RENDER_STATE_ROW_CELLS_DATA_GRAPHEMES_UTF8,
                &gbuf
            )
            writtenLen = gbuf.len
        }
    }
    guard result == GHOSTTY_SUCCESS, writtenLen > 0 else {
        return ""
    }
    return String(decoding: scratch[0..<writtenLen], as: UTF8.self)
}
