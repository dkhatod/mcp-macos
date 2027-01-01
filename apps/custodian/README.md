# Custodian — the Messages mirror

`Custodian.app` holds **one** permission — a user-selected folder grant on
`~/Library/Messages` — and keeps `~/.personai/state/chat/mirror.db` fresh for
the MCP server. Nothing else on the machine needs Full Disk Access, and the
process that talks to your MCP client holds no grants at all. No network.

| | |
|---|---|
| Bundle id | `com.dkat.mcp-macos.custodian` (keep it: the grant is keyed to it) |
| Signing | ad-hoc (`codesign --sign -`); rebuilds change the cdhash but not the bundle id, so the grant survives |
| Entitlements | `app-sandbox`, `files.user-selected.read-write`, temp exceptions `/.personai/state/chat/` and `/.personai/state/approvals/` (home-relative) |
| Grant | security-scoped bookmark for `~/Library/Messages`, stored in the sandbox container defaults |
| Output | `~/.personai/state/chat/mirror.db` (0600, dir 0700), `mirror.json`, `run.json`; approver answers to `~/.personai/state/approvals/<id>.answer.json` |
| Modes | `--choose` (the one human step) · `--snapshot` (default) · `--status` · `--approver` (native read-approval prompts) |

## How the grant works

`--choose` opens an `NSOpenPanel` on `~/Library/Messages`. Because the app is
App Sandboxed, the macOS powerbox turns that pick into a folder access
extension, and the app saves a security-scoped bookmark in its container
defaults (`~/Library/Containers/com.dkat.mcp-macos.custodian/Data/Library/Preferences/com.dkat.mcp-macos.custodian.plist`,
key `messagesFolderBookmark`). Every `--snapshot` resolves the bookmark,
calls `startAccessingSecurityScopedResource()`, and runs
`/usr/bin/sqlite3 <messages>/chat.db ".backup <tmp>"` — so it works when
launched by launchd with no Full Disk Access anywhere.

Two gotchas that are already handled in `main.swift`:

- Inside the sandbox `NSHomeDirectory()` is the container; the real home is
  resolved with `getpwuid(getuid())` and the state dir is reached through the
  temp exception (do not replace this with `NSHomeDirectory()`).
- `.backup` leaves `-wal`/`-shm`; the snapshot runs `PRAGMA
  journal_mode=DELETE`, deletes them, chmods the temp file to 0600 and swaps
  it in atomically.

The grant is **not** a TCC permission: it never appears in System Settings →
Privacy & Security, and `tccutil` does not touch it. The bookmark *is* the
grant.

## Install and uninstall

```sh
apps/custodian/install.sh      # build -> ~/Applications/Custodian.app -> 2 plists -> bootstrap
apps/custodian/uninstall.sh    # bootout both jobs + remove plists + remove app
```

Both are idempotent and safe to re-run. `install.sh` renders
[`packaging/launchd/com.dkat.mcp-macos.custodian.plist`](../../packaging/launchd/com.dkat.mcp-macos.custodian.plist)
into `~/Library/LaunchAgents/` (the `@HOME@` token becomes your home
directory; launchd does not expand `~` in `ProgramArguments` or
`WatchPaths`), bootstraps it and the approver job (see **Approver** below),
waits for the first snapshot to land and prints `--status`.

`uninstall.sh` options:

| Flag | Effect |
|---|---|
| *(none)* | bootout both jobs (snapshot + approver), remove both plists and `~/Applications/Custodian.app`; keeps the grant, the mirror and `allow.json` |
| `--revoke` | also deletes `~/Library/Containers/com.dkat.mcp-macos.custodian` → **deletes the bookmark = revokes the folder grant** |
| `--purge` | also deletes `~/.personai/state/chat` (mirror, metadata, allowlist) |

## The one human step: grant, re-grant, revoke

```sh
open -a ~/Applications/Custodian.app --args --choose
```

Pick `~/Library/Messages` (Cmd+Shift+G lets you type the path) → **Grant**.
It prints one JSON line, e.g.
`{"bookmark":true,"chats":835,"folder":"/Users/you/Library/Messages","grant":"ok","ok":true}`
— `chats` proves `chat.db` was actually readable through the new grant.

- **Re-grant** (bookmark stale/revoked, or Messages folder moved): run the same
  `--choose` command again; it overwrites the bookmark.
- **Revoke**: `apps/custodian/uninstall.sh --revoke` (or, with the job booted
  out, `rm -rf ~/Library/Containers/com.dkat.mcp-macos.custodian`). The next
  `--snapshot` exits 4 and records why; the next install needs `--choose`.
- **Rebuild**: `install.sh` rebuilds and replaces the app. The container and
  bookmark persist because the bundle id is unchanged; no re-grant needed
  (verified: rebuild → `--snapshot` → exit 0, 400,835 rows).

`--status` reports the grant as `grant`:

| `grant` | Meaning |
|---|---|
| `ok` | bookmark resolves, sandbox access works, `chat.db` present |
| `stale` | works now, but the bookmark is stale — re-run `--choose` |
| `missing` | no bookmark in the container — run `--choose` |
| `unresolvable` | bookmark exists but does not resolve (container reset / revoked) |
| `revoked` | resolves but `startAccessingSecurityScopedResource()` returns false |
| `source_missing` | access works, but the granted folder has no `chat.db` (wrong folder picked) |

## Freshness — the LaunchAgent

`~/Library/LaunchAgents/com.dkat.mcp-macos.custodian.plist` runs
`~/Applications/Custodian.app/Contents/MacOS/custodian --snapshot` with
`ProgramArguments` (never `BundleProgram`, which is SMAppService-only and
fails under `launchctl bootstrap`) and `AssociatedBundleIdentifiers` so
System Settings → General → Login Items shows **Custodian**.

**Decision: WatchPaths *and* StartInterval, not either alone.**

- `WatchPaths` on `~/Library/Messages/chat.db-wal` and `chat.db`: Messages
  runs `chat.db` in WAL mode, so a new message lands in `chat.db-wal` within
  seconds and the mirror is refreshed right after it — the agent sees recent
  messages without waiting for a timer.
- `StartInterval` 300: a safety net. If a WatchPaths event is missed, or the
  WAL is absent after a reboot until Messages reopens, the mirror is still at
  most 5 minutes old.
- `ThrottleInterval` 10 (launchd's default, written out explicitly) plus the
  custodian's own single-flight `flock` on `custodian.lock`: a burst of WAL
  writes becomes at most one snapshot per 10 s, and overlapping runs are
  impossible (a second run prints `{"skipped": ...}` and exits 0).
- `RunAtLoad`: snapshot as soon as the job loads. `Nice` 5 + `LowPriorityIO`:
  the copy is ~680 MB, keep it out of the way.

Measured on this machine: full snapshot of 400,835 messages ≈ **1.3 s**
(680 MB); pruned snapshot (2 chats, 170,110 messages, with `VACUUM`) ≈
**6 s** (278 MB).

**Do not use `launchctl submit` for this.** A submitted job is treated as
KeepAlive: it respawns forever. The spike left seven such jobs behind and they
were snapshotting every ~2 s; if you ever used `launchctl submit -l cust-…`,
remove it with `launchctl bootout gui/$(id -u)/cust-…`. Use `install.sh` /
the plist only.

### Triggering a refresh from the Rust side

Two documented triggers; both end up in the same single-flight lock.

1. **Synchronous, preferred** — run the CLI; it returns when the mirror is
   already swapped, with the outcome on stdout and the exit code:

   ```sh
   ~/Applications/Custodian.app/Contents/MacOS/custodian --snapshot
   ```

   ~1.3 s for a full copy (~6 s pruned). If the LaunchAgent is mid-snapshot it
   returns in ~10 ms with `{"skipped": "another snapshot is already running"}`
   and exit 0 — the in-flight run refreshes the mirror, so poll the mtime.

2. **Asynchronous wake** — ask launchd to start the job:

   ```sh
   launchctl kickstart -k gui/$(id -u)/com.dkat.mcp-macos.custodian
   ```

   Cheap when the job has not run in the last 10 s, but note: **`launchctl
   kickstart` blocks until launchd spawns the job**, and launchd throttles
   spawns by `ThrottleInterval` (10 s) — so a kickstart issued within 10 s of
   a previous run can block for the remaining window (measured: 10.0 s), and
   the snapshot itself finishes ~1.3 s after launchctl returns. Use it
   detached (fire and forget) and poll `mirror.db`'s mtime, or just use
   trigger 1.

   Is the job installed? `launchctl print gui/$(id -u)/com.dkat.mcp-macos.custodian >/dev/null 2>&1`
   — if it fails, tell the user to run `apps/custodian/install.sh`.

## Honest status

```sh
~/Applications/Custodian.app/Contents/MacOS/custodian --status
```

One JSON object on stdout; exit **0** when `healthy`, **1** when
`problems` is non-empty:

```json
{"age_seconds":5,"allow":{"entries":0,"error":null,"path":"~/.personai/state/chat/allow.json","present":false},
 "bookmark":true,"bookmark_stale":false,"chats":835,"data_as_of":"2027-01-01T01:07:09Z","filtered":false,
 "fresh":true,"fresh_within_seconds":600,"grant":"ok","healthy":true,
 "last_run":{"at":"2027-01-01T01:07:09Z","duration_ms":1264,"error":null,"exit":0,"ok":true,"rows":400835},
 "mirror":true,"problems":[],"rows":400835,"warnings":[]}
```

- `fresh`: mirror mtime within `fresh_within_seconds` (600 = 2 ×
  `StartInterval`). `rows`/`chats` are counted live from `mirror.db`.
- `grant`: see the table above. `problems` carries the actionable sentence
  (including the exact `--choose` command) when it is not `ok`.
- `last_run` is `~/.personai/state/chat/run.json`, rewritten at the end of
  **every** snapshot attempt, success or failure. A failed run (missing
  bookmark, revoked grant, bad `allow.json`, sqlite error) records its exit
  code and message there and makes `healthy` false — launchd's stdout is not
  captured, so this file is the record. `mirror.json` keeps the last
  *successful* snapshot (`at`, `rows`, `chats`, `filtered`, `allow_entries`,
  `source`, `duration_ms`); the previous mirror is left untouched when a run
  fails.
- `--snapshot` exit codes: 2 choose cancelled, 3 bookmark save failed, 4 grant
  missing/unusable, 5 state dir/lock, 6 `.backup` failed (e.g. `authorization
  denied` after a revoke), 7 sqlite query/prune/count failed, 8 mirror swap
  failed, 9 invalid `allow.json`, 11 allowlist matched 0 chats, 12 choose
  verification failed, 64 usage.

Job-level view: `launchctl print gui/$(id -u)/com.dkat.mcp-macos.custodian |
grep -E 'state|last exit|runs'`.

## Optional chat scoping: `allow.json`

`~/.personai/state/chat/allow.json` is a JSON array of chat identifiers. Any
entry may be a `chat_identifier` (e.g. `"+15551234567"`,
`"chat123456789"`) or a chat `guid` (e.g. `"iMessage;-;+15551234567"`);
both columns are matched.

```json
["+15551234567", "SMS;-;+15557654321", "chat686978440342818719"]
```

| `allow.json` | Behaviour |
|---|---|
| absent, or `[]` | full 1:1 copy of `chat.db` |
| non-empty | mirror is pruned to messages in those chats, then `VACUUM`ed |
| invalid JSON / not an array of strings | snapshot **fails** (exit 9); a typo never silently widens the mirror |
| matches 0 chats | snapshot **fails** (exit 11); the mirror is left untouched |

Pruning keeps the messages of the listed chats plus their attachment/handle
rows (`chat_message_join`, `message`, `message_attachment_join`,
`attachment`, `chat`, `chat_handle_join`, `handle`). Because the copy
carries Messages' own triggers, which call SQL functions only Messages.app
registers (`no such function: after_delete_message_plugin`), the custodian
drops the triggers in the throwaway copy first. Verified: 835 chats / 400,835
messages / 680 MB → 2 chats / 170,110 messages / 278 MB, `integrity_check` ok.

**What the allowlist does and does not protect**

- It prunes the **copy** the agent can read (`mirror.db`), not the **grant**.
  The custodian still holds access to the whole `~/Library/Messages` folder and
  could copy everything; the live `chat.db` is untouched.
- The agent only ever sees the mirror (and the MCP responses carry
  `source`/`data_as_of`), so pruning the mirror is what shrinks its reachable
  data — but it is a data-minimisation control, not a permission boundary. The
  permission boundary is the one folder grant, revoked by `--revoke`.
- Attachment *files* in `~/Library/Messages/Attachments/` are not copied into
  the mirror at all; only database rows are.
- Changing `allow.json` takes effect on the next snapshot (the next
  WatchPaths/StartInterval run, or trigger the CLI).

## Approver — the native human-facing approver

The read-escalation gate (`docs/safety.md`, "Read escalation gate") publishes a
request file when an agent asks for a read outside the allowlist and **does not
execute**. Custodian is the native approver for that request: while it runs, a
new `<state-dir>/approvals/<id>.request.json` puts a foreground prompt on
screen, and only a human click writes `<id>.answer.json`. Nothing is written
when the human does nothing, and the agent's narration is never an input.

### How the prompt appears (and why not a notification)

**Decision: a foreground `NSAlert` panel, not a
`UNUserNotificationCenter` banner.**

- An alert works from a launchd `LSUIElement` agent with **no notification
  permission**: no authorization prompt, no silent drop when Notifications are
  off or a Focus mode is on. A security decision should not depend on a
  notification setting.
- The required content — tool, exact scope, exact args, bounded preview, id,
  expiry — is longer than a banner and must be shown verbatim. A banner cannot
  display it, and acting on a banner needs a registered category + delegate
  that still cannot show the full payload.
- `NSAlert.runModal()` puts three explicit labelled buttons in the same surface
  as the evidence, and closing the window is unambiguously "no answer". A
  banner can be missed or dismissed accidentally and then silently time out;
  the modal panel blocks until the human chooses or the request expires.

It is a plain AppKit window owned by Custodian.app — the agent can write files
in the approvals directory, but it cannot draw into or answer this panel.

The panel shows (monospaced, read-only, selectable plain text — never markup):

```
tool:    messages_read
scope:   messages:read:Mom
id:      <32 hex>
expires: in 287s (unix <expires_at_unix>)

args:
{"chat":"Mom","limit":20,"offset":null}

preview:
messages_read scope=messages:read:Mom args={"chat":"Mom","limit":20}
```

Rendering is bounded by trusted code before display: `preview` to 400 chars and
`args` to 1200 chars, each with an explicit `…[+N chars truncated]` notice; the
strings are rendered as plain `NSTextView` text, so a chat name like
`<b>Mom & Dad</b>` is shown literally, never interpreted.

**Buttons:** `Deny` (first added = default, so a stray Return never approves),
`Allow once`, `Always allow`. A click maps to the request id shown in the panel
and is written atomically (private `.tmp` in the same directory, `0600`,
`rename(2)`) as `{"answered_at_unix":N,"decision":"allow_once"}` (or
`always_allow`, `deny`) to `<id>.answer.json`. The server reads the verdict on
the agent's re-invocation: `allow_once` executes once, `always_allow` appends
the exact scope to `read-allowlist.txt` and executes, `deny` refuses.
Custodian itself never edits `read-allowlist.txt`; that stays server-side.

### Queue, expiry, closing the panel

- **One prompt at a time**, pending requests ordered by
  `(created_at_unix, id)`; the next request prompts after the current one is
  answered or dropped.
- **Expired is dropped**: a request with `now >= expires_at_unix` is never
  prompted and never answered. A request that expires while its panel is open
  is aborted by a timer; a click after expiry writes nothing.
- **Closing the window** (or Escape/Cmd-W) writes **no** answer file and the
  request is not re-prompted during this approver run — it stays unanswered
  (the server returns `approval_pending` until expiry; answer it any time with
  `mcp-macos --state-dir ~/.personai/state --answer <id> <decision>`).
- **Nothing is written when the human does nothing.** Clicking is the only
  cause of an answer file in the UI path.
- If the answer file cannot be written (sandbox/entitlement problem), Custodian
  shows an explicit error panel instead of pretending success: the server sees
  no answer and never allows the call.

### Answering, pausing, denying everything

| Intent | How |
|---|---|
| Answer one request | click **Allow once** / **Always allow** / **Deny** in the panel |
| Pause prompting (still running) | `~/Applications/Custodian.app/Contents/MacOS/custodian --approver-pause` — writes `~/.personai/state/chat/approver.paused`; pending requests stay unanswered until expiry |
| Resume prompting | `… --approver-resume` |
| Deny every pending request now | `… --approver-deny-all` (writes `deny` for each unexpired unanswered request; skips expired) |
| Stop the approver entirely (hard pause) | `launchctl bootout gui/$(id -u)/com.dkat.mcp-macos.custodian.approver` (re-enable with `install.sh`) |
| Permanent deny for a scope | add a `!messages:read:Secret` line to `~/.personai/state/read-allowlist.txt` (server policy: deny always wins, no prompt) |
| Answer from a terminal | `mcp-macos --state-dir ~/.personai/state --answer <id> allow_once\|always_allow\|deny` |

**What happens when Custodian is not running:** nobody answers. If the server
can still publish the request file the agent gets
`{"status":"approval_pending"}` until the id expires; if the approvals
directory is not writable it gets
`{"status":"denied","verdict":"denied_no_approver"}`. In both cases the read
**never executes** — there is no auto-allow fallback. If you want the gate
readable by agents with no approver, set `read_gate: "auto"` in
`mcp-macos.json` explicitly.

### Launching it

`install.sh` installed and bootstrapped **two** jobs:

| Job | Plist | Runs |
|---|---|---|
| `com.dkat.mcp-macos.custodian` | `packaging/launchd/com.dkat.mcp-macos.custodian.plist` | `custodian --snapshot` on WatchPaths + every 300 s |
| `com.dkat.mcp-macos.custodian.approver` | `apps/custodian/com.dkat.mcp-macos.custodian.approver.plist` | `custodian --approver` (KeepAlive, watches `~/.personai/state/approvals/`) |

Both point into the signed app bundle; the approver job runs in the Aqua
session (`LimitLoadToSessionType Aqua`) so it can show its window. It polls
the approvals directory every 0.5 s (cheap, and survives the directory not
existing yet). Manual run:
`~/Applications/Custodian.app/Contents/MacOS/custodian --approver`
(`--approvals-dir <dir>` for a non-default state dir). stderr goes to
`~/.personai/state/chat/approver.err.log`; prompt/answer/drop/dismiss events
are logged as one JSON line each on stdout (`prompting`, `answered`, `dropped`,
`dismissed`). The default state dir is `~/.personai/state`; if the
server is started with a different `--state-dir`, launch the approver manually
with `--approvals-dir <that state dir>/approvals`.

### Sandbox, signature and grant consequences

- `custodian.entitlements` gains one home-relative temp exception:
  `/.personai/state/approvals/` (read-write). It needs read for
  `<id>.request.json` and write for `<id>.answer.json`; it still does **not**
  get the Messages grant for this mode and never writes the allowlist or the
  audit file.
- The rebuild changes the ad-hoc cdhash (new designated requirement), **not**
  the bundle id. The powerbox bookmark lives in the sandbox container keyed to
  the bundle id, so the folder grant survives: verified with `--status` after
  rebuilding and after `install.sh` (`grant: "ok"`). If a future change ever
  makes `--status` report `grant` other than `ok`/`stale`, re-grant with this
  one-line command (verbatim):
  ```sh
  open -a ~/Applications/Custodian.app --args --choose
  ```
- `--status` now also reports the approver queue:
  `"approvals":{"path":…,"present":…,"readable":…,"pending":N,"expired":N,"answered":N,"invalid":N,"paused":…}`.

### Verifying the approver

```sh
# 1. Headless contract checks (no UI, no click): parse, bounds, ordering,
#    expiry drop, atomic answer write, deny-all. Builds first.
apps/custodian/selftest-approver.sh

# 2. Apply a decision to one synthetic request file (headless)
APV=~/.personai/state/approvals; mkdir -p "$APV"
ID=0123456789abcdef0123456789abcdef
cat > "$APV/$ID.request.json" <<'EOF'
{"id":"0123456789abcdef0123456789abcdef","tool":"messages_read","args":{"chat":"Mom","limit":20,"offset":null},"scope":"messages:read:Mom","preview":"messages_read scope=messages:read:Mom","created_at_unix":1000,"expires_at_unix":9999999999}
EOF
~/Applications/Custodian.app/Contents/MacOS/custodian --approver-answer "$APV/$ID.request.json" allow_once
cat "$APV/$ID.answer.json"     # {"answered_at_unix":…,"decision":"allow_once"}
rm -f "$APV/$ID.request.json" "$APV/$ID.answer.json"

# 3. Live prompt (one human click): create/inspect a pending request, watch the
#    panel appear with tool/scope/args/preview and three buttons, click one,
#    then confirm the answer file landed and no temp file remains.
ls -la "$APV"
~/Applications/Custodian.app/Contents/MacOS/custodian --status | grep -o '"approvals":{[^}]*}'

# 4. Real end-to-end through the gate: set read_gate.messages = "ask" in
#    ~/.personai/state/mcp-macos.json, call an out-of-allowlist Messages read,
#    click in the panel, re-invoke with the approval_id, and check
#    ~/.personai/state/read-audit.jsonl for allowed_once / always_allowed /
#    denied.
mcp-macos --state-dir ~/.personai/state --pending
```

## What to verify

```sh
# 1. job loaded and healthy
launchctl print gui/$(id -u)/com.dkat.mcp-macos.custodian | grep -E 'state|last exit'
~/Applications/Custodian.app/Contents/MacOS/custodian --status; echo "exit=$?"

# 2. mirror exists, correct mode, readable without FDA
ls -la ~/.personai/state/chat/mirror.db            # -rw------- 
sqlite3 -readonly ~/.personai/state/chat/mirror.db "select count(*) from message"

# 3. snapshot through the LaunchAgent, on demand
launchctl kickstart -k gui/$(id -u)/com.dkat.mcp-macos.custodian
cat ~/.personai/state/chat/run.json    # ok:true, fresh "at"

# 4. grant really is one folder: no TCC entry needed
codesign -d --entitlements - ~/Applications/Custodian.app   # the three entitlements only
```

If `--status` is unhealthy, `problems` names the fix (almost always
`open -a ~/Applications/Custodian.app --args --choose`).

## Files

| Path | Role |
|---|---|
| `apps/custodian/main.swift` | `--choose` / `--snapshot` / `--status` |
| `apps/custodian/Approver.swift` | approver contract: parse/validate/bounds/expiry/ordering, atomic answer write, NSAlert prompt, headless modes, selftest |
| `apps/custodian/Info.plist`, `custodian.entitlements` | bundle id, `LSUIElement`, sandbox + chat/approvals temp exceptions |
| `apps/custodian/build.sh` | `swiftc` (main + Approver) → bundle → ad-hoc `codesign` |
| `apps/custodian/selftest-approver.sh` | headless approver contract verification |
| `apps/custodian/com.dkat.mcp-macos.custodian.approver.plist` | approver LaunchAgent template (`@HOME@` rendered by `install.sh`) |
| `apps/custodian/install.sh`, `uninstall.sh` | install/update, remove/revoke/purge |
| `packaging/launchd/com.dkat.mcp-macos.custodian.plist` | LaunchAgent template (`@HOME@` rendered by `install.sh`) |
| `~/.personai/state/chat/` | `mirror.db`, `mirror.json`, `run.json`, `allow.json`, `custodian.lock`, `approver.paused` |
| `~/.personai/state/approvals/` | gate request files (`<id>.request.json`) and Custodian's answers (`<id>.answer.json`) |
