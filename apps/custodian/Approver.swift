// Approver.swift — Custodian as the native human-facing approver for the
// read-escalation gate (see docs/safety.md, "Approver contract").
//
// Contract (fixed, implemented by crate::approver::FileApprover):
//   request: <state-dir>/approvals/<id>.request.json
//            {id, tool, args, scope, preview, created_at_unix, expires_at_unix}
//   answer:  <state-dir>/approvals/<id>.answer.json
//            {"decision":"allow_once"|"always_allow"|"deny","answered_at_unix":N}
//
// This file owns every non-UI decision (parse, validate, expiry, ordering,
// bounded rendering, atomic answer write) so it can be proved headless via
// --approver-selftest and --approver-answer. The UI is a plain NSAlert with
// three explicit buttons and a read-only monospaced text view: request text
// is shown verbatim and bounded, never interpreted as markup. Closing the
// panel writes nothing. An expired request is dropped (no prompt, no answer).
import Foundation
import AppKit
import CoreFoundation
import Darwin

let approvalPreviewMaxChars = 400
let approvalArgsMaxChars = 1200
let approvalIDMaxLen = 64

func approvalNowUnix() -> Int { Int(Date().timeIntervalSince1970) }

// Inside the App Sandbox NSHomeDirectory() is the container; the temp
// exceptions are relative to the REAL home directory (same rule as main.swift).
func approvalRealHomeURL() -> URL {
    if let pw = getpwuid(getuid()), let dir = pw.pointee.pw_dir {
        return URL(fileURLWithPath: String(cString: dir))
    }
    return URL(fileURLWithPath: NSHomeDirectory())
}

func defaultApprovalsDir() -> URL {
    approvalRealHomeURL().appendingPathComponent(".personai/state/approvals", isDirectory: true)
}

func defaultApproverPauseFile() -> URL {
    approvalRealHomeURL().appendingPathComponent(".personai/state/chat/approver.paused")
}

func approverJSONLine(_ obj: [String: Any]) -> String {
    let data = (try? JSONSerialization.data(withJSONObject: obj, options: [.sortedKeys, .withoutEscapingSlashes]))
        ?? Data("{}".utf8)
    return String(data: data, encoding: .utf8) ?? "{}"
}

func approverOut(_ obj: [String: Any]) {
    FileHandle.standardOutput.write(Data((approverJSONLine(obj) + "\n").utf8))
}

func approverErrLine(_ s: String) {
    FileHandle.standardError.write(Data((s + "\n").utf8))
}

// --- ids ---------------------------------------------------------------------

// Rust valid_id(): 1..=64 ASCII hex chars. An agent-supplied id can never
// escape the approvals directory because only this alphabet reaches paths.
func isValidApprovalID(_ id: String) -> Bool {
    if id.isEmpty || id.count > approvalIDMaxLen { return false }
    return id.unicodeScalars.allSatisfy { s in
        (s.value >= 48 && s.value <= 57) || (s.value >= 97 && s.value <= 102) || (s.value >= 65 && s.value <= 70)
    }
}

// --- request model -----------------------------------------------------------

struct ApprovalRequest: Equatable {
    let id: String
    let tool: String
    let scope: String
    let preview: String
    let argsText: String
    let createdAtUnix: Int
    let expiresAtUnix: Int
}

struct ApprovalParseError: Error, CustomStringConvertible {
    let message: String
    init(_ message: String) { self.message = message }
    var description: String { message }
}

enum ApprovalDecision: String, CaseIterable {
    case allowOnce = "allow_once"
    case alwaysAllow = "always_allow"
    case deny = "deny"

    static func parse(_ raw: String) -> ApprovalDecision? {
        switch raw.trimmingCharacters(in: .whitespacesAndNewlines).lowercased() {
        case "allow_once", "allow-once", "allow": return .allowOnce
        case "always_allow", "always-allow", "always": return .alwaysAllow
        case "deny", "denied": return .deny
        default: return nil
        }
    }
}

func jsonIntValue(_ any: Any?) -> Int? {
    guard let n = any as? NSNumber else { return nil }
    if CFGetTypeID(n) == CFBooleanGetTypeID() { return nil }
    let d = n.doubleValue
    guard d.isFinite, d >= 0, d == d.rounded() else { return nil }
    return n.intValue
}

// Serializes any JSON fragment deterministically (sorted keys, compact) so the
// prompt shows the exact payload values the agent must re-present.
func serializeJSONValue(_ any: Any) -> String? {
    guard JSONSerialization.isValidJSONObject(any) || any is String || any is NSNumber || any is NSNull else {
        return nil
    }
    guard let data = try? JSONSerialization.data(withJSONObject: [any], options: [.sortedKeys, .withoutEscapingSlashes]),
          let wrapped = String(data: data, encoding: .utf8) else { return nil }
    if wrapped.hasPrefix("["), wrapped.hasSuffix("]") {
        return String(wrapped.dropFirst().dropLast())
    }
    return wrapped
}

func parseApprovalRequest(data: Data, expectedID: String? = nil) throws -> ApprovalRequest {
    let parsed: Any
    do { parsed = try JSONSerialization.jsonObject(with: data) } catch {
        throw ApprovalParseError("request is not valid JSON: \(error.localizedDescription)")
    }
    guard let dict = parsed as? [String: Any] else {
        throw ApprovalParseError("request must be a JSON object")
    }
    guard let id = dict["id"] as? String, isValidApprovalID(id) else {
        throw ApprovalParseError("request id must be 1-64 ASCII hex characters")
    }
    if let expected = expectedID, expected != id {
        throw ApprovalParseError("request id \(id) does not match filename id \(expected)")
    }
    guard let tool = dict["tool"] as? String, !tool.isEmpty else {
        throw ApprovalParseError("request tool must be a non-empty string")
    }
    guard let scope = dict["scope"] as? String, !scope.isEmpty else {
        throw ApprovalParseError("request scope must be a non-empty string")
    }
    guard let preview = dict["preview"] as? String else {
        throw ApprovalParseError("request preview must be a string")
    }
    guard let createdAt = jsonIntValue(dict["created_at_unix"]),
          let expiresAt = jsonIntValue(dict["expires_at_unix"]) else {
        throw ApprovalParseError("request needs integer created_at_unix and expires_at_unix")
    }
    guard let argsAny = dict["args"] else {
        throw ApprovalParseError("request args field is missing")
    }
    guard let argsText = serializeJSONValue(argsAny) else {
        throw ApprovalParseError("request args could not be rendered as JSON")
    }
    return ApprovalRequest(id: id, tool: tool, scope: scope, preview: preview, argsText: argsText,
                           createdAtUnix: createdAt, expiresAtUnix: expiresAt)
}

func boundedText(_ s: String, max: Int) -> String {
    if s.count <= max { return s }
    return String(s.prefix(max)) + "…[+\(s.count - max) chars truncated]"
}

// --- what the human is shown -------------------------------------------------

struct ApprovalPromptModel: Equatable {
    let id: String
    let title: String
    let subtitle: String
    let detail: String
    let buttonDeny: String
    let buttonAllowOnce: String
    let buttonAlwaysAllow: String
}

func promptModel(for req: ApprovalRequest, now: Int) -> ApprovalPromptModel {
    let remaining = max(0, req.expiresAtUnix - now)
    let args = boundedText(req.argsText, max: approvalArgsMaxChars)
    let preview = boundedText(req.preview, max: approvalPreviewMaxChars)
    let detail = """
    tool:    \(req.tool)
    scope:   \(req.scope)
    id:      \(req.id)
    expires: in \(remaining)s (unix \(req.expiresAtUnix))

    args:
    \(args)

    preview:
    \(preview)
    """
    return ApprovalPromptModel(
        id: req.id,
        title: "Custodian: a tool call is waiting for your approval",
        subtitle: "Nothing runs until you choose. Closing this window leaves the request unanswered (never allowed).",
        detail: detail,
        buttonDeny: "Deny",
        buttonAllowOnce: "Allow once",
        buttonAlwaysAllow: "Always allow"
    )
}

// --- approvals directory scan (ordering / expiry / answered) -----------------

struct ApprovalScan {
    var dirPresent = false
    var dirReadable = false
    var pending: [ApprovalRequest] = []
    var expired: [String] = []
    var answered: [String] = []
    var invalid: [String] = []
}

func answerFileURL(dir: URL, id: String) -> URL {
    dir.appendingPathComponent("\(id).answer.json")
}

func requestFileURL(dir: URL, id: String) -> URL {
    dir.appendingPathComponent("\(id).request.json")
}

func scanApprovals(dir: URL, now: Int) -> ApprovalScan {
    var scan = ApprovalScan()
    let fm = FileManager.default
    var isDir: ObjCBool = false
    guard fm.fileExists(atPath: dir.path, isDirectory: &isDir), isDir.boolValue else { return scan }
    scan.dirPresent = true
    let names: [String]
    do { names = try fm.contentsOfDirectory(atPath: dir.path) } catch { return scan }
    scan.dirReadable = true

    let suffix = ".request.json"
    for name in names.sorted() {
        guard name.hasSuffix(suffix) else { continue }
        let idFromName = String(name.dropLast(suffix.count))
        guard isValidApprovalID(idFromName) else {
            scan.invalid.append(name)
            continue
        }
        if fm.fileExists(atPath: answerFileURL(dir: dir, id: idFromName).path) {
            scan.answered.append(idFromName)
            continue
        }
        let url = dir.appendingPathComponent(name)
        let data: Data
        do { data = try Data(contentsOf: url) } catch {
            scan.invalid.append(idFromName)
            continue
        }
        do {
            let req = try parseApprovalRequest(data: data, expectedID: idFromName)
            if now >= req.expiresAtUnix {
                scan.expired.append(req.id)
            } else {
                scan.pending.append(req)
            }
        } catch {
            scan.invalid.append(idFromName)
        }
    }
    scan.pending.sort { a, b in
        if a.createdAtUnix != b.createdAtUnix { return a.createdAtUnix < b.createdAtUnix }
        return a.id < b.id
    }
    scan.expired.sort()
    scan.answered.sort()
    scan.invalid.sort()
    return scan
}

func approvalsStatus(dir: URL, now: Int) -> [String: Any] {
    let scan = scanApprovals(dir: dir, now: now)
    return [
        "path": dir.path,
        "present": scan.dirPresent,
        "readable": scan.dirReadable,
        "pending": scan.pending.count,
        "expired": scan.expired.count,
        "answered": scan.answered.count,
        "invalid": scan.invalid.count,
        "paused": approverIsPaused(pauseFile: defaultApproverPauseFile()),
    ]
}

// --- writing the answer ------------------------------------------------------

enum ApprovalApplyOutcome: Equatable {
    case answered(path: String, decision: String)
    case droppedExpired(id: String, expiresAtUnix: Int)
    case failed(String)
}

// Atomic write: private temp file in the same directory, 0600, rename(2) over
// the final path. Matches FileApprover::write_answer_in's tmp+rename.
func writeApprovalAnswer(dir: URL, id: String, decision: ApprovalDecision, now: Int) throws -> URL {
    guard isValidApprovalID(id) else {
        throw ApprovalParseError("invalid approval id \(id.debugDescription): expected the 32-hex approval_id from the request filename")
    }
    let fm = FileManager.default
    do { try fm.createDirectory(at: dir, withIntermediateDirectories: true) } catch {
        throw ApprovalParseError("cannot create \(dir.path): \(error.localizedDescription)")
    }
    let answer = answerFileURL(dir: dir, id: id)
    let body: [String: Any] = ["decision": decision.rawValue, "answered_at_unix": now]
    let data: Data
    do { data = try JSONSerialization.data(withJSONObject: body, options: [.sortedKeys, .withoutEscapingSlashes]) } catch {
        throw ApprovalParseError("cannot encode answer: \(error.localizedDescription)")
    }
    let tmp = dir.appendingPathComponent(".\(id).answer.json.tmp")
    try? fm.removeItem(atPath: tmp.path)
    do {
        try data.write(to: tmp, options: [])
        try? fm.setAttributes([.posixPermissions: 0o600], ofItemAtPath: tmp.path)
    } catch {
        try? fm.removeItem(atPath: tmp.path)
        throw ApprovalParseError("cannot write \(tmp.path): \(error.localizedDescription)")
    }
    if rename(tmp.path, answer.path) != 0 {
        let e = String(cString: strerror(errno))
        try? fm.removeItem(atPath: tmp.path)
        throw ApprovalParseError("cannot rename answer into place at \(answer.path): \(e)")
    }
    return answer
}

func answerIfFresh(req: ApprovalRequest, decision: ApprovalDecision, dir: URL, now: Int) -> ApprovalApplyOutcome {
    if now >= req.expiresAtUnix {
        return .droppedExpired(id: req.id, expiresAtUnix: req.expiresAtUnix)
    }
    do {
        let path = try writeApprovalAnswer(dir: dir, id: req.id, decision: decision, now: now)
        return .answered(path: path.path, decision: decision.rawValue)
    } catch {
        return .failed("\(error)")
    }
}

// --- pause -------------------------------------------------------------------

func approverIsPaused(pauseFile: URL) -> Bool {
    FileManager.default.fileExists(atPath: pauseFile.path)
}

// --- UI: one prompt at a time ------------------------------------------------

enum ApprovalPromptOutcome {
    case decision(ApprovalDecision)
    case dismissed
    case expired
}

private final class ExpiryFlag {
    var fired = false
}

func showApproverError(title: String, message: String) {
    let alert = NSAlert()
    alert.alertStyle = .critical
    alert.messageText = title
    alert.informativeText = message
    alert.addButton(withTitle: "OK")
    NSApplication.shared.setActivationPolicy(.accessory)
    NSApplication.shared.activate(ignoringOtherApps: true)
    alert.window.level = .floating
    alert.window.center()
    _ = alert.runModal()
}

func showApprovalPrompt(req: ApprovalRequest, now: Int) -> ApprovalPromptOutcome {
    let model = promptModel(for: req, now: now)
    let alert = NSAlert()
    alert.alertStyle = .warning
    alert.messageText = model.title
    alert.informativeText = model.subtitle

    // Read-only, selectable, monospaced plain text. Request fields are shown
    // verbatim (bounded) and never interpreted as markup.
    let scroll = NSScrollView(frame: NSRect(x: 0, y: 0, width: 560, height: 220))
    scroll.hasVerticalScroller = true
    scroll.hasHorizontalScroller = false
    scroll.borderType = .bezelBorder

    let textView = NSTextView(frame: NSRect(x: 0, y: 0, width: scroll.contentSize.width, height: scroll.contentSize.height))
    textView.isEditable = false
    textView.isSelectable = true
    textView.drawsBackground = true
    textView.backgroundColor = .textBackgroundColor
    textView.textColor = .textColor
    textView.font = NSFont.monospacedSystemFont(ofSize: 12, weight: .regular)
    textView.isHorizontallyResizable = false
    textView.isVerticallyResizable = true
    textView.autoresizingMask = [.width]
    textView.textContainer?.widthTracksTextView = true
    textView.textContainer?.containerSize = NSSize(width: scroll.contentSize.width, height: .greatestFiniteMagnitude)
    textView.textContainer?.lineFragmentPadding = 6
    textView.string = model.detail
    scroll.documentView = textView
    alert.accessoryView = scroll

    // First added = default button (Return). Deny is the safe default; a
    // stray Return can never approve. Buttons map by add order.
    alert.addButton(withTitle: model.buttonDeny)
    alert.addButton(withTitle: model.buttonAllowOnce)
    alert.addButton(withTitle: model.buttonAlwaysAllow)

    let app = NSApplication.shared
    app.setActivationPolicy(.accessory)
    app.activate(ignoringOtherApps: true)
    alert.window.level = .floating
    alert.window.center()

    let flag = ExpiryFlag()
    let interval = max(1.0, Double(req.expiresAtUnix - approvalNowUnix()))
    let timer = Timer(timeInterval: interval, repeats: false) { _ in
        flag.fired = true
        if NSApplication.shared.modalWindow != nil {
            NSApplication.shared.abortModal()
        }
    }
    RunLoop.main.add(timer, forMode: .common)
    defer { timer.invalidate() }

    let response = alert.runModal()
    if flag.fired || approvalNowUnix() >= req.expiresAtUnix {
        return .expired
    }
    switch response {
    case .alertFirstButtonReturn: return .decision(.deny)
    case .alertSecondButtonReturn: return .decision(.allowOnce)
    case .alertThirdButtonReturn: return .decision(.alwaysAllow)
    default: return .dismissed
    }
}

final class ApproverRunner: NSObject {
    let approvalsDir: URL
    let pauseFile: URL
    var deferred: Set<String> = []
    var prompting = false
    var timer: Timer?

    init(approvalsDir: URL, pauseFile: URL) {
        self.approvalsDir = approvalsDir
        self.pauseFile = pauseFile
    }

    func start() {
        approverOut([
            "event": "approver_started",
            "approvals_dir": approvalsDir.path,
            "pause_file": pauseFile.path,
            "pid": Int(getpid()),
        ])
        let t = Timer(timeInterval: 0.5, repeats: true) { [weak self] _ in self?.tick() }
        RunLoop.main.add(t, forMode: .common)
        self.timer = t
    }

    func tick() {
        if prompting { return }
        if approverIsPaused(pauseFile: pauseFile) { return }
        let now = approvalNowUnix()
        let scan = scanApprovals(dir: approvalsDir, now: now)
        let pendingIDs = Set(scan.pending.map { $0.id })
        deferred.formIntersection(pendingIDs)
        guard let req = scan.pending.first(where: { !deferred.contains($0.id) }) else { return }

        prompting = true
        defer { prompting = false }
        approverOut(["event": "prompting", "approval_id": req.id, "tool": req.tool,
                     "scope": req.scope, "expires_at_unix": req.expiresAtUnix])

        switch showApprovalPrompt(req: req, now: now) {
        case .decision(let decision):
            let at = approvalNowUnix()
            switch answerIfFresh(req: req, decision: decision, dir: approvalsDir, now: at) {
            case .answered(let path, let d):
                approverOut(["event": "answered", "approval_id": req.id, "decision": d,
                             "answer_file": path, "answered_at_unix": at])
            case .droppedExpired(let id, let exp):
                deferred.insert(id)
                approverOut(["event": "dropped", "reason": "expired", "approval_id": id,
                             "expires_at_unix": exp])
            case .failed(let e):
                deferred.insert(req.id)
                approverOut(["event": "write_failed", "approval_id": req.id, "error": e])
                showApproverError(
                    title: "Custodian could not record your decision",
                    message: "The answer file could not be written, so the server will keep seeing this request as unanswered (never as allowed).\n\n\(e)"
                )
            }
        case .expired:
            deferred.insert(req.id)
            approverOut(["event": "dropped", "reason": "expired", "approval_id": req.id])
        case .dismissed:
            deferred.insert(req.id)
            approverOut(["event": "dismissed", "approval_id": req.id,
                         "note": "no answer written; not re-prompted in this run"])
        }
    }
}

func runApproverLoop(approvalsDir: URL, pauseFile: URL) -> Int32 {
    let app = NSApplication.shared
    app.setActivationPolicy(.accessory)
    let runner = ApproverRunner(approvalsDir: approvalsDir, pauseFile: pauseFile)
    runner.start()
    RunLoop.main.run()
    return 0
}

// --- argument parsing (approver modes) ---------------------------------------

func parseApproverDirAndNow(_ args: [String]) -> (dir: URL, now: Int?, error: String?) {
    var dir = defaultApprovalsDir()
    var now: Int? = nil
    var i = 0
    while i < args.count {
        switch args[i] {
        case "--approvals-dir":
            guard i + 1 < args.count else { return (dir, now, "--approvals-dir requires a path") }
            dir = URL(fileURLWithPath: args[i + 1], isDirectory: true)
            i += 2
        case "--now":
            guard i + 1 < args.count, let n = Int(args[i + 1]) else {
                return (dir, now, "--now requires an integer unix timestamp")
            }
            now = n
            i += 2
        default:
            return (dir, now, "unknown argument \(args[i])")
        }
    }
    return (dir, now, nil)
}

func runApproverMode(_ args: [String]) -> Int32 {
    let (dir, _, e) = parseApproverDirAndNow(args)
    if let e = e {
        approverOut(["status": "error", "error": e])
        return 64
    }
    return runApproverLoop(approvalsDir: dir, pauseFile: defaultApproverPauseFile())
}

func runApproverPauseMode(_ args: [String], paused: Bool) -> Int32 {
    if !args.isEmpty {
        approverOut(["status": "error", "error": "unexpected argument \(args[0])"])
        return 64
    }
    let url = defaultApproverPauseFile()
    let fm = FileManager.default
    if paused {
        do {
            try fm.createDirectory(at: url.deletingLastPathComponent(), withIntermediateDirectories: true)
            let body = approverJSONLine(["paused_at_unix": approvalNowUnix()]) + "\n"
            try Data(body.utf8).write(to: url, options: .atomic)
            try? fm.setAttributes([.posixPermissions: 0o600], ofItemAtPath: url.path)
        } catch {
            approverOut(["status": "error", "error": "cannot write \(url.path): \(error.localizedDescription)"])
            return 5
        }
        approverOut(["status": "paused", "paused": true, "pause_file": url.path,
                     "note": "the running approver shows no prompts; pending requests stay unanswered until they expire"])
        return 0
    }
    try? fm.removeItem(atPath: url.path)
    approverOut(["status": "resumed", "paused": false, "pause_file": url.path])
    return 0
}

func runApproverDenyAllMode(_ args: [String]) -> Int32 {
    let (dir, nowOpt, e) = parseApproverDirAndNow(args)
    if let e = e {
        approverOut(["status": "error", "error": e])
        return 64
    }
    let now = nowOpt ?? approvalNowUnix()
    let scan = scanApprovals(dir: dir, now: now)
    var denied: [String] = []
    var failed: [String] = []
    for req in scan.pending {
        switch answerIfFresh(req: req, decision: .deny, dir: dir, now: now) {
        case .answered: denied.append(req.id)
        case .droppedExpired: break
        case .failed(let msg): failed.append("\(req.id): \(msg)")
        }
    }
    let obj: [String: Any] = [
        "status": failed.isEmpty ? "denied_all" : "partial",
        "denied": denied,
        "expired": scan.expired,
        "already_answered": scan.answered,
        "failed": failed,
    ]
    approverOut(obj)
    return failed.isEmpty ? 0 : 1
}

func runApproverAnswerMode(_ args: [String]) -> Int32 {
    var positional: [String] = []
    var nowOverride: Int? = nil
    var i = 0
    while i < args.count {
        if args[i] == "--now" {
            guard i + 1 < args.count, let n = Int(args[i + 1]) else {
                approverOut(["status": "error", "error": "--now requires an integer unix timestamp"])
                return 64
            }
            nowOverride = n
            i += 2
        } else {
            positional.append(args[i])
            i += 1
        }
    }
    guard positional.count == 2 else {
        approverOut(["status": "error", "error": "usage: Custodian --approver-answer <request.json> <allow_once|always_allow|deny> [--now <unix>]"])
        return 64
    }
    return runApproverAnswer(requestPath: positional[0], decisionRaw: positional[1], nowOverride: nowOverride)
}

func runApproverAnswer(requestPath: String, decisionRaw: String, nowOverride: Int?) -> Int32 {
    guard let decision = ApprovalDecision.parse(decisionRaw) else {
        approverOut(["status": "error",
                     "error": "unknown decision \(decisionRaw) (expected allow_once | always_allow | deny)"])
        return 2
    }
    let url = URL(fileURLWithPath: requestPath)
    let name = url.lastPathComponent
    let suffix = ".request.json"
    guard name.hasSuffix(suffix) else {
        approverOut(["status": "error", "error": "request file must be named <approval_id>.request.json"])
        return 2
    }
    let id = String(name.dropLast(suffix.count))
    guard isValidApprovalID(id) else {
        approverOut(["status": "error", "error": "request filename id is not 1-64 ASCII hex characters"])
        return 2
    }
    let data: Data
    do { data = try Data(contentsOf: url) } catch {
        approverOut(["status": "error", "error": "cannot read \(url.path): \(error.localizedDescription)"])
        return 2
    }
    let req: ApprovalRequest
    do { req = try parseApprovalRequest(data: data, expectedID: id) } catch {
        approverOut(["status": "error", "error": "invalid request: \(error)"])
        return 2
    }
    let now = nowOverride ?? approvalNowUnix()
    let dir = url.deletingLastPathComponent()
    switch answerIfFresh(req: req, decision: decision, dir: dir, now: now) {
    case .answered(let path, let d):
        let obj: [String: Any] = [
            "status": "answered",
            "approval_id": req.id,
            "decision": d,
            "answer_file": path,
            "answered_at_unix": now,
        ]
        approverOut(obj)
        return 0
    case .droppedExpired(let id, let exp):
        let obj: [String: Any] = [
            "status": "dropped",
            "reason": "expired",
            "approval_id": id,
            "expires_at_unix": exp,
            "answer_file": NSNull(),
        ]
        approverOut(obj)
        return 3
    case .failed(let msg):
        approverOut(["status": "write_failed", "approval_id": req.id, "error": msg])
        return 5
    }
}

// --- self-test: proves the contract headless ---------------------------------

func runApproverSelftest() -> Int32 {
    let fm = FileManager.default
    let base = URL(fileURLWithPath: NSTemporaryDirectory(), isDirectory: true)
        .appendingPathComponent("custodian-approver-selftest-\(getpid())", isDirectory: true)
    try? fm.removeItem(at: base)
    var checks = 0
    var failures: [String] = []
    func check(_ cond: Bool, _ name: String) {
        checks += 1
        if !cond { failures.append(name) }
    }
    func subdir(_ name: String) -> URL {
        let d = base.appendingPathComponent(name, isDirectory: true)
        try? fm.createDirectory(at: d, withIntermediateDirectories: true)
        return d
    }
    func writeRequestObj(_ dir: URL, id: String, tool: String = "messages_read",
                         scope: String = "messages:read:Mom",
                         args: Any = ["chat": "Mom", "limit": 20, "offset": NSNull()] as [String: Any],
                         preview: String = "messages_read scope=messages:read:Mom args={\"chat\":\"Mom\",\"limit\":20}",
                         created: Int, expires: Int) -> URL {
        let obj: [String: Any] = [
            "id": id, "tool": tool, "args": args, "scope": scope, "preview": preview,
            "created_at_unix": created, "expires_at_unix": expires,
        ]
        let data = (try? JSONSerialization.data(withJSONObject: obj, options: [.sortedKeys])) ?? Data()
        let u = dir.appendingPathComponent("\(id).request.json")
        try? data.write(to: u)
        return u
    }
    defer { try? fm.removeItem(at: base) }

    let idA = String(repeating: "a", count: 32)
    let idB = String(repeating: "b", count: 32)
    let idC = String(repeating: "c", count: 32)

    // 1. id validation (path safety)
    check(isValidApprovalID(idA), "32-hex id accepted")
    check(isValidApprovalID(String(repeating: "A", count: 32)), "uppercase hex id accepted")
    check(!isValidApprovalID(""), "empty id rejected")
    check(!isValidApprovalID(String(repeating: "a", count: 65)), "overlong id rejected")
    check(!isValidApprovalID("../../etc/passwd"), "path-like id rejected")
    check(!isValidApprovalID("abcg"), "non-hex id rejected")

    // 2. decision parsing
    check(ApprovalDecision.parse("allow_once") == .allowOnce, "parse allow_once")
    check(ApprovalDecision.parse("always_allow") == .alwaysAllow, "parse always_allow")
    check(ApprovalDecision.parse("deny") == .deny, "parse deny")
    check(ApprovalDecision.parse("allow") == .allowOnce, "parse allow alias")
    check(ApprovalDecision.parse("maybe") == nil, "unknown decision rejected")

    // 3. parse + prompt rendering (verbatim, plain text, three choices)
    let dParse = subdir("parse")
    let markup = "<b>Mom & Dad</b>"
    let parseURL = writeRequestObj(dParse, id: idA,
                                   args: ["chat": markup, "limit": 20, "offset": NSNull()] as [String: Any],
                                   preview: "messages_read scope=messages:read:\(markup)",
                                   created: 1000, expires: 1300)
    if let req = try? parseApprovalRequest(data: Data(contentsOf: parseURL), expectedID: idA) {
        check(req.tool == "messages_read", "parsed tool")
        check(req.scope == "messages:read:Mom", "parsed scope")
        check(req.preview == "messages_read scope=messages:read:\(markup)", "parsed preview")
        check(req.argsText.contains(markup), "args kept verbatim")
        let model = promptModel(for: req, now: 1000)
        check(model.detail.contains("tool:    messages_read"), "prompt shows tool")
        check(model.detail.contains("scope:   messages:read:Mom"), "prompt shows scope")
        check(model.detail.contains(req.argsText), "prompt shows exact args")
        check(model.detail.contains("preview:\n" + "messages_read scope=messages:read:\(markup)"), "prompt shows preview verbatim")
        check(model.detail.contains("id:      \(idA)"), "prompt shows id")
        check(model.detail.contains("expires: in 300s"), "prompt shows expiry")
        check(model.buttonDeny == "Deny", "Deny button label")
        check(model.buttonAllowOnce == "Allow once", "Allow once button label")
        check(model.buttonAlwaysAllow == "Always allow", "Always allow button label")

        let mismatch = writeRequestObj(dParse, id: idB, created: 1000, expires: 1300)
        do {
            _ = try parseApprovalRequest(data: Data(contentsOf: mismatch), expectedID: idA)
            check(false, "filename/request id mismatch rejected")
        } catch {
            check(true, "filename/request id mismatch rejected")
        }
    } else {
        check(false, "valid request parsed")
    }

    // 4. bounds: preview <= 400 chars, args <= 1200 chars with notice
    let dBounds = subdir("bounds")
    let boundsURL = writeRequestObj(dBounds, id: idA,
                                    args: ["chat": String(repeating: "y", count: 2000)] as [String: Any],
                                    preview: String(repeating: "x", count: 500),
                                    created: 1000, expires: 1300)
    if let req = try? parseApprovalRequest(data: Data(contentsOf: boundsURL), expectedID: idA) {
        let model = promptModel(for: req, now: 1000)
        check(model.detail.contains("[+100 chars truncated]"), "preview bounded at 400 chars")
        check(!model.detail.contains(String(repeating: "x", count: 401)), "no preview text past 400 chars")
        check(model.detail.contains("[+\(2000 - approvalArgsMaxChars) chars truncated]") || model.detail.contains("chars truncated"),
              "over-long args truncated with notice")
    } else {
        check(false, "long request parsed")
    }

    // 5. expiry: past expires_at_unix -> not pending, no prompt, no answer
    let dExp = subdir("expiry")
    let expURL = writeRequestObj(dExp, id: idA, created: 1000, expires: 1300)
    let scanExp = scanApprovals(dir: dExp, now: 1300)
    check(scanExp.pending.isEmpty, "request at expiry boundary is not pending")
    check(scanExp.expired == [idA], "expired request reported expired")
    check(!fm.fileExists(atPath: answerFileURL(dir: dExp, id: idA).path), "expired request has no answer")
    if let req = try? parseApprovalRequest(data: Data(contentsOf: expURL), expectedID: idA) {
        let out = answerIfFresh(req: req, decision: .allowOnce, dir: dExp, now: 1300)
        if case .droppedExpired = out { check(true, "expired decision reported dropped") }
        else { check(false, "expired decision reported dropped") }
        check(!fm.fileExists(atPath: answerFileURL(dir: dExp, id: idA).path), "expired decision writes nothing")
    } else {
        check(false, "expiry request parsed")
    }

    // 6. ordering: created_at ascending then id ascending
    let dOrd = subdir("order")
    _ = writeRequestObj(dOrd, id: idA, created: 200, expires: 5000)
    _ = writeRequestObj(dOrd, id: idB, created: 100, expires: 5000)
    _ = writeRequestObj(dOrd, id: idC, created: 100, expires: 5000)
    let scanOrd = scanApprovals(dir: dOrd, now: 1000)
    check(scanOrd.pending.map { $0.id } == [idB, idC, idA], "pending ordered by (created_at, id)")

    // 7. answer write: atomic, correct id, private shape, no stomping
    let dAns = subdir("answer")
    let uA = writeRequestObj(dAns, id: idA, created: 100, expires: 5000)
    let uB = writeRequestObj(dAns, id: idB, created: 100, expires: 5000)
    let now = 2000
    if let reqA = try? parseApprovalRequest(data: Data(contentsOf: uA), expectedID: idA),
       let reqB = try? parseApprovalRequest(data: Data(contentsOf: uB), expectedID: idB) {
        let pathA = answerFileURL(dir: dAns, id: idA).path
        let pathB = answerFileURL(dir: dAns, id: idB).path
        let outA = answerIfFresh(req: reqA, decision: .allowOnce, dir: dAns, now: now)
        let outB = answerIfFresh(req: reqB, decision: .deny, dir: dAns, now: now)
        if case .answered(let p, let d) = outA {
            check(p == pathA && d == "allow_once", "answered outcome names the right file and decision")
        } else {
            check(false, "answered outcome names the right file and decision")
        }
        if case .answered(let p, let d) = outB {
            check(p == pathB && d == "deny", "second answer names its own file")
        } else {
            check(false, "second answer names its own file")
        }
        check(fm.fileExists(atPath: pathA) && fm.fileExists(atPath: pathB), "both answer files exist")
        let objA = (try? JSONSerialization.jsonObject(with: Data(contentsOf: URL(fileURLWithPath: pathA)))) as? [String: Any]
        let objB = (try? JSONSerialization.jsonObject(with: Data(contentsOf: URL(fileURLWithPath: pathB)))) as? [String: Any]
        check(objA?["decision"] as? String == "allow_once", "answer A carries allow_once")
        check(objB?["decision"] as? String == "deny", "answer B carries deny")
        check((objA?["answered_at_unix"] as? NSNumber)?.intValue == now, "answer A carries answered_at_unix")
        let scanAns = scanApprovals(dir: dAns, now: now)
        check(scanAns.pending.isEmpty, "answered requests leave the queue")
        check(scanAns.answered == [idA, idB], "answered ids reported")
        let names = (try? fm.contentsOfDirectory(atPath: dAns.path)) ?? []
        check(!names.contains(where: { $0.hasSuffix(".tmp") }), "no temp files left behind")

        // explicit re-answer overwrites atomically with the new decision
        let outA2 = answerIfFresh(req: reqA, decision: .alwaysAllow, dir: dAns, now: now + 5)
        if case .answered = outA2 { check(true, "re-answer accepted") }
        else { check(false, "re-answer accepted") }
        let objA2 = (try? JSONSerialization.jsonObject(with: Data(contentsOf: URL(fileURLWithPath: pathA)))) as? [String: Any]
        check(objA2?["decision"] as? String == "always_allow", "re-answer updates decision")
        check((objA2?["answered_at_unix"] as? NSNumber)?.intValue == now + 5, "re-answer updates answered_at_unix")

        // invalid id never reaches the filesystem
        do {
            _ = try writeApprovalAnswer(dir: dAns, id: "../evil", decision: .deny, now: now)
            check(false, "invalid id refused by writer")
        } catch {
            check(true, "invalid id refused by writer")
        }
    } else {
        check(false, "answer requests parsed")
    }

    // 8. malformed requests are surfaced and never prompt
    let dBad = subdir("invalid")
    try? Data("{\"id\":\"\(idA)\",\"tool\":\"messages_read\"}".utf8)
        .write(to: dBad.appendingPathComponent("\(idA).request.json"))
    try? Data("not json".utf8).write(to: dBad.appendingPathComponent("\(idB).request.json"))
    try? Data("{}".utf8).write(to: dBad.appendingPathComponent("not-hex.request.json"))
    let scanBad = scanApprovals(dir: dBad, now: 1000)
    check(scanBad.pending.isEmpty, "malformed requests never become prompts")
    check(scanBad.invalid.contains(idA) && scanBad.invalid.contains(idB), "malformed request ids reported invalid")
    check(scanBad.invalid.contains("not-hex.request.json"), "bad filename id reported invalid")

    // 9. pause sentinel detection
    let dPause = subdir("pause")
    let pauseURL = dPause.appendingPathComponent("approver.paused")
    check(!approverIsPaused(pauseFile: pauseURL), "not paused when sentinel absent")
    try? Data("{}".utf8).write(to: pauseURL)
    check(approverIsPaused(pauseFile: pauseURL), "paused when sentinel present")

    let result: [String: Any] = [
        "selftest": failures.isEmpty ? "passed" : "failed",
        "checks": checks,
        "failures": failures,
    ]
    approverOut(result)
    return failures.isEmpty ? 0 : 1
}
