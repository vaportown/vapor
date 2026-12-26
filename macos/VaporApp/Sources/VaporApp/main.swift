// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

import AppKit
import Darwin
import Foundation
import VaporAppCore

private func runSelfTest(cycles: Int = 30) -> Int32 {
    guard let pngRep = NSBitmapImageRep(
        bitmapDataPlanes: nil,
        pixelsWide: 4,
        pixelsHigh: 4,
        bitsPerSample: 8,
        samplesPerPixel: 4,
        hasAlpha: true,
        isPlanar: false,
        colorSpaceName: .deviceRGB,
        bytesPerRow: 0,
        bitsPerPixel: 0
    ) else {
        return 1
    }
    pngRep.setColor(NSColor(srgbRed: 0.91, green: 0.365, blue: 0.165, alpha: 1.0), atX: 0, y: 0)
    guard let pngBase64 = pngRep.representation(using: .png, properties: [:])?.base64EncodedString() else {
        return 2
    }

    for cycle in 0..<cycles {
        let ok: Bool = autoreleasepool {
            let preset: PopoverSizePreset = cycle.isMultiple(of: 2) ? .narrow : .wide
            let view = TerminalCanvasView(frame: NSRect(origin: .zero, size: preset.size))
            let grid = view.computeGridSize(for: preset.size)
            guard let engine = try? GhosttyTerminalEngine(
                cols: grid.cols,
                rows: grid.rows,
                cellWidthPx: view.metrics.widthPx,
                cellHeightPx: view.metrics.heightPx,
                isDark: cycle.isMultiple(of: 2)
            ) else {
                return false
            }
            defer {
                view.detach()
                engine.close()
            }
            view.attach(engine: engine)
            let vt = "\u{1b}[?1049h\u{1b}[2J\u{1b}[H\u{1b}[1;38;2;232;93;42mVapor\u{1b}[0m cycle \(cycle)" +
                "\u{1b}[1;1H\u{1b}_Ga=t,i=1,f=100,q=2,m=0;\(pngBase64)\u{1b}\\" +
                "\u{1b}[1;1H\u{1b}_Ga=p,i=1,p=1,c=2,r=1,z=-1,C=1,q=2\u{1b}\\"
            _ = engine.writeVT(Data(vt.utf8))
            guard engine.kittyPlacementCount() == 1,
                  let rep = view.bitmapImageRepForCachingDisplay(in: view.bounds)
            else {
                return false
            }
            view.cacheDisplay(in: view.bounds, to: rep)
            return true
        }
        if !ok {
            return 3
        }
    }

    let sem = DispatchSemaphore(value: 0)
    let outputLock = NSLock()
    var accumulated = ""
    var sawOutput = false
    guard let pty = try? PTYSession(
        executablePath: "/bin/sh",
        arguments: ["-c", "printf 'OK\\n'; sleep 10"],
        cols: 60,
        rows: 20,
        widthPx: 960,
        heightPx: 640,
        onOutput: { data in
            outputLock.lock()
            accumulated += String(decoding: data, as: UTF8.self)
            let matched = !sawOutput && accumulated.contains("OK")
            if matched {
                sawOutput = true
            }
            outputLock.unlock()
            if matched {
                sem.signal()
            }
        },
        onExit: { _ in }
    ) else {
        return 4
    }
    _ = sem.wait(timeout: .now() + 2.0)
    let pid = pty.pid
    pty.resize(cols: 90, rows: 30, widthPx: 1440, heightPx: 960)
    pty.stop(waitForExit: true)
    outputLock.lock()
    let gotOutput = sawOutput
    outputLock.unlock()
    guard gotOutput, Darwin.kill(pid, 0) == -1, errno == ESRCH else {
        return 5
    }

    print("{\"is\":\"ok\",\"cycles\":\(cycles)}")
    return 0
}

let args = CommandLine.arguments
if args.contains("--version") {
    let version = Bundle.main.infoDictionary?["CFBundleShortVersionString"] as? String ?? "0.0.0"
    print("Vapor.app \(version)")
    exit(0)
}
if args.contains("--self-test") {
    exit(runSelfTest(cycles: 30))
}

let openRexOnLaunch = !args.contains("--menu-bar-only")

let app = NSApplication.shared
let delegate = VaporAppDelegate(openRexOnLaunch: openRexOnLaunch)
app.delegate = delegate
app.run()
