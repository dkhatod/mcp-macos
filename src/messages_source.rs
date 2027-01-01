//! Messages data source: where the SQLite message history comes from.
//!
//! Default is the live `~/Library/Messages/chat.db` (needs Full Disk
//! Access for the process running the server). An operator can point the
//! Messages tools at another SQLite file — most usefully the custodian
//! mirror at `~/.personai/state/chat/mirror.db`, a plain 0600 file that
//! needs no TCC grant. The mirror is a `sqlite3 .backup` copy, so the
//! schema is identical and only the path changes.
//!
//! Precedence (first non-empty wins):
//! 1. `--messages-chat-db` CLI flag
//! 2. `MCP_MACOS_CHAT_DB` environment variable
//! 3. `messages.chat_db` in `<state_dir>/mcp-macos.json`
//! 4. default `$HOME/Library/Messages/chat.db`
//!
//! Anything other than the live `chat.db` path is treated as a mirror:
//! responses carry `source: "mirror"` plus the snapshot age, so an agent
//! never mistakes a stale copy for live data.

use std::path::{Component, Path, PathBuf};

/// Environment variable override (precedence layer 2).
pub const ENV_CHAT_DB: &str = "MCP_MACOS_CHAT_DB";
/// Default live database, relative to `$HOME`.
pub const DEFAULT_LIVE_REL: &str = "Library/Messages/chat.db";

/// Resolved Messages data source.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MessagesSource {
    /// Filesystem path handed to `sqlite3` (tilde expanded at resolve
    /// time). May contain spaces or apostrophes — builders shell-quote it.
    pub db_path: String,
    /// True when `db_path` is anything other than the live chat.db.
    pub is_mirror: bool,
}

impl MessagesSource {
    /// The built-in default: `$HOME/Library/Messages/chat.db`, live.
    pub fn default_live() -> Self {
        let home = std::env::var_os("HOME").map(PathBuf::from);
        Self::live_at(default_live_path(home.as_deref()))
    }

    /// A live source at an explicit path.
    pub fn live_at(db_path: String) -> Self {
        Self {
            db_path,
            is_mirror: false,
        }
    }

    /// A mirror source at an explicit path.
    pub fn mirror_at(db_path: String) -> Self {
        Self {
            db_path,
            is_mirror: true,
        }
    }

    /// Resolves the configured source. Pure: no filesystem access, so
    /// precedence and mirror detection are testable on Linux.
    ///
    /// `home` is `None` only when `$HOME` is unset; the default then
    /// degrades to `/Library/Messages/chat.db`, matching what the legacy
    /// unquoted `$HOME/...` shell token expanded to.
    pub fn resolve(
        cli: Option<&str>,
        env: Option<&str>,
        config: Option<&str>,
        home: Option<&Path>,
    ) -> (Self, Vec<String>) {
        let mut warnings = Vec::new();
        let mut chosen: Option<String> = None;
        for (layer, candidate) in [
            ("--messages-chat-db", cli),
            (ENV_CHAT_DB, env),
            ("config messages.chat_db", config),
        ] {
            let Some(raw) = candidate else { continue };
            let trimmed = raw.trim();
            if trimmed.is_empty() {
                warnings.push(format!("messages: ignoring empty {layer}"));
                continue;
            }
            chosen = Some(expand_tilde(trimmed, home));
            break;
        }
        let live_default = default_live_path(home);
        let db_path = chosen.unwrap_or_else(|| live_default.clone());
        // Any deviation from the live chat.db path is a snapshot/copy.
        let is_mirror = normalize_path(&db_path) != normalize_path(&live_default);
        (Self { db_path, is_mirror }, warnings)
    }

    /// `"live"` | `"mirror"` — the wire label for responses.
    pub fn source_label(&self) -> &'static str {
        if self.is_mirror { "mirror" } else { "live" }
    }

    /// Freshness stamp. `None` for a live source. For a mirror: the
    /// custodian's `mirror.json` `at` when present, else the database
    /// file's mtime — both RFC3339 UTC. `Some("")` when the mirror path
    /// cannot be stat'ed (source is still a mirror).
    pub fn data_as_of(&self) -> Option<String> {
        if !self.is_mirror {
            return None;
        }
        let path = Path::new(&self.db_path);
        if let Some(at) = path.parent().and_then(mirror_json_at) {
            return Some(at);
        }
        let Some(mtime) = std::fs::metadata(path).ok().and_then(|m| m.modified().ok()) else {
            return Some(String::new());
        };
        Some(rfc3339_utc(mtime))
    }
}

/// `$HOME/Library/Messages/chat.db` (or `/Library/Messages/chat.db` when
/// `home` is `None`).
pub fn default_live_path(home: Option<&Path>) -> String {
    home.map(|h| h.join(DEFAULT_LIVE_REL))
        .unwrap_or_else(|| PathBuf::from("/").join(DEFAULT_LIVE_REL))
        .display()
        .to_string()
}

/// Expands a leading `~` or `~/` against `home`; everything else is
/// literal (a `$` in a configured path is never expanded).
fn expand_tilde(raw: &str, home: Option<&Path>) -> String {
    if raw == "~" {
        return home
            .map(|h| h.display().to_string())
            .unwrap_or_else(|| raw.to_string());
    }
    if let Some(rest) = raw.strip_prefix("~/")
        && let Some(h) = home
    {
        return h.join(rest).display().to_string();
    }
    raw.to_string()
}

/// Lexical normalization: drops `.`, folds `..`, trims trailing slashes.
/// Enough to compare a configured path with the default without touching
/// the filesystem (the mirror may not exist yet in tests).
fn normalize_path(p: &str) -> String {
    let mut out = PathBuf::new();
    for comp in Path::new(p).components() {
        match comp {
            Component::CurDir => {}
            Component::ParentDir => {
                if !out.pop() && !out.has_root() {
                    out.push("..");
                }
            }
            other => out.push(other.as_os_str()),
        }
    }
    out.to_string_lossy().into_owned()
}

/// Reads `at` from the sibling `mirror.json` the custodian writes.
fn mirror_json_at(dir: &Path) -> Option<String> {
    let raw = std::fs::read_to_string(dir.join("mirror.json")).ok()?;
    let v: serde_json::Value = serde_json::from_str(&raw).ok()?;
    let at = v.get("at")?.as_str()?.trim();
    (!at.is_empty()).then(|| at.to_string())
}

fn rfc3339_utc(t: std::time::SystemTime) -> String {
    let secs = t
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0);
    epoch_to_rfc3339(secs)
}

/// Unix seconds → `YYYY-MM-DDTHH:MM:SSZ` (civil-from-days, Hinnant).
fn epoch_to_rfc3339(secs: i64) -> String {
    let days = secs.div_euclid(86_400);
    let rem = secs.rem_euclid(86_400);
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = z - era * 146_097; // [0, 146096]
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365; // [0, 399]
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100); // [0, 365]
    let mp = (5 * doy + 2) / 153; // [0, 11]
    let d = doy - (153 * mp + 2) / 5 + 1; // [1, 31]
    let m = if mp < 10 { mp + 3 } else { mp - 9 }; // [1, 12]
    let y = if m <= 2 { y + 1 } else { y };
    format!(
        "{y:04}-{m:02}-{d:02}T{:02}:{:02}:{:02}Z",
        rem / 3_600,
        (rem % 3_600) / 60,
        rem % 60
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn home() -> PathBuf {
        PathBuf::from("/Users/tester")
    }

    #[test]
    fn default_is_live_chat_db() {
        let (src, warnings) = MessagesSource::resolve(None, None, None, Some(&home()));
        assert!(warnings.is_empty());
        assert_eq!(src.db_path, "/Users/tester/Library/Messages/chat.db");
        assert!(!src.is_mirror);
        assert_eq!(src.source_label(), "live");
        assert_eq!(src.data_as_of(), None);
    }

    #[test]
    fn precedence_cli_beats_env_config_and_default() {
        let (src, warnings) = MessagesSource::resolve(
            Some("/cli/mirror.db"),
            Some("/env/mirror.db"),
            Some("/config/mirror.db"),
            Some(&home()),
        );
        assert!(warnings.is_empty());
        assert_eq!(src.db_path, "/cli/mirror.db");
        assert!(src.is_mirror);
    }

    #[test]
    fn precedence_env_beats_config_and_default() {
        let (src, _) = MessagesSource::resolve(
            None,
            Some("/env/mirror.db"),
            Some("/config/mirror.db"),
            Some(&home()),
        );
        assert_eq!(src.db_path, "/env/mirror.db");
        assert!(src.is_mirror);
    }

    #[test]
    fn precedence_config_beats_default() {
        let (src, _) =
            MessagesSource::resolve(None, None, Some("/config/mirror.db"), Some(&home()));
        assert_eq!(src.db_path, "/config/mirror.db");
        assert!(src.is_mirror);
    }

    #[test]
    fn empty_values_warn_and_fall_through() {
        let (src, warnings) = MessagesSource::resolve(
            Some("   "),
            Some(""),
            Some("/config/mirror.db"),
            Some(&home()),
        );
        assert_eq!(src.db_path, "/config/mirror.db");
        assert_eq!(warnings.len(), 2);
        assert!(warnings[0].contains("--messages-chat-db"), "{warnings:?}");
        assert!(warnings[1].contains(ENV_CHAT_DB), "{warnings:?}");
    }

    #[test]
    fn explicit_live_path_is_not_a_mirror() {
        let (src, _) = MessagesSource::resolve(
            Some("/Users/tester/Library/Messages/chat.db"),
            None,
            None,
            Some(&home()),
        );
        assert!(!src.is_mirror);
        assert_eq!(src.source_label(), "live");
    }

    #[test]
    fn tilde_expands_and_still_detects_mirror() {
        let (src, _) = MessagesSource::resolve(
            Some("~/.personai/state/chat/mirror.db"),
            None,
            None,
            Some(&home()),
        );
        assert_eq!(src.db_path, "/Users/tester/.personai/state/chat/mirror.db");
        assert!(src.is_mirror);
    }

    #[test]
    fn tilde_live_path_normalizes_to_live() {
        let (src, _) = MessagesSource::resolve(
            Some("~/Library/Messages/chat.db"),
            None,
            None,
            Some(&home()),
        );
        assert!(!src.is_mirror);
    }

    #[test]
    fn lexical_dot_segments_do_not_fake_a_mirror() {
        let (src, _) = MessagesSource::resolve(
            Some("/Users/tester/Library/./Messages/../Messages/chat.db"),
            None,
            None,
            Some(&home()),
        );
        assert!(!src.is_mirror, "{}", src.db_path);
    }

    #[test]
    fn mirror_data_as_of_prefers_mirror_json_then_mtime() {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("mirror.db");
        std::fs::write(&db, b"").unwrap();
        let src = MessagesSource::mirror_at(db.display().to_string());
        // No mirror.json → file mtime, RFC3339 shape.
        let stamp = src.data_as_of().unwrap();
        assert_eq!(stamp.len(), 20, "{stamp}");
        assert!(stamp.ends_with('Z') && stamp.contains('T'), "{stamp}");

        // mirror.json wins.
        std::fs::write(
            dir.path().join("mirror.json"),
            r#"{"at":"2027-01-01T00:51:18Z","rows":400835}"#,
        )
        .unwrap();
        assert_eq!(src.data_as_of().unwrap(), "2027-01-01T00:51:18Z");
    }

    #[test]
    fn missing_mirror_file_still_labels_mirror_with_empty_stamp() {
        let src = MessagesSource::mirror_at("/nonexistent/dir/mirror.db".to_string());
        assert_eq!(src.source_label(), "mirror");
        assert_eq!(src.data_as_of().as_deref(), Some(""));
    }

    #[test]
    fn rfc3339_matches_known_instants() {
        assert_eq!(epoch_to_rfc3339(0), "1970-01-01T00:00:00Z");
        // 2027-01-01T00:51:18Z — the custodian spike's snapshot stamp.
        assert_eq!(epoch_to_rfc3339(1_798_764_678), "2027-01-01T00:51:18Z");
        // Leap day.
        assert_eq!(epoch_to_rfc3339(1_709_164_800), "2024-02-29T00:00:00Z");
    }
}
