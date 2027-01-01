# mcp-macos

A production-grade [Model Context Protocol](https://modelcontextprotocol.io)
server that gives any MCP client safe, structured access to Apple Mail,
Messages, Calendar, Reminders, Contacts, Notifications and the Clipboard on
macOS.

One Rust binary. One config line. Every tool returns bounded, paginated JSON
designed for small local-model context windows.

Permissions are **grant-scoped** by default design: the terminal your MCP
client runs in needs no Full Disk Access and no Automation grant. See
[Permissions](#permissions-without-full-disk-access).

```
$ cargo install mcp-macos        # or download a release binary
```

## Quickstart (5 minutes)

1. **Install** the binary (`cargo install mcp-macos`, or grab a prebuilt
   `aarch64-apple-darwin` tarball from Releases).
2. **Grant permissions** (first run only) — you choose the level:
   - **Simple:** run `mcp-macos` in-process as a terminal child, call
     `permissions_check`, approve the Automation prompts. The terminal is the
     grant holder.
   - **Grant-scoped (recommended):** `bash packaging/install-daemon.sh` gives
     the server its own launchd identity, and (for Messages without Full Disk
     Access) `bash apps/custodian/install.sh` proves a user-picked folder
     grant on `~/Library/Messages`. See
     [Permissions](#permissions-without-full-disk-access).
3. **Wire it into your MCP client.** An installed binary does nothing until
   your client's config registers it — the server only mounts at session
   start. Give it a distinctive name: if another server already uses a
   near-identical one (e.g. the unrelated `macos-mcp` desktop-automation
   npm package), you may believe yours is connected when it isn't.

   Oh My Pi (`~/.omp/agent/mcp.json`, or project `.omp/mcp.json`):

   ```json
   {
     "mcpServers": {
       "mcp-macos": {
         "command": "/Users/YOU/.cargo/bin/mcp-macos",
         "args": ["--state-dir", "~/.personai/state"]
       }
     }
   }
   ```

   Claude Code: `claude mcp add mcp-macos -- ~/.cargo/bin/mcp-macos`

   Cursor / Windsurf / generic (`mcp.json`): same shape as the OMP block
   above under `"mcpServers"`.

4. **Verify the mount before real use.** Start a fresh session (servers do
   not hot-load into running ones) and confirm your agent sees the tools:

   - OMP: `/mcp list` shows the server; ask the agent *"list your
     mail-related tools"* — expect `mail_search`, `mail_read`,
     `mail_list_accounts`.
   - Any client: same question works; if the answer describes AppleScript
     instead, the mount failed — check the config path and name collisions,
     then restart the session.

5. **Call a tool.** Example `mail_search` response:

```json
{
  "total": 3,
  "offset": 0,
  "limit": 20,
  "results": [
    {
      "id": "30575",
      "subject": "Your application at Acme",
      "from": "recruiter@acme.com",
      "date": "2026-08-19T10:00:00Z",
      "snippet": "We'd love to move forward..."
    }
  ]
}
```

## Tools

| Tool | What it does | Safety tier |
|---|---|---|
| `mail_list_accounts` | List accounts with identity details (email, type) | auto |
| `mail_list_mailboxes` | List mailboxes per account with counts | auto |
| `mail_config` | Read-only scope doctor: effective folders, default sender, deny-set, state dir | auto |
| `mail_sync` | Refresh the local mail index (`state_dir/index.db`) incrementally (watermarked) or in full; per-folder commits, resumable | auto |
| `mail_search` | Search message metadata (never bodies) across all accounts by default; `any_of` OR terms, folder/sender scoping, date windows, `group_by="sender"/"subject"` counts with `latest_id` + `distinct_subjects`; `source:"index"` queries the local cache instantly (`data_as_of` freshness marker); snippets off by default | auto |
| `mail_read` | Read one full message by id — bodies capped at 20k chars and cached on first read (`"cached": true`) | auto |
| `mail_send` | Send email (optional sender identity) | soft-gated |
| `mail_forward` / `mail_reply` | Forward / reply with Mail's native verbs, threading preserved | soft-gated |
| `messages_read` | Read iMessage/SMS history from chat.db (tapbacks excluded) | auto |
| `messages_chats` | List chats with `is_group`, participant count and up to 8 participants — resolves group vs individual before sending | auto |
| `messages_sync` | Mirror chat.db history into the local index (`state_dir/index.db`) — incremental by ROWID watermark, seconds per delta | auto |
| `messages_search` | Full-text search over ALL synced history; bounded snippets, newest first, `data_as_of` freshness marker | auto |
| `messages_unread` | Per-chat unread counts, heaviest first — triage/digest input | auto |
| `messages_attachments` | List attachment metadata (name/mime/bytes/date), optionally scoped to one chat; never content | auto |
| `messages_send` | Send iMessage/SMS (optional recipient allowlist) | soft-gated |
| `contacts_search` | Search Contacts: name/org/email → id, emails, phones (read-only) | auto |
| `calendar_list` | List calendar names | auto |
| `calendar_read` | Events in a time range, paginated | auto |
| `calendar_create` | Create an event (named calendar, location, notes) | soft-gated |
| `calendar_update` | Modify an event by uid | soft-gated |
| `calendar_delete` | Delete an event by uid (recoverable in Calendar) | soft-gated |
| `reminders_list_lists` / `reminders_read` | List reminder lists / read reminders | auto |
| `reminders_create` / `reminders_complete` | Create / complete a reminder | soft-gated |
| `notifications_post` | Post a local notification banner | auto |
| `clipboard_get` / `clipboard_set` | Read / write the pasteboard | auto |
| `permissions_check` | TCC doctor: per-app Automation status + fix | auto |

Full request/response examples: [docs/tools.md](docs/tools.md).

## Permissions without Full Disk Access

macOS attaches a privacy grant to the *responsible process*, not to a binary:
a program launched as a child of your terminal inherits the terminal's grants.
mcp-macos therefore splits the work across processes that each hold at most
one grant:

| Process | Started by | Grants it may hold |
|---|---|---|
| `mcp-macos --daemon` | your MCP client (terminal) | **none** — it only forwards JSON-RPC over a `0600` unix socket |
| `mcp-macosd.app` | launchd (`packaging/install-daemon.sh`) | Automation (Mail/Calendar/Messages/…) |
| `Custodian.app` | launchd (`apps/custodian/install.sh`) | **one user-picked folder** (`~/Library/Messages`) via the system file picker — no Full Disk Access |

Run `bash packaging/make-signing-cert.sh` **once** before
`packaging/install-daemon.sh`: it creates a local self-signed code-signing
identity (`mcp-macos local signing`, in its own keychain
`~/Library/Keychains/mcp-macos-signing.keychain-db`) so the daemon's
designated requirement is `identifier + certificate leaf` and its Automation
grants survive rebuilds. Without it the install is ad-hoc signed and macOS
treats every rebuild as a new app (re-approve Automation each time). The cert
is self-signed, so `spctl` will reject the app — expected; TCC matches the
leaf hash, not the trust chain.

Messages tools read a SQLite **mirror** that the custodian keeps current at
`~/.personai/state/chat/mirror.db` (`messages.chat_db`, `--messages-chat-db`,
or `MCP_MACOS_CHAT_DB`); every mirror-sourced response carries
`"source":"mirror"` and `data_as_of`. The custodian can prune the mirror to
named chats with `~/.personai/state/chat/allow.json`.

Details, revocation and the honest limits: [docs/safety.md](docs/safety.md).

## Safety model

- **Auto tier** — reads, searches, notifications, clipboard: execute
  immediately, always bounded (default page 20, hard max 100, `total` +
  `offset` for paging).
- **Read escalation gate (opt-in)** — per group in
  `state_dir/mcp-macos.json`, `{"read_gate":{"messages":"ask"}}` makes reads
  outside `read-allowlist.txt` ask a human out-of-band (approver files under
  `state_dir/approvals/`, answerable via `mcp-macos --answer <id>
  allow_once|always_allow|deny`, or from the Custodian app). "Always allow"
  appends one line to the readable allowlist; `read-audit.jsonl` records
  every decision. Default is off.
- **Soft gate** — sends, calendar writes and reminder writes return
  `{"status": "requires_confirmation", "payload": …, "confirmation_token": …}`
  instead of executing. The agent shows the payload to the user; re-invoking
  with the token **and that same payload** executes. Tokens are 32 hex
  characters, single-use, bound to the exact payload, and expire in 5
  minutes — changing the payload after approval is refused. Gates are
  enforced in `personai-core::safety`, not in prompts.

Details and the hard-gate roadmap: [docs/safety.md](docs/safety.md).

## Trimming the tool set

Load only what a client needs (spec: each client loads only what it needs):

```
mcp-macos --tools mail,calendar
MCP_MACOS_TOOLS=mail mcp-macos        # equivalent via env
```

Disabled groups are hidden from `tools/list` and refuse `tools/call`.
Groups: `mail`, `messages`, `calendar`, `contacts`, `reminders`,
`notifications`, `clipboard`. `permissions_check` is always available.

## Requirements

- macOS (any Apple Silicon or Intel Mac; binaries built for aarch64, x86_64
  via `cargo build --release`).
- **Automation permission** for Mail and Calendar (the `permissions_check`
  doctor walks you through it) — attach it to `mcp-macosd` with the daemon
  install, or to your terminal in the simple in-process setup.
- **Messages without Full Disk Access:** install the custodian
  (`apps/custodian/install.sh`), pick `~/Library/Messages` once, and point
  the server at the mirror (`{"messages":{"chat_db":"~/.personai/state/chat/mirror.db"}}`).
  Nothing else in this server needs FDA.
- **Troubleshooting** — `messages_read` parse errors ("trailing
  characters"): re-run with `MCP_MACOS_DEBUG_RAW=1` and share the captured
  HEAD/TAIL stderr dump.

## Output format note

Array payloads are emitted **one record per line** (still valid JSON).
Client output-compaction features that truncate long single lines will
then drop whole records instead of mid-record fragments — pair this with
a generous tool-output threshold in your client config for best results.

## Anti-features (binding)

- No telemetry, ever. No outbound network calls from the server.
- No unbounded results: every list tool is paginated and metadata-first.
- Minimal dependencies; single static binary.

## Development

```sh
cargo test          # mock-transport tests run on any OS
cargo test          # on macOS: also exercises real osascript (read-only)
cargo clippy -- -D warnings
```

See [docs/development.md](docs/development.md) for architecture, the JXA
integration notes, and how to add a tool group.

## License

MIT — see [LICENSE](LICENSE).
