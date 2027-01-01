// mcp-macos custodian — holds a user-selected folder grant on ~/Library/Messages
// (powerbox) and keeps ~/.personai/state/chat/mirror.db fresh without Full Disk
// Access. No network. Its only file permission is that one folder plus a
// write-only exception for ~/.personai/state/chat/.
//
// Modes: --choose (the folder grant UI), --snapshot (copy/prune, default),
// --status (one JSON object: freshness, rows, grant, last run, approvals),
// --approver (native prompts for read-escalation requests; see Approver.swift).
import Foundation
import AppKit

// Inside the App Sandbox NSHomeDirectory() is the container; the temp
// exception /.personai/state/chat/ is relative to the REAL home directory.
func realHomePath() -> String {
    if let pw = getpwuid(getuid()), let dir = pw.pointee.pw_dir { return String(cString: dir) }
    return NSHomeDirectory()
}
let home = URL(fileURLWithPath: realHomePath())
let stateDir = home.appendingPathComponent(".personai/state/chat", isDirectory: true)
let mirrorURL = stateDir.appendingPathComponent("mirror.db")
let metaURL = stateDir.appendingPathComponent("mirror.json")
let runURL = stateDir.appendingPathComponent("run.json")
let allowURL = stateDir.appendingPathComponent("allow.json")
let lockURL = stateDir.appendingPathComponent("custodian.lock")
let bookmarkKey = "messagesFolderBookmark"
// 2 x the LaunchAgent's StartInterval (300 s): the mirror may legitimately be
// up to one interval old, plus slack for a run in flight.
let freshWithinSeconds = 600
let regrantHint = "open -a ~/Applications/Custodian.app --args --choose"

func err(_ s: String) { FileHandle.standardError.write((s + "\n").data(using: .utf8)!) }
func out(_ s: String) { print(s) }
func trim(_ s: String) -> String { s.trimmingCharacters(in: .whitespacesAndNewlines) }

func run(_ path: String, _ args: [String]) -> (Int32, String) {
    let p = Process()
    p.executableURL = URL(fileURLWithPath: path)
    p.arguments = args
    let pipe = Pipe()
    p.standardOutput = pipe
    p.standardError = pipe
    do { try p.run() } catch { return (-1, "spawn failed: \(error)") }
    let data = pipe.fileHandleForReading.readDataToEndOfFile()
    p.waitUntilExit()
    return (p.terminationStatus, String(data: data, encoding: .utf8) ?? "")
}

func sqlite(_ db: String, _ sql: String, readonly: Bool = false) -> (Int32, String) {
    let args = readonly ? ["-readonly", db, sql] : [db, sql]
    return run("/usr/bin/sqlite3", args)
}

func iso(_ d: Date = Date()) -> String {
    let f = ISO8601DateFormatter()
    f.formatOptions = [.withInternetDateTime]
    return f.string(from: d)
}

func jsonData(_ obj: [String: Any]) -> Data {
    (try? JSONSerialization.data(withJSONObject: obj, options: [.sortedKeys, .withoutEscapingSlashes]))
        ?? Data("{}".utf8)
}
func jsonLine(_ obj: [String: Any]) -> String { String(data: jsonData(obj), encoding: .utf8) ?? "{}" }
func writeJSON(_ obj: [String: Any], to url: URL) { try? jsonData(obj).write(to: url, options: .atomic) }
func readJSON(_ url: URL) -> [String: Any]? {
    guard let d = try? Data(contentsOf: url) else { return nil }
    return (try? JSONSerialization.jsonObject(with: d)) as? [String: Any]
}

func ensureStateDir() -> String? {
    do { try FileManager.default.createDirectory(at: stateDir, withIntermediateDirectories: true) }
    catch { return "cannot create state dir \(stateDir.path): \(error.localizedDescription)" }
    try? FileManager.default.setAttributes([.posixPermissions: 0o700], ofItemAtPath: stateDir.path)
    return nil
}

func sqlQuote(_ s: String) -> String { "'" + s.replacingOccurrences(of: "'", with: "''") + "'" }

// run.json is written at the end of EVERY snapshot attempt (success or failure)
// so a revoked grant can never fail silently.
func writeRun(ok: Bool, exit: Int32, error: String?, rows: Int?, chats: Int?,
              filtered: Bool?, allowEntries: Int?, started: Date) {
    var obj: [String: Any] = [
        "at": iso(),
        "ok": ok,
        "exit": Int(exit),
        "duration_ms": Int(Date().timeIntervalSince(started) * 1000),
        "error": error.map { $0 as Any } ?? NSNull(),
    ]
    if let r = rows { obj["rows"] = r }
    if let c = chats { obj["chats"] = c }
    if let f = filtered { obj["filtered"] = f }
    if let a = allowEntries { obj["allow_entries"] = a }
    writeJSON(obj, to: runURL)
}

// --- grant (powerbox security-scoped bookmark) ------------------------------
struct Grant {
    var present = false
    var stale = false
    var state = "missing" // ok | stale | missing | unresolvable | revoked | source_missing
    var error: String? = nil
}

// open=true returns the folder with the security scope held (caller must
// stopAccessingSecurityScopedResource). open=false probes and releases.
func inspectGrant(open: Bool) -> (Grant, URL?) {
    var g = Grant()
    guard let data = UserDefaults.standard.data(forKey: bookmarkKey) else {
        g.error = "grant missing: no bookmark in the container defaults — grant access with: \(regrantHint)"
        return (g, nil)
    }
    g.present = true
    var stale = false
    let url: URL
    do {
        url = try URL(resolvingBookmarkData: data, options: [.withSecurityScope],
                      relativeTo: nil, bookmarkDataIsStale: &stale)
    } catch {
        g.state = "unresolvable"
        g.error = "grant unusable: bookmark does not resolve (container reset or grant revoked) — re-grant with: \(regrantHint)"
        return (g, nil)
    }
    g.stale = stale
    guard url.startAccessingSecurityScopedResource() else {
        g.state = "revoked"
        g.error = "grant revoked: the bookmark exists but the sandbox no longer grants access — re-grant with: \(regrantHint)"
        return (g, nil)
    }
    if !FileManager.default.fileExists(atPath: url.appendingPathComponent("chat.db").path) {
        url.stopAccessingSecurityScopedResource()
        g.state = "source_missing"
        g.error = "grant points at \(url.path), which has no chat.db — re-grant and choose ~/Library/Messages"
        return (g, nil)
    }
    g.state = stale ? "stale" : "ok"
    if open { return (g, url) }
    url.stopAccessingSecurityScopedResource()
    return (g, nil)
}

func choose() -> Int32 {
    let panel = NSOpenPanel()
    panel.canChooseDirectories = true
    panel.canChooseFiles = false
    panel.allowsMultipleSelection = false
    panel.message = "Choose your ~/Library/Messages folder (Cmd+Shift+G to type the path)"
    panel.prompt = "Grant"
    panel.directoryURL = home.appendingPathComponent("Library/Messages", isDirectory: true)
    let app = NSApplication.shared
    app.setActivationPolicy(.accessory)
    app.activate(ignoringOtherApps: true)
    guard panel.runModal() == .OK, let url = panel.url else { err("cancelled"); return 2 }
    do {
        let data = try url.bookmarkData(options: [.withSecurityScope],
                                        includingResourceValuesForKeys: nil, relativeTo: nil)
        UserDefaults.standard.set(data, forKey: bookmarkKey)
        _ = UserDefaults.standard.synchronize()
    } catch {
        err("bookmark failed: \(error.localizedDescription)")
        return 3
    }
    // Verify the new grant immediately: the human sees right away whether the
    // chosen folder actually holds a readable chat.db.
    var obj: [String: Any] = ["bookmark": true, "folder": url.path]
    let (grant, scoped) = inspectGrant(open: true)
    obj["grant"] = grant.state
    if let folder = scoped {
        defer { folder.stopAccessingSecurityScopedResource() }
        let (rc, cnt) = sqlite(folder.appendingPathComponent("chat.db").path,
                               "SELECT count(*) FROM chat;", readonly: true)
        if rc == 0, let chats = Int(trim(cnt)) {
            obj["ok"] = true
            obj["chats"] = chats
            out(jsonLine(obj))
            return 0
        }
        obj["ok"] = false
        obj["error"] = "bookmark saved, but sqlite3 could not read chat.db: \(trim(cnt))"
    } else {
        obj["ok"] = false
        obj["error"] = grant.error ?? "bookmark saved, but the folder could not be opened"
    }
    out(jsonLine(obj))
    err("choose: \(obj["error"] as? String ?? "verification failed")")
    return 12
}

// --- allow.json --------------------------------------------------------------
struct AllowConfig {
    var present = false
    var entries: [String] = []
    var error: String? = nil
}

// Absent or empty array = full copy. Invalid JSON/type = loud failure (a typo
// must never silently widen the mirror back to everything).
func loadAllow() -> AllowConfig {
    var c = AllowConfig()
    let fm = FileManager.default
    guard fm.fileExists(atPath: allowURL.path) else { return c }
    c.present = true
    guard let data = try? Data(contentsOf: allowURL) else {
        c.error = "cannot read \(allowURL.path)"
        return c
    }
    guard let parsed = try? JSONSerialization.jsonObject(with: data) else {
        c.error = "\(allowURL.path) is not valid JSON"
        return c
    }
    guard let arr = parsed as? [Any] else {
        c.error = "\(allowURL.path) must be a JSON array of chat identifiers"
        return c
    }
    var seen = Set<String>()
    for item in arr {
        guard let s = item as? String else {
            c.error = "\(allowURL.path) entries must be strings"
            return c
        }
        let t = trim(s)
        if t.isEmpty { continue }
        if seen.insert(t).inserted { c.entries.append(t) }
    }
    return c
}

// --- --snapshot --------------------------------------------------------------
func snapshot() -> Int32 {
    let started = Date()
    let fm = FileManager.default
    if let e = ensureStateDir() { err(e); return 5 }

    // Single-flight: a WatchPaths burst, StartInterval and a manual kickstart
    // must not race on mirror.db.tmp.
    let lockFD = open(lockURL.path, O_CREAT | O_RDWR, 0o600)
    if lockFD < 0 { err("cannot open lock file \(lockURL.path)"); return 5 }
    if flock(lockFD, LOCK_EX | LOCK_NB) != 0 {
        out(jsonLine(["skipped": "another snapshot is already running"]))
        close(lockFD)
        return 0
    }
    defer { flock(lockFD, LOCK_UN); close(lockFD) }

    let tmp = stateDir.appendingPathComponent("mirror.db.tmp")
    func cleanupTmp() {
        for p in [tmp.path, tmp.path + "-wal", tmp.path + "-shm", tmp.path + "-journal"] {
            try? fm.removeItem(atPath: p)
        }
    }
    func fail(_ code: Int32, _ message: String, allowEntries: Int? = nil) -> Int32 {
        cleanupTmp()
        err("snapshot failed (exit \(code)): \(message)")
        writeRun(ok: false, exit: code, error: message, rows: nil, chats: nil,
                 filtered: nil, allowEntries: allowEntries, started: started)
        return code
    }

    let allow = loadAllow()
    if let e = allow.error { return fail(9, "allow.json: \(e)") }
    let allowCount = allow.entries.count

    let (grant, folderOpt) = inspectGrant(open: true)
    guard let folder = folderOpt else {
        return fail(4, grant.error ?? "grant unavailable", allowEntries: allowCount)
    }
    defer { folder.stopAccessingSecurityScopedResource() }
    if grant.stale { err("warning: bookmark is stale; re-grant with \(regrantHint)") }

    let chatdb = folder.appendingPathComponent("chat.db")
    cleanupTmp()

    let (rcBackup, logBackup) = sqlite(chatdb.path, ".backup '\(tmp.path)'")
    if rcBackup != 0 {
        return fail(6, "sqlite3 .backup failed (rc=\(rcBackup)): \(trim(logBackup))", allowEntries: allowCount)
    }
    // Owner-only from the first byte: the mirror is the whole message store.
    try? fm.setAttributes([.posixPermissions: 0o600], ofItemAtPath: tmp.path)

    // Flatten WAL into the snapshot so the mirror is one self-contained file.
    _ = sqlite(tmp.path, "PRAGMA journal_mode=DELETE;")
    for suffix in ["-wal", "-shm", "-journal"] { try? fm.removeItem(atPath: tmp.path + suffix) }

    var filtered = false
    if allowCount > 0 {
        filtered = true
        let inList = allow.entries.map(sqlQuote).joined(separator: ",")
        // Entries may be chat_identifier (e.g. +15551234567, chat123) or the
        // chat guid (e.g. iMessage;-;+15551234567); match either.
        let whereClause = "chat_identifier IN (\(inList)) OR guid IN (\(inList))"

        let (rcMatch, matchOut) = sqlite(tmp.path, "SELECT count(*) FROM chat WHERE \(whereClause);", readonly: true)
        if rcMatch != 0 { return fail(7, "allowlist match query failed: \(trim(matchOut))", allowEntries: allowCount) }
        let matched = Int(trim(matchOut)) ?? 0
        if matched == 0 {
            return fail(11, "allow.json matched 0 chats (entries: \(allow.entries.joined(separator: ", "))) — refusing to prune; mirror left untouched", allowEntries: allowCount)
        }

        // The copy carries Messages' own triggers, which call SQL functions only
        // Messages.app registers ("no such function: after_delete_message_plugin");
        // drop them in this throwaway copy so DELETE can run.
        let (rcTrig, trigOut) = sqlite(tmp.path, "SELECT name FROM sqlite_master WHERE type='trigger';", readonly: true)
        if rcTrig != 0 { return fail(7, "trigger listing failed: \(trim(trigOut))", allowEntries: allowCount) }
        var dropSQL = ""
        for raw in trigOut.split(separator: "\n") {
            let name = raw.replacingOccurrences(of: "\"", with: "\"\"")
            if !name.isEmpty { dropSQL += "DROP TRIGGER IF EXISTS \"\(name)\";\n" }
        }
        let pruneSQL = dropSQL + """
        PRAGMA foreign_keys=OFF;
        CREATE TEMP TABLE allow_chat(chat_rowid INTEGER PRIMARY KEY);
        INSERT INTO allow_chat SELECT ROWID FROM chat WHERE \(whereClause);
        DELETE FROM chat_message_join WHERE chat_id NOT IN (SELECT chat_rowid FROM allow_chat);
        DELETE FROM message WHERE ROWID NOT IN (SELECT message_id FROM chat_message_join);
        DELETE FROM message_attachment_join WHERE message_id NOT IN (SELECT ROWID FROM message);
        DELETE FROM attachment WHERE ROWID NOT IN (SELECT attachment_id FROM message_attachment_join);
        DELETE FROM chat_handle_join WHERE chat_id NOT IN (SELECT chat_rowid FROM allow_chat);
        DELETE FROM chat WHERE ROWID NOT IN (SELECT chat_rowid FROM allow_chat);
        DELETE FROM handle WHERE ROWID NOT IN (SELECT handle_id FROM chat_handle_join UNION SELECT handle_id FROM message);
        VACUUM;
        """
        let (rcPrune, pruneOut) = sqlite(tmp.path, pruneSQL)
        if rcPrune != 0 {
            return fail(7, "allowlist prune failed (rc=\(rcPrune)): \(trim(pruneOut))", allowEntries: allowCount)
        }
    }

    let (rcCount, countOut) = sqlite(tmp.path, "SELECT count(*) FROM message; SELECT count(*) FROM chat;", readonly: true)
    if rcCount != 0 { return fail(7, "count failed (rc=\(rcCount)): \(trim(countOut))", allowEntries: allowCount) }
    let lines = countOut.split(separator: "\n").map { trim(String($0)) }
    guard lines.count >= 2, let rows = Int(lines[0]), let chats = Int(lines[1]) else {
        return fail(7, "unexpected count output: \(trim(countOut))", allowEntries: allowCount)
    }

    // chmod before the swap so the mirror is never world-readable.
    try? fm.setAttributes([.posixPermissions: 0o600], ofItemAtPath: tmp.path)
    do {
        if fm.fileExists(atPath: mirrorURL.path) {
            _ = try fm.replaceItemAt(mirrorURL, withItemAt: tmp)
        } else {
            try fm.moveItem(at: tmp, to: mirrorURL)
        }
    } catch {
        return fail(8, "mirror replace failed: \(error.localizedDescription)", allowEntries: allowCount)
    }
    try? fm.setAttributes([.posixPermissions: 0o700], ofItemAtPath: stateDir.path)
    try? fm.setAttributes([.posixPermissions: 0o600], ofItemAtPath: mirrorURL.path)

    let now = Date()
    let meta: [String: Any] = [
        "at": iso(now),
        "rows": rows,
        "chats": chats,
        "filtered": filtered,
        "allow_entries": allowCount,
        "source": chatdb.path,
        "duration_ms": Int(now.timeIntervalSince(started) * 1000),
    ]
    writeJSON(meta, to: metaURL)
    writeRun(ok: true, exit: 0, error: nil, rows: rows, chats: chats,
             filtered: filtered, allowEntries: allowCount, started: started)
    out(jsonLine(meta))
    return 0
}

// --- --status ----------------------------------------------------------------
func status() -> Int32 {
    let fm = FileManager.default
    var problems: [String] = []
    var warnings: [String] = []

    let mirrorExists = fm.fileExists(atPath: mirrorURL.path)
    var rows = 0
    var chats = 0
    var age: Int? = nil
    if mirrorExists {
        let (rc, o) = sqlite(mirrorURL.path, "SELECT count(*) FROM message; SELECT count(*) FROM chat;", readonly: true)
        let lines = o.split(separator: "\n").map { trim(String($0)) }
        if rc == 0, lines.count >= 2, let r = Int(lines[0]), let c = Int(lines[1]) {
            rows = r
            chats = c
        } else {
            problems.append("mirror.db unreadable: \(trim(o))")
        }
        if let attrs = try? fm.attributesOfItem(atPath: mirrorURL.path),
           let mtime = attrs[.modificationDate] as? Date {
            let a = max(0, Int(Date().timeIntervalSince(mtime)))
            age = a
            if a > freshWithinSeconds {
                problems.append("mirror is stale: last snapshot \(a)s ago (threshold \(freshWithinSeconds)s)")
            }
        }
    } else {
        problems.append("no mirror at \(mirrorURL.path) — run --snapshot or kickstart the LaunchAgent")
    }

    let meta = readJSON(metaURL) ?? [:]
    let dataAsOf = meta["at"] as? String ?? ""

    let allow = loadAllow()
    if let e = allow.error { problems.append("allow.json is invalid: \(e)") }

    let (grant, _) = inspectGrant(open: false)
    if let e = grant.error { problems.append(e) }
    if grant.state == "stale" { warnings.append("bookmark is stale; re-grant with: \(regrantHint)") }

    let lastRun = readJSON(runURL)
    if let lr = lastRun, (lr["ok"] as? Bool) == false {
        let at = lr["at"] as? String ?? "?"
        let e = lr["error"] as? String ?? "unknown error"
        problems.append("last snapshot failed at \(at): \(e)")
    }

    let fresh = mirrorExists && age != nil && age! <= freshWithinSeconds
    let proceed = problems.isEmpty

    let allowObj: [String: Any] = [
        "path": allowURL.path,
        "present": allow.present,
        "entries": allow.entries.count,
        "error": allow.error.map { $0 as Any } ?? NSNull(),
    ]
    let approvalsObj = approvalsStatus(dir: defaultApprovalsDir(), now: Int(Date().timeIntervalSince1970))
    let obj: [String: Any] = [
        "healthy": proceed,
        "mirror": mirrorExists,
        "rows": rows,
        "chats": chats,
        "filtered": meta["filtered"] as? Bool ?? false,
        "data_as_of": dataAsOf,
        "age_seconds": age.map { $0 as Any } ?? NSNull(),
        "fresh": fresh,
        "fresh_within_seconds": freshWithinSeconds,
        "allow": allowObj,
        "approvals": approvalsObj,
        "bookmark": grant.present,
        "bookmark_stale": grant.stale,
        "grant": grant.state,
        "last_run": lastRun.map { $0 as Any } ?? NSNull(),
        "problems": problems,
        "warnings": warnings,
    ]
    out(jsonLine(obj))
    return proceed ? 0 : 1
}

let args = Array(CommandLine.arguments.dropFirst())
let mode = args.first ?? "--snapshot"
switch mode {
case "--choose": exit(choose())
case "--snapshot": exit(snapshot())
case "--status": exit(status())
case "--approver": exit(runApproverMode(Array(args.dropFirst())))
case "--approver-answer": exit(runApproverAnswerMode(Array(args.dropFirst())))
case "--approver-deny-all": exit(runApproverDenyAllMode(Array(args.dropFirst())))
case "--approver-pause": exit(runApproverPauseMode(Array(args.dropFirst()), paused: true))
case "--approver-resume": exit(runApproverPauseMode(Array(args.dropFirst()), paused: false))
case "--approver-selftest": exit(runApproverSelftest())
case "--help", "-h":
    out("""
    usage: Custodian [--choose | --snapshot | --status | --approver | ...]

      --choose    pick ~/Library/Messages in a folder panel (the one human step)
      --snapshot  copy chat.db into ~/.personai/state/chat/mirror.db (default)
      --status    print one JSON object: mirror freshness, rows, grant, last run,
                  approvals queue (exit 0 when healthy, 1 when there is a problem)
      --approver  watch ~/.personai/state/approvals and prompt the human for each
                  pending read request (Allow once / Always allow / Deny)
      --approver-answer <request.json> <decision> [--now <unix>]
                  headless: apply one decision to a request file atomically
      --approver-deny-all [--approvals-dir <dir>] [--now <unix>]
                  answer deny to every pending unexpired request
      --approver-pause | --approver-resume
                  stop / restart prompting (pending requests stay unanswered)
      --approver-selftest
                  run the headless approver contract checks in a temp dir

    Files: ~/.personai/state/chat/{mirror.db,mirror.json,run.json,allow.json}
           ~/.personai/state/approvals/<id>.<request|answer>.json
    """)
    exit(0)
default:
    err("usage: Custodian [--choose | --snapshot | --status | --approver | ...]")
    exit(64)
}
