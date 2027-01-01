//! Messages corpus index: the configured SQLite history source (live
//! chat.db by default, or a mirror) → `msg_messages` mirror with FTS5,
//! incremental by the monotone `message.ROWID` watermark.

use personai_core::index::{IndexError, IndexHandle};
use personai_core::macos::{AppleError, AppleTransport};
use serde_json::{Value, json};

use crate::messages_source::MessagesSource;
use crate::util::shell_single_quote;

const SOURCE: &str = "messages";
const SCOPE: &str = "chatdb";
/// Rows per sqlite invocation — bounds pipe size and keeps each spawn well
/// under the transport timeout.
pub const BATCH_ROWS: u32 = 2000;
/// Safety valve: 400 batches ≈ 800k messages per call.
const MAX_BATCHES: usize = 400;
const BUDGET_MS: u64 = 20_000;

struct MsgRow {
    rowid_src: i64,
    chat_identifier: String,
    is_from_me: i64,
    sender: String,
    text: String,
    date_iso: String,
}

fn apple(e: impl std::fmt::Display) -> AppleError {
    AppleError::Transport(e.to_string())
}

/// One batched pull of message metadata newer than `after_rowid`.
/// Tapback/reaction stubs (`associated_message_type != 0`) are excluded at
/// the source — they are metadata noise, not content.
pub fn sync_expr(after_rowid: i64, batch: u32, db: &str) -> String {
    let db = shell_single_quote(db);
    let cmd = format!(
        "sqlite3 {db} \"\
         SELECT json_object(\
           'i', m.ROWID,\
           'c', COALESCE(c.chat_identifier,''),\
           'f', COALESCE(m.is_from_me,0),\
           's', COALESCE(h.id,''),\
           't', REPLACE(REPLACE(COALESCE(m.text,''),char(13),' '),char(10),' '),\
           'd', REPLACE(datetime(m.date/1000000000+978307200,'unixepoch'),' ','T')||'Z') \
         FROM message m \
         LEFT JOIN handle h ON h.ROWID=m.handle_id \
         LEFT JOIN chat_message_join cmj ON cmj.message_id=m.ROWID \
         LEFT JOIN chat c ON c.ROWID=cmj.chat_id \
         WHERE m.ROWID > {after_rowid} AND COALESCE(m.associated_message_type,0)=0 \
         ORDER BY m.ROWID LIMIT {batch};\""
    );
    // Rows arrive as one JSON object per line — no separator ambiguity with
    // empty senders or pipe-bearing text.
    format!(
        r#"(() => {{
  const app = Application.currentApplication();
  app.includeStandardAdditions = true;
  const out = String(app.doShellScript({}));
  const lines = out.length === 0 ? [] : out.split(/\r\n|\r|\n/);
  const rows = [];
  for (const line of lines) {{
    if (!line) continue;
    const o = JSON.parse(line);
    rows.push({{i: Number(o.i), c: String(o.c == null ? '' : o.c),
               f: Number(o.f) || 0, s: String(o.s == null ? '' : o.s),
               t: String(o.t == null ? '' : o.t),
               d: String(o.d == null ? '' : o.d)}});
  }}
  return JSON.stringify({{rows: rows}});
}})()"#,
        crate::util::js_str(&cmd)
    )
}

fn parse_rows(v: &Value) -> Vec<MsgRow> {
    v.get("rows")
        .and_then(Value::as_array)
        .map(|rows| {
            rows.iter()
                .filter_map(|r| {
                    Some(MsgRow {
                        rowid_src: r["i"].as_i64()?,
                        chat_identifier: r["c"].as_str().unwrap_or_default().to_string(),
                        is_from_me: r["f"].as_i64().unwrap_or(0),
                        sender: r["s"].as_str().unwrap_or_default().to_string(),
                        text: r["t"].as_str().unwrap_or_default().to_string(),
                        date_iso: r["d"].as_str().unwrap_or_default().to_string(),
                    })
                })
                .collect()
        })
        .unwrap_or_default()
}

/// Incremental mirror of the configured source into `index.db`. `full`
/// clears the table first (heals edits/deletes drift). Commits per batch —
/// resumable. The response names the source (`source`); mirrors also
/// carry `source_data_as_of` (snapshot age). `data_as_of` keeps its
/// existing meaning: newest message date synced.
pub async fn sync_messages_from<T: AppleTransport>(
    t: &mut T,
    h: &IndexHandle,
    source: &MessagesSource,
    full: bool,
    batch: u32,
) -> Result<String, AppleError> {
    let batch = batch.max(1);
    let stored = h.watermark(SOURCE, SCOPE).map_err(apple)?;
    let mut after: i64 = if full {
        0
    } else {
        stored
            .as_ref()
            .and_then(|(wm, _, _)| wm.parse::<i64>().ok())
            .unwrap_or(0)
    };
    if full {
        h.query("DELETE FROM msg_messages", &[]).map_err(apple)?;
    }

    let started = std::time::Instant::now();
    let mut synced = 0usize;
    let mut batches = 0usize;
    let mut truncated = false;
    let mut last_date = String::new();
    loop {
        if batches >= MAX_BATCHES || started.elapsed().as_millis() as u64 > BUDGET_MS {
            truncated = true;
            break;
        }
        let expr = sync_expr(after, batch, &source.db_path);
        let v = crate::run_jxa_json_pub(t, &expr).await?;
        // Production mapper returns a PRESERIALIZED string payload.
        let v = match v {
            Value::String(inner) => serde_json::from_str::<Value>(&inner).map_err(apple)?,
            other => other,
        };
        let rows = parse_rows(&v);
        if rows.is_empty() {
            break;
        }
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs() as i64;
        let storage: Vec<Value> = rows
            .iter()
            .map(|r| {
                json!({
                    "rowid_src": r.rowid_src, "chat_identifier": r.chat_identifier,
                    "is_from_me": r.is_from_me, "sender": r.sender,
                    "text": r.text, "date_iso": r.date_iso, "fetched_at": now,
                })
            })
            .collect();
        h.upsert(
            "msg_messages",
            &[
                "rowid_src",
                "chat_identifier",
                "is_from_me",
                "sender",
                "text",
                "date_iso",
                "fetched_at",
            ],
            &["rowid_src"],
            &storage,
        )
        .map_err(apple)?;
        for r in &rows {
            if r.rowid_src > after {
                after = r.rowid_src;
            }
            if r.date_iso > last_date {
                last_date = r.date_iso.clone();
            }
        }
        synced += rows.len();
        batches += 1;
    }

    let count: i64 = h
        .query("SELECT COUNT(*) AS n FROM msg_messages", &[])
        .map_err(apple)?
        .remove(0)["n"]
        .as_i64()
        .unwrap_or(0);
    let source_as_of = source.data_as_of();
    let mut counts = json!({"count": count, "source": source.source_label()});
    if let Some(as_of) = &source_as_of {
        counts["source_data_as_of"] = json!(as_of);
    }
    h.set_watermark(SOURCE, SCOPE, &after.to_string(), &counts)
        .map_err(apple)?;

    let mut out = json!({
        "synced": synced, "batches": batches, "total_indexed": count,
        "data_as_of": last_date,
        "duration_ms": started.elapsed().as_millis() as u64,
        "source": source.source_label(),
    });
    if let Some(as_of) = &source_as_of {
        out["source_data_as_of"] = json!(as_of);
    }
    if truncated {
        out["truncated"] = json!(true);
    }
    Ok(out.to_string())
}

/// Back-compat wrapper: sync from the default live chat.db.
pub async fn sync_messages<T: AppleTransport>(
    t: &mut T,
    h: &IndexHandle,
    full: bool,
    batch: u32,
) -> Result<String, AppleError> {
    sync_messages_from(t, h, &MessagesSource::default_live(), full, batch).await
}

/// Query parameters for index-mode message search.
pub struct MsgQuery<'a> {
    pub query: &'a str,
    pub chat: Option<&'a str>,
    pub limit: u32,
    pub offset: u32,
}

/// FTS5 MATCH is a query language — raw user text (`a -b`, `NEAR/5`,
/// unbalanced quotes) would error or change semantics. Wrapping the whole
/// query as one quoted phrase gives predictable literal matching.
fn fts_quote(q: &str) -> String {
    format!("\"{}\"", q.replace('"', "\"\""))
}

/// Token-efficient full-text search over the mirrored corpus: bounded
/// snippets (never full texts), paginated, freshness-stamped.
pub async fn search_messages(h: &IndexHandle, q: &MsgQuery<'_>) -> Result<String, IndexError> {
    let phrase = fts_quote(q.query.trim());
    if phrase == "\"\"" {
        return Ok(
            json!({"total":0,"offset":q.offset,"limit":q.limit,"results":[],"data_as_of":""})
                .to_string(),
        );
    }
    let mut params = vec![json!(phrase)];
    let mut chat_clause = String::new();
    if let Some(c) = q.chat.filter(|c| !c.is_empty()) {
        chat_clause = " AND m.chat_identifier = ?2".to_string();
        params.push(json!(c));
    }
    let join = "FROM msg_messages m JOIN msg_fts f ON f.rowid = m.rowid_src \
         WHERE msg_fts MATCH ?";
    let total = h
        .query(
            &format!("SELECT COUNT(*) AS n {join}{chat_clause}"),
            &params,
        )?
        .remove(0)["n"]
        .as_i64()
        .unwrap_or(0);

    let rows = h.query(
        &format!(
            "SELECT m.chat_identifier AS chat, m.is_from_me AS me, m.sender AS sender, \
             m.date_iso AS date_iso, \
             snippet(msg_fts, 0, '[', ']', '\u{2026}', 10) AS snip \
             {join}{chat_clause} ORDER BY m.date_iso DESC LIMIT {} OFFSET {}",
            q.limit, q.offset
        ),
        &params,
    )?;
    let results: Vec<Value> = rows
        .iter()
        .map(|r| {
            let snip = r["snip"].as_str().unwrap_or_default();
            // Hard cap on excerpt bytes regardless of token width.
            let snip: String = snip.chars().take(80).collect();
            json!({
                "chat": r["chat"],
                "from": if r["me"].as_i64().unwrap_or(0) == 1 {
                    json!("me")
                } else {
                    r["sender"].clone()
                },
                "direction": if r["me"].as_i64().unwrap_or(0) == 1 { "out" } else { "in" },
                "date": r["date_iso"],
                "snippet": snip,
            })
        })
        .collect();

    let wm = h.watermark(SOURCE, SCOPE)?;
    let data_as_of = wm.as_ref().map(|(w, _, _)| w.clone()).unwrap_or_default();
    let mut out = json!({
        "total": total,
        "offset": q.offset,
        "limit": q.limit,
        "results": results,
        "data_as_of": data_as_of,
    });
    // Source provenance recorded at sync time travels with the index, so
    // an agent can tell an index built from a mirror from a live one.
    let counts: Value = wm
        .as_ref()
        .and_then(|(_, _, c)| serde_json::from_str(c).ok())
        .unwrap_or(Value::Null);
    for key in ["source", "source_data_as_of"] {
        if let Some(v) = counts.get(key).and_then(Value::as_str) {
            out[key] = json!(v);
        }
    }
    Ok(out.to_string())
}
