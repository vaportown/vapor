// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: MIT

import AppKit
import SwiftUI

/// Live state for mission requirements and read-only Field check inspection.
@MainActor
public final class MissionChecksModel: ObservableObject {
    public typealias Fetcher = @Sendable (String) async -> Result<FieldChecksReport, DaemonClientError>

    @Published public private(set) var missions: [MissionSummary] = []
    @Published public private(set) var connection: DaemonConnectionState = .connecting
    @Published public var folder: String = ""
    @Published public private(set) var loading = false
    @Published public private(set) var report: FieldChecksReport?
    @Published public private(set) var errorMessage: String?

    private let fetcher: Fetcher
    private var requestID: UInt64 = 0
    private(set) var inspectTask: Task<Void, Never>?

    public init(
        missions: [MissionSummary] = [],
        connection: DaemonConnectionState = .connecting,
        folder: String = "",
        fetcher: @escaping Fetcher
    ) {
        self.missions = missions
        self.connection = connection
        self.folder = folder
        self.fetcher = fetcher
    }

    public var checkedMissions: [MissionSummary] {
        missions
            .filter { $0.state != .archived && $0.checks != nil }
            .sorted { lhs, rhs in
                let lhsProblem = lhs.checks?.problem != nil
                let rhsProblem = rhs.checks?.problem != nil
                if lhsProblem != rhsProblem {
                    return lhsProblem
                }
                let titleOrder = lhs.title.localizedCaseInsensitiveCompare(rhs.title)
                if titleOrder != .orderedSame {
                    return titleOrder == .orderedAscending
                }
                if lhs.title != rhs.title {
                    return lhs.title < rhs.title
                }
                return lhs.id < rhs.id
            }
    }

    public var problemCount: Int {
        checkedMissions.reduce(0) { count, mission in
            count + (mission.checks?.problem == nil ? 0 : 1)
        }
    }

    public func apply(missions: [MissionSummary], connection: DaemonConnectionState) {
        if self.missions != missions {
            self.missions = missions
        }
        if self.connection != connection {
            self.connection = connection
        }
    }

    public func inspect(folder: String) {
        self.folder = folder
        inspect()
    }

    public func inspect() {
        requestID &+= 1
        let activeID = requestID
        inspectTask?.cancel()
        inspectTask = nil

        let trimmed = folder.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !trimmed.isEmpty else {
            loading = false
            report = nil
            errorMessage = "Enter a project folder path to inspect Field checks."
            return
        }

        if folder != trimmed {
            folder = trimmed
        }
        loading = true
        errorMessage = nil
        let fetch = fetcher

        inspectTask = Task { [weak self] in
            let result = await fetch(trimmed)
            guard let self, !Task.isCancelled, self.requestID == activeID else { return }
            self.loading = false
            self.inspectTask = nil
            switch result {
            case .success(let fetched):
                self.report = fetched
                self.errorMessage = nil
            case .failure(let error):
                self.report = nil
                self.errorMessage = Self.describe(error)
            }
        }
    }

    public func cancelPending() {
        requestID &+= 1
        inspectTask?.cancel()
        inspectTask = nil
        loading = false
    }

    nonisolated static func describe(_ error: DaemonClientError) -> String {
        switch error {
        case .missingToken, .connectFailed:
            return "Vapor's daemon is not running. Start it with vapor daemon start."
        case .httpMessage(401, _), .httpError(401):
            return "The daemon refused the local token. Restart Vapor to reconnect."
        case .httpMessage(_, let message):
            let trimmed = message.trimmingCharacters(in: .whitespacesAndNewlines)
            if trimmed.isEmpty {
                return "The daemon refused the Field checks request."
            }
            if trimmed.hasSuffix(".") || trimmed.hasSuffix("?") {
                return trimmed
            }
            return "\(trimmed)."
        case .httpError(404):
            return "The running daemon does not support Field checks. Update Vapor and restart the daemon."
        case .httpError(403):
            return "The daemon refused the local token. Restart Vapor to reconnect."
        case .httpError(let status):
            return "The daemon refused the request (HTTP \(status))."
        case .decodeFailed:
            return "Vapor could not read the Field checks response."
        case .invalidEndpoint, .ioFailed:
            return "Could not reach Vapor's daemon."
        }
    }
}

/// Native macOS window content showing live mission requirements and read-only project checks.
public struct MissionChecksView: View {
    @ObservedObject public var model: MissionChecksModel
    public let onOpenMission: @MainActor (String) -> Void
    public let onChooseFolder: @MainActor () -> String?

    public init(
        model: MissionChecksModel,
        onOpenMission: @escaping @MainActor (String) -> Void = { _ in },
        onChooseFolder: @escaping @MainActor () -> String? = MissionChecksView.defaultChooseFolder
    ) {
        self.model = model
        self.onOpenMission = onOpenMission
        self.onChooseFolder = onChooseFolder
    }

    @MainActor
    public static func defaultChooseFolder() -> String? {
        let panel = NSOpenPanel()
        panel.title = "Choose project folder"
        panel.prompt = "Choose"
        panel.canChooseFiles = false
        panel.canChooseDirectories = true
        panel.allowsMultipleSelection = false
        panel.canCreateDirectories = false
        guard panel.runModal() == .OK else { return nil }
        return panel.url?.path
    }

    private var hasFolderInput: Bool {
        !model.folder.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty
    }

    public var body: some View {
        VStack(spacing: 0) {
            if let notice = connectionNotice {
                ConnectionBanner(notice: notice)
                Divider()
            }
            ScrollView(.vertical) {
                VStack(alignment: .leading, spacing: 20) {
                    missionRequirementsSection
                    Divider()
                    projectChecksSection
                }
                .padding(16)
                .frame(maxWidth: .infinity, alignment: .leading)
            }
        }
        .frame(maxWidth: .infinity, maxHeight: .infinity, alignment: .topLeading)
        .background(Color(nsColor: .windowBackgroundColor))
    }

    private var connectionNotice: ConnectionNotice? {
        switch model.connection {
        case .connected:
            return nil
        case .connecting:
            return ConnectionNotice(
                symbol: "arrow.triangle.2.circlepath",
                tint: .secondary,
                text: "Connecting to Vapor's daemon."
            )
        case .offline(let reason):
            let trimmed = reason.trimmingCharacters(in: .whitespacesAndNewlines)
            let text: String
            if trimmed.isEmpty {
                text = "Vapor's daemon is not running."
            } else if trimmed.hasSuffix(".") || trimmed.hasSuffix("?") {
                text = trimmed
            } else {
                text = "\(trimmed)."
            }
            return ConnectionNotice(
                symbol: "exclamationmark.triangle.fill",
                tint: .orange,
                text: text
            )
        case .formatMismatch:
            return ConnectionNotice(
                symbol: "exclamationmark.triangle.fill",
                tint: .orange,
                text: "Update Vapor to sync live mission checks with the running daemon."
            )
        case .authRefused:
            return ConnectionNotice(
                symbol: "exclamationmark.triangle.fill",
                tint: .orange,
                text: "The daemon refused the local token. Restart Vapor to reconnect."
            )
        }
    }

    private var missionRequirementsSection: some View {
        VStack(alignment: .leading, spacing: 10) {
            HStack(alignment: .firstTextBaseline, spacing: 8) {
                Text("Mission requirements")
                    .font(.headline)
                if model.problemCount > 0 {
                    let noun = model.problemCount == 1 ? "issue" : "issues"
                    StatusPill(
                        label: "\(model.problemCount) \(noun)",
                        symbol: "exclamationmark.triangle.fill",
                        tint: .orange
                    )
                }
                Spacer(minLength: 0)
            }

            if model.checkedMissions.isEmpty {
                VStack(alignment: .leading, spacing: 4) {
                    Text("No active missions require Field checks.")
                        .foregroundStyle(.secondary)
                        .fixedSize(horizontal: false, vertical: true)
                    Text("Pin required checks when creating or editing a mission with vapor mission.")
                        .font(.caption)
                        .foregroundStyle(.secondary)
                        .fixedSize(horizontal: false, vertical: true)
                }
                .padding(12)
                .frame(maxWidth: .infinity, alignment: .leading)
                .background(cardBackground)
            } else {
                VStack(alignment: .leading, spacing: 10) {
                    ForEach(model.checkedMissions, id: \.id) { mission in
                        if let checks = mission.checks {
                            MissionRequirementCard(
                                mission: mission,
                                checks: checks,
                                onOpen: { onOpenMission(mission.id) }
                            )
                        }
                    }
                }
            }
        }
    }

    private var projectChecksSection: some View {
        VStack(alignment: .leading, spacing: 12) {
            HStack(alignment: .firstTextBaseline, spacing: 8) {
                Text("Project checks")
                    .font(.headline)
                Text("Read-only")
                    .font(.caption)
                    .foregroundStyle(.secondary)
                Spacer(minLength: 0)
            }

            ViewThatFits(in: .horizontal) {
                HStack(spacing: 8) {
                    folderField
                        .frame(minWidth: 220)
                    browseButton
                    inspectButton
                }
                VStack(alignment: .leading, spacing: 8) {
                    folderField
                    HStack(spacing: 8) {
                        browseButton
                        inspectButton
                        Spacer(minLength: 0)
                    }
                }
            }

            if model.loading {
                HStack(spacing: 8) {
                    ProgressView()
                        .controlSize(.small)
                    Text("Inspecting Field checks…")
                        .font(.callout)
                        .foregroundStyle(.secondary)
                }
            }

            if let errorMessage = model.errorMessage {
                HStack(alignment: .top, spacing: 8) {
                    Image(systemName: "exclamationmark.triangle.fill")
                        .foregroundStyle(.orange)
                    Text(errorMessage)
                        .font(.callout)
                        .fixedSize(horizontal: false, vertical: true)
                }
                .padding(10)
                .frame(maxWidth: .infinity, alignment: .leading)
                .background(
                    RoundedRectangle(cornerRadius: 8)
                        .fill(Color.orange.opacity(0.1))
                        .overlay(
                            RoundedRectangle(cornerRadius: 8)
                                .strokeBorder(Color.orange.opacity(0.35), lineWidth: 1)
                        )
                )
            }

            if let report = model.report {
                ProjectChecksReportView(report: report)
            } else if !model.loading && model.errorMessage == nil {
                Text("Choose a project folder to inspect .vapor/checks.json and recorded replay attempts.")
                    .foregroundStyle(.secondary)
                    .fixedSize(horizontal: false, vertical: true)
                    .padding(12)
                    .frame(maxWidth: .infinity, alignment: .leading)
                    .background(cardBackground)
            }

            Text("Project checks are read-only here. Run replays from a terminal with vapor field replay.")
                .font(.caption)
                .foregroundStyle(.secondary)
                .fixedSize(horizontal: false, vertical: true)
        }
    }

    private var folderField: some View {
        TextField("Path to Git worktree", text: $model.folder)
            .textFieldStyle(.roundedBorder)
            .onSubmit { model.inspect() }
            .accessibilityLabel("Project folder path")
    }

    private var browseButton: some View {
        Button("Browse…") {
            if let picked = onChooseFolder() {
                model.inspect(folder: picked)
            }
        }
        .fixedSize()
    }

    private var inspectButton: some View {
        Button(model.report == nil ? "Inspect" : "Refresh") {
            model.inspect()
        }
        .disabled(model.loading || !hasFolderInput)
        .fixedSize()
    }
}

// MARK: - Subviews

private struct ConnectionNotice {
    let symbol: String
    let tint: Color
    let text: String
}

private struct ConnectionBanner: View {
    let notice: ConnectionNotice

    var body: some View {
        HStack(alignment: .top, spacing: 8) {
            Image(systemName: notice.symbol)
                .foregroundStyle(notice.tint)
            Text(notice.text)
                .font(.callout)
                .fixedSize(horizontal: false, vertical: true)
            Spacer(minLength: 0)
        }
        .padding(.horizontal, 16)
        .padding(.vertical, 10)
        .background(Color(nsColor: .controlBackgroundColor))
    }
}

private struct StatusPill: View {
    let label: String
    let symbol: String
    let tint: Color

    var body: some View {
        HStack(spacing: 4) {
            Image(systemName: symbol)
            Text(label)
        }
        .font(.caption.weight(.medium))
        .foregroundStyle(tint)
        .padding(.horizontal, 7)
        .padding(.vertical, 2)
        .background(
            Capsule()
                .fill(tint.opacity(0.14))
        )
        .fixedSize()
    }
}

extension MissionSummary.ReportPause {
    fileprivate var stopDate: Date? {
        guard case let .resume(_, until?) = self else { return nil }
        return Date(timeIntervalSince1970: TimeInterval(until))
    }

    func guidance(at now: Date) -> String {
        let reason = "Vapor paused automatically at the scheduled report time."
        if self == .limited || stopDate.map({ $0 <= now }) == true {
            return reason + " A stop limit also applies. Review the time and check limits in Missions."
        }
        return reason + " In Missions, choose “Resume past report” to continue without another report deadline."
    }
}

/// Status cards and banners show captions. Only Home offers actions on links.
func reportText(_ source: String) -> AttributedString {
    guard let text = try? AttributedString(markdown: source) else { return AttributedString(source) }
    var result = AttributedString()
    var previous: PresentationIntent?
    for (link, block, range) in text.runs[\.link, \.presentationIntent] {
        if block != previous {
            previous = block
            var separator = "\n", marker = ""
            var ordered = false
            for component in (block?.components ?? []).reversed() {
                switch component.kind {
                case .tableCell(let column) where column > 0: separator = " │ "
                case .orderedList: ordered = true
                case .unorderedList: ordered = false
                case .listItem(let n): marker = ordered ? "\(n). " : "• "
                case .blockQuote: marker = "│ "
                default: break
                }
            }
            if !result.characters.isEmpty { result += AttributedString(separator) }
            result += AttributedString(marker)
        }
        var span = AttributedString()
        for run in text[range].runs {
            var inline = run.inlinePresentationIntent ?? []
            var words = String(text[run.range].characters)
            switch block?.components.first?.kind {
            case .header: inline.insert(.stronglyEmphasized)
            case .codeBlock:
                inline.insert(.code)
                if words.hasSuffix("\n") { words.removeLast() }
            default: break
            }
            if inline.contains(.softBreak) || inline.contains(.lineBreak) { words = "\n" }
            var styled = AttributedString(words)
            styled.inlinePresentationIntent = inline
            span += styled
        }
        result += link.map { reportCaption(span, $0) } ?? span
    }
    return result
}

private func reportCaption(_ caption: AttributedString, _ url: URL) -> AttributedString {
    let label = String(caption.characters)
    guard let scheme = url.scheme?.lowercased(), scheme == "https" || scheme == "http",
          url.user == nil, url.password == nil, let host = url.host else { return caption }
    let raw = label == url.absoluteString
    let path = url.pathComponents
    if scheme == "https", host.lowercased() == "github.com", url.port == nil, path.count >= 5,
       path[3] == "pull", let number = UInt64(path[4]), number > 0 {
        if raw { return AttributedString("\(path[1])/\(path[2])#\(number)") }
        let pattern = "#\(number)(?![0-9])"
        if label != "PR \(number)", label.range(of: pattern, options: .regularExpression) == nil {
            return caption + AttributedString(" #\(number)")
        }
    }
    guard raw else { return caption }
    let site = (scheme == "http" ? "http://" : "") + host + (url.port.map { ":\($0)" } ?? "")
    let pathText = url.path(percentEncoded: true)
    var shown = site + (pathText == "/" ? "" : pathText)
    if shown.count > 48, site.count + 9 <= 48, let last = pathText.split(separator: "/").last {
        shown = "\(site)/…/\(last)"
    }
    if url.query != nil || url.fragment != nil { shown.append("…") }
    if site.count + 9 <= 48, shown.count > 48 { shown = String(shown.prefix(47)) + "…" }
    return AttributedString(shown)
}

struct MissionRequirementCard: View {
    let mission: MissionSummary
    let checks: MissionSummary.Checks
    let onOpen: () -> Void

    private var hasProblem: Bool {
        checks.problem != nil
    }

    var body: some View {
        VStack(alignment: .leading, spacing: 8) {
            ViewThatFits(in: .horizontal) {
                HStack(alignment: .firstTextBaseline, spacing: 8) {
                    missionTitleAndState
                    Spacer(minLength: 8)
                    openButton
                }
                VStack(alignment: .leading, spacing: 6) {
                    missionTitleAndState
                    openButton
                }
            }

            if let pause = mission.reportPause {
                Group {
                    // A separate stop time can pass without a new snapshot.
                    if let stop = pause.stopDate, stop > .now, stop < .distantFuture {
                        TimelineView(.explicit([stop])) { context in
                            Text(pause.guidance(at: context.date))
                        }
                    } else {
                        Text(pause.guidance(at: .now))
                    }
                }
                .font(.callout)
                .fixedSize(horizontal: false, vertical: true)
            }

            if !mission.findings.isEmpty {
                Text(mission.findings)
                    .font(.callout)
                    .fixedSize(horizontal: false, vertical: true)
            }

            HStack(alignment: .top, spacing: 6) {
                Image(systemName: hasProblem ? "exclamationmark.triangle.fill" : "checkmark.circle.fill")
                    .foregroundStyle(hasProblem ? .orange : .green)
                Text(checks.summary)
                    .font(.callout)
                    .fixedSize(horizontal: false, vertical: true)
            }

            if !checks.required.isEmpty {
                VStack(alignment: .leading, spacing: 3) {
                    ForEach(Array(checks.required.enumerated()), id: \.offset) { _, requirement in
                        HStack(spacing: 6) {
                            Text(requirement.id)
                                .font(.caption.monospaced().weight(.medium))
                            Text(shortDigest(requirement.digest))
                                .font(.caption.monospaced())
                                .foregroundStyle(.secondary)
                        }
                        .frame(maxWidth: .infinity, alignment: .leading)
                    }
                }
            }

            if mission.statusFirst { status }
            let lines = mission.checkInLines
            if !lines.isEmpty {
                Text(verbatim: lines.joined(separator: "\n"))
                    .font(.callout)
                    .lineSpacing(2)
                    .fixedSize(horizontal: false, vertical: true)
            }
            if !mission.statusFirst { status }
        }
        .padding(12)
        .frame(maxWidth: .infinity, alignment: .leading)
        .background(cardBackground)
    }

    @ViewBuilder private var status: some View {
        if !mission.status.isEmpty {
            Text(reportText(mission.status))
                .font(.caption)
                .foregroundStyle(.secondary)
                .fixedSize(horizontal: false, vertical: true)
        }
    }

    private var missionTitleAndState: some View {
        let title = Text(mission.title)
            .font(.subheadline.weight(.semibold))
            .fixedSize(horizontal: false, vertical: true)
        let state = Text(mission.stateLabel)
            .font(.caption)
            .foregroundStyle(.secondary)
        return ViewThatFits(in: .horizontal) {
            HStack(alignment: .firstTextBaseline, spacing: 8) {
                title
                state.fixedSize()
            }
            VStack(alignment: .leading, spacing: 4) {
                title
                state
            }
        }
    }

    private var openButton: some View {
        Button("Open in Rex", action: onOpen)
            .controlSize(.small)
            .fixedSize()
    }
}

private struct ProjectChecksReportView: View {
    let report: FieldChecksReport

    var body: some View {
        VStack(alignment: .leading, spacing: 12) {
            ViewThatFits(in: .horizontal) {
                HStack(spacing: 10) {
                    revisionLabel
                    worktreeStatusPill
                    Spacer(minLength: 0)
                }
                VStack(alignment: .leading, spacing: 6) {
                    revisionLabel
                    worktreeStatusPill
                }
            }

            if report.checks.isEmpty {
                Text("No checks are defined in .vapor/checks.json for this project.")
                    .foregroundStyle(.secondary)
                    .fixedSize(horizontal: false, vertical: true)
                    .padding(12)
                    .frame(maxWidth: .infinity, alignment: .leading)
                    .background(cardBackground)
            } else {
                VStack(alignment: .leading, spacing: 10) {
                    ForEach(Array(report.checks.enumerated()), id: \.offset) { _, finding in
                        FieldCheckFindingCard(finding: finding)
                    }
                }
            }
        }
    }

    private var revisionLabel: some View {
        HStack(spacing: 6) {
            Text("Revision")
                .font(.caption)
                .foregroundStyle(.secondary)
            Text(report.revision.isEmpty ? "Unknown" : shortDigest(report.revision))
                .font(.caption.monospaced().weight(.medium))
        }
        .fixedSize()
    }

    private var worktreeStatusPill: some View {
        StatusPill(
            label: report.clean ? "Clean" : "Uncommitted changes",
            symbol: report.clean ? "checkmark.circle" : "pencil.circle",
            tint: report.clean ? .green : .orange
        )
    }
}

private struct FieldCheckFindingCard: View {
    let finding: FieldCheckFinding

    var body: some View {
        VStack(alignment: .leading, spacing: 8) {
            ViewThatFits(in: .horizontal) {
                HStack(alignment: .firstTextBaseline, spacing: 8) {
                    findingHeading
                    Spacer(minLength: 8)
                    stateBadge
                }
                VStack(alignment: .leading, spacing: 6) {
                    findingHeading
                    stateBadge
                }
            }

            Text(finding.check.claim)
                .font(.callout)
                .fixedSize(horizontal: false, vertical: true)

            LabeledDetail(label: "Counterexample", value: finding.check.counterexample)
            LabeledDetail(label: "Control", value: finding.check.control)

            if let impactSummary = replayImpactSummary(finding.replayImpact) {
                Text(impactSummary)
                    .font(.caption)
                    .foregroundStyle(.secondary)
                    .fixedSize(horizontal: false, vertical: true)
            }

            if !finding.check.cases.isEmpty {
                VStack(alignment: .leading, spacing: 3) {
                    Text("Pinned cases")
                        .font(.caption.weight(.semibold))
                        .foregroundStyle(.secondary)
                    ForEach(Array(finding.check.cases.enumerated()), id: \.offset) { _, caseName in
                        Text("• \(caseName)")
                            .font(.caption.monospaced())
                            .fixedSize(horizontal: false, vertical: true)
                    }
                }
            }

            VStack(alignment: .leading, spacing: 4) {
                Text("Attempt history")
                    .font(.caption.weight(.semibold))
                    .foregroundStyle(.secondary)
                if finding.attempts.isEmpty {
                    Text("No attempts recorded yet.")
                        .font(.caption)
                        .foregroundStyle(.secondary)
                } else {
                    ForEach(Array(finding.attempts.enumerated()), id: \.offset) { _, attempt in
                        AttemptRow(attempt: attempt)
                    }
                }
            }
        }
        .padding(12)
        .frame(maxWidth: .infinity, alignment: .leading)
        .background(cardBackground)
    }

    private var findingHeading: some View {
        HStack(alignment: .firstTextBaseline, spacing: 8) {
            Text(finding.check.id)
                .font(.subheadline.monospaced().weight(.semibold))
                .lineLimit(1)
                .truncationMode(.tail)
            Text(shortDigest(finding.digest))
                .font(.caption.monospaced())
                .foregroundStyle(.secondary)
                .fixedSize()
            if let decision = finding.decision {
                Text("Decision #\(decision)")
                    .font(.caption)
                    .foregroundStyle(.secondary)
                    .fixedSize()
            }
        }
    }

    private var stateBadge: some View {
        let style = fieldCheckStateStyle(finding.state)
        return StatusPill(label: style.label, symbol: style.symbol, tint: style.tint)
    }
}

private struct LabeledDetail: View {
    let label: String
    let value: String

    var body: some View {
        VStack(alignment: .leading, spacing: 2) {
            Text(label)
                .font(.caption.weight(.semibold))
                .foregroundStyle(.secondary)
            Text(value)
                .font(.caption)
                .fixedSize(horizontal: false, vertical: true)
        }
    }
}

private struct AttemptRow: View {
    let attempt: FieldCheckAttempt

    private var authorText: String {
        attempt.author ?? "terminal"
    }

    private var revisionText: String {
        let short = shortDigest(attempt.revision)
        return attempt.clean ? short : "\(short) (dirty)"
    }

    var body: some View {
        VStack(alignment: .leading, spacing: 2) {
            ViewThatFits(in: .horizontal) {
                HStack(spacing: 8) {
                    numberLabel
                    revisionLabel
                    outcomeLabel
                    authorLabel
                    Spacer(minLength: 0)
                }
                VStack(alignment: .leading, spacing: 2) {
                    HStack(spacing: 8) {
                        numberLabel
                        revisionLabel
                        Spacer(minLength: 0)
                    }
                    HStack(spacing: 8) {
                        outcomeLabel
                        authorLabel
                        Spacer(minLength: 0)
                    }
                }
            }
            if let failedCase = attempt.failedCase {
                Text("Failed case: \(failedCase)")
                    .font(.caption.monospaced())
                    .foregroundStyle(.red)
                    .fixedSize(horizontal: false, vertical: true)
            }
        }
        .padding(.vertical, 2)
    }

    private var numberLabel: some View {
        Text("#\(attempt.number)")
            .font(.caption.monospaced().weight(.medium))
            .fixedSize()
    }

    private var revisionLabel: some View {
        Text(revisionText)
            .font(.caption.monospaced())
            .foregroundStyle(.secondary)
            .fixedSize()
    }

    private var outcomeLabel: some View {
        let style = fieldCheckOutcomeStyle(attempt.outcome)
        return Text(style.label)
            .font(.caption.weight(.medium))
            .foregroundStyle(style.tint)
            .fixedSize()
    }

    private var authorLabel: some View {
        Text(authorText)
            .font(.caption)
            .foregroundStyle(.secondary)
            .lineLimit(1)
            .truncationMode(.middle)
    }
}

private var cardBackground: some View {
    RoundedRectangle(cornerRadius: 8)
        .fill(Color(nsColor: .controlBackgroundColor))
        .overlay(
            RoundedRectangle(cornerRadius: 8)
                .strokeBorder(Color(nsColor: .separatorColor).opacity(0.6), lineWidth: 1)
        )
}

private func shortDigest(_ value: String) -> String {
    String(value.prefix(12))
}

private func fieldCheckStateStyle(_ state: FieldCheckState) -> (label: String, symbol: String, tint: Color) {
    switch state {
    case .passed:
        return ("Passed", "checkmark.circle.fill", .green)
    case .advisory:
        return ("Advisory", "info.circle.fill", .blue)
    case .failed:
        return ("Failed", "xmark.circle.fill", .red)
    case .stale:
        return ("Stale", "clock.arrow.circlepath", .orange)
    case .incomplete:
        return ("Incomplete", "exclamationmark.circle.fill", .orange)
    case .missing:
        return ("Missing", "questionmark.circle.fill", .secondary)
    }
}

private func fieldCheckOutcomeStyle(_ outcome: FieldCheckOutcome) -> (label: String, tint: Color) {
    switch outcome {
    case .passed: return ("Passed", .green)
    case .failed: return ("Failed", .red)
    case .incomplete: return ("Incomplete", .orange)
    }
}

private func replayImpactSummary(_ impact: FieldCheckReplayImpact?) -> String? {
    guard let impact else { return nil }
    var targets: [String] = []
    if impact.missions > 0 {
        let noun = impact.missions == 1 ? "mission" : "missions"
        targets.append("\(impact.missions) \(noun)")
    }
    if impact.requests > 0 {
        let noun = impact.requests == 1 ? "request" : "requests"
        targets.append("\(impact.requests) \(noun)")
    }
    guard !targets.isEmpty else { return nil }
    return "Required by \(targets.joined(separator: " and "))."
}

// MARK: - Window Controller

@MainActor
final class MissionChecksController: NSObject, NSWindowDelegate {
    let model: MissionChecksModel
    private let onOpenMission: @MainActor (String) -> Void
    private let onChooseFolder: @MainActor () -> String?
    private let presentWindow: @MainActor (NSWindow) -> Void
    private(set) var window: NSWindow?

    init(
        model: MissionChecksModel,
        onOpenMission: @escaping @MainActor (String) -> Void = { _ in },
        onChooseFolder: @escaping @MainActor () -> String? = MissionChecksView.defaultChooseFolder,
        presentWindow: @escaping @MainActor (NSWindow) -> Void = { window in
            window.makeKeyAndOrderFront(nil)
            NSApp.activate()
        }
    ) {
        self.model = model
        self.onOpenMission = onOpenMission
        self.onChooseFolder = onChooseFolder
        self.presentWindow = presentWindow
        super.init()
    }

    var isVisible: Bool {
        window?.isVisible == true || window?.isMiniaturized == true
    }

    func show() {
        let target: NSWindow
        if let existing = window {
            target = existing
        } else {
            let rootView = MissionChecksView(
                model: model,
                onOpenMission: onOpenMission,
                onChooseFolder: onChooseFolder
            )
            let hosting = NSHostingController(rootView: rootView)
            hosting.sizingOptions = []
            let created = NSWindow(contentViewController: hosting)
            created.title = "Mission checks"
            created.styleMask = [.titled, .closable, .miniaturizable, .resizable]
            created.isReleasedWhenClosed = false
            created.tabbingMode = .disallowed
            created.minSize = NSSize(width: 360, height: 420)
            created.setContentSize(NSSize(width: 680, height: 560))
            created.delegate = self
            created.center()
            self.window = created
            target = created
        }
        presentWindow(target)
    }

    func update(missions: [MissionSummary], connection: DaemonConnectionState) {
        model.apply(missions: missions, connection: connection)
    }

    func close() {
        model.cancelPending()
        window?.close()
    }

    func windowWillClose(_ notification: Notification) {
        guard let closed = notification.object as? NSWindow, closed === window else { return }
        model.cancelPending()
    }
}
