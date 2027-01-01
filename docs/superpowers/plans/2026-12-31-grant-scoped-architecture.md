# Grant-Scoped Permissions Implementation Plan

> **For agentic workers:** execute task-by-task with checkboxes (`- [ ]`). Task 0
> is a human-in-the-loop spike that gates the rest; do not start Task 2 until
> its outcome is written down.

**Goal:** Run mcp-macos with Messages tools working while **no FDA grant exists
anywhere on the machine** and the terminal that launches the MCP holds **zero**
TCC grants.

**Architecture:** three processes, three responsibilities, each grant attached
to the smallest object that can hold it — a stdio proxy with no grants, a
launchd daemon whose bundle identity holds only Automation, and a sandboxed
custodian whose only file permission is a user-picked folder that it snapshots
into a mirror the daemon reads as a plain file.

```
MCP client (pi, Claude, …) ──stdio──▶ mcp-macos        terminal child, ZERO TCC grants
                                       │  unix socket (0600, peer-uid checked)
                                       ▼
                              mcp-macosd.app   LaunchAgent, own bundle id — Automation only
                                 ├── JXA → Mail / Calendar / Contacts / Reminders / Messages send
                                 └── reads ~/.personai/state/chat/mirror.db   (plain file, no TCC)
                                       ▲
                        mcp-macos-custodian.app  LaunchAgent, sandboxed, own bundle id
                                 └── powerbox folder grant on ~/Library/Messages
                                     → sqlite3 .backup → mirror.db (+ mirror.json)
```

**Tech Stack:** Rust (edition 2024, rmcp 3.x, personai-core) · Swift/ObjC for the
custodian's `NSOpenPanel` bookmark step · launchd LaunchAgents · codesign.

## Global Constraints

- `./init.sh` green at every commit (fmt, clippy `-D warnings`, tests, stdio smoke).
- No publishing (`cargo publish`, tags) without explicit approval.
- Every tool returns ONE bounded JSON object; API responses stay additive —
  new keys only, existing shapes and tests unchanged.
- All Apple scripting via `personai_core::macos` transports; user text only
  through `util::js_str` / shell single-quote escaping.
- Sends/writes keep going through `personai_core::safety::SoftGate`.
- Tests must pass on Linux against `MockTransport`; real-app tests are
  `#[cfg(target_os = "macos")]` and read-only.
- No telemetry, no outbound network from any new binary.
- New crate dependencies justify themselves; the custodian may be a separate
  app directory rather than a cargo dependency.

**Evidence base:** [`docs/research/2026-12-31-tcc-grant-scoping.md`](../research/2026-12-31-tcc-grant-scoping.md)
— read it before Task 0. The load-bearing facts: FDA attaches to the
responsible process (terminal today); launchd/Launch Services launch paths
give a bundle its own identity; a certificate-backed signature keeps that
identity across rebuilds; the only zero-FDA route to `chat.db` is an App
Sandboxed app with a user-selected folder grant.

---

### Task 0 — Spike: prove the folder grant (BLOCKING, needs one human click)

**Deliverable:** a recorded yes/no in the research doc, and the fallback
decision if no.

**Files:**
- Create `apps/custodian/main.swift` — `--choose` (NSOpenPanel on a
  directory, save a security-scoped bookmark in UserDefaults), `--snapshot`
  (resolve bookmark, `startAccessingSecurityScopedResource`, run
  `/usr/bin/sqlite3 <dir>/chat.db ".backup '<tmp>'"`, rename to
  `~/.personai/state/chat/mirror.db`, print counts).
- Create `apps/custodian/Info.plist` (`CFBundleIdentifier
  com.dkat.mcp-macos.custodian`, `LSUIElement`).
- Create `apps/custodian/custodian.entitlements`:
  `com.apple.security.app-sandbox = true`,
  `com.apple.security.files.user-selected.read-write = true`,
  `com.apple.security.temporary-exception.files.home-relative-path.read-write =
  /.personai/state/chat/`. No network entitlement.
- Create `apps/custodian/build.sh` — `swiftc` → bundle → `codesign --force
  --sign - --entitlements custodian.entitlements`.

Steps:
- [ ] Write the four files; run `build.sh`; confirm `codesign -dv` shows the
      sandbox entitlement.
- [ ] Run `open -a apps/custodian/Custodian.app --args --choose`; pick
      `~/Library/Messages` (Cmd+Shift+G) — **human step**.
- [x] Run `--snapshot` from launchd (`launchctl submit`) — not from the shell —
      and check `mirror.db` appears with a row count. (Observed: 400835 rows,
      mirror at `~/.personai/state/chat/mirror.db`, 0600.)
- [x] From a **no-FDA** launchd child, read `mirror.db` and count rows —
      proves the mirror is a plain file. (Observed: 400835; same context denied
      chat.db.)
- [ ] Probe whether the sandboxed app can also read `Attachments/` (needed only
      for `messages_attachments` content; metadata stays in the DB).
- [x] Record the outcome in `docs/research/2026-12-31-tcc-grant-scoping.md` §3
      (**passed**; two gotchas: sandboxed `NSHomeDirectory()` is the container,
      and `.backup` leaves `-wal`/`-shm`).
- [ ] If it fails: record the fallback — custodian runs unsandboxed and holds
      **FDA itself** (still removes FDA from the terminal; Task 1–3 unchanged),
      and drop Task 0's powerbox wording from Tasks 2 and 5.

### Task 1 — Messages mirror path indirection (no behaviour change by default)

**Deliverable:** `messages_*` reads a configurable SQLite path; default is
still `$HOME/Library/Messages/chat.db`.

**Files:**
- Create `src/messages_source.rs` — `MessagesSource { db_path: PathBuf,
  is_mirror: bool, data_as_of: Option<String> }`, `resolve(cli:
  Option<&str>, state_dir: &Path) -> Result<MessagesSource, String>`.
  Precedence: `--messages-chat-db` > `MCP_MACOS_CHAT_DB` > config key
  `messages.chat_db` in `state_dir/mcp-macos.json` > default.
  Mirror detection = path is under `state_dir`. `data_as_of` = file mtime
  RFC3339.
- Modify `src/messages.rs` — `read_expr`, `chats_expr`, `unread_expr`,
  `attachments_expr` take `db: &str`; the path enters the shell command
  single-quoted (`'` → `'\\''`) and the whole command still goes through
  `js_str`. `MessagesToolset` holds a `MessagesSource`; add
  `with_source`; keep `new` defaulting to live.
- Modify `src/messages_index.rs` — `sync_expr(after_rowid, batch, db)`.
- Modify `src/main.rs` — add `--messages-chat-db`; resolve and pass into the
  server.
- Modify `src/lib.rs` — thread the source through `ServerState`; append
  `"source": "live"|"mirror"` and (mirror only) `"data_as_of"` to
  `messages_read`, `messages_chats`, `messages_unread`,
  `messages_attachments` responses.
- Modify `src/policy.rs` or the config loader — accept `messages.chat_db`
  with the same unknown-key warnings the mail policy already emits.

Steps:
- [ ] Write failing tests in `tests/messages.rs`: a configured path appears in
      the generated script with spaces and an apostrophe escaped;
      `resolve` precedence (cli > env > config > default); mirror response
      carries `source:"mirror"` + `data_as_of`; live response does not.
- [ ] Implement `messages_source.rs`; make tests pass.
- [ ] Thread `db` through the four builders and `sync_expr`; existing
      `tests/messages*.rs` stay green.
- [ ] Run `./init.sh`; commit `feat: configurable Messages db path (mirror-ready)`.

### Task 2 — Custodian: folder grant → curated mirror

**Deliverable:** a launchd job keeps `~/.personai/state/chat/mirror.db` fresh
without FDA.

**Files:**
- `apps/custodian/main.swift` gains `--status` (JSON: mirror mtime, rows,
  bookmark present) and allowlist filtering: read
  `~/.personai/state/chat/allow.json` (array of chat identifiers); when
  non-empty, copy with `sqlite3 .backup` then `DELETE FROM message WHERE
  ROWID NOT IN (SELECT message_id FROM chat_message_join cmj JOIN chat c ON
  c.ROWID=cmj.chat_id WHERE c.chat_identifier IN (...))`, `VACUUM`, then
  atomic rename. Mirror metadata in `mirror.json` (`at`, `rows`, `chats`,
  `filtered`).
- `packaging/launchd/com.dkat.mcp-macos.custodian.plist` — `ProgramArguments`
  into `~/Applications/Custodian.app/Contents/MacOS/Custodian`,
  `StartInterval` 60, `WatchPaths` on `~/Library/Messages/chat.db-wal`,
  `AssociatedBundleIdentifiers`, socket-free.
- `src/messages_refresh.rs` + tool `messages_refresh` — `launchctl kickstart
  -k gui/$UID/com.dkat.mcp-macos.custodian`, poll mirror mtime up to 5 s,
  return `{ok, data_as_of, rows}`; when the job is absent return the exact
  install command in `fix` (never error silently).

Steps:
- [ ] Bookmark approach documented for the operator: after `--choose`, the
      bookmark lives in the app's defaults; `security delete-generic-password`
      or defaults delete revokes it.
- [ ] Add allowlist filter; test the SQL against a copy with a mock transport
      (Linux-testable pure-string builder test in `tests/messages_refresh.rs`).
- [ ] Add `messages_refresh`; assert response bounds and the absent-job
      `fix` path.
- [ ] Add the plist; `launchctl bootstrap gui/$UID`; confirm the mirror
      updates after sending a test message to yourself.
- [ ] `./init.sh`; commit `feat: custodian mirror + messages_refresh`.

### Task 3 — Daemon identity: `mcp-macosd` + stdio proxy

**Deliverable:** the process holding grants is a launchd job, not the terminal.

**Files:**
- `src/bin/mcp-macosd.rs` (or second `[[bin]]` in `Cargo.toml`) — serves the
  existing `MacosServer` over a unix socket at `state_dir/mcp-macos.sock`
  (created by launchd `Sockets`/`launch_activate_socket` when launched as a
  job, else bound directly); reject peers whose uid ≠ `getuid()`
  (`LOCAL_PEERCRED`).
- `src/bin/mcp-macos.rs` (= today's `main.rs`) — when config
  `transport: "socket"` or `--daemon` is passed and the socket exists,
  proxy stdio ↔ socket line-by-line; otherwise behave exactly as today.
  Missing socket → one-line actionable error naming
  `launchctl bootstrap`.
- `packaging/launchd/com.dkat.mcp-macosd.plist` — `ProgramArguments` into the
  signed bundle, `RunAtLoad`, `KeepAlive`, `Sockets` `SockPathMode` 384,
  `AssociatedBundleIdentifiers`.
- Modify `docs/architecture.md` — new decision record **10: unix-socket
  transport replaces stdio-only for the daemon**, with the 0600 + peer-uid
  reasoning; **11: grant-scoped identities**.

Steps:
- [ ] Test proxy framing with `MockTransport` on Linux (feed ndjson, assert
      byte-identical passthrough, error on closed socket).
- [ ] Test peer-uid rejection (spawn daemon on a `/tmp` socket owned by a
      different uid in a test double; assert refused).
- [ ] Wire `transport` into `mcp-macos.json` parsing with warnings.
- [ ] Build both bins, bootstrap the job, point pi's MCP entry at
      `mcp-macos --daemon`, confirm `tools/list` matches.
- [ ] `./init.sh`; commit `feat: launchd daemon + stdio proxy`.

### Task 4 — Packaging and signing

**Deliverable:** `packaging/install.sh` produces two signed bundles and their
LaunchAgents; `uninstall.sh` removes them.

**Files:** `packaging/sign.sh` (self-signed cert in the login keychain via
`openssl` → `pkcs12` → `security import` → `codesign -s "mcp-macos local
signing" --identifier <bundle-id>`; print `codesign -d -r-` and fail if the
designated requirement is a bare cdhash), `packaging/Info.plist` templates,
`packaging/install.sh`, `packaging/uninstall.sh`, `apps/custodian/build.sh`
reused.

Steps:
- [ ] `install.sh` copies to `~/Applications`, signs both bundles, writes both
      plists, `launchctl bootstrap`.
- [ ] `codesign -d -r-` on both bundles shows identifier + certificate leaf
      (survives rebuilds — the reason for a real cert, per TN3127).
- [ ] `uninstall.sh` boots out jobs, removes plists and bundles, leaves the
      keychain cert (documented).
- [ ] Document the one human step: `open -a `custodian --choose`, and — only
      in fallback mode — System Settings → Full Disk Access for the custodian.

### Task 5 — Docs, threat model, operator flow

**Files:** `SECURITY.md`, `docs/safety.md`, `docs/architecture.md`,
`README.md`, `feature_list.json`, `progress.md`.

- [ ] `docs/safety.md`: new "Grant model" section — which identity holds which
      grant, what revocation looks like for each, and the mirror path as the
      Messages data boundary.
- [ ] `SECURITY.md`: replace the "Known limitations" FDA bullet with the new
      model; state plainly that the mirror is a full copy of the messages the
      allowlist permits and lives at `state_dir/chat/mirror.db`.
- [ ] `README.md`: install section rewritten around `packaging/install.sh`.
- [ ] `feature_list.json`: add entries with evidence for mirror, custodian,
      daemon, proxy; `progress.md` prepend.

### Task 6 — Acceptance (human, end state proof)

- [ ] System Settings → Full Disk Access: **no** Terminal, **no** mcp-macos
      entry; only the custodian (fallback mode only) or none (powerbox mode).
- [ ] Terminal: `sqlite3 ~/Library/Messages/chat.db "select 1"` → fails
      (`authorization denied` / `unable to open`).
- [ ] MCP: `messages_read`, `messages_chats`, `messages_unread`,
      `messages_search`, `messages_refresh` all return data with
      `source:"mirror"` and a fresh `data_as_of`.
- [ ] `mail_send` still returns `requires_confirmation` + token, and a
      confirmed send works (Automation now on `mcp-macosd`).
- [ ] Kill the daemon: client gets one actionable error, no crash.
- [ ] `./init.sh` green on the final commit.


### Task 7 — Escalation gate: allow / ask / deny with a human-facing channel

**Goal:** reads are auto today and the SoftGate shows the payload *through the
agent*. Give the user a decision table for reads too, and a human-facing
surface that the agent's narration never touches.

**Tiers (per group, config-driven, `state_dir/mcp-macos.json`):**

| Tier | When | Behaviour |
|---|---|---|
| auto | inside the existing allow scope (mail folders, messages send allowlist, chat allowlist) | execute as today |
| ask | outside scope and not denied | the approver shows the exact call + bounded preview; Allow once / Always allow <scope> / Deny; timeout = deny |
| deny | in `deny_set` | refuse with a `fix` string; never prompt |

**Files:**
- `src/approvals.rs` — pure decision engine (`decide(scope, request) ->
  Auto | Ask{approval_id} | Deny`), persistent rules file
  `state_dir/approvals.json` (`{scope, verdict, created_at, expires?}`),
  single-use payload-bound approval tokens reusing `SoftGate` semantics.
- `src/approver.rs` — trait `Approver` with two impls: `FileApprover` (tests /
  headless) and `CustodianApprover` (unix socket to the Custodian app).
- `apps/custodian/` — gains the prompt: UNUserNotificationCenter category with
  action buttons, falling back to an NSPanel when notifications are denied;
  plus a pause toggle in the menu bar.
- `docs/safety.md` — the tier table + the honest limits below.

**Non-blocking rule:** the server must **not** hold `ServerState`'s mutex
across a human prompt. An escalated call returns
`{"status":"requires_approval","approval_id":…,"payload":…}` and the agent
re-invokes with `approval_id`; the answer comes from the approver.

**Honest limits (write these down, do not oversell):**
1. A per-call dialog is enforced by *our code*, not by macOS. A fork of the
   server ignores it. Only the folder grant and TCC rows are OS-enforced.
2. A dialog cannot be made unforgeable against the agent: any process can draw
   a look-alike, and with Accessibility granted the agent can click the real
   button. **Terminal currently holds `kTCCServiceAccessibility` (observed)** —
   revoke it alongside FDA.
3. The durable variant of "Always allow" is an allowlist edit; expose it as a
   file the user can read, grep and delete.
## Risk register

| Risk | Likelihood | Guard |
|---|---|---|
| Powerbox folder grant on `~/Library/Messages` refused on macOS 27 | unknown — Task 0 decides | fallback: custodian holds FDA alone; terminal still clean |
| AppleEvents decisions on macOS 27 behave unlike documented (no rows observed today) | medium | Task 3 step 5 exercises every daemon-owned tool before the terminal's grants are revoked |
| Sandbox blocks spawning `sqlite3` | low | Task 0 step 3; else link sqlite via `rusqlite` in the custodian only |
| Mirror staleness misread as live data | medium | every mirror response carries `source` + `data_as_of`; index responses already carry `data_as_of` |
| Signed-identity churn re-prompts after rebuild | high if ad-hoc | `sign.sh` refuses a cdhash-only requirement |
