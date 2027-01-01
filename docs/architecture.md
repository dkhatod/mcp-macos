# Architecture

How mcp-macos works: components, request lifecycle, the transport layer,
the safety model, and the decisions that got us here. For API-level detail
see [tools.md](tools.md); for contribution mechanics see
[development.md](development.md).

## 1. Design principles

1. **Context discipline.** The bottleneck for local-model agents is context,
   not MCP overhead. Every tool returns one bounded JSON object: metadata
   first, page default 20 / hard max 100, `total` + `offset` for paging.
   Search results never contain bodies; `mail_read` fetches one message.
2. **Safety is code, not prompts.** Sends, calendar writes and reminder
   writes physically cannot execute without a single-use confirmation token
   minted by the server and **bound to the exact payload the user was
   shown** (`personai-core::safety`). Agent instructions can't bypass this.
3. **Boring, testable units.** Each Apple app is one self-contained
   toolset module behind a transport trait. Tests run on Linux against a
   mock transport; real-app tests are read-only and skip when the host
   lacks grants.
4. **No telemetry, no network.** The server makes zero outbound calls.

## 2. Component map

```
 MCP client (OMP, Claude, …)
        │  JSON-RPC over stdio (ndjson codec)
        ▼
 MacosServer ── rmcp 3.x ── #[tool] methods (thin)
   │  │
   │  └── ServerHandler impl — call_tool/get_tool generated;
   │       list_tools hand-written (hides disabled groups)
   ▼
 tokio::sync::Mutex<ServerState>
   ├── MailToolset         src/mail.rs          JXA + Mail.app
   ├── MessagesToolset     src/messages.rs      sqlite3 (chat.db) + JXA send
   ├── CalendarToolset     src/calendar.rs      JXA + Calendar.app
   ├── ContactsToolset     src/contacts.rs      JXA + Contacts.app
   ├── RemindersToolset    src/reminders.rs     JXA + Reminders.app
   ├── NotificationsToolset src/notifications.rs StandardAdditions
   ├── ClipboardToolset    src/clipboard.rs     pbcopy/pbpaste subprocesses
   └── SoftGate (per gated group)               personai-core::safety
        │
        ▼
 personai_core::macos
   ├── JxaTransport      osascript -l JavaScript + JSON envelope
   ├── RealTransport     osascript (AppleScript, scalar results only)
   └── MockTransport     canned envelopes for tests (runs on Linux)
```

Responsibilities are strict:

| Layer | Owns | Never does |
|---|---|---|
| `MacosServer` | routing, locking, group enable/disable, annotations | app logic |
| Toolsets | scripts, pagination, gate checks, response shaping | process spawning |
| Transports | subprocess, timeout, stderr classification | know about tools |
| core::safety | token lifecycle (single-use, 5-min TTL) | execute actions |

## 3. Anatomy of a request

`mail_search {"query": "acme", "since": "2026-08-01T00:00:00Z"}`:

1. **Route** — rmcp deserializes arguments into `MailSearchParams`
   (schema generated from the struct), dispatches to the method.
2. **Guard** — `self.enabled.mail`? Disabled groups return
   `{"error": "tool group 'mail' is disabled…"}` without touching apps.
3. **Lock** — `ServerState` mutex (async; held across subprocess awaits).
4. **Build** — `search_expr()` renders a JXA program with all user text
   passed through `util::js_str` (JS string escaping). No string enters a
   script any other way.
5. **Execute** — `run_jxa_json` wraps the expression in an envelope:

   ```js
   (() => {
   try {
     const value = (<expression>);
     return JSON.stringify({ok: true, value: value});
   } catch (e) {
     const num = typeof e.errorNumber === 'number' ? e.errorNumber : -1;
     return JSON.stringify({ok: false, error: {number: num, desc: String(e.message || e)}});
   }
   })()
   ```

   and spawns `osascript -l JavaScript -e <program>` with a 30 s timeout.
6. **Filter & paginate** — the script fetches four bulk arrays (id /
   subject / sender / receivedDate of the newest ≤1000 inbox messages),
   filters in JS, returns `{total, results[page]}`; snippets are fetched
   only for the returned page (≤100 items).
7. **Shape** — the toolset re-checks the contract Rust-side (strips any
   `body` key, truncates to limit) and emits `{total, offset, limit,
   results}`.
8. **Respond** — errors become `{"error": …}` payloads (plus `"fix"`
   guidance when the failure is a TCC denial) so agents always receive
   parseable output.

## 4. The transport layer

### Why JXA and not AppleScript

The original design wrapped AppleScript expressions in a Python-JSON
envelope. Two fatal properties surfaced during live validation:

- AppleScript text coercion flattens lists/records — structured data never
  survived the boundary (only scalars ever did).
- Every dynamic value needed shell-quoting through `do shell script`,
  which broke on real content.

JXA (`osascript -l JavaScript`) has native objects, native
`JSON.stringify`, native ISO dates, and needs no external helpers. The
envelope contract (`{"ok":…}` → parsed `value` or mapped `AppleError`)
is unchanged between transports, so mocks and production stay identical.

AppleScript remains available in core for scalar-only scripts; mcp-macos
uses JXA exclusively.

### Hard-won integration rules

These cost real debugging time against live data (22k-message inbox, 25
calendars) — do not rediscover them:

- **Bulk gets beat specifiers.** `box.messages.subject()` is one Apple
  Event. A `whose(...)` specifier re-evaluates its whole query on *every*
  element access — paging through one times out.
- **whose() results cannot take bulk gets** (`Invalid key form`, `-10002`;
  `Can't get object`, `-1728`). Use `.length` or indexed items only.
- **Dictionary names differ from AppleScript's**: Mail exposes
  `dateReceived`/`content`, not `received date`/`plain text content`.
  Discover with `Object.keys(x.properties())`.
- **Timeouts are the symptom**, not the diagnosis — a hang means an O(n²)
  specifier pattern or a network-backed property (Gmail body fetch).

### Error taxonomy

`personai_core::macos::AppleError`: `AppNotRunning`, `PermissionDenied`,
`Timeout`, `Parse`, `AppleEvent{number, desc}`, `Transport`. Stderr
classification maps `-600`/`not running` and `-1743`/`not allowed`;
through the JSON envelope, AppleEvent `-1743` is recognized as a TCC
denial too (`is_tcc_denial`). Denials carry actionable `fix` guidance
(System Settings path) all the way to the agent.

### Daemon transport (opt-in, `mcp-macosd` + `mcp-macos --daemon`)

Today's default is stdio and stays stdio. But a stdio server is a child of the
MCP client's terminal, so every TCC grant it uses is granted to the *terminal*
and inherited by every shell command and every other CLI agent. The opt-in
daemon path removes that:

```
 MCP client (pi, Claude, …)
   │ stdio
   ▼
 mcp-macos --daemon          terminal child, does no AppleScript: ZERO TCC grants
   │ unix socket  <state_dir>/mcp-macos.sock  (dir 0700, socket 0600, peer uid checked)
   ▼
 mcp-macosd                  LaunchAgent, ProgramArguments into signed mcp-macosd.app
   └── own TCC identity (com.dkat.mcp-macosd): Automation to Mail / Calendar / Messages
```

- **Socket, not HTTP.** The socket is `<state_dir>/mcp-macos.sock`; the state
  dir is tightened to `0700` and the socket to `0600`. Every accepted peer's
  effective uid must equal the daemon's own (`SO_PEERCRED` on Linux,
  `LOCAL_PEERCRED` on macOS, both via `UnixStream::peer_cred`); a foreign peer
  is dropped before a byte of MCP traffic is read. There is no TCP listener,
  no port, and no auth token to invent.
- **launchd owns the listener when started as a job.** The LaunchAgent has a
  `Sockets` dictionary (`SockPathName`, `SockType` stream, `SockPathMode`
  384 = 0600) and the daemon picks the fd up with
  `launch_activate_socket("Listener", …)` — the fd is not 0. Run directly
  (tests, manual runs) the daemon binds the path itself with the same
  permissions checks.
- **The proxy is a byte pipe.** `mcp-macos --daemon` (or
  `MCP_MACOS_TRANSPORT=socket`) connects, then copies stdin → socket and
  socket → stdout. Framing is untouched: ndjson JSON-RPC arrives at the daemon
  byte-identical. When the client closes stdin the proxy shuts the socket
  write half and waits for in-flight responses; when the daemon drops the
  connection first the proxy exits non-zero with an actionable message instead
  of hanging. With no socket at all it fails immediately with one sentence
  naming `packaging/install-daemon.sh` and the `launchctl bootstrap` command.
- **Default path unchanged.** `mcp-macos` with no `--daemon` and no
  `MCP_MACOS_TRANSPORT` serves in-process over stdio exactly as before.
- **Sessions.** Each accepted connection is one rmcp session; clones of
  `MacosServer` share the same inner state and per-group gates, so multiple
  clients can coexist without a second copy of the token stores.

## 5. Safety model

Soft-gated tools: `mail_send`, `mail_forward`, `mail_reply`,
`messages_send`, `calendar_create`, `calendar_update`, `calendar_delete`,
`reminders_create`, `reminders_complete`.

```
 agent                    server                        disk
   │  mail_send{to,…}       │                             │
   ├───────────────────────►│ gate.check("mail.send")     │
   │                        │── mint token, persist ─────►│ tokens.mail.json
   │◄─ {status:"requires_…",│   (atomic tmp+rename)       │
   │    payload, token}     │                             │
   │  (user approves)       │                             │
   ├─ …with token ─────────►│ verify action+payload+TTL   │
   │    AND same payload    │   +unused                   │
   │                        │── consume, persist ────────►│
   │◄─ {status:"sent"}      │── run send script           │
```

- Tokens are 32 hex characters (128 bits), single-use, 5-minute TTL;
  replaying a consumed token re-enters confirmation rather than resending.
- A token is bound to ONE action and ONE payload. Re-invoking with a valid
  token but a changed payload returns an error and executes nothing; the
  token stays unconsumed, so the approved payload can still run.
- Each gated group owns its store file (`tokens.<group>.json`) under the
  state dir — single-use holds per action-name scope without sharing state.
- Hard-gate (irreversible actions) exists in core (`personai-core confirm
  <action> --secret …`) but no v1 tool uses it.
- `ToolAnnotations` (read_only/destructive hints) are advisory metadata for
  clients; the gates above are the enforcement.

## 5b. The index layer (0.1.8)

`mail_sync` + `mail_search(source:"index")` add a local corpus cache over
one SQLite file (`state_dir/index.db`). Responsibilities are split:

- `personai-core::index` (generic engine): migrations via `PRAGMA
  user_version`, per-scope watermarks (`sync_state`), transactional
  upsert / partition-replace, raw JSON-typed queries. Knows nothing about
  mail; Messages/Calendar can reuse it unchanged.
- `src/mail_index.rs` (surface): the mail schema (`mail_messages` +
  FTS5 external-content mirror kept consistent by triggers,
  `mail_bodies` body cache), fingerprint hashing to detect Apple-id reuse,
  and the per-folder sync scripts. One osascript run per folder keeps every
  commit independent — an interrupted sweep resumes with no partial state.

Index-mode search executes filters/grouping as SQL: no Apple Events, no
25 s budget; responses carry `data_as_of` (the watermark) instead of
pretending freshness.

The Messages surface reuses the same engine and file. Because SQLite's
`PRAGMA user_version` is per-FILE, every opener passes ONE composed list —
`index_schema::INDEX_MIGRATIONS` (mail v1 + messages v2); a build knowing
fewer migrations than the file's stamp is rejected, never misread.

Two hard-won encoding rules live in every chat.db/sqlite mapper:
1. `doShellScript` returns CR-delimited text — mappers split on
   `\r\n|\r|\n`, never bare `\n` (splitting wrong once made every live
   read silently empty).
2. Rows are emitted as sqlite `json_object()` per line, parsed with
   `JSON.parse` — separator counting is ambiguous whenever a field is
   empty or contains the separator itself.

## 6. Performance characteristics

Measured on an M-series Mac, 22k-message Gmail inbox, 25 calendars:

| Operation | Latency | Dominant cost |
|---|---|---|
| `mail_list_accounts` | ~0.3 s | app wake-up |
| `mail_search` (no since) | 2–5 s | 4 bulk AE fetches + snippet fetch per page item |
| `mail_search` (since) | 5–12 s | same, larger scan window |
| `mail_read` | 1–2 s | id lookup whose() scan |
| `messages_read` | 0.3 s | sqlite3 query |
| `calendar_list` | ~0.3 s | app wake-up |
| `calendar_read` (wide range) | 8–20 s | bulk startDate() per calendar |

Levers if this matters more later (from the MacOS-MCP review): parallelize
per-calendar scans (tokio tasks), narrow the default scan window, cache
metadata between calls invalidated by app events. None implemented in v1 —
correctness first, these are additive.

## 7. Threat model (summary)

- **The agent is semi-trusted**: it can read what you can read. Writes need
  human token confirmation; irreversible actions don't exist yet.
- **Injection**: user-controlled strings (query, subject, body, chat
  filter) enter scripts only through escaping helpers with golden tests.
  SQL uses parameter-shaped literals built Rust-side.
- **No amplification**: responses are capped, so a poisoned mailbox can't
  blow up an agent context or the server's memory.
- **Local-only, with one local socket in opt-in mode.** The default
  transport is stdio: no sockets, no auth surface. `mcp-macos --daemon` adds
  exactly one surface: a unix-domain socket at `<state_dir>/mcp-macos.sock`,
  mode `0600` inside a `0700` directory, reachable only by processes running
  as the same user — the daemon reads the peer's effective uid from the
  kernel (`SO_PEERCRED` / `LOCAL_PEERCRED`) and drops any connection that
  does not match its own before touching MCP traffic. Filesystem permission
  and uid check are independent layers; neither is a network listener. What
  the socket grants is what `mcp-macos` already grants a same-user terminal
  child: the tool surface, with the SoftGate still requiring a human
  confirmation token for every send/write, and tokens still living in the
  same `0600` state-dir files. A same-user process could read those files or
  run the client directly anyway; the socket adds no privilege escalation,
  and the proxy process itself holds no TCC grants. There is no TCP port, no
  HTTP transport and no browser-facing surface. If HTTP transport is ever
  added, adopt the SSRF/IP-allowlist/auth-key patterns from the MacOS-MCP
  review before exposing anything.

Full policy: [safety.md](safety.md). Risk tiers per tool: [SECURITY.md](../SECURITY.md).

## 8. Decision records

| # | Decision | Rationale | Rejected alternative |
|---|---|---|---|
| 1 | Rust + official rmcp SDK | single static binary, near-zero cold start, typed tools | Python/fastmcp (heavy deps, slow start, telemetry pressure) |
| 2 | JXA for structured results | native JSON/dates, survives coercion | AppleScript + python3 envelope (lossy, fragile quoting) |
| 3 | Per-group token stores | single-use semantics without shared mutable gate state | one shared gate file |
| 4 | Hand-written `list_tools` | static router stays; disabled groups hidden | runtime-built routers (complexity) |
| 5 | stdio by default (amended by 10) | v1 shipped stdio-only: local threat model, zero auth surface. Amended by 10: the default is still stdio/in-process, and the daemon path is a local unix socket — never HTTP | SSE/HTTP (deferred with security prerequisites) |
| 6 | Read-only CI integration tests | CI runners can't approve TCC prompts; tests skip gracefully | headless automation grant hacks |
| 7 | Metadata-only search | context discipline + privacy (bodies on explicit read) | full-text search returning bodies |
| 8 | Tokens bound to the exact payload | an approval is for what the user saw, not for an action name; a swap is refused, never executed | action-only tokens (one token could retarget a recipient) |
| 9 | 32-hex-char tokens | ~8 tokens of agent context per confirmation round trip; 128 bits never collides | 256-char tokens (64 tokens of context to say "yes") |
| 10 | Unix-domain socket transport for the daemon (`mcp-macosd` ↔ `mcp-macos --daemon`) | A stdio server is a terminal child and cannot hold its own TCC identity. A per-user unix socket at `<state_dir>/mcp-macos.sock` is the smallest local IPC that lets a launchd-started daemon serve an unchanged stdio client: dir 0700, socket 0600 (same mode as launchd `SockPathMode` 384), peer uid must equal the daemon's euid (`SO_PEERCRED`/`LOCAL_PEERCRED`), byte-level proxy leaves framing untouched, no token to mint or leak | HTTP/SSE on localhost (network stack, port collisions, browser/SSRF surface, new auth); abstract-namespace socket (no filesystem permission, invisible to the user); XPC (Swift/ObjC-only) |
| 11 | Grant-scoped process identities | TCC attaches grants to the *responsible* process, not to a binary: a bundle's own executable launched as a shell child still inherits the terminal's grants, and only launchd / Launch Services detach attribution (observed — docs/research/2026-12-31-tcc-grant-scoping.md). So the terminal-side `mcp-macos --daemon` proxy does no AppleScript (zero grants), the daemon bundle holds Automation, and the custodian holds a user-picked Messages folder grant instead of FDA. A certificate-backed signature keeps the designated requirement — and therefore the grant — stable across rebuilds | leaving every grant on the terminal (every shell command and CLI agent inherits it); `responsibility_spawnattrs_setdisclaim` (TCC client becomes the binary path, fragile across rebuilds) |
