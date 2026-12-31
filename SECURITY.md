# Security Policy

mcp-macos gives AI agents access to personal data (email, messages,
calendar) and communication channels. This document describes the trust
model, per-tool risk, and how to report vulnerabilities.

## Trust model

- The server runs **locally with your user privileges**. It can read
  anything your user can read (subject to macOS TCC grants) and write what
  your user can write.
- **Reads execute without confirmation**; they are bounded (paginated,
  metadata-first) but not permission-gated.
- **Writes and sends are gated**: they return a confirmation payload plus a
  single-use token instead of acting. Execution requires re-invocation with
  that token **and the exact same payload**, and the token expires in 5
  minutes. A token is never a capability to change the recipient, body, or
  event after approval — a mismatched payload is refused before anything
  runs. See [docs/safety.md](docs/safety.md).
- There is **no telemetry and no outbound network access**. The binary
  speaks stdio JSON-RPC only — no listening sockets.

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
- `messages_read` reads chat.db directly and requires Full Disk Access for
  the host process — that grant covers more than this server.
- AppleScript/JXA execution inherits TCC grants of the parent process
  (terminal or MCP client host). Revoking those grants revokes the server's.
