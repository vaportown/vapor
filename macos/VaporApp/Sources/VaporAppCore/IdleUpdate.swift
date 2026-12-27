// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

import Foundation

/// Sparkle installs on quit. A menu bar app can run for weeks without a quit.
@MainActor
final class IdleUpdate {
    private let defaults: UserDefaults
    private let relaunchKey = "town.vapor.app.backgroundUpdateBuild"
    private var install: (() -> Void)?
    private var idleSince: TimeInterval?
    private(set) var version: String?

    init(defaults: UserDefaults = .standard) {
        self.defaults = defaults
    }

    func schedule(version: String, build: String, install: @escaping () -> Void) {
        self.version = version
        idleSince = nil
        self.install = { [defaults, relaunchKey] in
            defaults.set(build, forKey: relaunchKey)
            install()
        }
    }

    func check(at now: TimeInterval, idle: Bool) {
        guard let install else { return }
        guard idle else { idleSince = nil; return }
        guard let idleSince else { self.idleSince = now; return }
        guard now - idleSince >= 60 else { return }
        cancel()
        install()
    }

    func cancel() {
        install = nil
        version = nil
        idleSince = nil
    }

    /// Sparkle can abort after the immediate installer has run. A later copy
    /// of the same build must not inherit the failed attempt's relaunch.
    func abortRelaunch() {
        defaults.removeObject(forKey: relaunchKey)
    }

    /// A background relaunch must not bring Rex to the front.
    func consumeRelaunch(build: String?) -> Bool {
        guard let expected = defaults.string(forKey: relaunchKey) else { return false }
        defaults.removeObject(forKey: relaunchKey)
        return build == expected
    }
}
