// Listens while a person speaks a prompt, and turns the sound into words with Apple's recognizer
// on this Mac. `voice.rs` starts it at F2, writes one-word orders to its input, and reads one
// JSON line for everything that it says. When its input closes, it ends at once, and with it the
// microphone. It keeps no sound and opens no connection.
//
// `--sound FILE` hears a recorded file in place of the microphone, for the tests.

import AVFoundation
import Speech

/// Words that Apple's recognizer doesn't expect. Without them it writes "cloud code".
let names = [
    "Claude", "Claude Code", "Codex", "Antigravity", "Grok", "Grok Build", "Grok 4.7", "Grok 5 Beta",
    "Vapor", "Rex", "Opus", "Astra", "GitHub",
    "pull request", "README", "JSON", "TypeScript", "Rust", "refactor",
]

enum Order: String {
    case fetch, pause, resume, finish
    /// The Mac has another microphone now, or this one has another format.
    case changed
}

/// What keeps it from listening. `voice.rs` has a sentence for each.
enum Why: String, Error {
    case denied, microphone, lost, language, fetch, other
}

/// One line for Vapor. The microphone's thread says something too, and no line may split another.
let mouth = NSLock()
func say(_ what: String, _ more: [String: Any] = [:]) {
    let line = more.merging(["is": what]) { _, new in new }
    guard var bytes = try? JSONSerialization.data(withJSONObject: line) else { return }
    bytes.append(10)
    mouth.withLock {
        var rest = bytes[...]
        while !rest.isEmpty {
            let count = rest.withUnsafeBytes { write(1, $0.baseAddress, $0.count) }
            // Nobody reads any more.
            if count <= 0 { _exit(0) }
            rest = rest.dropFirst(count)
        }
    }
}

/// Says the same every second until the work is over, so that Vapor knows that something goes on.
func saying<T>(_ what: String, _ more: [String: Any] = [:], _ work: () async throws -> T)
    async rethrows -> T
{
    let voice = Task {
        while !Task.isCancelled {
            say(what, more)
            try? await Task.sleep(for: .seconds(1))
        }
    }
    defer { voice.cancel() }
    return try await work()
}

/// Turns the sound of one microphone or file into what the recognizer takes, and hands it over.
/// Only one thread at a time calls `hear`.
final class Ear: @unchecked Sendable {
    private let format: AVAudioFormat
    private let feed: AsyncStream<AnalyzerInput>.Continuation
    private let lock = NSLock()
    private var frames: Int64 = 0
    private var converter: AVAudioConverter?

    init(_ format: AVAudioFormat, _ feed: AsyncStream<AnalyzerInput>.Continuation) {
        (self.format, self.feed) = (format, feed)
    }

    /// The last sound that the recognizer has got. It would wait forever for the one after that.
    var last: CMTime? {
        let frames = lock.withLock { self.frames }
        let rate = CMTimeScale(format.sampleRate)
        return frames > 0 ? CMTime(value: frames - 1, timescale: rate) : nil
    }

    func hear(_ sound: AVAudioPCMBuffer) {
        if converter?.inputFormat != sound.format {
            converter = AVAudioConverter(from: sound.format, to: format)
        }
        let room = Double(sound.frameLength) * format.sampleRate / sound.format.sampleRate
        guard let converter,
            let speech = AVAudioPCMBuffer(
                pcmFormat: format, frameCapacity: AVAudioFrameCount(room) + 64)
        else { return }
        var given = false
        converter.convert(to: speech, error: nil) { _, status in
            status.pointee = given ? .noDataNow : .haveData
            defer { given = true }
            return given ? nil : sound
        }
        say("level", ["level": level(sound)])
        if speech.frameLength > 0 {
            lock.withLock { frames += Int64(speech.frameLength) }
            feed.yield(AnalyzerInput(buffer: speech))
        }
    }

    /// 0 for a quiet room to 7 for a loud voice, 5 decibels each.
    private func level(_ sound: AVAudioPCMBuffer) -> Int {
        guard let samples = sound.floatChannelData?[0], sound.frameLength > 0 else { return 0 }
        var sum: Float = 0
        for i in 0..<Int(sound.frameLength) { sum += samples[i] * samples[i] }
        let decibels = 10 * log10(sum / Float(sound.frameLength) + 1e-10)
        return Int(min(max((decibels + 50) / 5, 0), 7))
    }
}

/// Where the sound comes from. It opens and closes as often as the person pauses.
protocol Sound {
    func open(_ ear: Ear) throws
    func close()
}

final class Microphone: Sound {
    private let changed: () -> Void
    private var engine: AVAudioEngine?
    private var watch: NSObjectProtocol?

    init(changed: @escaping () -> Void) { self.changed = changed }

    /// A new engine takes the microphone that the Mac uses now.
    func open(_ ear: Ear) throws {
        let engine = AVAudioEngine()
        let format = engine.inputNode.outputFormat(forBus: 0)
        guard format.sampleRate > 0, format.channelCount > 0 else { throw Why.lost }
        // Eight levels a second, and Vapor draws at most ten.
        let size = AVAudioFrameCount(format.sampleRate / 8)
        engine.inputNode.installTap(onBus: 0, bufferSize: size, format: format) { sound, _ in
            ear.hear(sound)
        }
        watch = NotificationCenter.default.addObserver(
            forName: .AVAudioEngineConfigurationChange, object: engine, queue: nil
        ) { [changed] _ in changed() }
        self.engine = engine
        engine.prepare()
        do { try engine.start() } catch { throw Why.lost }
    }

    func close() {
        if let watch { NotificationCenter.default.removeObserver(watch) }
        engine?.inputNode.removeTap(onBus: 0)
        engine?.stop()
        (engine, watch) = (nil, nil)
    }
}

/// A recorded file, as fast as somebody speaks. After its end comes silence.
final class Recording: Sound {
    private let file: AVAudioFile
    private var clock: DispatchSourceTimer?

    init(_ path: String) throws {
        file = try AVAudioFile(forReading: URL(fileURLWithPath: path))
    }

    func open(_ ear: Ear) throws {
        let clock = DispatchSource.makeTimerSource(queue: DispatchQueue(label: "recording"))
        clock.setEventHandler { [file] in
            let format = file.processingFormat
            let count = AVAudioFrameCount(format.sampleRate / 8)
            guard let sound = AVAudioPCMBuffer(pcmFormat: format, frameCapacity: count) else { return }
            try? file.read(into: sound, frameCount: count)
            if sound.frameLength == 0 {
                // A quiet room goes on after the file. No microphone hears nothing at all.
                sound.frameLength = count
                for at in 0..<Int(count) {
                    sound.floatChannelData![0][at] = .random(in: -0.0017...0.0017)
                }
            }
            ear.hear(sound)
        }
        clock.schedule(deadline: .now(), repeating: .milliseconds(125))
        clock.activate()
        self.clock = clock
    }

    func close() {
        clock?.cancel()
        clock = nil
    }
}

/// The first language in System Settings that Apple's recognizer knows without the network.
func language() async throws -> Locale {
    for preferred in Locale.preferredLanguages {
        let locale = Locale(identifier: preferred)
        if let known = await DictationTranscriber.supportedLocale(equivalentTo: locale) {
            return known
        }
    }
    throw Why.language
}

/// Whether the microphone may open. It never does right after macOS has asked, because the person
/// may have gone to another window before they said yes.
func allowed() async -> Bool {
    let status = AVCaptureDevice.authorizationStatus(for: .audio)
    if status != .notDetermined { return status == .authorized }
    let yes = await saying("asking") { await AVCaptureDevice.requestAccess(for: .audio) }
    if yes {
        say("allowed")
        _exit(0)
    }
    return false
}

/// Asks before Apple sends what the language needs. It never listens after a download, because
/// nobody may look at the screen any more.
func fetch(_ transcriber: DictationTranscriber, _ locale: Locale, _ orders: AsyncStream<Order>)
    async throws
{
    let status = await AssetInventory.status(forModules: [transcriber])
    if status == .installed { return }
    if status == .unsupported { throw Why.language }
    let wanted = locale.identifier(.bcp47)
    func get() async throws {
        do {
            // macOS reserves a model for the program that asks, and five at most. One is enough.
            for other in await AssetInventory.reservedLocales
            where other.identifier(.bcp47) != wanted {
                await AssetInventory.release(reservedLocale: other)
            }
            let request = try await AssetInventory.assetInstallationRequest(supporting: [transcriber])
            try await request?.downloadAndInstall()
        } catch {
            complain(error)
            throw Why.fetch
        }
    }
    // Dictation or another app already brought the model to this Mac. macOS calls it installed for
    // this program only after a request, which takes a fifth of a second and loads nothing. When
    // the request fails, the model is there all the same, and listening tells whether it works.
    let here = await DictationTranscriber.installedLocales.map { $0.identifier(.bcp47) }
    if here.contains(wanted) {
        try? await get()
        return
    }

    let code = locale.language.languageCode?.identifier ?? locale.identifier
    let name = Locale(identifier: "en").localizedString(forLanguageCode: code) ?? code
    if status != .downloading {
        say("missing", ["language": name, "megabytes": 600])
        for await order in orders where order == .fetch { break }
    }
    try await saying("fetching", ["language": name]) { try await get() }
    say("fetched", ["language": name])
    _exit(0)
}

func listen(_ path: String?, _ orders: AsyncStream<Order>, _ changed: @escaping () -> Void)
    async throws
{
    let sound: any Sound
    if let path {
        sound = try Recording(path)
    } else {
        guard AVCaptureDevice.default(for: .audio) != nil else { throw Why.microphone }
        guard await allowed() else { throw Why.denied }
        sound = Microphone(changed: changed)
    }
    let locale = try await language()
    let transcriber = DictationTranscriber(locale: locale, preset: .progressiveLongDictation)
    try await fetch(transcriber, locale, orders)

    // Alone, the recognizer writes "no" or "yes" where nobody speaks, and Enter would send that.
    // The detector prevents it. macOS brings it along, and without it nothing listens.
    let detector = SpeechDetector()
    guard await AssetInventory.status(forModules: [detector]) == .installed
    else { throw Why.other }
    let modules: [any SpeechModule] = [transcriber, detector]
    guard let format = await SpeechAnalyzer.bestAvailableAudioFormat(compatibleWith: modules)
    else { throw Why.other }
    let (input, feed) = AsyncStream<AnalyzerInput>.makeStream()
    let ear = Ear(format, feed)
    // The recognizer takes a moment to get ready. What is said meanwhile waits in the stream.
    try sound.open(ear)
    say("listening")

    let reading = Task {
        do {
            for try await result in transcriber.results {
                say(result.isFinal ? "words" : "draft", ["text": String(result.text.characters)])
            }
        } catch { fail(error) }
    }
    let analyzer = SpeechAnalyzer(modules: modules)
    let context = AnalysisContext()
    context.contextualStrings[.general] = names
    try await analyzer.setContext(context)
    try await analyzer.start(inputSequence: input)

    var open = true
    /// The last syllable may still be on its way from the microphone.
    func close() async {
        guard open else { return }
        try? await Task.sleep(for: .milliseconds(150))
        sound.close()
        open = false
    }
    for await order in orders {
        switch order {
        case .pause where open:
            await close()
            // A task of its own, so that no order ever waits for the recognizer.
            if let last = ear.last { Task { try await analyzer.finalize(through: last) } }
        case .resume where !open:
            try sound.open(ear)
            open = true
            say("listening")
        case .changed where open:
            sound.close()
            try sound.open(ear)
        case .finish:
            await close()
            feed.finish()
            try await analyzer.finalizeAndFinishThroughEndOfInput()
            await reading.value
            say("over")
            return
        default: break
        }
    }
}

/// Vapor throws this away. The tests on GitHub show it.
func complain(_ error: any Error) {
    fputs("\(error)\n", stderr)
}

func fail(_ error: any Error) -> Never {
    complain(error)
    say("failed", ["why": (error as? Why ?? .other).rawValue])
    _exit(0)
}

let (orders, order) = AsyncStream<Order>.makeStream()
Thread.detachNewThread {
    while let line = readLine() {
        if let wanted = Order(rawValue: line) { order.yield(wanted) }
    }
    _exit(0)
}
// Another program that Vapor started may have got a copy of that input, which keeps it open.
let vapor = DispatchSource.makeProcessSource(identifier: getppid(), eventMask: .exit)
vapor.setEventHandler { _exit(0) }
vapor.activate()

do {
    // Only a start without any argument may open the microphone. Every other one needs a file.
    let path = CommandLine.arguments.dropFirst().last
    try await listen(path, orders) { order.yield(.changed) }
} catch { fail(error) }
_exit(0)
