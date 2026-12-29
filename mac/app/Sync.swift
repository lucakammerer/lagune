import AppKit

/// What `lagune status --json` says. `status.rs` has the meaning of each.
struct Status: Decodable, Equatable {
    struct Change: Decodable, Hashable {
        let path: String
        let what: String
        let isSent: Bool
        let time: TimeInterval
    }

    struct LeftOut: Decodable, Hashable {
        let path: String
        let code: String
        let text: String
    }

    let state: String
    let running: Bool
    let server: String?
    let folder: String?
    let changesLeft: Int?
    let reason: Why?
    let notSynced: [LeftOut]
    let recent: [Change]
}

/// Not in `Status`, because it is another one each time.
private struct Sign: Decodable {
    let silent: Int?
}

struct Why: Decodable, Equatable {
    let code: String
    let text: String
}

private func decode<T: Decodable>(_ data: Data) -> T? {
    let decoder = JSONDecoder()
    decoder.keyDecodingStrategy = .convertFromSnakeCase
    return try? decoder.decode(T.self, from: data)
}

/// The program `lagune` in this app. Everything goes through its commands.
private func lagune(_ arguments: [String]) -> Process {
    let process = Process()
    process.executableURL = Bundle.main.bundleURL.appending(path: "Contents/Helpers/lagune")
    process.arguments = arguments + ["--json"]
    process.standardError = FileHandle.nullDevice
    return process
}

/// Runs a command to its end. `input` is what it reads, such as a password.
private func run(_ arguments: [String], input: String = "") async -> (isDone: Bool, output: Data) {
    await withCheckedContinuation { continuation in
        DispatchQueue.global().async {
            let process = lagune(arguments)
            let (to, from) = (Pipe(), Pipe())
            process.standardInput = to
            process.standardOutput = from
            guard (try? process.run()) != nil else {
                continuation.resume(returning: (false, Data()))
                return
            }
            // It may end before it reads this.
            try? to.fileHandleForWriting.write(contentsOf: Data(input.utf8))
            try? to.fileHandleForWriting.close()
            let output = from.fileHandleForReading.readDataToEndOfFile()
            process.waitUntilExit()
            continuation.resume(returning: (process.terminationStatus == 0, output))
        }
    }
}

/// Nil if the command did what it should.
private func failure(_ arguments: [String], input: String = "") async -> Why? {
    let (isDone, output) = await run(arguments, input: input)
    return isDone ? nil : decode(output) ?? Why(code: "crashed", text: "")
}

/// Keeps one `lagune sync` running, and knows what it does.
@MainActor
final class Sync: ObservableObject {
    enum Now: Equatable {
        case signedOut, noFolder, paused, synced
        /// The user has signed out, for example, and the last sync still has to end.
        case stopping
        /// How many changes are left, if that is known.
        case syncing(Int?)
        /// The server does not answer, which needs nobody to do anything.
        case waiting
        case needsYou(Why)
    }

    @Published private(set) var status: Status?
    /// Why nobody knows the state.
    @Published private(set) var blind: Why?
    /// `lagune sync` is there, but does nothing any more.
    @Published private(set) var isStuck = false
    /// Why the last `lagune sync` has ended, unless this app ended it.
    @Published private(set) var ended: Why?
    @Published private(set) var folder = UserDefaults.standard.string(forKey: "folder")

    private var process: Process?
    private var input: Pipe?
    @Published private var isStopping = false
    /// This clock does not count the sleep of the Mac, and after that `lagune` first has to say something.
    private let clock = SuspendingClock()
    private var silentSince: SuspendingClock.Instant?
    private var failures = 0
    private var next: Task<Void, Never>?
    /// The system would slow down an app without a window otherwise. The Mac may still sleep.
    private let activity = ProcessInfo.processInfo.beginActivity(
        options: .userInitiatedAllowingIdleSystemSleep, reason: "syncs a folder")

    var now: Now? {
        if let blind { return .needsYou(blind) }
        guard let status else { return nil }
        if status.state == "signed_out" { return .signedOut }
        if folder == nil { return .noFolder }
        // Another one may run in the Terminal. Then this one waits for its end.
        if let ended, !status.running { return .needsYou(ended) }
        if isStopping { return .stopping }
        if isStuck { return .needsYou(Why(code: "stuck", text: "")) }
        switch status.state {
        case "paused": return .paused
        case "synced": return .synced
        case "failed":
            guard let reason = status.reason, reason.code != "no_answer" else { return .waiting }
            return .needsYou(reason)
        default: return .syncing(status.changesLeft)
        }
    }

    /// Looks at the state as long as the app runs.
    func watch() async {
        await refresh()
        if folder == nil { folder = status?.folder }
        start()
        while true {
            var isBusy = false
            if case .syncing = now { isBusy = true }
            try? await Task.sleep(for: .seconds(isBusy ? 1 : 3))
            await refresh()
        }
    }

    func refresh() async {
        let output = await run(["status"]).output
        let status: Status? = decode(output)
        // Whoever shows it need not do that again if nothing is new.
        let blind = status == nil ? decode(output) ?? Why(code: "no_program", text: "") : nil
        if blind != self.blind { self.blind = blind }
        guard let status else { return }
        if status != self.status { self.status = status }
        // `lagune` gives a sign every ten seconds, however long something takes.
        let sign: Sign? = decode(output)
        silentSince = (sign?.silent ?? 0) > 60 ? silentSince ?? clock.now : nil
        let isStuck = silentSince.map { clock.now - $0 > .seconds(15) } ?? false
        if isStuck != self.isStuck { self.isStuck = isStuck }
    }

    func start() {
        next?.cancel()
        guard process == nil, !isStopping, let folder, status?.state != "signed_out" else { return }
        let process = lagune(["sync", folder, "--until-closed"])
        let (input, output) = (Pipe(), Pipe())
        process.standardInput = input
        process.standardOutput = output
        let began = Date()
        process.terminationHandler = { process in
            let why: Why? = decode(output.fileHandleForReading.readDataToEndOfFile())
            Task { @MainActor in self.hasEnded(why, after: -began.timeIntervalSinceNow) }
        }
        ended = nil
        do {
            try process.run()
            (self.process, self.input) = (process, input)
        } catch {
            hasEnded(nil, after: 0)
        }
    }

    private func hasEnded(_ why: Why?, after time: TimeInterval) {
        (process, input) = (nil, nil)
        if isStopping { return }
        ended = why ?? Why(code: "crashed", text: "")
        // Otherwise it would seem to run until the next look.
        Task { await refresh() }
        // Trying again changes nothing about the first, and macOS would ask for a password each time
        // with the second.
        if ["signed_out", "keychain"].contains(why?.code) { return }
        failures = time > 60 ? 0 : failures + 1
        let pause = min(pow(2, Double(failures)), 60)
        next = Task {
            try? await Task.sleep(for: .seconds(pause))
            if !Task.isCancelled { start() }
        }
    }

    /// Returns when `lagune sync` is gone. It may end at any point, so nothing has to be waited for but
    /// that.
    func stop() async {
        next?.cancel()
        isStopping = true
        try? input?.fileHandleForWriting.close()
        let began = Date()
        while let process {
            if began.timeIntervalSinceNow < -3, process.isRunning { kill(process.processIdentifier, SIGKILL) }
            try? await Task.sleep(for: .milliseconds(20))
        }
    }

    /// Now, and not only when it is time for the next attempt.
    func tryAgain() async {
        await stop()
        restart()
    }

    func restart() {
        isStopping = false
        failures = 0
        start()
    }

    func setPaused(_ isPaused: Bool) async {
        _ = await run([isPaused ? "pause" : "resume"])
        await refresh()
    }

    /// The password goes through the standard input, where no other program can see it.
    func signIn(address: String, account: String, password: String, code: String, name: String) async -> Why? {
        // This one is signed out by the server, and only its login is still here.
        if status?.state != "signed_out", let why = await signOut(isOffline: true) { return why }
        // One with the login from before may still run.
        await stop()
        let input = code.isEmpty ? "\(password)\n" : "\(password)\n\(code)\n"
        let why = await failure(["login", address, account, name], input: input)
        if why == nil {
            ended = nil
            forgetFolder()
        }
        await refresh()
        restart()
        return why
    }

    /// Without the server if `isOffline`, which then still lists this Mac.
    func signOut(isOffline: Bool = false) async -> Why? {
        await stop()
        let why = await failure(["sign-out"] + (isOffline ? ["--offline"] : []))
        // First, or the window would ask for a folder in between.
        await refresh()
        if why == nil { forgetFolder() }
        restart()
        return why
    }

    private func forgetFolder() {
        UserDefaults.standard.removeObject(forKey: "folder")
        folder = nil
    }

    func choose(_ folder: String) async {
        await stop()
        UserDefaults.standard.set(folder, forKey: "folder")
        self.folder = folder
        restart()
        await refresh()
    }
}
