//! Human approval channel for escalated read tools.
//!
//! The approver is an out-of-band decision point: the server **publishes** a
//! bounded request (tool, exact args, scope, preview) under an approval id
//! and later **reads** the human's verdict. It never blocks the MCP call
//! waiting for a human, and it never lets agent narration decide anything.
//!
//! Contract (a separate signed app implements the same file layout):
//!
//! - Request file: `<state-dir>/approvals/<id>.request.json`
//!   `{id, tool, args, scope, preview, created_at_unix, expires_at_unix}`
//! - Answer file: `<state-dir>/approvals/<id>.answer.json`
//!   `{"decision": "allow_once" | "always_allow" | "deny"}`
//!
//! The file-driven implementation ([`FileApprover`]) is the reference
//! approver; the CLI (`mcp-macos --answer <id> <decision>`) writes the same
//! answer files for a human at a terminal.

use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

/// Preview bound: enough for a human to recognise the request, never a body
/// dump.
pub const MAX_PREVIEW_CHARS: usize = 400;

/// What the approver is asked to decide on. Bounded by construction: the
/// args are the exact tool arguments (already small scalar selectors) and
/// the preview is truncated to [`MAX_PREVIEW_CHARS`].
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ApprovalRequest {
    /// One-shot approval id (the SoftGate token string, 32 hex chars).
    pub id: String,
    /// MCP tool name, e.g. `messages_read`.
    pub tool: String,
    /// The exact arguments the agent must re-present verbatim.
    pub args: serde_json::Value,
    /// The allow/deny scope this request belongs to, e.g.
    /// `messages:read:Mom`.
    pub scope: String,
    /// Human-readable bounded summary (never full message bodies).
    pub preview: String,
    pub created_at_unix: u64,
    pub expires_at_unix: u64,
}

/// What the human may answer.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Decision {
    /// Execute this one call, consume the approval id.
    AllowOnce,
    /// Append the scope to the allowlist and execute this call.
    AlwaysAllow,
    /// Refuse this call and every retry of this approval id.
    Deny,
}

impl Decision {
    pub fn parse(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "allow_once" | "allow-once" | "allow" => Some(Self::AllowOnce),
            "always_allow" | "always-allow" | "always" => Some(Self::AlwaysAllow),
            "deny" | "denied" => Some(Self::Deny),
            _ => None,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::AllowOnce => "allow_once",
            Self::AlwaysAllow => "always_allow",
            Self::Deny => "deny",
        }
    }
}

/// Answer file shape written by the human / signed app / CLI.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct AnswerFile {
    pub decision: Decision,
    #[serde(default)]
    pub answered_at_unix: u64,
}

/// The approval channel. Implementations must be non-blocking: `publish`
/// records the request and returns; `answer` returns `Ok(None)` while no
/// human verdict exists.
#[async_trait]
pub trait Approver: Send + Sync {
    /// Surface a request to the human. An error here means no approver is
    /// reachable — the caller must deny with a fix string, never hang.
    async fn publish(&self, req: &ApprovalRequest) -> Result<(), String>;
    /// Read the human verdict for `id`. `Ok(None)` = still pending.
    async fn answer(&self, id: &str) -> Result<Option<Decision>, String>;
}

/// Approval ids are 32-hex SoftGate tokens. Anything else is refused so an
/// agent-supplied id can never escape the approvals directory.
pub fn valid_id(id: &str) -> bool {
    !id.is_empty() && id.len() <= 64 && id.chars().all(|c| c.is_ascii_hexdigit())
}

/// File-driven approver rooted at `<state-dir>/approvals`.
#[derive(Clone, Debug)]
pub struct FileApprover {
    dir: PathBuf,
}

impl FileApprover {
    pub fn new(dir: PathBuf) -> Self {
        Self { dir }
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }

    pub fn request_file(&self, id: &str) -> PathBuf {
        self.dir.join(format!("{id}.request.json"))
    }

    pub fn answer_file(&self, id: &str) -> PathBuf {
        self.dir.join(format!("{id}.answer.json"))
    }

    /// Writes the human verdict answer file. Idempotent overwrite.
    pub fn write_answer_in(dir: &Path, id: &str, decision: Decision) -> Result<PathBuf, String> {
        if !valid_id(id) {
            return Err(format!(
                "invalid approval id {id:?}: expected the 32-hex approval_id from an approval_required response"
            ));
        }
        std::fs::create_dir_all(dir).map_err(|e| format!("create {}: {e}", dir.display()))?;
        let path = dir.join(format!("{id}.answer.json"));
        let body = AnswerFile {
            decision,
            answered_at_unix: now_unix(),
        };
        write_atomic(
            &path,
            &serde_json::to_string_pretty(&body).map_err(|e| e.to_string())?,
        )?;
        Ok(path)
    }

    /// Requests published with no answer file yet (oldest first).
    pub fn list_pending(&self) -> Vec<ApprovalRequest> {
        let mut out = Vec::new();
        let Ok(rd) = std::fs::read_dir(&self.dir) else {
            return out;
        };
        for entry in rd.flatten() {
            let name = entry.file_name().to_string_lossy().to_string();
            let Some(id) = name.strip_suffix(".request.json") else {
                continue;
            };
            if self.answer_file(id).exists() {
                continue;
            }
            if let Ok(raw) = std::fs::read_to_string(entry.path())
                && let Ok(req) = serde_json::from_str::<ApprovalRequest>(&raw)
            {
                out.push(req);
            }
        }
        out.sort_by_key(|r| (r.created_at_unix, r.id.clone()));
        out
    }
}

#[async_trait]
impl Approver for FileApprover {
    async fn publish(&self, req: &ApprovalRequest) -> Result<(), String> {
        if !valid_id(&req.id) {
            return Err(format!("invalid approval id {:?}", req.id));
        }
        std::fs::create_dir_all(&self.dir)
            .map_err(|e| format!("create {}: {e}", self.dir.display()))?;
        let path = self.request_file(&req.id);
        let body = serde_json::to_string_pretty(req).map_err(|e| e.to_string())?;
        write_atomic(&path, &body)
    }

    async fn answer(&self, id: &str) -> Result<Option<Decision>, String> {
        if !valid_id(id) {
            return Err(format!(
                "invalid approval id {id:?}: expected the 32-hex approval_id from an approval_required response"
            ));
        }
        let path = self.answer_file(id);
        let raw = match std::fs::read_to_string(&path) {
            Ok(r) => r,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(format!("read {}: {e}", path.display())),
        };
        if raw.trim().is_empty() {
            return Ok(None);
        }
        let parsed: AnswerFile = serde_json::from_str(&raw).map_err(|e| {
            format!(
                "malformed answer file {}: {e} (expected {{\"decision\":\"allow_once\"|\"always_allow\"|\"deny\"}})",
                path.display()
            )
        })?;
        Ok(Some(parsed.decision))
    }
}

/// Atomic write: tmp file + rename.
fn write_atomic(path: &Path, body: &str) -> Result<(), String> {
    let tmp = path.with_extension("tmp");
    std::fs::write(&tmp, body).map_err(|e| format!("write {}: {e}", tmp.display()))?;
    std::fs::rename(&tmp, path).map_err(|e| format!("rename {}: {e}", path.display()))?;
    Ok(())
}

pub(crate) fn now_unix() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}
