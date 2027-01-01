# mcp-macos

A production-grade [Model Context Protocol](https://modelcontextprotocol.io)
server that gives any MCP client safe, structured access to Apple Mail,
Messages, Calendar, Reminders, Contacts, Notifications and the Clipboard on
macOS.

One Rust binary (plus an optional signed daemon and mirror helper). One
config line. Every tool returns bounded, paginated JSON designed for small
local-model context windows.

Permissions are **grant-scoped** by design: the terminal your MCP client runs
in needs no Full Disk Access and no Automation grant. See
[Permissions](#permissions-without-full-disk-access).

## Pick your path

| | **Simplest** | **Grant-scoped (recommended)** |
|---|---|---|
| Command | `cargo install mcp-macos` | `git clone … && cd mcp-macos && ./install.sh` |
| Client config | 1 JSON block | printed by the installer, absolute paths resolved |
| Grant holder | your terminal | `mcp-macosd` daemon + `Custodian.app` (terminal holds none) |
| Messages | live `chat.db` (needs Full Disk Access) | mirror via user-picked folder grant (no FDA) |
| Human steps | Automation prompts | **1 folder-picker click** + Automation prompts |

**Prerequisites (both paths):**

- macOS 13 Ventura or later. The grant-scoped path needs **macOS 14 Sonoma
  or later** (`Custodian.app`'s minimum).
- Rust stable ≥ 1.88 (edition 2024) via [rustup](https://rustup.rs).
- Xcode Command Line Tools: `xcode-select --install` (provides `cc`,
  `swiftc`, `codesign`, `openssl`, `python3`).
- `git` (clone only).
- **No sudo at any step.** Only the build/install steps touch the network
  (git clone + crates.io); the server itself makes no network calls.

## Quickstart

### Simplest — 1 line + 1 JSON block

```sh
cargo install mcp-macos        # or download the release tarball (see below)
```

Add this block to your MCP client config (pi `~/.pi/agent/mcp.json`, Oh My
Pi `~/.omp/agent/mcp.json`, Cursor/Windsurf `~/.cursor/mcp.json`):

```json
{
  "mcpServers": {
    "mcp-macos": {
      "command": "/Users/YOU/.cargo/bin/mcp-macos"
    }
  }
}
```

Claude Code: `claude mcp add mcp-macos -- /Users/YOU/.cargo/bin/mcp-macos`

No `args` are needed: the default state directory is
`~/.personai/state` (do not pass `~` in `--state-dir` — it is not
tilde-expanded).

Verify the handshake before wiring a session:

```sh
printf '%s\n' '{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2026-07-28","capabilities":{},"clientInfo":{"name":"verify","version":"0"}}}' | /Users/YOU/.cargo/bin/mcp-macos | grep -o '"serverInfo":{[^}]*}'
```

Expect `"serverInfo":{"name":"mcp-macos","version":"0.1.10"}`.

In this mode **your terminal is the grant holder**: the first
Mail/Calendar call pops macOS Automation prompts (approve each app once), and
Messages reads the live `~/Library/Messages/chat.db`, which requires Full
Disk Access for that terminal. Nothing else needs FDA.

**Release tarball alternative:** download
`mcp-macos-aarch64-apple-darwin.tar.gz` from Releases — it contains both
`mcp-macos` (stdio server / daemon proxy) and `mcp-macosd` (the daemon) —
and put `mcp-macos` on `PATH`. The release does **not** include
`Custodian.app`: it is built from source by the grant-scoped installer
(needs `swiftc` from the Command Line Tools). `cargo install` requires the
crate to be published on crates.io; until then use the tarball or the
one-command path below.

### Grant-scoped (recommended) — 1 command

```sh
git clone https://github.com/dkhatod/mcp-macos.git && cd mcp-macos && ./install.sh
```

There is **exactly one manual click**: the custodian's folder picker opens —
choose `~/Library/Messages` and click **Grant** (the installer skips the
picker when the grant already works). Everything else is automatic and
idempotent; re-running is safe.

What that one command does:

1. Checks prerequisites and fails with one clear line if something is
   missing (macOS version, `cargo`, `git`, `cc/swiftc/codesign/openssl`).
2. Clones the sibling `personai-core` crate next to this repo if missing
   (it is a local path dependency until published) and builds the release
   binaries `mcp-macos` and `mcp-macosd`.
3. Creates the local self-signed signing identity `mcp-macos local signing`
   (once; idempotent) so the daemon's Automation grants survive rebuilds.
4. Installs and starts the `mcp-macosd` LaunchAgent
   (`~/Applications/mcp-macosd.app`, socket `~/.personai/state/mcp-macos.sock`).
5. Installs and starts `Custodian.app` (folder grant on
   `~/Library/Messages`, launchd refresh, optional chat allowlist, native
   read-approval prompts), opens the folder picker, and takes the first
   snapshot (`~/.personai/state/chat/mirror.db`).
6. Writes/merges `~/.personai/state/mcp-macos.json` so Messages reads the
   mirror: `{"messages":{"chat_db":"…/mirror.db"}}`. Existing keys and your
   values are kept — it only fills `messages.chat_db` when absent or blank.
7. Installs the stdio binary/proxy at `~/.local/bin/mcp-macos`.
8. Verifies the daemon socket with a real MCP handshake, prints the custodian
   status, and prints the exact client config below with resolved absolute
   paths plus a one-line verify command.

Printed client config (grant-scoped):

```json
{
  "mcpServers": {
    "mcp-macos": {
      "command": "/Users/YOU/.local/bin/mcp-macos",
      "args": ["--daemon", "--state-dir", "/Users/YOU/.personai/state"]
    }
  }
}
```

`pi`: `pi mcp add mcp-macos -- /Users/YOU/.local/bin/mcp-macos --daemon --state-dir /Users/YOU/.personai/state`

Claude Code: `claude mcp add mcp-macos -- /Users/YOU/.local/bin/mcp-macos --daemon --state-dir /Users/YOU/.personai/state`

Flags: `--simple` (binary only, same as path 1), `--skip-daemon`,
`--skip-custodian`, `--no-picker`, `--no-build`,
`--uninstall [--revoke] [--purge]`, `-h`.

### Wire it into your client

Servers mount at session start — restart your client after editing config.
An installed binary does nothing until a client registers it. Give it a
distinctive name: if another server already uses a near-identical one (e.g.
the unrelated `macos-mcp` desktop-automation npm package), you may believe
yours is connected when it isn't.

| Client | Where |
|---|---|
| pi | `~/.pi/agent/mcp.json` (or `pi mcp add mcp-macos -- <cmd> [args]`) |
| Oh My Pi | `~/.omp/agent/mcp.json` or project `.omp/mcp.json` |
| Claude Code | `claude mcp add mcp-macos -- <cmd> [args]` |
| Cursor / Windsurf | `~/.cursor/mcp.json` |

All take the same `mcpServers` JSON shape shown above.

### Verify the mount before real use

- Any client: ask the agent *"list your mail-related tools"* — expect
  `mail_search`, `mail_read`, `mail_list_accounts`. If the answer describes
  AppleScript instead, the mount failed — check the config path and name
  collisions, then restart the session.
- pi / Oh My Pi: `/mcp list` (or `pi mcp list`) shows the server.
- Or run the one-line verify command the installer printed.

### What you still have to click or know

- **Grant-scoped:** the folder picker (`~/Library/Messages` → Grant) and the
  macOS Automation prompts for **`mcp-macosd`** on the first
  Mail/Calendar/Messages call. `spctl`/Gatekeeper rejecting the self-signed
  app is expected; TCC matches the certificate leaf hash.
- **Simplest:** the Automation prompts for your terminal on first use, plus
  Full Disk Access for the terminal if you want live Messages.
- Tools that read a mirror say `"source":"mirror"` and `data_as_of`; never
  present that as live.

### Undo

```sh
./install.sh --uninstall                     # daemon + Custodian.app + ~/.local/bin/mcp-macos
./install.sh --uninstall --revoke            # also revoke the ~/Library/Messages folder grant
./install.sh --uninstall --revoke --purge    # also delete ~/.personai/state/chat and messages.chat_db from the config
```

Without `--purge` the config, mirror and the local signing identity are kept
for a quick reinstall. To remove the signing identity too:

```sh
security delete-keychain ~/Library/Keychains/mcp-macos-signing.keychain-db
```

Simplest path: `cargo uninstall mcp-macos` (or delete the tarball binary)
and remove the `mcpServers` entry from your client config. Under the hood
the pieces can also be removed individually:
`apps/custodian/uninstall.sh [--revoke] [--purge]`, and
`launchctl bootout gui/$(id -u)/com.dkat.mcp-macosd` plus deleting
`~/Library/LaunchAgents/com.dkat.mcp-macosd.plist` and
`~/Applications/mcp-macosd.app`.

Example `mail_search` response:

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

`./install.sh` performs all three steps for you. Under the hood it runs
`packaging/make-signing-cert.sh` **once** before
`packaging/install-daemon.sh`: it creates a local self-signed code-signing
identity (`mcp-macos local signing`, in its own keychain
`~/Library/Keychains/mcp-macos-signing.keychain-db`) so the daemon's
designated requirement is `identifier + certificate leaf` and its Automation
grants survive rebuilds. Without it the install is ad-hoc signed and macOS
treats every rebuild as a new app (re-approve Automation each time). The cert
is self-signed, so `spctl` will reject the app — expected; TCC matches the
leaf hash, not the trust chain.

Messages tools read a SQLite **mirror** that the custodian keeps current at
`~/.personai/state/chat/mirror.db` (`messages.chat_db`,
`--messages-chat-db`, or `MCP_MACOS_CHAT_DB`); the installer writes the
config key for you. Every mirror-sourced response carries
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

- macOS 13 Ventura+ (macOS 14 Sonoma+ for the Custodian app / grant-scoped
  path). Apple Silicon or Intel (release tarballs are aarch64; `cargo build
  --release` builds either).
- Rust stable ≥ 1.88 (edition 2024) for building from source.
- Xcode Command Line Tools (`xcode-select --install`) for `cc`, `swiftc`,
  `codesign`, `openssl`, `python3`. No sudo anywhere.
- **Automation permission** for Mail and Calendar (the `permissions_check`
  doctor walks you through it) — attach it to `mcp-macosd` with the
  grant-scoped install, or to your terminal in the simple in-process setup.
- **Messages without Full Disk Access:** the grant-scoped installer sets up
  the custodian and points the server at the mirror. Nothing else in this
  server needs FDA.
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
