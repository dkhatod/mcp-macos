# Tools reference

Every tool returns a single JSON object as text content. List tools are
paginated: `total` (matching items overall), `offset`, `limit` echo, and the
item array. Page size defaults to 20 and is hard-capped at 100 — prefer
small pages and iterate `offset`.

Safety tiers: **auto** executes immediately; **soft-gated** returns a
confirmation payload first. Soft-gated tools mint a single-use token that
expires after 5 minutes and is **bound to the exact payload it was minted
for**: re-invoking with the token but a different payload is refused
(`confirmation_token does not match this payload`) and nothing executes.
See [safety.md](safety.md) for the full gate contract.

Tool groups (`mail`, `messages`, `calendar`, `contacts`, `reminders`,
`notifications`, `clipboard`) can be trimmed at startup with
`--tools mail,calendar`; `permissions_check` and `mail_config` are always
available.

## Mail

### mail_list_accounts — auto

List configured Mail accounts **with identity details** (display names alone
are often just "Google"/"Exchange").

```json
{"accounts": [
  {"name": "Google", "email": "you@gmail.com", "accountType": "imap", "enabled": true},
  {"name": "Exchange", "email": "you@work.com", "accountType": "exchange", "enabled": true}
]}
```

### mail_list_mailboxes — auto

Enumerate mailboxes per account with message counts. Gmail labels (Work,
Personal, Important…) are mailboxes *outside* the inbox — call this before
`mail_search` when unsure where mail lives. ~2 s for a full sweep.

| Param | Type | Notes |
|---|---|---|
| account | string? | narrow to one account name |

```json
{"mailboxes": [
  {"account": "Google", "name": "INBOX", "count": 120},
  {"account": "Google", "name": "Work", "count": 7},
  {"account": "Google", "name": "All Mail", "count": 23551}
]}
```

### mail_config — auto

Read-only doctor for the active Mail scope policy. No arguments, no side
effects.

```json
{"mode": "allowlist",
 "folders": ["Google/INBOX", "Exchange/Apps"],
 "default_from": "you@gmail.com",
 "deny_set": ["Trash", "Spam", "Junk", "Drafts", "Outbox", "Scheduled", "All Mail"],
 "state_dir": "/Users/you/.personai/state",
 "state_files": ["job-apps.json"]}
```

`folders` is the **full** effective list of `Account/Mailbox` entries
`mail_search` accepts — never truncated. `deny_set` lists the mailbox names
excluded when no explicit allowlist is configured.

### mail_sync — auto

Refresh the local mail index (`state_dir/index.db`) from Mail.app. One
osascript run **per folder** (independent commits ⇒ resumable mid-sweep);
incremental by default — only messages newer than the folder's watermark
minus a 1 h buffer are fetched. `full: true` re-reads whole folders and
replaces their cached rows (fixes moved/deleted drift).

| Param | Type | Notes |
|---|---|---|
| folders | string[]? | `["Account/Mailbox", …]` or `["*"]` = every scoped folder; default = every scoped folder |
| account | string? | keep only that account's folders |
| full | bool? | ignore watermarks, replace partitions wholesale |
| scan_limit | u32? | per-mailbox scan depth, default 5000, max 25000 |

```json
{"synced_per_folder": {"Exchange/Apps": {"scanned": 164, "new": 2,
  "updated": 1, "mismatches": 0, "error": "…"}},
 "errors": {"Google/Notes": "…"},
 "data_as_of": "2026-08-24T12:00:00.000Z", "duration_ms": 4210}
```

A folder that throws (for example the special Notes mailboxes) is reported
under `errors` and skipped — the rest of the sweep continues.

Run it once per session before index-mode searches; repeat syncs cost
O(new mail), typically seconds.

### mail_search — auto

Returns metadata **only** — never bodies. By default searches the **unified
inbox of ALL accounts**; `account` narrows to one account's inbox, and
`account` + `mailbox` targets a specific mailbox (Gmail labels live there,
not in the inbox).

All text terms (`query` + `any_of`) are OR-combined (max 8) and matched
case-insensitively against subject or sender. **No terms at all = match-all
census** — pair it with `group_by="sender"` to collapse a whole mailbox
into one page of counts.

| Param | Type | Notes |
|---|---|---|
| query | string? | case-insensitive match against subject or sender; omit for a census |
| any_of | string[]? | extra OR terms, combined with `query` (max 8 total) |
| account | string? | restrict to one account (its inbox) |
| mailbox | string? | target this named mailbox within `account` |
| folders | string[]? | `["Account/Mailbox", …]` or `["*"]` for every scoped folder; takes precedence over account/mailbox |
| since | ISO 8601 string? | only messages received after this instant |
| until | ISO 8601 string? | only messages received before this instant (exclusive) |
| limit | u32? | page size, default 20, hard max 100 |
| offset | u32? | default 0 |
| scan_limit | u32? | per-mailbox scan depth, newest first; default 5000, max 25000 |
| group_by | "sender"\|"subject"? | aggregate rows into `{groups:[…]}` ordered by count; subject mode strips Re:/Fwd: chains |
| include_snippets | bool? | **default false**; `true` adds a 140-char body preview per row (one extra Apple Event each) |
| source | "live"\|"index"? | default `"live"` (Mail.app Apple Events, 25 s budget). `"index"` queries the local corpus cache from `mail_sync` instead — instant, no budget, carries `data_as_of` |

```json
{"total": 3, "offset": 0, "limit": 20,
 "scanned_per_folder": {"Google/INBOX": 1000},
 "results": [
  {"id": "30575", "subject": "…", "from": "…", "date": "2026-08-21T16:01:33Z",
   "folder": "Google/INBOX"}]}
```

Grouped responses replace `results` with `groups` and add `total_groups`:

| Group field | Meaning |
|---|---|
| `key` / `name` | sender address (or normalized subject) |
| `count` | rows in the group |
| `first` / `last` | oldest and newest date |
| `latest_id` / `latest_ids` | newest message id(s) — up to 3; feed to `mail_read` |
| `sample_subjects` | up to 4 distinct subjects — **capped**, so a big sender can hide more threads |
| `distinct_subjects` | the real number of threads behind one sender; when it exceeds `sample_subjects.length`, drill down before reporting |
| `folders` | folders the group spans |

A partial page (25 s budget or `scan_limit`) sets `truncated: true`;
`scanned_per_folder` shows how far each mailbox was read.

Passing an EMAIL address as `account` returns
`{"error":"unknown Mail account…","available_accounts":[…]}` instead of a
raw AppleEvent error — self-correct in one turn.

### mail_read — auto

Read one full message by `id` from a search result.

| Param | Type | Notes |
|---|---|---|
| id | string | message id from a search result |
| folder | string? | the row's `folder` tag to target its mailbox directly; without it the inbox is tried first, then every mailbox |

```json
{"id": "30575", "subject": "…", "from": "…",
 "date": "2026-08-21T16:01:33Z", "body": "plain-text body",
 "body_truncated": false}
```

Bodies are capped at 20 000 chars (`body_truncated: true` when clipped) and
cached in `mail_bodies` on first read: a repeat read of the same message is
served from disk and carries `"cached": true`. Cache size is pruned to
~200 MB (oldest evicted first).

### mail_send — soft-gated

| Param | Type | Notes |
|---|---|---|
| to | string | recipient address |
| subject | string | subject line |
| body | string | plain-text body |
| from | string? | sender identity: live account name or its primary email; omit for the configured default, else Mail's own default |
| confirmation_token | string? | token from a previous `requires_confirmation` response |

Call with `{to, subject, body}` and no token:

```json
{
  "status": "requires_confirmation",
  "payload": {"to": "mom@example.com", "subject": "Hi", "body": "Hello!"},
  "confirmation_token": "9f2c…",
  "note": "re-invoke with confirmation_token"
}
```

Re-invoke adding `"confirmation_token"` **and the same payload** to execute:

```json
{"status": "sent", "to": "mom@example.com", "subject": "Hi"}
```

Tokens are 32 hex characters, single-use, bound to the exact payload, and
expire after 5 minutes. Replaying a used token re-enters confirmation
instead of sending again; changing the payload is refused.

### mail_forward — soft-gated

Forward an existing message with Mail's native forward verb — sent from the
account that owns the source message, threading headers preserved.

| Param | Type | Notes |
|---|---|---|
| id | string | message id from a search result |
| to | string | recipient address |
| comment | string? | optional text placed above the forwarded content |
| confirmation_token | string? | as above |

### mail_reply — soft-gated

Reply with Mail's native reply verb; recipients come from the original
message, threading headers preserved.

| Param | Type | Notes |
|---|---|---|
| id | string | message id from a search result |
| body | string | plain-text reply body |
| confirmation_token | string? | as above |

## Messages

Message history is read from SQLite through `sqlite3`. The default source is
the live `~/Library/Messages/chat.db` (needs Full Disk Access for the
process running the server). An operator can point the tools at another
SQLite file instead — typically the custodian mirror at
`~/.personai/state/chat/mirror.db`, a 0600 plain file read with no TCC
grant at all (same schema — it is a `sqlite3 .backup` of `chat.db`, so only
the path changes).

Data-source precedence (first non-empty wins):

1. `--messages-chat-db <path>` CLI flag
2. `MCP_MACOS_CHAT_DB` environment variable
3. `messages.chat_db` in `state_dir/mcp-macos.json`, e.g.
   `{"messages":{"chat_db":"/Users/you/.personai/state/chat/mirror.db"}}`
   (`~/…` expands against `$HOME`)
4. default `~/Library/Messages/chat.db` (live)

Provenance: every Messages response carries `source` — `"live"` for the
default `chat.db`, `"mirror"` for any other configured path. Mirror
responses also carry the snapshot age: `data_as_of` (RFC3339 UTC — the
custodian's `mirror.json` `at` when present, else the database file's
mtime). The index tools (`messages_sync`, `messages_search`) already use
`data_as_of` for their own watermark, so on those the mirror snapshot stamp
is `source_data_as_of`. Never present mirror data as live: if `source` is
`"mirror"`, say the data is from a snapshot and cite `data_as_of`.

Read gate: with `read_gate.messages = "ask"` (or `"strict"`) in
`state_dir/mcp-macos.json`, `messages_read`, `messages_attachments`,
`messages_search`, `messages_chats` and `messages_unread` check the scope
against `read-allowlist.txt` before executing. Out-of-scope `ask` calls do
not execute: they return `{"status":"approval_required","approval_id":…,
"payload":…,"scope":…,"fix":…}`, the human answers out-of-band, and the
agent re-invokes with the identical payload plus `approval_id`. See
[safety.md](safety.md#read-escalation-gate-allow--ask--deny--messages).
Default (`auto`) is unchanged. Each gated tool below accepts an optional
`approval_id` parameter for that re-invocation.

### messages_read — auto (or ask/strict under read_gate)

Reads the configured Messages source via `sqlite3` — default
`~/Library/Messages/chat.db` (needs Full Disk Access), or a configured
mirror (plain file, no TCC grant). Newest first.

| Param | Type | Notes |
|---|---|---|
| chat | string? | matches chat id, display name, or participant handle |
| limit / offset | u32? | default 20 / hard max 100 |
| approval_id | string? | id from a previous `approval_required` response (read gate only) |

```json
{"total": 5, "source": "live", "messages": [
  {"from": "+15550001111", "direction": "in", "text": "Call me",
   "date": "2026-08-19T12:00:00Z"}]}
```

A mirror source adds `"data_as_of": "2027-01-01T00:51:18Z"` (plus
`"source": "mirror"`).

`direction` is `in`/`out`; outgoing rows report `from: "me"`.
Attachment-only messages have empty `text`. Tapback/reaction stubs are
excluded by default. Stored text cannot corrupt the response envelope —
control characters are sanitized server-side.

### messages_chats — auto

List chats, most recent first. THE way to resolve "send to NAME" into a
concrete handle before `messages_send`, and the way to tell a group from an
individual.

```json
{"total": 12, "source": "live", "chats": [
  {"identifier": "chat-9", "display_name": "Weekend Crew", "service": "iMessage",
   "handle": "+15550001111", "message_count": 421,
   "last_activity": "2026-08-24T01:00:00Z",
   "is_group": true, "participants": ["+1555…", "+1425…"], "participant_count": 5}]}
```

`participants` is capped at 8; `participant_count` is the real number.
Mirror sources add `data_as_of`.

### messages_sync — auto

Mirror Messages history — the configured source, live chat.db or mirror —
into `state_dir/index.db` for instant full-text search. Incremental by the
monotone message ROWID (batched 2 000 rows per sqlite call, ~20 s budget,
resumable — rerun until `truncated` disappears). Tapback stubs are excluded
at the source.

| Param | Type | Notes |
|---|---|---|
| full | bool? | rebuild from scratch (heals edited/deleted drift) |

```json
{"synced": 127467, "batches": 64, "total_indexed": 347467,
 "data_as_of": "2026-08-25T16:58:55Z", "duration_ms": 8175,
 "source": "live"}
```

`data_as_of` is the newest synced message date. `source` is `"live"` or
`"mirror"`; a mirror also reports `source_data_as_of` (the snapshot time).
The source is remembered with the index watermark, so `messages_search`
echoes it.

### messages_search — auto

FTS5 over the mirrored corpus. The query matches as a literal phrase
(special characters cannot break it). Results carry bounded snippets —
follow up with `messages_read(chat=…)`.

| Param | Type | Notes |
|---|---|---|
| query | string | required, non-blank |
| chat | string? | scope to one chat identifier/handle |
| limit / offset | u32? | default 20 / 0, max 100 |
| approval_id | string? | id from a previous `approval_required` response (read gate only) |

```json
{"total": 94, "results": [
  {"chat": "+1425…", "from": "me", "direction": "out",
   "date": "2026-06-06T20:11:00Z", "snippet": "just be at the [hackathon] …"}],
 "data_as_of": "241067", "source": "live"}
```

`data_as_of` is the sync watermark — cite it as your coverage window.
`source` (and `source_data_as_of` for mirrors) is carried over from the
last `messages_sync`.

### messages_unread — auto

Per-chat unread counts (`is_from_me=0 AND is_read=0`), heaviest first.
Read from the configured source (live chat.db or a mirror); the response
carries `source` and, for mirrors, `data_as_of`. The input for digests.

| Param | Type | Notes |
|---|---|---|
| limit | u32? | max chats, default 20, max 100 |
| approval_id | string? | id from a previous `approval_required` response (read gate only) |

```json
{"total": 2, "source": "live", "chats": [
  {"chat": "chat-9", "display_name": "Weekend Crew", "unread": 5,
   "last_activity": "2026-08-24T01:00:00Z"}]}
```

### messages_attachments — auto

Attachment METADATA only (name/mime/bytes/date), optionally scoped to one
chat. Content stays on disk. Response carries `source` and, for mirrors,
`data_as_of`.

| Param | Type | Notes |
|---|---|---|
| chat | string? | scope to one chat identifier/handle |
| limit / offset | u32? | default 20 / 0, max 100 |
| approval_id | string? | id from a previous `approval_required` response (read gate only) |

```json
{"total": 1, "attachments": [
  {"name": "offer.pdf", "mime": "application/pdf",
   "bytes": 182044, "date": "2026-08-01T12:00:00Z", "chat": "a@x"}]}
```

### messages_send — soft-gated

Same flow as `mail_send`: `{to, body}` → confirmation token → execute.
`to` is a participant handle (phone number or email). Action name:
`messages.send`. The send walks every enabled service until the handle
resolves and reports which service sent.

Optional recipient allowlist: `state_dir/messages-send-allowlist.json`
(JSON array of handles). When non-empty, recipients outside it are refused
before the gate — see [safety.md](safety.md).

## Contacts

### contacts_search — auto

Search macOS Contacts (**read-only**): case-insensitive substring over name,
organization, and email addresses; an empty query lists the directory. Use
it to resolve "email Mom" / "text Sam" into concrete addresses and handles.

| Param | Type | Notes |
|---|---|---|
| query | string? | substring; empty = directory census |
| limit / offset | u32? | default 20 / 0, max 100 |

```json
{"total": 2, "contacts": [
  {"id": "A1B2", "name": "Ada Lovelace", "organization": "Analytical Engine",
   "emails": ["ada@example.com"], "phones": ["+15550001111"]}]}
```

## Reminders

### reminders_list_lists — auto

```json
{"lists": ["Reminders", "Work"]}
```

### reminders_read — auto

| Param | Type | Notes |
|---|---|---|
| list | string? | filter to one list name |
| include_completed | bool? | default false |
| limit / offset | u32? | default 20 / 0, max 100 |

```json
{"total": 3, "reminders": [
  {"id": "x-apple-reminder://…", "name": "Submit forms", "due": "2026-08-26T09:00:00Z",
   "body": "", "priority": 0, "completed": false}]}
```

### reminders_create — soft-gated

`{name, list?, due?, notes?}` → confirmation → `{"status": "created",
"name": "…"}`. Action: `reminders.create`.

### reminders_complete — soft-gated

`{id}` → confirmation → `{"status": "completed", "id": "…"}`.
Action: `reminders.complete`.

## Calendar

### calendar_list — auto

```json
{"calendars": ["Home", "Work"]}
```

### calendar_read — auto

| Param | Type | Notes |
|---|---|---|
| start | ISO 8601 | inclusive range start on event start date |
| end | ISO 8601 | exclusive range end |
| limit / offset | u32? | default 20 / hard max 100 |

```json
{"total": 2, "events": [
  {"id": "E1A2…", "title": "Acme phone screen",
   "start": "2026-08-21T14:00:00Z", "end": "2026-08-21T14:30:00Z",
   "calendar": "Home"}]}
```

### calendar_create — soft-gated

`{title, start, end, calendar?, location?, notes?}` → confirmation →
`{"status": "created", "id": "…", "calendar": "…"}`. `calendar` defaults
to the first calendar and the response reports which one was used.
Action: `calendar.create`.

### calendar_update — soft-gated

`{id, title?, start?, end?, location?, notes?}` → confirmation →
`{"status": "updated", "id": "…"}`. Only provided fields change.
Action: `calendar.update`.

### calendar_delete — soft-gated

`{id}` → confirmation → `{"status": "deleted", "id": "…"}`. Marks the
event deleted — recoverable in Calendar's UI. Action: `calendar.delete`.

## Notifications

### notifications_post — auto

`{title, message, subtitle?}` →

```json
{"status": "posted", "title": "personai"}
```

## Clipboard

### clipboard_get — auto

```json
{"text": "current clipboard contents"}
```

### clipboard_set — auto

`{text}` → `{"status": "set"}`.

## Permissions doctor

### permissions_check — auto, always available

Probes Automation permission for Mail, Calendar, Messages with minimal
read-only scripts.

```json
{"ok": true, "permissions": [
  {"app": "Mail", "ok": true},
  {"app": "Calendar", "ok": true},
  {"app": "Messages", "ok": true}]}
```

On denial the entry carries `fix` with exact System Settings guidance:

```json
{"app": "Calendar", "ok": false,
 "error": "permission denied: …",
 "fix": "Automation permission missing or revoked. Fix: System Settings > Privacy & Security > Automation > …"}
```

## Error shape

Tool-level failures return HTTP-200 text payloads so agents always get
structured output:

```json
{"error": "osascript timed out after 30s"}
{"error": "permission denied: …", "fix": "System Settings > Privacy & Security > …"}
{"error": "gate error: confirmation_token does not match this payload: a token authorizes exactly one action and one payload — re-invoke without confirmation_token to request a fresh confirmation"}
```
