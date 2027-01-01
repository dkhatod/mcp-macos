//! Allow / ask / deny escalation gate for read tools (Messages first).
//!
//! Modes per group, configured in `<state-dir>/mcp-macos.json` under
//! `read_gate` (default `auto` = today's behaviour: reads execute, no files
//! touched):
//!
//! - `auto`: every read executes, no prompts, no audit.
//! - `ask`: scope in the allowlist -> execute; scope outside -> escalate to
//!   the approver (one-shot, payload-bound id, non-blocking); scope denied ->
//!   refuse with a fix string and never prompt.
//! - `strict`: scope in the allowlist -> execute; everything else refused
//!   with a fix string (never prompts).
//!
//! Durability (all under the state dir):
//! - `read-allowlist.txt`: human-readable scope lines; revoking = deleting a
//!   line. `#` comments and blank lines ignored; a `!scope` line is an
//!   explicit deny.
//! - `read-audit.jsonl`: append-only one JSON object per decision
//!   `{timestamp, timestamp_unix, tool, scope, verdict}`.
//! - `read-approvals.<group>.json`: the shared `SoftGate` token store
//!   (payload-bound, single-use, 5-minute TTL).

use crate::approver::{
    ApprovalRequest, Approver, Decision, FileApprover, MAX_PREVIEW_CHARS, now_unix,
};
use personai_core::safety::{GateOutcome, SoftGate};
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::sync::Arc;

/// Approval id lifetime: matches `personai_core::safety` SoftGate TTL.
pub const APPROVAL_TTL_SECS: u64 = 300;

/// How a read group treats reads outside its allowlist.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ReadMode {
    /// Today's behaviour: reads execute automatically, no prompts, no audit.
    #[default]
    Auto,
    /// Escalate out-of-scope reads to the human approver.
    Ask,
    /// Refuse out-of-scope reads (never prompt).
    Strict,
}

impl ReadMode {
    pub fn parse(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "auto" => Some(Self::Auto),
            "ask" => Some(Self::Ask),
            "strict" => Some(Self::Strict),
            _ => None,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::Ask => "ask",
            Self::Strict => "strict",
        }
    }
}

/// Read-gate settings from `mcp-macos.json`:
/// `{"read_gate":{"messages":"ask"},"read_deny":{"messages":["messages:read:Secret"]}}`.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ReadGateConfig {
    pub messages: ReadMode,
    pub deny: Vec<String>,
}

impl ReadGateConfig {
    /// Loads the read gate settings from `<state_dir>/mcp-macos.json`.
    /// Missing file or missing keys = `auto` with no deny scopes.
    pub fn load(state_dir: &Path) -> Self {
        let cfg_path = state_dir.join("mcp-macos.json");
        let (_policy, server_cfg, warnings) =
            crate::policy::MailPolicy::load_with_config(None, None, &cfg_path);
        for w in warnings {
            eprintln!("warning: {w}");
        }
        server_cfg.read_gate
    }

    /// Applies one top-level config entry (`read_gate` / `read_deny`) onto
    /// `cfg`. Unknown modes/scopes are warned about and ignored, never fatal.
    pub fn apply_config_entry(
        key: &str,
        val: &Value,
        cfg: &mut ReadGateConfig,
        warnings: &mut Vec<String>,
    ) {
        match key {
            "read_gate" => {
                let Some(obj) = val.as_object() else {
                    warnings.push(
                        "config: 'read_gate' must be an object keyed by group; ignored".to_string(),
                    );
                    return;
                };
                for (group, mode) in obj {
                    let Some(parsed) = mode.as_str().and_then(ReadMode::parse) else {
                        warnings.push(format!(
                            "config: 'read_gate.{group}' must be auto|ask|strict; ignored"
                        ));
                        continue;
                    };
                    match group.as_str() {
                        "messages" => cfg.messages = parsed,
                        other => warnings
                            .push(format!("config: unknown read_gate group '{other}' ignored")),
                    }
                }
            }
            "read_deny" => {
                let Some(obj) = val.as_object() else {
                    warnings.push(
                        "config: 'read_deny' must be an object keyed by group; ignored".to_string(),
                    );
                    return;
                };
                for (group, scopes) in obj {
                    let Some(items) = scopes.as_array() else {
                        warnings.push(format!(
                            "config: 'read_deny.{group}' must be an array of scope strings; ignored"
                        ));
                        continue;
                    };
                    match group.as_str() {
                        "messages" => {
                            for item in items {
                                match item.as_str().map(str::trim).filter(|s| !s.is_empty()) {
                                    Some(scope) => cfg.deny.push(scope.to_string()),
                                    None => warnings.push(
                                        "config: 'read_deny.messages' entries must be non-empty scope strings; ignored".to_string(),
                                    ),
                                }
                            }
                        }
                        other => warnings
                            .push(format!("config: unknown read_deny group '{other}' ignored")),
                    }
                }
            }
            _ => {}
        }
    }
}

/// The outcome of a read-gate check.
#[derive(Debug, Clone)]
pub enum GateDecision {
    /// Authorized: run the tool body.
    Execute,
    /// Do not execute: return this bounded JSON object to the caller
    /// (approval_required / approval_pending / denied / error, each with a
    /// `fix` string).
    Respond(Value),
}

/// Builds the scope string for a Messages read: `messages:<kind>:<chat|*>`.
/// An absent or blank chat selector is the whole-history scope `*`.
pub fn messages_scope(kind: &str, chat: Option<&str>) -> String {
    let sel = chat.map(str::trim).filter(|c| !c.is_empty()).unwrap_or("*");
    format!("messages:{kind}:{sel}")
}

/// Segment-wise glob match: `pattern` and `scope` split on ':', a `*`
/// pattern segment matches any one scope segment. `messages:read:*` matches
/// `messages:read:Mom`; `messages:*:*` matches every Messages scope.
pub fn scope_matches(pattern: &str, scope: &str) -> bool {
    let p: Vec<&str> = pattern.trim().split(':').collect();
    let s: Vec<&str> = scope.trim().split(':').collect();
    p.len() == s.len()
        && p.iter()
            .zip(s.iter())
            .all(|(pat, seg)| *pat == "*" || pat == seg)
}

/// Escalation gate for one read group. Non-blocking: `check` never awaits a
/// human; escalation publishes a request and returns immediately.
pub struct ReadGate {
    group: String,
    mode: ReadMode,
    state_dir: PathBuf,
    token_path: PathBuf,
    allowlist_path: PathBuf,
    audit_path: PathBuf,
    deny: Vec<String>,
    approver: Arc<dyn Approver>,
    gate: Option<SoftGate>,
}

impl ReadGate {
    /// Production constructor for the Messages group: reads `read_gate` /
    /// `read_deny` from `mcp-macos.json` and uses the file approver at
    /// `<state_dir>/approvals`.
    pub fn messages(state_dir: &Path) -> Self {
        let cfg = ReadGateConfig::load(state_dir);
        let approver = Arc::new(FileApprover::new(state_dir.join("approvals")));
        Self::with_parts(
            "messages",
            cfg.messages,
            state_dir.to_path_buf(),
            approver,
            cfg.deny,
        )
    }

    /// Explicit constructor (tests, future groups): caller supplies mode,
    /// approver, and config deny scopes.
    pub fn with_parts(
        group: &str,
        mode: ReadMode,
        state_dir: PathBuf,
        approver: Arc<dyn Approver>,
        deny: Vec<String>,
    ) -> Self {
        let token_path = state_dir.join(format!("read-approvals.{group}.json"));
        let gate = SoftGate::new(token_path.clone()).ok();
        Self {
            group: group.to_string(),
            mode,
            allowlist_path: state_dir.join("read-allowlist.txt"),
            audit_path: state_dir.join("read-audit.jsonl"),
            state_dir,
            token_path,
            deny,
            approver,
            gate,
        }
    }

    pub fn mode(&self) -> ReadMode {
        self.mode
    }

    pub fn allowlist_path(&self) -> &Path {
        &self.allowlist_path
    }

    pub fn audit_path(&self) -> &Path {
        &self.audit_path
    }

    /// Allowlist lines from `read-allowlist.txt`: `#` comments and blanks
    /// skipped; `!scope` lines are explicit denies, the rest are allows.
    fn allowlist_lines(&self) -> Vec<String> {
        std::fs::read_to_string(&self.allowlist_path)
            .map(|raw| {
                raw.lines()
                    .map(str::trim)
                    .filter(|l| !l.is_empty() && !l.starts_with('#'))
                    .map(str::to_string)
                    .collect()
            })
            .unwrap_or_default()
    }

    /// Denied scopes: config `read_deny` plus `!scope` allowlist lines.
    /// Deny always wins over allow and never prompts.
    pub fn is_denied(&self, scope: &str) -> bool {
        if self.deny.iter().any(|p| scope_matches(p, scope)) {
            return true;
        }
        self.allowlist_lines()
            .iter()
            .filter_map(|l| l.strip_prefix('!'))
            .map(str::trim)
            .any(|p| scope_matches(p, scope))
    }

    /// Whether `scope` is inside the allowlist (and not denied).
    pub fn is_allowed(&self, scope: &str) -> bool {
        if self.is_denied(scope) {
            return false;
        }
        self.allowlist_lines()
            .iter()
            .filter(|l| !l.starts_with('!'))
            .any(|p| scope_matches(p, scope))
    }

    /// "Always allow" durable line edit: append `scope` to the readable
    /// allowlist. Idempotent; revoking is deleting the line.
    pub fn append_allowlist(&self, scope: &str) -> Result<(), String> {
        if !scope.contains(':') || scope.trim().is_empty() {
            return Err(format!("refusing to allow malformed scope {scope:?}"));
        }
        if self.allowlist_lines().iter().any(|l| l == scope.trim()) {
            return Ok(());
        }
        if let Some(parent) = self.allowlist_path.parent() {
            std::fs::create_dir_all(parent)
                .map_err(|e| format!("create {}: {e}", parent.display()))?;
        }
        let mut existing = std::fs::read_to_string(&self.allowlist_path).unwrap_or_default();
        if !existing.is_empty() && !existing.ends_with('\n') {
            existing.push('\n');
        }
        existing.push_str(scope.trim());
        existing.push('\n');
        let tmp = self.allowlist_path.with_extension("txt.tmp");
        std::fs::write(&tmp, existing).map_err(|e| format!("write {}: {e}", tmp.display()))?;
        std::fs::rename(&tmp, &self.allowlist_path)
            .map_err(|e| format!("rename {}: {e}", self.allowlist_path.display()))?;
        Ok(())
    }

    /// Appends one bounded audit record to `read-audit.jsonl`:
    /// `{timestamp, timestamp_unix, tool, scope, verdict, group}`. Audit
    /// write failures are reported on stderr, never turned into an allow.
    fn audit(&self, tool: &str, scope: &str, verdict: &str) {
        let now = now_unix();
        let record = json!({
            "timestamp": rfc3339_utc(now),
            "timestamp_unix": now,
            "group": self.group,
            "tool": tool,
            "scope": scope,
            "verdict": verdict,
        });
        let line = format!("{}\n", record);
        let append = || -> std::io::Result<()> {
            use std::io::Write;
            if let Some(parent) = self.audit_path.parent() {
                std::fs::create_dir_all(parent)?;
            }
            let mut f = std::fs::OpenOptions::new()
                .create(true)
                .append(true)
                .open(&self.audit_path)?;
            f.write_all(line.as_bytes())
        };
        if let Err(e) = append() {
            eprintln!(
                "read-gate audit write failed ({}): {e}",
                self.audit_path.display()
            );
        }
    }

    /// Checks a read call against the mode, allowlist and deny scopes.
    ///
    /// `payload` is the exact tool arguments WITHOUT the approval id;
    /// `approval_id` is the id from a previous `approval_required` response
    /// on re-invocation.
    pub async fn check(
        &mut self,
        tool: &str,
        scope: &str,
        payload: &Value,
        approval_id: Option<&str>,
    ) -> GateDecision {
        if self.mode == ReadMode::Auto {
            return GateDecision::Execute;
        }
        if self.is_denied(scope) {
            self.audit(tool, scope, "denied_by_policy");
            return GateDecision::Respond(self.denied_by_policy(tool, scope));
        }
        if self.is_allowed(scope) {
            self.audit(tool, scope, "allowed_auto");
            return GateDecision::Execute;
        }
        match self.mode {
            ReadMode::Auto => GateDecision::Execute,
            ReadMode::Strict => {
                self.audit(tool, scope, "denied_strict");
                GateDecision::Respond(self.denied_strict(tool, scope))
            }
            ReadMode::Ask => match approval_id.map(str::trim).filter(|s| !s.is_empty()) {
                None => self.escalate(tool, scope, payload, None).await,
                Some(id) => self.resolve(tool, scope, payload, id).await,
            },
        }
    }

    fn denied_by_policy(&self, tool: &str, scope: &str) -> Value {
        json!({
            "status": "denied",
            "error": format!("{tool}: scope '{scope}' is explicitly denied by read-gate policy"),
            "tool": tool,
            "scope": scope,
            "verdict": "denied_by_policy",
            "fix": format!(
                "scope '{scope}' is denied by policy (a '!scope' line in {} or read_deny.messages in {}/mcp-macos.json); it is never sent to the approver. Pick another chat, or ask the human to edit the policy",
                self.allowlist_path.display(),
                self.state_dir.display()
            ),
        })
    }

    fn denied_strict(&self, tool: &str, scope: &str) -> Value {
        json!({
            "status": "denied",
            "error": format!("{tool}: scope '{scope}' is outside the read allowlist (strict mode)"),
            "tool": tool,
            "scope": scope,
            "verdict": "denied_strict",
            "fix": format!(
                "add the line '{scope}' to {} (or set read_gate.messages = \"ask\" in {}/mcp-macos.json to escalate instead of refusing)",
                self.allowlist_path.display(),
                self.state_dir.display()
            ),
        })
    }

    fn escalation_payload(
        &self,
        id: &str,
        tool: &str,
        scope: &str,
        payload: &Value,
        note: Option<&str>,
    ) -> Value {
        let answer_file = format!("{}/approvals/{id}.answer.json", self.state_dir.display());
        let mut out = json!({
            "status": "approval_required",
            "approval_id": id,
            "tool": tool,
            "scope": scope,
            "payload": payload,
            "preview": preview(tool, scope, payload),
            "expires_at_unix": now_unix() + APPROVAL_TTL_SECS,
            "approver": {
                "request_file": format!("{}/approvals/{id}.request.json", self.state_dir.display()),
                "answer_file": answer_file,
                "decisions": ["allow_once", "always_allow", "deny"],
            },
            "fix": format!(
                "human approval required out-of-band: answer with 'mcp-macos --state-dir {} --answer {id} allow_once|always_allow|deny' (or write the answer file), then re-invoke {tool} with the identical payload plus approval_id\"{id}\"",
                self.state_dir.display()
            ),
        });
        if let Some(n) = note
            && let Some(obj) = out.as_object_mut()
        {
            obj.insert("note".to_string(), json!(n));
        }
        out
    }

    /// Mints an approval id bound to this exact payload, publishes the
    /// request to the approver (non-blocking), and returns the escalation
    /// object. No approver reachable -> deny with a fix string.
    async fn escalate(
        &mut self,
        tool: &str,
        scope: &str,
        payload: &Value,
        note: Option<&str>,
    ) -> GateDecision {
        let action = format!("read.{tool}");
        let minted = match self.gate.as_mut() {
            Some(gate) => gate.check(&action, payload, None).await,
            None => {
                self.audit(tool, scope, "denied_no_approver");
                return GateDecision::Respond(json!({
                    "status": "denied",
                    "error": format!("{tool}: approval store {} is unreadable", self.token_path.display()),
                    "tool": tool,
                    "scope": scope,
                    "verdict": "denied_no_approver",
                    "fix": format!(
                        "state-dir approval store {} is not valid JSON; remove or repair it, or set read_gate.messages = \"auto\" in {}/mcp-macos.json",
                        self.token_path.display(),
                        self.state_dir.display()
                    ),
                }));
            }
        };
        let GateOutcome::Confirm { token, .. } = minted.unwrap_or_else(|_e| GateOutcome::Confirm {
            token: String::new(),
            payload: payload.clone(),
        }) else {
            // presented == None always mints a Confirm.
            return GateDecision::Execute;
        };
        if token.is_empty() {
            return GateDecision::Respond(json!({
                "status": "denied",
                "error": format!("{tool}: approval store failed to mint an approval id"),
                "tool": tool,
                "scope": scope,
                "fix": format!("check write permissions on {}", self.token_path.display()),
            }));
        }
        let now = now_unix();
        let req = ApprovalRequest {
            id: token.clone(),
            tool: tool.to_string(),
            args: payload.clone(),
            scope: scope.to_string(),
            preview: preview(tool, scope, payload),
            created_at_unix: now,
            expires_at_unix: now + APPROVAL_TTL_SECS,
        };
        if let Err(e) = self.approver.publish(&req).await {
            self.audit(tool, scope, "denied_no_approver");
            return GateDecision::Respond(json!({
                "status": "denied",
                "error": format!("{tool}: no approver reachable: {e}"),
                "tool": tool,
                "scope": scope,
                "verdict": "denied_no_approver",
                "fix": format!(
                    "approver unavailable ({e}); ensure the approvals directory under {} is writable, or set read_gate.messages = \"auto\" in {}/mcp-macos.json",
                    self.state_dir.display(),
                    self.state_dir.display()
                ),
            }));
        }
        self.audit(tool, scope, "asked");
        GateDecision::Respond(self.escalation_payload(&token, tool, scope, payload, note))
    }

    /// Handles a re-invocation carrying an approval id: reads the human
    /// verdict, verifies payload equality + TTL + single use through the
    /// shared SoftGate, and only then executes. Never blocks.
    async fn resolve(
        &mut self,
        tool: &str,
        scope: &str,
        payload: &Value,
        id: &str,
    ) -> GateDecision {
        let answer = self.approver.answer(id).await;
        match answer {
            Err(e) => {
                self.audit(tool, scope, "denied_invalid_answer");
                GateDecision::Respond(json!({
                    "status": "denied",
                    "error": format!("{tool}: {e}"),
                    "tool": tool,
                    "scope": scope,
                    "verdict": "denied_invalid_answer",
                    "fix": format!(
                        "{e}; pass the 32-hex approval_id from an approval_required response, or write {{\"decision\": \"allow_once\"|\"always_allow\"|\"deny\"}} to {}/approvals/<id>.answer.json (or use mcp-macos --answer <id> allow_once)",
                        self.state_dir.display()
                    ),
                }))
            }
            Ok(None) => GateDecision::Respond(json!({
                "status": "approval_pending",
                "approval_id": id,
                "tool": tool,
                "scope": scope,
                "payload": payload,
                "approver": {
                    "request_file": format!("{}/approvals/{id}.request.json", self.state_dir.display()),
                    "answer_file": format!("{}/approvals/{id}.answer.json", self.state_dir.display()),
                    "decisions": ["allow_once", "always_allow", "deny"],
                },
                "fix": format!(
                    "no human answer yet: answer with 'mcp-macos --state-dir {} --answer {id} allow_once|always_allow|deny' (or write the answer file), then re-invoke {tool} with the identical payload plus approval_id\"{id}\"",
                    self.state_dir.display()
                ),
            })),
            Ok(Some(Decision::Deny)) => {
                self.audit(tool, scope, "denied");
                GateDecision::Respond(json!({
                    "status": "denied",
                    "approval_id": id,
                    "tool": tool,
                    "scope": scope,
                    "verdict": "denied",
                    "error": format!("{tool}: the human denied this read of scope '{scope}'"),
                    "fix": "the human said no; do not retry this approval_id. Ask the human what they want instead, or have them change the answer file before re-invoking",
                }))
            }
            Ok(Some(decision)) => {
                if decision == Decision::AlwaysAllow
                    && let Err(e) = self.append_allowlist(scope)
                {
                    self.audit(tool, scope, "denied_allowlist_write_failed");
                    return GateDecision::Respond(json!({
                        "status": "denied",
                        "approval_id": id,
                        "tool": tool,
                        "scope": scope,
                        "verdict": "denied_allowlist_write_failed",
                        "error": format!("{tool}: could not append scope to allowlist: {e}"),
                        "fix": format!(
                            "add the line '{scope}' to {} manually, or fix write permissions there and re-invoke with the same approval_id",
                            self.allowlist_path.display()
                        ),
                    }));
                }
                let action = format!("read.{tool}");
                let outcome = match self.gate.as_mut() {
                    Some(gate) => gate.check(&action, payload, Some(id)).await,
                    None => Err(personai_core::safety::SafetyError::PayloadMismatch),
                };
                match outcome {
                    Ok(GateOutcome::Execute) => {
                        let verdict = match decision {
                            Decision::AlwaysAllow => "always_allowed",
                            _ => "allowed_once",
                        };
                        self.audit(tool, scope, verdict);
                        GateDecision::Execute
                    }
                    Err(personai_core::safety::SafetyError::PayloadMismatch) => {
                        self.audit(tool, scope, "denied_payload_mismatch");
                        GateDecision::Respond(json!({
                            "status": "denied",
                            "approval_id": id,
                            "tool": tool,
                            "scope": scope,
                            "verdict": "denied_payload_mismatch",
                            "error": format!("{tool}: approval_id {id} does not match this payload — an approval authorizes exactly one payload (the one the human was shown)"),
                            "fix": "re-invoke with the identical payload the request file shows, or drop approval_id to request fresh approval for the new payload",
                        }))
                    }
                    Ok(_) => {
                        // Unknown, expired or already-used id: SoftGate minted
                        // a fresh token. Re-enter escalation with it (no
                        // silent execute, no silent allow).
                        let fresh = match self.gate.as_mut() {
                            Some(gate) => gate.check(&action, payload, None).await,
                            None => return GateDecision::Respond(self.denied_strict(tool, scope)),
                        };
                        let Ok(GateOutcome::Confirm { token, .. }) = fresh else {
                            return GateDecision::Respond(self.denied_strict(tool, scope));
                        };
                        let now = now_unix();
                        let req = ApprovalRequest {
                            id: token.clone(),
                            tool: tool.to_string(),
                            args: payload.clone(),
                            scope: scope.to_string(),
                            preview: preview(tool, scope, payload),
                            created_at_unix: now,
                            expires_at_unix: now + APPROVAL_TTL_SECS,
                        };
                        if let Err(e) = self.approver.publish(&req).await {
                            self.audit(tool, scope, "denied_no_approver");
                            return GateDecision::Respond(json!({
                                "status": "denied",
                                "error": format!("{tool}: no approver reachable: {e}"),
                                "tool": tool,
                                "scope": scope,
                                "fix": format!("ensure the approvals directory under {} is writable", self.state_dir.display()),
                            }));
                        }
                        self.audit(tool, scope, "asked");
                        GateDecision::Respond(self.escalation_payload(
                            &token,
                            tool,
                            scope,
                            payload,
                            Some(&format!(
                                "approval_id {id} was expired, already used, or unknown — fresh approval requested"
                            )),
                        ))
                    }
                    Err(e) => {
                        self.audit(tool, scope, "denied_gate_error");
                        GateDecision::Respond(json!({
                            "status": "denied",
                            "tool": tool,
                            "scope": scope,
                            "error": format!("{tool}: approval gate error: {e}"),
                            "fix": format!("check write permissions on {}", self.token_path.display()),
                        }))
                    }
                }
            }
        }
    }
}

/// Bounded human-readable preview: tool, scope and the args JSON truncated
/// to [`MAX_PREVIEW_CHARS`]. Never message bodies (reads carry selectors).
pub fn preview(tool: &str, scope: &str, payload: &Value) -> String {
    let args = payload.to_string();
    let head: String = args.chars().take(200).collect();
    let ellipsis = if args.chars().count() > 200 {
        "…"
    } else {
        ""
    };
    let full = format!("{tool} scope={scope} args={head}{ellipsis}");
    full.chars().take(MAX_PREVIEW_CHARS).collect()
}

/// Minimal RFC3339 UTC formatter (no chrono dependency).
fn rfc3339_utc(unix: u64) -> String {
    let days = (unix / 86_400) as i64;
    let secs = unix % 86_400;
    let (y, m, d) = civil_from_days(days);
    format!(
        "{:04}-{:02}-{:02}T{:02}:{:02}:{:02}Z",
        y,
        m,
        d,
        secs / 3600,
        (secs % 3600) / 60,
        secs % 60
    )
}

/// Howard Hinnant civil-from-days (days since 1970-01-01 -> y/m/d).
fn civil_from_days(z: i64) -> (i64, u32, u32) {
    let z = z + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    (if m <= 2 { y + 1 } else { y }, m as u32, d as u32)
}
