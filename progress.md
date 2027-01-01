# progress — mcp-macos

Newest entry on top. Read top-to-bottom to reconstruct state; prepend after
each session. `feature_list.json` is the authoritative feature/status map.

## 2026-12-31 — Released 0.2.0 (grant-scoped permissions)

**Published:** `mcp-macos 0.2.0` on crates.io (`cargo publish`); `main` pushed
to `dkhatod/mcp-macos` at `d36be97`, lightweight tag `v0.2.0` pushed (release
workflow tars `mcp-macos` + `mcp-macosd`). CI runs queued for both.

**Bump touches:** Cargo.toml (+ repository URL fixed to dkhatod), src/lib.rs
version literal, README example, CHANGELOG `[0.2.0] — 2026-12-31`, Cargo.lock.

**Note:** published from a clean `/tmp/pub` clone because a peer session had
an untracked `tests/zz_investigation_bench.rs` in the working tree (left
untouched; peer notified).

## 2026-12-31 — Grant-scoped permissions shipped (Tasks 1–3, Task 7 core) + docs

**Landed:** `86542cf` configurable Messages source with mirror provenance;
`4fdf5dd` custodian productionised (LaunchAgent WatchPaths+StartInterval,
chat allowlist pruning, `--status`, install/uninstall); `a2bcd46`
`mcp-macosd` daemon + `mcp-macos --daemon` unix-socket proxy; `0edfe22` /
`a5f0406` opt-in read escalation gate for Messages + approver contract docs.

**Verification:** `./init.sh` ALL GREEN (new `tests/approvals.rs` 18,
`tests/daemon.rs` 7). Live: custodian snapshot 400,835 rows under launchd,
mirror read from a no-FDA launchd child; daemon served through launchd's
activated socket and the proxy returned an identical `tools/list`.

**Still open:** Mail-side read-gate wiring (seam only — Messages is gated);
Custodian native approver UI (agent in progress); D9 `mail_sync` benchmark
table (`live-acceptance-018`) still never measured. Human steps: install the
daemon (`packaging/install-daemon.sh`), point the client at `mcp-macos
--daemon`, revoke Terminal FDA + Automation + Accessibility, optionally set
`{"read_gate":{"messages":"ask"}}`.

## 2026-12-31 — Task 0 spike PASSED: zero-FDA Messages mirror works

**Observed:** `apps/custodian` (ad-hoc signed, App Sandboxed, powerbox folder
grant on `~/Library/Messages`, temp exception for `/.personai/state/chat/`)
ran `sqlite3 .backup` under launchd — no Terminal attribution, no FDA — and
produced `~/.personai/state/chat/mirror.db` with 400,835 rows, 0600 in a 0700
dir. A no-FDA launchd child read the mirror (400835) while the same context
was denied `chat.db`. Gotchas: sandboxed `NSHomeDirectory()` is the
container (use `getpwuid`), and `.backup` leaves `-wal`/`-shm` to clean.

**Next:** Task 1 — configurable Messages db path (`src/messages_source.rs`, CLI
`--messages-chat-db`, env, config key) so `messages_*` can read the mirror.

## 2026-12-31 — Grant-scoped permissions: research + plan + spike

**State:** planning only; no source changed. `./init.sh` untouched.

**Evidence (three research agents + live probes, all recorded in
docs/research/2026-12-31-tcc-grant-scoping.md):** Terminal holds
`kTCCServiceSystemPolicyAllFiles` (auth_value 2); TCC attaches grants to the
responsible process, so a shell child inherits Terminal FDA while
`open -a` / LaunchAgent launches of a signed .app get their own identity;
self-signed cert keeps the designated requirement stable across rebuilds
(ad-hoc cdhash does not); the only zero-FDA route to chat.db is an App
Sandboxed app with a user-selected folder grant on ~/Library/Messages
(iMCP's pattern). Messages' JXA dictionary exposes chats/participants but no
message text; Shortcuts, Spotlight and IMCore XPC are all closed.

**Written:** docs/superpowers/plans/2026-12-31-grant-scoped-architecture.md
(Tasks 0–6: spike → mirror path indirection → custodian → launchd daemon +
stdio proxy → packaging/signing → docs → acceptance), plus a runnable spike
at apps/custodian (Swift, sandbox entitlements, powersbox bookmark,
sqlite3 .backup → ~/.personai/state/chat/mirror.db).

**Next:** human runs `open -a apps/custodian/build/Custodian.app --args --choose`
then `--snapshot`; result decides Task 2's shape (powerbox vs custodian-holds-FDA).

## 2026-08-31 — Run 6: security gap + docs truthfulness pass

**State:** Security fix landed in `personai-core`, docs re-aligned with the
code. **Released:** `personai-core 0.2.0` and `mcp-macos 0.1.10` published to
crates.io, main + tags v0.2.0 / v0.1.10 pushed.

**Fixed:** soft-gate tokens authorized a payload the user never saw —
`SoftGate::check` now requires the presented payload to equal the stored
one and returns `SafetyError::PayloadMismatch` otherwise (token stays
unconsumed). Tokens are 32 hex chars instead of 256. Guarded end-to-end by
`tests/mail.rs::send_token_cannot_change_payload` and three core safety
tests.

**Docs:** `docs/tools.md` now documents all 30 tools (added mail_config,
mail_forward, mail_reply, messages_chats, contacts_search, reminders_*,
calendar_delete) and fixes `include_snippets` default (false);
`docs/safety.md` + `SECURITY.md` list every gated tool and the payload
binding; README tool table deduped; architecture/development maps and ADRs
8–9 updated.

**Verification:** `./init.sh` green (fmt, clippy --all-targets, tests,
stdio smoke); `personai-core` `cargo test --test safety` 11/11.

**Next:** live acceptance items in feature_list.json; no publishing.

## 2026-08-25 — Run 5: Messages integration (index surface)

**State:** Built TDD-first (8 red-green cycles), committed locally, binary
reinstalled to ~/.cargo/bin (0.1.10, version string now parity-guarded by
tests/version_parity.rs).

**Shipped:** shared INDEX_MIGRATIONS composition; messages_sync
(rowid-watermarked, batched, budgeted, resumable); messages_search (FTS5,
bounded snippets, phrase-escaped MATCH); messages_unread;
messages_attachments (metadata only); tapback exclusion in reads; optional
send allowlist. Live verified on real chat.db: 347,467 msgs indexed,
0 shifted rows after full rebuild, search + scoped Dhruv reads working.

**Root causes fixed this run:** doShellScript CR line endings broke every
Messages mapper since inception; separator-counting ambiguity with empty
fields (fixed via sqlite json_object rows); control-char envelope
corruption (sanitizer + JSON.stringify).

**Verification:** cargo test 140 passed / 0 failed / 4 ignored (live
smokes opt-in via env); fmt + clippy -D warnings clean; ./init.sh green.

**Next:** live acceptance items in feature_list.json (mail D9 benchmarks +
messages scoped spot-checks). No publishing.

Newest entry on top. Read top-to-bottom to reconstruct state; prepend after
each session. `feature_list.json` is the authoritative feature/status map.

## 2026-08-24 — Run 4: local memory layer (0.1.8)

**State:** Built and committed locally; crates.io untouched (path dep on
../personai-core until first publish). Live acceptance pending.

**Shipped:** `mail_sync` tool, `mail_search(source:"index")`, cached
`mail_read` — all over a new SQLite corpus index (`state_dir/index.db`)
built on personai-core 0.2's generic index engine. FTS5 mirror maintained
by triggers; fingerprints detect Apple-id reuse; per-folder commits make
sweeps resumable.

**Verification evidence:** cargo test 97 passed / 1 failed
(`real_messages_read` — pre-existing live chat.db parse failure, reproduced
on pre-change code); clippy `-D warnings` clean; fmt clean. New test suites:
tests/mail_index.rs, tests/mail_search_index.rs, tests/mail_body_cache.rs,
tests/mail_server_index.rs.

## 2026-08-22 — Run 2 complete: all v1 features built and verified

**State:** All plan tasks 6–10 plus spec §11.1 additions implemented,
committed locally (no GitHub remote yet).

**Verification evidence (all green on this machine, macOS arm64):**
- `cargo test`: 10 suites, 35 tests — mock contract tests + real-app
  integration (Mail search over 22k-message inbox, Calendar over 25
  calendars, real chat.db read, live permissions probes).
- `cargo clippy -- -D warnings` clean, `cargo fmt --check` clean.
- stdio smoke: initialize → tools/list returns 14 tools with annotations;
  `--tools mail` returns exactly the mail set; disabled groups refuse calls.

**Key design decisions this run (see git log for detail):**
- Structured results run through JXA (`osascript -l JavaScript`) via new
  `personai-core::macos::{run_jxa_json, JxaTransport}` — the AppleScript
  envelope flattens lists/records and only ever preserved scalars.
- Mail/Calendar reads use bulk metadata fetch + JS filtering; per-item
  `whose()` access re-evaluates queries and times out on large mailboxes.
- Each gated group owns its own token store file
  (`tokens.<group>.json`) under the state dir.

**Blocked / next:**
1. DONE 2026-08-22: published — `personai-core 0.1.0` and `mcp-macos 0.1.0`
   live on crates.io; path dep flipped to `"0.1"`; tags v0.1.0 (push when
   remote exists).
2. Create GitHub remotes and push (CI + release job unexecuted; tags push
   triggers first binary release).
3. E2E release gate in OMP (spec §9.4): "check my email for job
   application updates" and "send this summary to Mom" (soft gate →
   confirm). Real sends were deliberately never exercised during this run.
4. Docs deep-dive in progress: architecture.md + reference-codebase review
   brainstorm (see Docs Review phase).

**Known gaps (accepted for v1):**
- `mail_send` / `messages_send` / calendar writes validated by mock + gate
  unit tests only; script shapes follow documented app object models.
- Release binaries: aarch64 only (documented in README).
