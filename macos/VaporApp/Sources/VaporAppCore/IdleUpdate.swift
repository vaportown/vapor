// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

import Foundation

/// Sparkle installs on quit. A menu bar app can run for weeks without a quit.
@MainActor
final class IdleUpdate {
    private let defaults: UserDefaults
    private let relaunchKey = "town.vapor.app.backgroundUpdateBuild"
    private var idleSince: TimeInterval?
    private var pending: (version: String, build: String, install: () -> Void)? {
        didSet {
            idleSince = nil
            onChange?()
        }
    }
    var onChange: (() -> Void)?
    var version: String? { pending?.version }
    var build: String? { pending?.build }

    init(defaults: UserDefaults = .standard) {
        self.defaults = defaults
    }

    func schedule(version: String, build: String, install: @escaping () -> Void) {
        pending = (version, build, install)
    }

    func check(at now: TimeInterval, idle: Bool) {
        guard pending != nil else { return }
        guard idle else { idleSince = nil; return }
        guard let idleSince else { self.idleSince = now; return }
        guard now - idleSince >= 60 else { return }
        installPending()
    }

    func installIfConfirmed(_ confirm: (String) -> Bool) {
        // Sparkle can withdraw or replace the download during the confirmation.
        guard let offer = pending, confirm(offer.version), pending?.build == offer.build else { return }
        installPending()
    }

    private func installPending() {
        guard let pending else { return }
        cancel()
        defaults.set(pending.build, forKey: relaunchKey)
        pending.install()
    }

    func cancel() {
        pending = nil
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
