//! Read escalation gate: allow / ask / deny tiers, one-shot payload-bound
//! approvals, durable allowlist + audit, non-blocking approver contract.

use async_trait::async_trait;
use mcp_macos::approvals::{GateDecision, ReadGate, ReadMode, messages_scope, scope_matches};
use mcp_macos::approver::{ApprovalRequest, Approver, Decision, FileApprover};
use mcp_macos::{
    EnabledTools, MacosServer, MessagesAttachmentsParams, MessagesReadParams, MessagesSearchParams,
    MessagesUnreadParams,
};
use rmcp::handler::server::wrapper::Parameters;
use serde_json::{Value, json};
use std::path::Path;
use std::sync::Arc;

type Dir = tempfile::TempDir;

fn gate(dir: &Dir, mode: ReadMode) -> ReadGate {
    ReadGate::with_parts(
        "messages",
        mode,
        dir.path().to_path_buf(),
        Arc::new(FileApprover::new(dir.path().join("approvals"))),
        Vec::new(),
    )
}

fn respond(d: GateDecision) -> Value {
    match d {
        GateDecision::Respond(v) => v,
        GateDecision::Execute => panic!("expected Respond(resp), got Execute"),
    }
}

fn answer(dir: &Dir, id: &str, decision: Decision) {
    FileApprover::write_answer_in(&dir.path().join("approvals"), id, decision).unwrap();
}

fn audit_lines(dir: &Dir) -> Vec<Value> {
    std::fs::read_to_string(dir.path().join("read-audit.jsonl"))
        .unwrap_or_default()
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect()
}

fn write_allowlist(dir: &Dir, body: &str) {
    std::fs::write(dir.path().join("read-allowlist.txt"), body).unwrap();
}

fn payload(chat: &str) -> Value {
    json!({ "chat": chat, "limit": null, "offset": null })
}

#[tokio::test]
async fn auto_mode_is_a_noop() {
    let dir = tempfile::tempdir().unwrap();
    let mut g = gate(&dir, ReadMode::Auto);
    for call in [None, Some("deadbeef")] {
        let d = g
            .check("messages_read", "messages:read:Mom", &payload("Mom"), call)
            .await;
        assert!(matches!(d, GateDecision::Execute));
    }
    assert!(!dir.path().join("read-audit.jsonl").exists());
    assert!(!dir.path().join("read-allowlist.txt").exists());
    assert!(!dir.path().join("approvals").exists());
    assert!(!dir.path().join("read-approvals.messages.json").exists());
}

#[tokio::test]
async fn default_config_is_auto() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("mcp-macos.json"), "{}").unwrap();
    let g = ReadGate::messages(dir.path());
    assert_eq!(g.mode(), ReadMode::Auto);
}

#[test]
fn scope_matching_is_segment_globs() {
    assert!(scope_matches("messages:read:Mom", "messages:read:Mom"));
    assert!(scope_matches("messages:read:*", "messages:read:Mom"));
    assert!(scope_matches("messages:*:*", "messages:read:Mom"));
    assert!(!scope_matches("messages:read:Mom", "messages:read:Dad"));
    assert!(!scope_matches("messages:read:*", "messages:read:Mom:extra"));
    assert_eq!(messages_scope("read", Some(" Mom ")), "messages:read:Mom");
    assert_eq!(messages_scope("read", None), "messages:read:*");
    assert_eq!(
        messages_scope("attachments", Some("")),
        "messages:attachments:*"
    );
}

#[tokio::test]
async fn ask_mode_escalates_and_publishes_request() {
    let dir = tempfile::tempdir().unwrap();
    let mut g = gate(&dir, ReadMode::Ask);
    let p = payload("Mom");
    let v = respond(
        g.check("messages_read", "messages:read:Mom", &p, None)
            .await,
    );
    assert_eq!(v["status"], "approval_required", "{v}");
    let id = v["approval_id"].as_str().unwrap();
    assert_eq!(id.len(), 32);
    assert!(id.chars().all(|c| c.is_ascii_hexdigit()));
    assert_eq!(v["payload"], p);
    assert_eq!(v["scope"], "messages:read:Mom");
    assert_eq!(v["tool"], "messages_read");
    assert!(v["fix"].as_str().unwrap().contains(id));
    assert!(v["preview"].as_str().unwrap().chars().count() <= 400);

    let req_path = dir
        .path()
        .join("approvals")
        .join(format!("{id}.request.json"));
    assert!(req_path.exists());
    let req: Value = serde_json::from_str(&std::fs::read_to_string(req_path).unwrap()).unwrap();
    assert_eq!(req["tool"], "messages_read");
    assert_eq!(req["args"], p);
    assert_eq!(req["scope"], "messages:read:Mom");
    assert!(req["expires_at_unix"].as_u64().unwrap() > req["created_at_unix"].as_u64().unwrap());
    assert!(
        !dir.path()
            .join("approvals")
            .join(format!("{id}.answer.json"))
            .exists()
    );

    let lines = audit_lines(&dir);
    assert_eq!(lines.len(), 1);
    assert_eq!(lines[0]["tool"], "messages_read");
    assert_eq!(lines[0]["scope"], "messages:read:Mom");
    assert_eq!(lines[0]["verdict"], "asked");
    assert!(lines[0]["timestamp"].as_str().unwrap().ends_with('Z'));
    assert!(lines[0]["timestamp_unix"].as_u64().unwrap() > 0);
}

#[tokio::test]
async fn unanswered_approval_is_pending_not_executed() {
    let dir = tempfile::tempdir().unwrap();
    let mut g = gate(&dir, ReadMode::Ask);
    let p = payload("Mom");
    let esc = respond(
        g.check("messages_read", "messages:read:Mom", &p, None)
            .await,
    );
    let id = esc["approval_id"].as_str().unwrap().to_string();
    let pending = respond(
        g.check("messages_read", "messages:read:Mom", &p, Some(&id))
            .await,
    );
    assert_eq!(pending["status"], "approval_pending", "{pending}");
    assert_eq!(pending["approval_id"], id);
    assert!(pending["fix"].as_str().unwrap().contains("allow_once"));
    // No verdict was recorded yet, so the only audit line is the escalation.
    assert_eq!(audit_lines(&dir).len(), 1);
}

#[tokio::test]
async fn allow_once_executes_and_is_single_use() {
    let dir = tempfile::tempdir().unwrap();
    let mut g = gate(&dir, ReadMode::Ask);
    let p = payload("Mom");
    let esc = respond(
        g.check("messages_read", "messages:read:Mom", &p, None)
            .await,
    );
    let id = esc["approval_id"].as_str().unwrap().to_string();
    answer(&dir, &id, Decision::AllowOnce);
    let d = g
        .check("messages_read", "messages:read:Mom", &p, Some(&id))
        .await;
    assert!(matches!(d, GateDecision::Execute));
    let lines = audit_lines(&dir);
    assert_eq!(lines.last().unwrap()["verdict"], "allowed_once");

    // Replay of a used id escalates again with a fresh id; never executes.
    let replay = respond(
        g.check("messages_read", "messages:read:Mom", &p, Some(&id))
            .await,
    );
    assert_eq!(replay["status"], "approval_required", "{replay}");
    let fresh = replay["approval_id"].as_str().unwrap();
    assert_ne!(fresh, id);
    assert!(replay["note"].as_str().unwrap().contains("used"));
    // Scope was NOT durably allowed.
    assert!(!dir.path().join("read-allowlist.txt").exists());
}

#[tokio::test]
async fn always_allow_appends_readable_allowlist_line() {
    let dir = tempfile::tempdir().unwrap();
    let mut g = gate(&dir, ReadMode::Ask);
    let p = payload("Mom");
    let esc = respond(
        g.check("messages_read", "messages:read:Mom", &p, None)
            .await,
    );
    let id = esc["approval_id"].as_str().unwrap().to_string();
    answer(&dir, &id, Decision::AlwaysAllow);
    let d = g
        .check("messages_read", "messages:read:Mom", &p, Some(&id))
        .await;
    assert!(matches!(d, GateDecision::Execute));
    let allow = std::fs::read_to_string(dir.path().join("read-allowlist.txt")).unwrap();
    assert_eq!(allow.trim(), "messages:read:Mom");
    assert_eq!(
        audit_lines(&dir).last().unwrap()["verdict"],
        "always_allowed"
    );

    // Next call for the same scope executes with no prompt; other chats still ask.
    let d = g
        .check("messages_read", "messages:read:Mom", &p, None)
        .await;
    assert!(matches!(d, GateDecision::Execute));
    let other = respond(
        g.check("messages_read", "messages:read:Dad", &payload("Dad"), None)
            .await,
    );
    assert_eq!(other["status"], "approval_required");
    // Revoking is deleting the line.
    write_allowlist(&dir, "");
    let again = respond(
        g.check("messages_read", "messages:read:Mom", &p, None)
            .await,
    );
    assert_eq!(again["status"], "approval_required");
}

#[tokio::test]
async fn deny_answer_refuses_never_executes() {
    let dir = tempfile::tempdir().unwrap();
    let mut g = gate(&dir, ReadMode::Ask);
    let p = payload("Mom");
    let esc = respond(
        g.check("messages_read", "messages:read:Mom", &p, None)
            .await,
    );
    let id = esc["approval_id"].as_str().unwrap().to_string();
    answer(&dir, &id, Decision::Deny);
    let v = respond(
        g.check("messages_read", "messages:read:Mom", &p, Some(&id))
            .await,
    );
    assert_eq!(v["status"], "denied", "{v}");
    assert_eq!(v["verdict"], "denied");
    assert!(v["fix"].is_string());
    assert_eq!(audit_lines(&dir).last().unwrap()["verdict"], "denied");
    assert!(!dir.path().join("read-allowlist.txt").exists());
}

#[tokio::test]
async fn payload_mismatch_refused_and_original_still_runnable() {
    let dir = tempfile::tempdir().unwrap();
    let mut g = gate(&dir, ReadMode::Ask);
    let approved = payload("Mom");
    let esc = respond(
        g.check("messages_read", "messages:read:Mom", &approved, None)
            .await,
    );
    let id = esc["approval_id"].as_str().unwrap().to_string();
    answer(&dir, &id, Decision::AllowOnce);

    let tampered = payload("Dad");
    let v = respond(
        g.check("messages_read", "messages:read:Mom", &tampered, Some(&id))
            .await,
    );
    assert_eq!(v["status"], "denied", "{v}");
    assert_eq!(v["verdict"], "denied_payload_mismatch");
    assert!(v["fix"].as_str().unwrap().contains("identical payload"));

    // The approval was not consumed: the approved payload still runs.
    let d = g
        .check("messages_read", "messages:read:Mom", &approved, Some(&id))
        .await;
    assert!(matches!(d, GateDecision::Execute));
}

#[tokio::test]
async fn unknown_id_is_pending_and_expired_id_requests_fresh_approval() {
    let dir = tempfile::tempdir().unwrap();
    let p = payload("Mom");
    let minted = {
        let mut g = gate(&dir, ReadMode::Ask);
        // A well-formed id the server never minted: no answer exists, so the
        // call stays pending — nothing executes without an approver verdict.
        let v = respond(
            g.check("messages_read", "messages:read:Mom", &p, Some("abc123"))
                .await,
        );
        assert_eq!(v["status"], "approval_pending", "{v}");
        let esc = respond(
            g.check("messages_read", "messages:read:Mom", &p, None)
                .await,
        );
        assert_eq!(esc["status"], "approval_required", "{esc}");
        esc["approval_id"].as_str().unwrap().to_string()
    };
    // Expire the minted token on disk and rebuild the gate (server restart).
    let store = dir.path().join("read-approvals.messages.json");
    let mut tokens: Value =
        serde_json::from_str(&std::fs::read_to_string(&store).unwrap()).unwrap();
    let expired_id = minted;
    assert!(
        tokens
            .as_array()
            .unwrap()
            .iter()
            .any(|t| t["token"] == expired_id.as_str())
    );
    answer(&dir, &expired_id, Decision::AllowOnce);
    tokens[0]["expires_at_unix"] = json!(1);
    std::fs::write(&store, serde_json::to_string_pretty(&tokens).unwrap()).unwrap();

    let mut g2 = gate(&dir, ReadMode::Ask);
    let v = respond(
        g2.check("messages_read", "messages:read:Mom", &p, Some(&expired_id))
            .await,
    );
    assert_eq!(v["status"], "approval_required", "{v}");
    assert_ne!(v["approval_id"].as_str().unwrap(), expired_id);
}

#[tokio::test]
async fn deny_scope_refuses_and_never_prompts() {
    let dir = tempfile::tempdir().unwrap();
    write_allowlist(&dir, "# policy\n!messages:read:Secret\nmessages:read:*\n");
    let mut g = gate(&dir, ReadMode::Ask);
    let v = respond(
        g.check(
            "messages_read",
            "messages:read:Secret",
            &payload("Secret"),
            None,
        )
        .await,
    );
    assert_eq!(v["status"], "denied", "{v}");
    assert_eq!(v["verdict"], "denied_by_policy");
    assert!(v["fix"].as_str().unwrap().contains("denied by policy"));
    assert!(!dir.path().join("approvals").exists(), "must not prompt");
    assert_eq!(
        audit_lines(&dir).last().unwrap()["verdict"],
        "denied_by_policy"
    );

    // Config deny scopes behave identically.
    let mut g2 = ReadGate::with_parts(
        "messages",
        ReadMode::Ask,
        dir.path().to_path_buf(),
        Arc::new(FileApprover::new(dir.path().join("approvals"))),
        vec!["messages:attachments:*".to_string()],
    );
    let v = respond(
        g2.check(
            "messages_attachments",
            "messages:attachments:Mom",
            &payload("Mom"),
            None,
        )
        .await,
    );
    assert_eq!(v["verdict"], "denied_by_policy");

    // Wildcard allow still auto-executes non-denied chats.
    let d = g
        .check("messages_read", "messages:read:Mom", &payload("Mom"), None)
        .await;
    assert!(matches!(d, GateDecision::Execute));
    assert_eq!(audit_lines(&dir).last().unwrap()["verdict"], "allowed_auto");
}

#[tokio::test]
async fn strict_mode_refuses_outside_allowlist_without_prompting() {
    let dir = tempfile::tempdir().unwrap();
    write_allowlist(&dir, "messages:read:Mom\n");
    let mut g = gate(&dir, ReadMode::Strict);
    let v = respond(
        g.check("messages_read", "messages:read:Dad", &payload("Dad"), None)
            .await,
    );
    assert_eq!(v["status"], "denied", "{v}");
    assert_eq!(v["verdict"], "denied_strict");
    assert!(v["fix"].as_str().unwrap().contains("read-allowlist.txt"));
    assert!(!dir.path().join("approvals").exists());

    let d = g
        .check("messages_read", "messages:read:Mom", &payload("Mom"), None)
        .await;
    assert!(matches!(d, GateDecision::Execute));
    assert_eq!(audit_lines(&dir).last().unwrap()["verdict"], "allowed_auto");
}

struct UnreachableApprover;

#[async_trait]
impl Approver for UnreachableApprover {
    async fn publish(&self, _req: &ApprovalRequest) -> Result<(), String> {
        Err("approvals directory is read-only".to_string())
    }
    async fn answer(&self, _id: &str) -> Result<Option<Decision>, String> {
        Ok(None)
    }
}

#[tokio::test]
async fn no_approver_reachable_denies_with_fix_string() {
    let dir = tempfile::tempdir().unwrap();
    let mut g = ReadGate::with_parts(
        "messages",
        ReadMode::Ask,
        dir.path().to_path_buf(),
        Arc::new(UnreachableApprover),
        Vec::new(),
    );
    let v = respond(
        g.check("messages_read", "messages:read:Mom", &payload("Mom"), None)
            .await,
    );
    assert_eq!(v["status"], "denied", "{v}");
    assert_eq!(v["verdict"], "denied_no_approver");
    assert!(v["fix"].as_str().unwrap().contains("approver unavailable"));
    assert_eq!(
        audit_lines(&dir).last().unwrap()["verdict"],
        "denied_no_approver"
    );
}

#[tokio::test]
async fn invalid_approval_id_cannot_escape_the_approvals_dir() {
    let dir = tempfile::tempdir().unwrap();
    let mut g = gate(&dir, ReadMode::Ask);
    let v = respond(
        g.check(
            "messages_read",
            "messages:read:Mom",
            &payload("Mom"),
            Some("../../evil"),
        )
        .await,
    );
    assert_eq!(v["status"], "denied", "{v}");
    assert!(v["fix"].as_str().unwrap().contains("32-hex"));
    assert!(
        FileApprover::write_answer_in(&dir.path().join("approvals"), "../x", Decision::AllowOnce)
            .is_err()
    );
}

#[tokio::test]
async fn file_approver_lists_pending_requests() {
    let dir = tempfile::tempdir().unwrap();
    let approver = FileApprover::new(dir.path().join("approvals"));
    let req = ApprovalRequest {
        id: "00ff".to_string(),
        tool: "messages_read".to_string(),
        args: json!({"chat": "Mom"}),
        scope: "messages:read:Mom".to_string(),
        preview: "messages_read scope=messages:read:Mom args={}".to_string(),
        created_at_unix: 1,
        expires_at_unix: 301,
    };
    approver.publish(&req).await.unwrap();
    assert_eq!(approver.list_pending().len(), 1);
    FileApprover::write_answer_in(approver.dir(), "00ff", Decision::AllowOnce).unwrap();
    assert!(approver.list_pending().is_empty());
    let answer = approver.answer("00ff").await.unwrap();
    assert_eq!(answer, Some(Decision::AllowOnce));
    assert_eq!(approver.answer("beef").await.unwrap(), None);
}

fn server(state_dir: &Path, config: Option<&str>) -> MacosServer {
    std::fs::create_dir_all(state_dir).unwrap();
    if let Some(cfg) = config {
        std::fs::write(state_dir.join("mcp-macos.json"), cfg).unwrap();
    }
    let enabled = EnabledTools::parse("messages").unwrap();
    MacosServer::new_with_tools(
        state_dir.to_path_buf(),
        enabled,
        mcp_macos::policy::MailPolicy::default(),
        mcp_macos::policy::EffectiveScope::open(),
    )
}

fn read_params(chat: &str, approval_id: Option<&str>) -> MessagesReadParams {
    serde_json::from_value(json!({
        "chat": chat,
        "limit": 5,
        "approval_id": approval_id,
    }))
    .unwrap()
}

#[tokio::test]
async fn server_ask_mode_escalates_reads_before_touching_any_transport() {
    let dir = tempfile::tempdir().unwrap();
    let s = server(dir.path(), Some(r#"{"read_gate":{"messages":"ask"}}"#));
    let out = s.messages_read(Parameters(read_params("Mom", None))).await;
    let v: Value = serde_json::from_str(&out).unwrap();
    assert_eq!(v["status"], "approval_required", "{out}");
    let id = v["approval_id"].as_str().unwrap().to_string();
    assert_eq!(v["payload"]["chat"], "Mom");
    assert_eq!(v["payload"]["limit"], 5);
    assert!(v["payload"].get("approval_id").is_none());

    // Re-invoking with the id while no human answered: pending, still no read.
    let pending: Value = serde_json::from_str(
        &s.messages_read(Parameters(read_params("Mom", Some(&id))))
            .await,
    )
    .unwrap();
    assert_eq!(pending["status"], "approval_pending", "{pending}");

    // Human denies -> refused, never executes.
    answer(&dir, &id, Decision::Deny);
    let denied: Value = serde_json::from_str(
        &s.messages_read(Parameters(read_params("Mom", Some(&id))))
            .await,
    )
    .unwrap();
    assert_eq!(denied["status"], "denied", "{denied}");
    assert_eq!(denied["verdict"], "denied");
}

#[tokio::test]
async fn server_ask_mode_covers_all_messages_read_tools() {
    let dir = tempfile::tempdir().unwrap();
    let s = server(dir.path(), Some(r#"{"read_gate":{"messages":"ask"}}"#));

    let attachments: MessagesAttachmentsParams =
        serde_json::from_value(json!({"chat": "Mom", "limit": 3})).unwrap();
    let v: Value =
        serde_json::from_str(&s.messages_attachments(Parameters(attachments)).await).unwrap();
    assert_eq!(v["status"], "approval_required", "{v}");
    assert_eq!(v["scope"], "messages:attachments:Mom");

    let chats: MessagesReadParams = serde_json::from_value(json!({"limit": 3})).unwrap();
    let v: Value = serde_json::from_str(&s.messages_chats(Parameters(chats)).await).unwrap();
    assert_eq!(v["status"], "approval_required", "{v}");
    assert_eq!(v["scope"], "messages:chats:*");

    let unread: MessagesUnreadParams = serde_json::from_value(json!({})).unwrap();
    let v: Value = serde_json::from_str(&s.messages_unread(Parameters(unread)).await).unwrap();
    assert_eq!(v["status"], "approval_required", "{v}");
    assert_eq!(v["scope"], "messages:unread:*");

    let search: MessagesSearchParams =
        serde_json::from_value(json!({"query": "dinner", "chat": "Mom"})).unwrap();
    let v: Value = serde_json::from_str(&s.messages_search(Parameters(search)).await).unwrap();
    assert_eq!(v["status"], "approval_required", "{v}");
    assert_eq!(v["scope"], "messages:search:Mom");
}

#[tokio::test]
async fn server_strict_mode_refuses_without_prompting() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(dir.path()).unwrap();
    std::fs::write(dir.path().join("read-allowlist.txt"), "messages:read:Dad\n").unwrap();
    let s = server(dir.path(), Some(r#"{"read_gate":{"messages":"strict"}}"#));
    let v: Value =
        serde_json::from_str(&s.messages_read(Parameters(read_params("Mom", None))).await).unwrap();
    assert_eq!(v["status"], "denied", "{v}");
    assert_eq!(v["verdict"], "denied_strict");
    assert!(!dir.path().join("approvals").exists());
}
