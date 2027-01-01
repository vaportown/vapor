// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

import AppKit
import SwiftUI

/// [settings.first-run] Set up Rex before handing control to the bundled screen.
/// The terminal owns login discovery, service installation, and the settings review.
@MainActor
final class MacSetup: NSObject, ObservableObject, NSWindowDelegate {
    typealias Install = (@escaping @MainActor (RexInstallPhase) -> Void) async throws -> URL
    @Published private(set) var phase: RexInstallPhase = .idle
    private(set) var work: Task<Void, Never>?
    private var attempt = 0
    private var panel: NSWindow?
    private var didProceed = false
    private let locate: () -> URL?
    private let install: Install
    private let open: (URL) async throws -> Void
    private let record: (DesktopFeature) -> Void
    private let proceed: () -> Void
    var onFailure: (() -> Void)?

    init(locate: @escaping () -> URL? = { RexInstaller.installedURL() },
         install: @escaping Install = { report in try await RexInstaller.install(progress: report) },
         open: @escaping (URL) async throws -> Void = { url in
             guard url.pathExtension == "app" else { return }
             let config = NSWorkspace.OpenConfiguration()
             config.activates = false
             _ = try await NSWorkspace.shared.openApplication(at: url, configuration: config)
         }, record: @escaping (DesktopFeature) -> Void = { _ in },
         proceed: @escaping () -> Void) {
        self.record = record
        self.locate = locate
        self.install = install
        self.open = open
        self.proceed = proceed
    }

    var busy: Bool { work != nil }
    var inProgress: Bool { busy || panel != nil }

    func shouldShow(hasScreen: Bool) -> Bool {
        if inProgress { return true }
        // Let a person return to an open draft. Only completing setup or choosing Later lasts until quit.
        if hasScreen || didProceed { return false }
        let plist = FileManager.default.homeDirectoryForCurrentUser
            .appendingPathComponent("Library/LaunchAgents/town.vapor.vapord.plist")
        return locate() == nil || !FileManager.default.fileExists(atPath: plist.path)
    }

    func show() {
        if let panel {
            panel.presentVaporWindow()
            return
        }
        if let installed = locate() {
            begin(installed: installed)
            return
        }
        present()
    }

    private func present() {
        if panel == nil {
            let controller = NSHostingController(rootView: RexWelcome(setup: self))
            let window = NSWindow(contentViewController: controller)
            window.title = "Set up Vapor"
            window.styleMask = [.titled, .closable, .miniaturizable]
            window.isReleasedWhenClosed = false
            window.delegate = self
            window.center()
            panel = window
            record(.setupShown)
        }
        panel?.presentVaporWindow()
    }

    func start() {
        begin(installed: locate())
    }

    private func begin(installed: URL?) {
        guard !busy else { return }
        attempt += 1
        let id = attempt
        phase = .checking
        work = Task { [weak self, install, open] in
            do {
                try Task.checkCancellation()
                let app: URL
                if let installed {
                    app = installed
                } else {
                    self?.record(.rexInstallStarted)
                    app = try await install { [weak self] update in
                        guard let self, self.attempt == id, self.busy else { return }
                        if case .downloading = update, self.phase == .verifying || self.phase == .installing { return }
                        self.phase = update
                    }
                }
                try Task.checkCancellation()
                // The installer can find a copy installed concurrently and skip the download.
                if let self, self.attempt == id, self.phase == .installing { self.record(.rexInstalled) }
                try await open(app)
                guard let self, self.attempt == id else { return }
                self.work = nil
                self.record(.rexReady)
                self.phase = .idle
                self.finish()
            } catch {
                guard let self, self.attempt == id else { return }
                self.work = nil
                self.record(.rexFailed)
                self.phase = .failed(error.localizedDescription)
                if let onFailure = self.onFailure { onFailure() } else { self.present() }
            }
        }
    }

    func stop() {
        attempt += 1
        work?.cancel()
        work = nil
        phase = .idle
    }

    func windowWillClose(_ notification: Notification) {
        stop()
        panel = nil
    }

    func later() {
        record(.setupSkipped)
        stop()
        finish()
    }

    private func finish() {
        didProceed = true
        panel?.close()
        proceed()
    }
}

private struct RexWelcome: View {
    @ObservedObject var setup: MacSetup

    var body: some View {
        VStack(alignment: .leading, spacing: 16) {
            HStack(spacing: 12) {
                Image(nsImage: NSApp.applicationIconImage).resizable().frame(width: 54, height: 54)
                VStack(alignment: .leading, spacing: 3) {
                    Text("Start your first session").font(.title2.bold())
                    Text("Vapor includes the command line and service.").foregroundStyle(.secondary)
                }
            }
            Divider()
            Text("Vapor opens each coding session in Rex. Install it from Superlogical, then choose a login and review what Vapor can do on its own.")
                .fixedSize(horizontal: false, vertical: true)
            if case let .failed(message) = setup.phase {
                Label(message, systemImage: "exclamationmark.triangle")
                    .fixedSize(horizontal: false, vertical: true)
                    .accessibilityIdentifier("rex-install-error")
            } else if setup.phase.isRunning {
                if case let .downloading(_, fraction) = setup.phase {
                    ProgressView(value: fraction).accessibilityLabel("Downloading Rex")
                } else {
                    ProgressView().controlSize(.small)
                }
            } else {
                Text("Vapor checks the download and app signatures before placing Rex in Applications.")
                    .foregroundStyle(.secondary).fixedSize(horizontal: false, vertical: true)
            }
            HStack {
                Link("Download page", destination: RexDistribution.downloadPageURL)
                Spacer()
                if setup.phase.isRunning {
                    Button("Cancel", action: setup.stop).keyboardShortcut(.cancelAction)
                        .disabled(setup.phase == .installing)
                } else {
                    Button("Later", action: setup.later).keyboardShortcut(.cancelAction)
                }
                Button(setup.phase.label, action: setup.start)
                    .keyboardShortcut(.defaultAction)
                    .disabled(setup.phase.isRunning)
                    .accessibilityIdentifier("install-rex")
            }
        }
        .padding(24)
        .frame(width: 450)
    }
}
