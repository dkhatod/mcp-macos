# Safety

Two confirmation tiers, identical behavior across every personai server.
Gates live in `personai-core::safety` and are enforced in code — never in
prompts or agent instructions.

## Auto tier

Reads, searches, notifications, clipboard. Execute immediately, but every
result is bounded: metadata-first, page default 20, hard max 100, `total` +
`offset` for paging. No tool returns an unbounded blob.

## Soft gate (send / write actions)

Covered tools and action names:

| Tool | Action | Token store |
|---|---|---|
| `mail_send` | `mail.send` | `<state-dir>/tokens.mail.json` |
| `mail_forward` | `mail.forward` | `<state-dir>/tokens.mail.json` |
| `mail_reply` | `mail.reply` | `<state-dir>/tokens.mail.json` |
| `messages_send` | `messages.send` | `<state-dir>/tokens.messages.json` |
| `calendar_create` | `calendar.create` | `<state-dir>/tokens.calendar.json` |
| `calendar_update` | `calendar.update` | `<state-dir>/tokens.calendar.json` |
| `calendar_delete` | `calendar.delete` | `<state-dir>/tokens.calendar.json` |
| `reminders_create` | `reminders.create` | `<state-dir>/tokens.reminders.json` |
| `reminders_complete` | `reminders.complete` | `<state-dir>/tokens.reminders.json` |

Flow:

1. Agent calls `mail_send {to, subject, body}` with no token.
2. The gate mints a random token, stores `{action, payload, token,
   expires_at_unix, used:false}`, and the tool responds with the **exact
   payload plus the token**. Nothing was sent.
3. The agent shows the payload to the user; the user approves.
4. The agent re-invokes with `confirmation_token` **and the payload the
   user approved**. The gate verifies action + payload equality + TTL +
   unused, marks the token used, and only then does the tool execute.
5. Replay of a used/expired token re-enters step 2 — never a silent resend.
6. Re-invoking with a valid token but a **different payload** is refused
   (`SafetyError::PayloadMismatch`) and nothing executes; the token stays
   unconsumed, so the payload the user actually approved can still run.

Properties:

- Single-use, 5-minute TTL (`TOKEN_TTL_SECS` in core).
- **Payload-bound**: a token authorizes exactly one action *and* one
  payload — the one the user was shown. It is never a capability to change
  a recipient, body, or calendar event after approval.
- Token strings are 32 hex characters (128 bits), short enough to cost an
  agent ~8 tokens of context per confirmation round trip.
- Store is a human-readable JSON file, written atomically (tmp + rename).
- Each gated group owns its own store file; single-use is enforced per
  group, which is the only scope an action name exists in.
- The token generator is clock-seeded and non-cryptographic, which is
  adequate here because the gate is a *consent* mechanism, not a secrecy
  one: any process able to guess the token could equally read the store
  file. Unpredictability buys nothing against the local threat model.

## Recipient allowlist (Messages)

`state_dir/messages-send-allowlist.json` — JSON array of handles. When the
file exists and is non-empty, `messages_send` refuses recipients outside it
BEFORE the soft gate (defense in depth). Missing/empty file = allow all.
Matching: emails lowercase-exact; phones digits-only with a >=7-digit
suffix rule, so formatting differences cannot smuggle a different number.

## Read escalation gate (allow / ask / deny) — Messages

Reads execute automatically by default. A per-group `read_gate` switch in
`state_dir/mcp-macos.json` can require human approval before a read runs:

```json
{"read_gate": {"messages": "ask"},
 "read_deny": {"messages": ["messages:read:Secret"]}}
```

Modes (`read_gate.<group>`, default `auto`):

| Mode | Inside allowlist scope | Outside scope |
|---|---|---|
| `auto` (default) | execute | execute — byte-for-byte today's behaviour, no prompts, no files written |
| `ask` | execute | escalate to the approver (one-shot, payload-bound id) |
| `strict` | execute | refuse with a `fix` string, never prompt |

Deny always wins and never prompts: a scope matching `read_deny.<group>` or
a `!scope` line in the allowlist is refused with a `fix` string in every
non-auto mode. Off by default: with no config the gate returns immediately
and touches no files.

Scopes (Messages): `messages:<kind>:<chat|*>` where kind is `read`,
`attachments`, `search`, `chats`, `unread`; an absent/blank chat selector
is `*`. Allowlist matching is segment-wise glob: `messages:read:*` allows
every chat for `messages_read`, `messages:*:*` allows all Messages reads.
Covered tools: `messages_read`, `messages_attachments`, `messages_search`,
`messages_chats`, `messages_unread` (`messages_sync` writes only the local
index and is not gated).

Files (all under the state dir, human-readable / git-diffable):

- `read-allowlist.txt` — one scope per line; `#` comments and blanks
  ignored; `!scope` lines are explicit denies. "Always allow" appends the
  exact scope line; revoking is **deleting the line**.
- `read-audit.jsonl` — append-only; one JSON object per decision:
  `{"timestamp":"<RFC3339 UTC>","timestamp_unix":N,"group":"messages",
  "tool":"messages_read","scope":"messages:read:Mom","verdict":"asked"}`.
  Verdicts: `allowed_auto`, `asked`, `allowed_once`, `always_allowed`,
  `denied`, `denied_by_policy`, `denied_strict`,
  `denied_payload_mismatch`, `denied_no_approver`, `denied_invalid_answer`,
  `denied_gate_error`, `denied_allowlist_write_failed`. Auto mode writes
  no audit.
- `read-approvals.messages.json` — the shared `SoftGate` token store for
  pending approval ids.

### Ephemeral approval flow

1. Agent calls e.g. `messages_read {chat:"Mom", limit:20}` with no
   `approval_id` and the scope outside the allowlist.
2. The gate does **not** execute. It mints a 32-hex approval id bound to the
   exact payload (shared `SoftGate`), publishes a request to the approver,
   appends `asked` to the audit, and returns promptly with:

   ```json
   {"status":"approval_required","approval_id":"<32 hex>","tool":"messages_read",
    "scope":"messages:read:Mom","payload":{"chat":"Mom","limit":20,"offset":null},
    "preview":"messages_read scope=messages:read:Mom args={…}",
    "expires_at_unix":1700000300,
    "approver":{"request_file":"…/<id>.request.json",
                "answer_file":"…/<id>.answer.json",
                "decisions":["allow_once","always_allow","deny"]},
    "fix":"human approval required out-of-band: …"}
   ```

   The agent's own narration is never an input to this decision; the answer
   comes only from the approver.
3. The human answers out-of-band through the approver (file approver:
   `mcp-macos --state-dir <dir> --answer <id> allow_once|always_allow|deny`,
   or write the `answer_file`; `--pending` lists unanswered requests).
4. The agent re-invokes the tool with the **identical payload** plus
   `approval_id`. The gate reads the verdict:
   - no answer yet → returns `{"status":"approval_pending",…}` promptly
     (never blocks, never executes);
   - `allow_once` → verifies payload equality + TTL + single use via
     `SoftGate`, consumes the id, audits `allowed_once`, executes;
   - `always_allow` → appends the scope line to `read-allowlist.txt`,
     audits `always_allowed`, consumes the id, executes;
   - `deny` → audits `denied`, refuses with `fix`, never executes.
5. Payload-bound: re-invoking with a different payload is refused
   (`denied_payload_mismatch`, same `SafetyError::PayloadMismatch`
   semantics) and the id stays unconsumed for the approved payload. Replay
   of a used/expired/unknown id re-enters step 2 with a fresh id — no silent
   resend. TTL is 5 minutes (`APPROVAL_TTL_SECS`, matching core).
6. No approver reachable (publish fails) → `{"status":"denied",
   "verdict":"denied_no_approver","fix":"…"}`; never hangs, never silently
   allows. Invalid approval ids are refused before any path is touched.

### Approver contract (for the signed app)

An approver implements two operations; the file layout below is the
reference implementation (`crate::approver::FileApprover`) and the contract
a separate signed app must match:

- **Sent** (request file `<state-dir>/approvals/<approval_id>.request.json`,
  written atomically): `{id, tool, args, scope, preview, created_at_unix,
  expires_at_unix}`. `args` is the exact payload the agent must re-present;
  `preview` is bounded to 400 chars and carries selectors only (never
  message bodies). The server never blocks waiting for a response.
- **Answered** (answer file `<state-dir>/approvals/<approval_id>.answer.json`):
  `{"decision":"allow_once"|"always_allow"|"deny"}` (optional
  `answered_at_unix`). The same decisions are exposed over the CLI:
  `mcp-macos --state-dir <dir> --answer <id> <decision>`;
  `mcp-macos --state-dir <dir> --pending` lists unanswered requests.
- **Lifetime**: ids expire after 300 s and are single-use; a stale answer
  file for an expired/used id is ignored because a fresh id is minted.
- **Never** does the server treat a missing/unreadable/malformed answer as
  allow — all three are bounded refusals with a `fix` string.
- **Non-blocking invariant**: the gate lock is taken only for the file
  operations in `ReadGate::check`; the Messages toolset mutex is acquired
  only after the gate allows execution, so no human prompt can ever hold a
  server mutex.

## Hard gate (future)

Irreversible actions — application submissions, deletes — will refuse
without a token minted out-of-band by the user via the CLI:

```
personai-core confirm <action> --secret <s>
```

Reserved for future servers; no mcp-macos v1 tool uses it.

## Permissions (TCC)

macOS gates Apple Events behind per-app Automation grants.

- `permissions_check` probes Mail / Calendar / Messages with minimal
  read-only scripts and reports status plus the fix.
- First run may pop consent prompts — approving them IS the onboarding.
- Revocation at runtime surfaces as `permission-denied` errors carrying a
  `fix` field (see [tools.md](tools.md#error-shape)) instead of cryptic
  AppleEvent codes. Classification lives in
  `personai_core::macos::AppleError::{is_tcc_denial, hint}`.
- `messages_read` reads the live `chat.db` (which needs Full Disk
  Access), or the custodian mirror at `~/.personai/state/chat/mirror.db`
  via `messages.chat_db` / `--messages-chat-db` / `MCP_MACOS_CHAT_DB`
  (no Full Disk Access; `./install.sh` sets this up).

## Extending a gated tool

Three steps, all in the new group's module:

```rust
let payload = json!({ "to": to, "body": body });
match self.check("mygroup.action", &payload, token).await? {
    GateOutcome::Confirm { payload, token } => Ok(confirm_response(payload, token)),
    GateOutcome::Execute => { /* run the real script */ }
}
```

Never execute first and confirm after; never treat a token as a capability
for a different payload.

## Anti-features (binding)

No telemetry. No outbound network from the server. No unbounded results. No
dependency bloat beyond what the features above need.
