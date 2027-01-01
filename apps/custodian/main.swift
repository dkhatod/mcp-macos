// mcp-macos custodian — spike (Task 0 of the grant-scoped plan).
// Holds a user-selected folder grant on ~/Library/Messages (powerbox) and
// snapshots chat.db into ~/.personai/state/chat/mirror.db. No network.
import Foundation
import AppKit

// Inside the App Sandbox NSHomeDirectory() is the container; the temp
// exception /.personai/state/chat/ is relative to the REAL home directory.
func realHome() -> String {
    if let pw = getpwuid(getuid()), let dir = pw.pointee.pw_dir { return String(cString: dir) }
    return NSHomeDirectory()
}
let home = URL(fileURLWithPath: realHome())
let stateDir = home.appendingPathComponent(".personai/state/chat", isDirectory: true)
let mirrorURL = stateDir.appendingPathComponent("mirror.db")
let metaURL = stateDir.appendingPathComponent("mirror.json")
let bookmarkKey = "messagesFolderBookmark"

func err(_ s: String) { FileHandle.standardError.write((s + "\n").data(using: .utf8)!) }
func out(_ s: String) { print(s) }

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
        let data = try url.bookmarkData(
            options: [.withSecurityScope], includingResourceValuesForKeys: nil, relativeTo: nil)
        UserDefaults.standard.set(data, forKey: bookmarkKey)
        out("bookmark saved for \(url.path)")
        return 0
    } catch {
        err("bookmark failed: \(error)")
        return 3
    }
}

func scopedFolder() -> URL? {
    guard let data = UserDefaults.standard.data(forKey: bookmarkKey) else {
        err("no bookmark — run: open -a Custodian.app --args --choose")
        return nil
    }
    var stale = false
    guard let url = try? URL(resolvingBookmarkData: data, options: [.withSecurityScope],
                             relativeTo: nil, bookmarkDataIsStale: &stale) else {
        err("bookmark does not resolve")
        return nil
    }
    if stale { err("warning: bookmark is stale; re-run --choose") }
    guard url.startAccessingSecurityScopedResource() else {
        err("startAccessingSecurityScopedResource returned false")
        return nil
    }
    return url
}

func snapshot() -> Int32 {
    guard let folder = scopedFolder() else { return 4 }
    defer { folder.stopAccessingSecurityScopedResource() }
    let chatdb = folder.appendingPathComponent("chat.db")
    do { try FileManager.default.createDirectory(at: stateDir, withIntermediateDirectories: true) }
    catch { err("cannot create state dir: \(error)"); return 5 }
    let tmp = stateDir.appendingPathComponent("mirror.db.tmp")
    try? FileManager.default.removeItem(at: tmp)

    let (rc, log) = run("/usr/bin/sqlite3", [chatdb.path, ".backup '\(tmp.path)'"])
    if rc != 0 { err("sqlite3 backup failed rc=\(rc): \(log)"); return 6 }

    // Flatten WAL into the snapshot so the mirror is a single self-contained file.
    _ = run("/usr/bin/sqlite3", [tmp.path, "PRAGMA journal_mode=DELETE;"])
    for suffix in ["-wal", "-shm"] { try? FileManager.default.removeItem(at: URL(fileURLWithPath: tmp.path + suffix)) }

    let (rcCount, countOut) = run("/usr/bin/sqlite3", [tmp.path, "select count(*) from message;"])
    if rcCount != 0 { err("count failed rc=\(rcCount): \(countOut)"); return 7 }
    let rows = Int(countOut.trimmingCharacters(in: .whitespacesAndNewlines)) ?? -1

    do {
        if FileManager.default.fileExists(atPath: mirrorURL.path) {
            _ = try FileManager.default.replaceItemAt(mirrorURL, withItemAt: tmp)
        } else {
            try FileManager.default.moveItem(at: tmp, to: mirrorURL)
        }
    } catch { err("rename failed: \(error)"); return 8 }

    // The mirror is the whole message store: owner-only, like chat.db itself.
    try? FileManager.default.setAttributes([.posixPermissions: 0o700], ofItemAtPath: stateDir.path)
    try? FileManager.default.setAttributes([.posixPermissions: 0o600], ofItemAtPath: mirrorURL.path)

    let iso = ISO8601DateFormatter().string(from: Date())
    let meta = "{\"at\":\"\(iso)\",\"rows\":\(rows),\"source\":\"\(chatdb.path)\"}"
    try? meta.write(to: metaURL, atomically: true, encoding: .utf8)
    out(meta)
    return 0
}

func status() -> Int32 {
    let fm = FileManager.default
    let exists = fm.fileExists(atPath: mirrorURL.path)
    let rows = exists ? run("/usr/bin/sqlite3", [mirrorURL.path, "select count(*) from message;"]).1
                      .trimmingCharacters(in: .whitespacesAndNewlines) : "0"
    let mtime = exists ? (try? fm.attributesOfItem(atPath: mirrorURL.path)[.modificationDate] as? Date)
                      .flatMap { $0 } : nil
    let bookmark = UserDefaults.standard.data(forKey: bookmarkKey) != nil
    let iso = mtime.map { ISO8601DateFormatter().string(from: $0) } ?? ""
    out("{\"mirror\":\(exists),\"rows\":\(rows),\"data_as_of\":\"\(iso)\",\"bookmark\":\(bookmark)}")
    return 0
}

let args = Array(CommandLine.arguments.dropFirst())
let mode = args.first ?? "--snapshot"
switch mode {
case "--choose":   exit(choose())
case "--snapshot": exit(snapshot())
case "--status":   exit(status())
default:
    err("usage: Custodian [--choose | --snapshot | --status]")
    exit(64)
}
