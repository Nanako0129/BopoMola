import Darwin
import Foundation
import ShanjieSettingsKit

/// The input method's end of the two pipes to the settings program (SETTINGS-PROC-1 §1.2). Everything runs on the main queue.
///
/// Never blocks on the pipe (P1-1): the write end is `O_NONBLOCK`; a snapshot keeps only the newest one, other events queue in
/// order up to `maxQueued`; on `EAGAIN` the unwritten rest of one event waits for a write-ready source, and a main-queue timer
/// gives up when no byte has gone out for `stallLimit` (whatever arrives meanwhile). Giving up closes both pipes and sends
/// SIGTERM to the child while it is not reaped. `EPIPE` is the child gone (P1-2: `F_SETNOSIGPIPE` on the write end, never a
/// process-wide `SIG_IGN`). Reading has a line cap; a line that is too long, does not decode, or comes before the child's `hello`
/// and is not one, closes the connection (P1-3, P2-5). Reading is bounded too: one `read` of at most `readChunk` bytes per
/// read-source event, then back to the run loop (the source fires again while bytes remain): a child that keeps the pipe full
/// cannot hold the main thread. It logs one fixed line, for an event left out (`send`); `rejected` tells the owner the child sent
/// something undecodable.
@MainActor
public final class SettingsPipe {
    /// PIPE_STALL_LIMIT (§1.2): provisional 2 s, ten times or more a snapshot's read in the settings program (step 0 measured a pipe
    /// capacity of 65,536 bytes; a snapshot is about 2 KB).
    public static let stallLimit: TimeInterval = 2
    /// Non-snapshot events in order; more than this is a stuck reader too.
    public static let maxQueued = 64
    /// One `read` per read-source event (the window sends a few dozen bytes per control).
    public static let readChunk = 16 * 1024
    /// A child that has not sent its `hello` this long after `start` is given up (closed, then SIGTERM): an AppKit launch takes
    /// well under a second in the test VM, so ten seconds only catches a child stuck before its first line.
    public nonisolated static let handshakeLimit: TimeInterval = 10

    public let pid: pid_t
    private var toChild: Int32
    private var fromChild: Int32
    private let stallLimit: TimeInterval
    private let handshakeLimit: TimeInterval
    /// Every `fcntl` of `init` succeeded; otherwise `start` closes at once (without `F_SETNOSIGPIPE` an EPIPE would be a SIGPIPE).
    private let setupOK: Bool
    private var readSource: DispatchSourceRead?
    /// The write-ready source while a write waits on `EAGAIN`; each one is cancelled when it fired or on close.
    private var writeSource: DispatchSourceWrite?
    /// Closes the write end only after every write source made on it ran its cancel handler (libdispatch's rule: a source fired
    /// and cancelled itself just before an `EPIPE` close must not see its descriptor closed under it).
    private var writeCloser: WriteEndCloser?
    private var stallTimer: DispatchSourceTimer?
    private var handshakeTimer: DispatchSourceTimer?
    private var splitter = LineSplitter(cap: SettingsWire.maxLineToInputMethod)
    private var pendingSnapshot: Data?
    private var queued: [Data] = []
    private var partial: Data?
    private var stalledSince: TimeInterval?
    /// Monotonic (`systemUptime`): a wall-clock change must not stretch or shorten the stall limit. The tests pass their own.
    private let now: () -> TimeInterval
    /// Reads `drainAndClose` makes at most: more than the 64 KiB a pipe holds.
    static let drainReads = 8
    /// Inside `drainAndClose`: the child has ended; commands still apply, nothing goes back.
    public private(set) var draining = false
    public private(set) var handshakeDone = false
    /// False after a mismatched `hello`: the child shows 請重新開啟輸入法 and ends by itself (§1.2), so no SIGTERM cuts that line off.
    public var terminateOnClose = true
    /// Set by the owner once `waitpid` returned the pid: no signal goes to a pid that may have been reused.
    public var reaped = false
    public private(set) var isOpen = true
    /// The connection closed because the child sent an over-long line or a value that does not decode.
    public private(set) var rejected = false

    /// The child's `hello`: true accepts it (then events flow), false closes the connection.
    public var onHello: ((Int, String) -> Bool)?
    /// Both `hello`s matched: events may flow now.
    public var onHandshake: (() -> Void)?
    /// The commands of one read after the handshake, in order.
    public var onCommands: (([SettingsCommand]) -> Void)?
    /// The connection closed (given up, the child's EOF, a protocol error). Called once.
    public var onClosed: (() -> Void)?

    public init(pid: pid_t, toChild: Int32, fromChild: Int32, stallLimit: TimeInterval = 2, handshakeLimit: TimeInterval = SettingsPipe.handshakeLimit,
                now: @escaping () -> TimeInterval = { ProcessInfo.processInfo.systemUptime }) {
        writeCloser = WriteEndCloser(fd: toChild)
        self.pid = pid
        self.toChild = toChild
        self.fromChild = fromChild
        self.stallLimit = stallLimit
        self.handshakeLimit = handshakeLimit
        self.now = now
        func nonBlocking(_ fd: Int32) -> Bool {
            let fl = fcntl(fd, F_GETFL)
            return fl != -1 && fcntl(fd, F_SETFL, fl | O_NONBLOCK) != -1
        }
        setupOK = fcntl(toChild, F_SETNOSIGPIPE, 1) != -1 && nonBlocking(toChild) && nonBlocking(fromChild)
            && fcntl(toChild, F_SETFD, FD_CLOEXEC) != -1 && fcntl(fromChild, F_SETFD, FD_CLOEXEC) != -1
    }

    /// Starts reading. The first thing written is this side's `hello` (`send` it after this).
    public func start() {
        guard setupOK else { return close() }
        let r = DispatchSource.makeReadSource(fileDescriptor: fromChild, queue: .main)
        r.setEventHandler { [weak self] in MainActor.assumeIsolated { self?.readAvailable() } }
        readSource = r
        r.resume()
        guard handshakeLimit > 0 else { return }
        let t = DispatchSource.makeTimerSource(queue: .main)
        t.schedule(deadline: .now() + handshakeLimit)
        t.setEventHandler { [weak self] in MainActor.assumeIsolated { if let self, !self.handshakeDone { self.close() } } }
        handshakeTimer = t
        t.resume()
    }

    /// Queues one event; returns at once. Before the handshake only `hello` goes out (§1.2: no snapshot before both sides checked).
    /// An event that JSON cannot carry or that is over the settings program's line cap is left out and the connection stays: sent, it would
    /// end that program (the window closing with no word).
    public func send(_ e: SettingsEvent) {
        guard isOpen, !draining else { return }  // the child has ended: it reads nothing more
        if !handshakeDone, case .hello = e {} else if !handshakeDone { return }
        guard var line = e.encoded(), line.count <= SettingsWire.maxLineToSettings else {
            return Log.shell.error("a settings event could not be sent")
        }
        line.append(0x0A)
        if case .snapshot = e {
            pendingSnapshot = line
        } else {
            guard queued.count < Self.maxQueued else { return close() }
            queued.append(line)
        }
        flush()
    }

    /// Gives up on the child: both pipes closed, SIGTERM to it unless reaped. Idempotent. A descriptor watched by a dispatch
    /// source is closed in that source's cancel handler (libdispatch's rule), so a respawn reusing the number gets no stale event.
    public func close() {
        guard isOpen else { return }
        isOpen = false
        let (rfd, wfd) = (fromChild, toChild)
        if let r = readSource {
            r.setCancelHandler { Darwin.close(rfd) }
            r.cancel()
        } else {
            Darwin.close(rfd)
        }
        writeSource?.cancel()
        if let c = writeCloser { c.closeWhenIdle() } else { Darwin.close(wfd) }
        writeCloser = nil
        stallTimer?.cancel()
        handshakeTimer?.cancel()
        readSource = nil
        writeSource = nil
        stallTimer = nil
        handshakeTimer = nil
        toChild = -1
        fromChild = -1
        pendingSnapshot = nil
        queued = []
        partial = nil
        if !reaped, terminateOnClose { kill(pid, SIGTERM) }
        onClosed?()
        onClosed = nil
    }

    /// The child ended and was reaped (set `reaped` first): what it wrote before ending is still in the pipe, and its exit event
    /// can come before the read event. Reads it (bounded), applies it through `onCommands`, then closes. Nothing is sent back.
    public func drainAndClose() {
        draining = true
        var reads = 0
        while isOpen, reads < Self.drainReads {
            readAvailable()
            reads += 1
        }
        close()
    }

    // MARK: writing

    private func flush() {
        while isOpen {
            if partial == nil {
                if let s = pendingSnapshot {
                    partial = s
                    pendingSnapshot = nil
                } else if !queued.isEmpty {
                    partial = queued.removeFirst()
                } else {
                    stalledSince = nil
                    stopStallTimer()
                    return
                }
            }
            guard let data = partial else { return }
            let n = data.withUnsafeBytes { write(toChild, $0.baseAddress!, $0.count) }
            if n > 0 {
                stalledSince = nil
                partial = n < data.count ? data.subdata(in: n..<data.count) : nil
                continue
            }
            if n < 0, errno == EINTR { continue }
            if n < 0, errno == EAGAIN {
                if stalledSince == nil { stalledSince = now() }
                armWriteSource()
                startStallTimer()
                return
            }
            return close()  // EPIPE or any other error: the child is gone
        }
    }

    private func armWriteSource() {
        guard writeSource == nil, let closer = writeCloser else { return }
        let w = DispatchSource.makeWriteSource(fileDescriptor: toChild, queue: .main)
        closer.live += 1
        w.setCancelHandler { MainActor.assumeIsolated { closer.sourceGone() } }
        w.setEventHandler { [weak self] in
            MainActor.assumeIsolated {
                guard let self else { return }
                self.writeSource?.cancel()
                self.writeSource = nil
                self.flush()
            }
        }
        writeSource = w
        w.resume()
    }

    /// A timer, not the next message, decides (§1.2): it fires with only snapshots arriving, or with nothing arriving at all.
    private func startStallTimer() {
        guard stallTimer == nil else { return }
        let t = DispatchSource.makeTimerSource(queue: .main)
        let tick = max(stallLimit / 8, 0.01)
        t.schedule(deadline: .now() + tick, repeating: tick)
        t.setEventHandler { [weak self] in
            MainActor.assumeIsolated {
                guard let self, let since = self.stalledSince else { return }
                if self.now() - since >= self.stallLimit { self.close() }
            }
        }
        stallTimer = t
        t.resume()
    }

    private func stopStallTimer() {
        stallTimer?.cancel()
        stallTimer = nil
    }

    // MARK: reading

    private func readAvailable() {
        guard isOpen else { return }
        var buf = [UInt8](repeating: 0, count: Self.readChunk)
        var n: Int
        repeat { n = read(fromChild, &buf, buf.count) } while n < 0 && errno == EINTR
        if n < 0, errno == EAGAIN { return }
        if n <= 0 { return close() }  // EOF: the child closed its end or ended
        guard let lines = try? splitter.feed(Data(buf[0..<n])) else { return reject() }
        var commands: [SettingsCommand] = []
        for line in lines {
            guard let c = try? SettingsCommand.decode(line) else { return reject() }
            if !handshakeDone {
                guard case .hello(let v, let b) = c, onHello?(v, b) == true else { return close() }
                handshakeDone = true
                handshakeTimer?.cancel()
                handshakeTimer = nil
                onHandshake?()
                continue
            }
            if case .hello = c { return close() }
            commands.append(c)
        }
        if !commands.isEmpty, isOpen { onCommands?(Self.coalesced(commands)) }
    }

    private func reject() {
        rejected = true
        close()
    }

    /// §1.2: within one read, the same setting keeps only its newest value (a tint drag sends dozens); other commands keep their order.
    public static func coalesced(_ commands: [SettingsCommand]) -> [SettingsCommand] {
        var lastIndex: [String: Int] = [:]
        for (i, c) in commands.enumerated() { if let k = settingKey(c) { lastIndex[k] = i } }
        return commands.enumerated().compactMap { i, c in
            guard let k = settingKey(c) else { return c }
            return lastIndex[k] == i ? c : nil
        }
    }

    private static func settingKey(_ c: SettingsCommand) -> String? {
        guard case .set(let s) = c else { return nil }
        switch s {
        case .bool(let k, _): return "b." + k.rawValue
        case .layout: return "layout"
        case .rerankLevel: return "rerankLevel"
        case .shiftSide: return "shiftSide"
        case .punctLayout: return "punctLayout"
        case .shuangpinScheme: return "shuangpinScheme"
        case .backtickKey: return "backtickKey"
        case .spaceBehavior: return "spaceBehavior"
        case .selectionKeys: return "selectionKeys"
        case .profileMode: return "profileMode"
        case .fuzzy(let bit, _): return "fuzzy.\(bit)"
        case .halfPunctBit(let bit, _): return "half.\(bit)"
        case .glassTint: return "glassTint"
        }
    }
}

/// Closes a pipe's write end once the pipe gave it up and every write source made on it finished cancelling (all on the main queue).
@MainActor
final class WriteEndCloser {
    let fd: Int32
    var live = 0
    private var closing = false
    private var closed = false
    init(fd: Int32) { self.fd = fd }

    func closeWhenIdle() {
        closing = true
        closeIfIdle()
    }

    func sourceGone() {
        live -= 1
        closeIfIdle()
    }

    private func closeIfIdle() {
        guard closing, live == 0, !closed else { return }
        closed = true
        Darwin.close(fd)
    }
}
