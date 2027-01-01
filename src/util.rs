//! Small helpers shared by tool-group modules.

/// Escapes `s` into a double-quoted JavaScript string literal, safe to
/// interpolate into JXA source. Control characters become `\uXXXX`.
pub(crate) fn js_str(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push('"');
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", c as u32)),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

/// Quotes `s` as one POSIX shell word: wrap in single quotes and turn
/// each embedded `'` into `'\''`. Safe for paths with spaces, quotes,
/// `$`, backticks or newlines — the shell never expands inside single
/// quotes. Config-derived text (e.g. the Messages db path) enters shell
/// commands ONLY through this helper.
pub(crate) fn shell_single_quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', "'\\''"))
}

/// Serializes rows one-per-line inside a JSON array so client-side output
/// compactors degrade gracefully: they drop whole records from the middle
/// instead of slicing through a single giant line (observed with OMP).
pub(crate) fn join_rows(rows: &[serde_json::Value]) -> String {
    let mut s = String::new();
    for (i, r) in rows.iter().enumerate() {
        if i > 0 {
            s.push_str(",\n");
        }
        s.push_str(&r.to_string());
    }
    s
}

/// When a builder returns its payload as a pre-serialized multi-line JSON
/// string (row-per-line diet), the transport envelope carries it as
/// `Value::String`; unwrap and re-parse so callers see the object shape.
pub(crate) fn unwrap_string_payload(
    v: serde_json::Value,
) -> Result<serde_json::Value, personai_core::macos::AppleError> {
    match v {
        serde_json::Value::String(s) => serde_json::from_str(&s)
            .map_err(|e| personai_core::macos::AppleError::Parse(e.to_string())),
        other => Ok(other),
    }
}

/// Strips control characters that corrupt downstream JSON consumers while
/// preserving `\n` / `\t` (row-per-line compaction relies on both).
pub(crate) fn sanitize_json_text(s: &str) -> String {
    s.chars()
        .map(|c| match c {
            '\n' | '\t' => c,
            c if (c as u32) < 0x20 || (c as u32) == 0x7F || c == '\u{2028}' || c == '\u{2029}' => {
                ' '
            }
            _ => c,
        })
        .collect()
}

/// Shared shell-SQL prologue: runs `cmd` inside JXA's doShellScript and
/// yields CR/CRLF/LF-safe `lines`. Builders append their own mapping.
pub(crate) fn sql_shell_lines_js(cmd: &str) -> String {
    format!(
        r#"(() => {{
  const app = Application.currentApplication();
  app.includeStandardAdditions = true;
  const out = String(app.doShellScript({}));
  // doShellScript emits CR-delimited text — accept CR, CRLF and LF.
  const lines = out.length === 0 ? [] : out.split(/\r\n|\r|\n/);
"#,
        js_str(cmd)
    )
}

#[cfg(test)]
mod tests {
    use super::{js_str, shell_single_quote};

    #[test]
    fn escapes_quotes_backslashes_and_control_chars() {
        assert_eq!(js_str("a\"b\\c"), r#""a\"b\\c""#);
        assert_eq!(js_str("line\nbreak"), "\"line\\nbreak\"");
        assert_eq!(js_str("\u{1}"), "\"\\u0001\"");
    }

    #[test]
    fn shell_single_quote_neutralizes_shell_metacharacters() {
        assert_eq!(shell_single_quote("/plain/path.db"), "'/plain/path.db'");
        assert_eq!(
            shell_single_quote("/Users/a b/O'Brien/mirror.db"),
            "'/Users/a b/O'\\''Brien/mirror.db'"
        );
        // $, backticks and spaces stay literal inside single quotes.
        assert_eq!(shell_single_quote("/x/$HOME/`id`"), "'/x/$HOME/`id`'");
    }
}
