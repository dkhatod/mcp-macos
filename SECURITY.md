# Security Policy

mcp-macos gives AI agents access to personal data (email, messages,
calendar) and communication channels. This document describes the trust
model, per-tool risk, and how to report vulnerabilities.

## Trust model

- The server runs **locally with your user privileges**. It can read
  anything your user can read (subject to macOS TCC grants) and write what
  your user can write.
- **Reads execute without confirmation by default**; they are bounded
  (paginated, metadata-first). An opt-in **read escalation gate**
  (`read_gate.<group>` = `auto` | `ask` | `strict`) can require an
  out-of-band human approval for reads outside `read-allowlist.txt`; the
  approver contract is file-based (`<state_dir>/approvals/`), non-blocking,
  one-shot and payload-bound. Default is `auto` = no behaviour change.
- **Writes and sends are gated**: they return a confirmation payload plus a
  single-use token instead of acting. Execution requires re-invocation with
  that token **and the exact same payload**, and the token expires in 5
  minutes. A token is never a capability to change the recipient, body, or
  event after approval — a mismatched payload is refused before anything
  runs. See [docs/safety.md](docs/safety.md).
- There is **no telemetry and no outbound network access**. The default
  transport is stdio. The opt-in daemon path (`mcp-macos --daemon`) adds one
  local surface: a unix socket at `<state_dir>/mcp-macos.sock`, `0600` in a
  `0700` dir, same-uid peers only — no TCP port, no HTTP.
- **Grant model.** TCC grants attach to the responsible process. Grant-scoped
  setup: terminal-side `mcp-macos --daemon` holds no grants, `mcp-macosd`
  holds Automation, the sandboxed `Custodian.app` holds one user-picked
  folder grant instead of Full Disk Access, and the Messages mirror it writes
  (`<state_dir>/chat/mirror.db`, `0600`) is the data boundary the server
  reads. Revocation and limits: [docs/safety.md](docs/safety.md).

## Per-tool risk tiers

| Tier | Tools | Risk notes |
|---|---|---|
| Irreversible | none | the hard gate (out-of-band tokens via the `personai-core` CLI) exists in core but no tool uses it yet |
| External side effects | `mail_send`, `mail_forward`, `mail_reply`, `messages_send` | sends email/iMessage on your behalf; soft-gated, payload shown and bound to the token before send |
| State mutation | `calendar_create`, `calendar_update`, `calendar_delete`, `reminders_create`, `reminders_complete`, `clipboard_set` | modify local data; soft-gated (clipboard_set is trivially reversible) |
| Read-only | `mail_list_accounts`, `mail_list_mailboxes`, `mail_config`, `mail_sync`, `mail_search`, `mail_read`, `messages_read`, `messages_chats`, `messages_sync`, `messages_search`, `messages_unread`, `messages_attachments`, `contacts_search`, `reminders_list_lists`, `reminders_read`, `calendar_list`, `calendar_read`, `clipboard_get`, `permissions_check` | expose personal data to the calling agent within pagination caps |
| Benign | `notifications_post` | local banner only |

## What this project is NOT for

- Compliance-regulated environments (HIPAA, FedRAMP, …). No audits, no
  attestation.
- Multi-tenant or network-exposed deployments. v1 is stdio-only by design;
  do not wrap it in network bridges without adding auth yourself.

## Reporting a vulnerability

Open a private security advisory via GitHub ("Security" → "Report a
vulnerability") on `dkhatod/mcp-macos`. Please include reproduction steps
and the tool/parameter affected. We aim to acknowledge within 7 days.

## Known limitations

- Confirmation tokens live in plaintext JSON under the state dir
  (`tokens.<group>.json`). They are 32 hex characters, single-use, bound to
  one action + payload, and expire in 5 minutes; protect your state
  directory like any other credential file.
- Token strings come from a clock-seeded non-cryptographic generator. That
  is deliberate: the gate is a consent mechanism (the agent must show the
  payload and the user must approve), not a secrecy mechanism, and any local
  process able to guess a token could read the store file instead.
- Without the custodian, `messages_read` reads `chat.db` directly and needs
  Full Disk Access for whatever process runs the server — that grant covers
  more than this server. With the custodian it needs no FDA at all.
- AppleScript/JXA execution inherits TCC grants of the responsible process.
  Run the server from the daemon bundle so the grant belongs to
  `mcp-macosd`, not to your terminal.
- The custodian's mirror is a copy of the message data its allowlist permits
  (`<state_dir>/chat/mirror.db`, 1:1 with `chat.db` when no allowlist is
  set; the hand-held allowlist shrank it to 278 MB of 680 MB). Protect the
  state dir like a credential file; `uninstall.sh --purge` removes it.
- A per-call approval prompt is enforced by this server's code, not by macOS:
  it stops an agent from *getting* data without a human answer, but any
  process on your user account can draw a look-alike dialog. With
  Accessibility granted to your terminal an agent could also click real
  buttons — keep `kTCCServiceAccessibility` off the terminal and the
  MCP client host.
