# TCC findings: where grants attach, and how to read Messages without Full Disk Access

**Date:** 2026-12-31 · **Machine:** macOS 27.0.1 (26A434), arm64, user `dkat`
**Method:** three read-only agents probed the live system and the public record.
Everything below marked **Observed** was produced by a real command on this
machine; **Inferred** is reasoning from it. Scratch files live in
`/tmp/fda-probe/`; the repo was not modified.

## 1. Starting state

**Observed** — `/Library/Application Support/com.apple.TCC/TCC.db`:

```console
$ sqlite3 "/Library/Application Support/com.apple.TCC/TCC.db" \
  "select service,client,auth_value from access where client='com.apple.Terminal'"
kTCCServiceAccessibility|com.apple.Terminal|2
kTCCServiceDeveloperTool|com.apple.Terminal|0
kTCCServiceScreenCapture|com.apple.Terminal|0
kTCCServiceSystemPolicyAllFiles|com.apple.Terminal|2
```

- **Terminal holds Full Disk Access** (auth_value 2 = allowed). That is why
  `sqlite3 ~/Library/Messages/chat.db "select count(*) from message"` returns
  400835 from this shell, and why a `launchctl submit` child (parent =
  launchd, no attribution) gets `authorization denied`.
- No `kTCCServiceAppleEvents` rows exist in the system DB, and the per-user
  DB (`~/Library/Application Support/com.apple.TCC/TCC.db`) does not exist on
  this machine. Yet `Application('Messages').chats()` works from an FDA-free
  launchd child (~0.1 s, no prompt). **Open question** — where macOS 27
  records Automation decisions; see §6.

## 2. Where a TCC grant attaches — the mechanism that matters

**Observed** — tccd attribution logs for a probe binary that opens chat.db:

| Launch path | Attribution | chat.db open |
|---|---|---|
| `/path/Probe.app/Contents/MacOS/probe` as a shell child | `responsible=com.apple.Terminal` | succeeds (inherits Terminal FDA) |
| `open -a Probe.app` (Launch Services) | `accessing=com.dkat.probe`, **no responsible=Terminal** | `Operation not permitted` |
| LaunchAgent + `ProgramArguments` into the .app | `accessing=com.dkat.probe2`, ppid=1 | `Operation not permitted` |
| plain CLI spawned with `responsibility_spawnattrs_setdisclaim` | `accessing=/private/tmp/.../plainprobe` | denied; new TCC row keyed by path |

- **A .app bundle does NOT get its own identity by being a .app.** Only
  launchd/Launch Services launch paths (or an explicit disclaim) detach
  attribution from the terminal.
- `responsibility_spawnattrs_setdisclaim(posix_spawnattr_t*, int)` is exported
  (from `/usr/lib/system/libquarantine.dylib`, re-exported by libSystem; no
  public header or man page; Chromium, Electron, LLDB use it). Works from a
  plain CLI, but the TCC client becomes the binary *path*, which is a fragile
  identity. **Recipe:** use launchd, not disclaim.
- FDA denial is **silent**: `auth_reason=5` "Service Policy", no prompt, no
  row change beyond a denied row. Granting FDA is a human action in System
  Settings; nothing can request it programmatically.
- `BundleProgram` in a hand-bootstrapped LaunchAgent plist fails
  (`Bootstrap failed: 5: Input/output error`); `man 5 launchd.plist` restricts
  it to `SMAppService`. Use `ProgramArguments` pointing into the bundle.

### Signing is what makes a grant survive rebuilds

**Observed** — `codesign -d -r-`:

```
# self-signed cert (openssl → pkcs12 → security import → codesign -s "Probe Code Signing")
designated => identifier "com.dkat.probe2" and certificate leaf = H"1a8d8edd..."

# ad-hoc (-s -)
designated => cdhash H"0b7e52b5..."
```

Rebuilding changed the CDHash in both cases, but the certificate-based
designated requirement was **unchanged**, and tccd matched the rebuilt binary
to the same stored `csreq`. Ad-hoc signing therefore forces a new grant on
every build. Apple documents the same rule in TN3127.

### launchd unix socket recipe (verified)

```xml
<key>Sockets</key><dict><key>Listener</key><dict>
  <key>SockPathName</key><string>/path/state/mcp.sock</string>
  <key>SockType</key><string>stream</string>
  <key>SockPathMode</key><integer>384</integer> <!-- 0600 decimal -->
</dict></dict>
```

The job **must** call `launch_activate_socket("Listener", &fds, &cnt)`
(`<launch.h>`); fd 0 is not the socket. Observed working: `nc -U
/path/probe.sock` reached the job, socket mode was `srw-------`, and the job
was attributed to its own bundle identity.

## 3. The zero-FDA path for Messages: a user-selected folder grant

The only FDA-free way to read `chat.db` found on this platform is to be an
**App Sandboxed app that holds a powerbox folder grant** for
`~/Library/Messages`, obtained once through `NSOpenPanel` — the pattern
`mattt/iMCP` ships: *"you'll be prompted to select your ~/Library/Messages
folder through the standard file picker… macOS adds that folder to the app's
sandbox. NSOpenPanel is magic like that."* (also notes a grant on `chat.db`
alone does not cover the `-wal` file, and Attachments is a second grant).

### Resolved: the spike passed (Task 0, 2026-12-31, **Observed**)

`apps/custodian` — ad-hoc signed, App Sandboxed, `com.apple.security.files.user-selected.read-write`
plus a temp exception for `/.personai/state/chat/`, no network entitlement —
ran the whole path on macOS 27:

```console
# folder picked once through NSOpenPanel; bookmark stored in the container defaults
$ open "$PWD/apps/custodian/build/Custodian.app" --args --choose
{"mirror":false,"rows":0,"data_as_of":"","bookmark":true}

# snapshot run by launchd (no Terminal attribution, no FDA anywhere)
$ launchctl submit -l cust-spike -- .../Custodian.app/Contents/MacOS/custodian --snapshot
{"at":"2027-01-01T00:51:18Z","rows":400835,"source":"/Users/dkat/Library/Messages/chat.db"}

# a no-FDA launchd child reads the mirror …
$ sqlite3 ~/.personai/state/chat/mirror.db "select count(*) from message"   → 400835
# … while the same context is still denied chat.db
$ sqlite3 ~/Library/Messages/chat.db "select 1"   → authorization denied
```

So the powerbox folder grant is real on macOS 27 and the sandbox extension is
inherited by the `sqlite3` child. Two gotchas found:

1. **`NSHomeDirectory()` inside the sandbox is the container**
   (`~/Library/Containers/com.dkat.mcp-macos.custodian/Data`), so a naive write
   lands 680 MB of mirror inside the container. The custodian resolves the
   real home via `getpwuid(getuid())`; the home-relative temp exception applies
   to that real home and was granted.
2. `.backup` leaves `-wal`/`-shm` beside the target; the custodian runs
   `PRAGMA journal_mode=DELETE` and deletes them before the atomic rename, and
   chmods the mirror to `0600` in a `0700` directory (it is the whole store).

Mirror size: 679,944,192 B — a 1:1 copy of chat.db. Pruning by chat allowlist
(Task 2) is what makes it smaller than the source.

## 4. Everything else is closed

| Route to message history | Works without FDA? | Evidence |
|---|---|---|
| `sqlite3 chat.db` | No | `authorization denied` from launchd |
| Messages.app AppleScript/JXA **text** | No | `Message not understood.` / `Can't convert types.`; the sdef has `chat` (id, name, account, participants) and commands `send`/`login`/`logout` — **no `message` class** |
| Messages.app AppleScript/JXA **metadata** | **Yes** | launchd child: `{"chatCount":233}`, participant handles and contact names, 0.1 s, no prompt |
| Shortcuts "Find Messages" | No such action | Messages ships only a Focus-filter App Intent; no `Metadata.appintents`; `shortcuts list` has 3 unrelated entries |
| Spotlight / `mdfind` | No (and nothing with FDA) | no Messages mdimporter; `mdfind -onlyin ~/Library/Messages '*'` → 0 |
| IMDPersistence / IMCore XPC | No | `Connection interrupted`; needs Apple-private entitlements `com.apple.private.imcore.imdpersistence.database-access`, `com.apple.private.security.storage.Messages` |
| Side stores (KnowledgeC, Biome, DuetExpertCenter, usernoted, CallHistoryDB, MobileSMS container) | No | all denied without FDA; none contained message bodies anyway |
| Path tricks (`/System/Volumes/Data` prefix, symlink, hardlink) | No | denied; creating a hardlink itself needs FDA |
| Siri `INSearchForMessagesIntent` | No CLI | extension's Info.plist only; Siri is not scriptable |

**Verdict:** no sanctioned API returns message text without FDA. The choice is
between (a) terminal holds FDA, (b) a signed bundle holds FDA, (c) a sandboxed
bundle holds a per-folder grant on `~/Library/Messages`. Only (c) removes
FDA from the machine.

## 5. Prior art

- The norm is FDA in the terminal: `imessage-exporter` FAQ, `mac_messages_mcp`
  README, BlueBubbles' own FDA check, `steipete/macos-automator-mcp` ("the
  application that launches the MCP server … owns its macOS privacy
  permissions").
- `mattt/iMCP` is the only project found that ships a signed app bundle with
  its own TCC identity and uses the sandbox folder picker instead of FDA
  (app + CLI + XPC authenticate each other by audit token and code
  signature).
- No macOS MCP server ships a launchd daemon to own its grants. The
  documented hook for making that visible to the user is
  `AssociatedBundleIdentifiers` in the plist (TN3179) or `SMAppService`.

## 6. Open questions

1. Where does macOS 27 store AppleEvents/Automation decisions? No
   `kTCCServiceAppleEvents` rows were found, and Messages' JXA autocomplete
   works from an FDA-free launchd child. A daemon that automates Mail,
   Calendar, Contacts, Reminders and Messages may or may not produce prompts.
2. Does the sandbox folder grant on `~/Library/Messages` survive in practice
   (the folder picker may refuse a path inside `~/Library`; iMCP says it
   works)? — Task 0.
3. Does System Settings accept a self-signed .app bundle for FDA, if the
   fallback (b) is ever needed? Not tested; needs a human click.

## 7. Probe artifacts to clean up

- LaunchAgents `com.dkat.probe.agent`, `com.dkat.probe.sock` — already booted out.
- Denied TCC rows for `com.dkat.probe`, `com.dkat.probe2`,
  `com.dkat.sockprobe` and `/private/tmp/fda-probe/plainprobe` in the system
  DB (harmless; `tccutil reset` refused them with -10814 — remove in System
  Settings if desired).
- `/tmp/fda-probe/` (probe apps, keychain `probe.keychain-db`)
  — `security delete-keychain /tmp/fda-probe/probe.keychain-db` after use.
