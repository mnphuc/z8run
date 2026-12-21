//! Claude Code's print-mode wire protocol for the isolated model CLI bridge.
//! The caller must use a pinned CLI, a clean disposable worker, and clear
//! inherited environment. These flags are not an OS security boundary.

pub(super) const ARGS: &[&str] = &[
    "--bare",
    "--print",
    "--input-format",
    "text",
    "--output-format",
    "json",
    "--no-session-persistence",
    "--no-chrome",
    "--disable-slash-commands",
    "--tools",
    "",
    "--disallowedTools",
    "*",
    "--strict-mcp-config",
    "--mcp-config",
    r#"{"mcpServers":{}}"#,
    "--permission-mode",
    "dontAsk",
    "--max-turns",
    "1",
];

const MAX_JSON_BYTES: usize = 1024 * 1024;

pub(super) fn parse_stdout(raw: &[u8]) -> Result<String, &'static str> {
    if raw.len() > MAX_JSON_BYTES {
        return Err("Claude CLI response exceeded its size limit");
    }

    let reply: serde_json::Value =
        serde_json::from_slice(raw).map_err(|_| "Claude CLI returned invalid JSON")?;

    if reply["type"].as_str() != Some("result")
        || reply["subtype"].as_str() != Some("success")
        || reply["is_error"].as_bool() != Some(false)
    {
        return Err("Claude CLI did not return a successful result");
    }

    if reply
        .get("permission_denials")
        .is_some_and(|denials| !matches!(denials.as_array(), Some(entries) if entries.is_empty()))
    {
        return Err("Claude CLI reported a tool permission denial");
    }

    if reply.get("stop_reason").is_some_and(|reason| {
        !reason.is_null() && !matches!(reason.as_str(), Some("end_turn" | "stop_sequence"))
    }) {
        return Err("Claude CLI did not complete its text response");
    }

    reply["result"]
        .as_str()
        .filter(|text| !text.trim().is_empty())
        .map(str::to_owned)
        .ok_or("Claude CLI returned no text")
}

#[cfg(test)]
mod tests {
    use super::{parse_stdout, ARGS, MAX_JSON_BYTES};

    #[test]
    fn flags_keep_tools_disabled_and_use_single_text_input() {
        assert!(ARGS.contains(&"--bare"));
        assert!(ARGS.contains(&"--disable-slash-commands"));
        assert!(ARGS.contains(&"--no-session-persistence"));
        assert!(ARGS.contains(&"--no-chrome"));
        assert!(ARGS.contains(&"--strict-mcp-config"));
        assert!(ARGS.windows(2).any(|pair| pair == ["--tools", ""]));
        assert!(ARGS
            .windows(2)
            .any(|pair| pair == ["--disallowedTools", "*"]));
        assert!(ARGS.windows(2).any(|pair| pair == ["--max-turns", "1"]));
        assert!(ARGS
            .windows(2)
            .any(|pair| pair == ["--permission-mode", "dontAsk"]));
        assert!(ARGS
            .windows(2)
            .any(|pair| pair == ["--input-format", "text"]));
        assert!(ARGS
            .windows(2)
            .any(|pair| pair == ["--output-format", "json"]));
        assert!(!ARGS.contains(&"--dangerously-skip-permissions"));
        assert!(!ARGS.contains(&"--allowedTools"));
        assert!(!ARGS.contains(&"--add-dir"));
        assert!(!ARGS.contains(&"--continue"));
    }

    #[test]
    fn returns_text_only_and_preserves_unicode_and_whitespace() {
        let raw = r#"{
            "type":"result","subtype":"success","is_error":false,
            "stop_reason":"end_turn","permission_denials":[],
            "result":"  Chào Phúc\nkiểm thử ✓\n","session_id":"not_returned"
        }"#;
        assert_eq!(
            parse_stdout(raw.as_bytes()).unwrap(),
            "  Chào Phúc\nkiểm thử ✓\n"
        );
    }

    #[test]
    fn supports_completed_results_without_optional_metadata() {
        let raw = br#"{"type":"result","subtype":"success","is_error":false,"result":"one"}"#;
        assert_eq!(parse_stdout(raw).unwrap(), "one");
    }

    #[test]
    fn rejects_non_success_results_without_disclosing_provider_text() {
        for raw in [
            r#"{"type":"result","subtype":"success","is_error":true,"result":"secret-body-marker"}"#,
            r#"{"type":"result","subtype":"error_max_turns","is_error":false,"result":"secret-body-marker"}"#,
            r#"{"type":"result","subtype":"success","result":"secret-body-marker"}"#,
            r#"{"type":"result","subtype":"success","is_error":"false","result":"secret-body-marker"}"#,
            r#"{"type":"assistant","subtype":"success","is_error":false,"result":"secret-body-marker"}"#,
        ] {
            assert!(!parse_stdout(raw.as_bytes())
                .unwrap_err()
                .contains("secret-body-marker"));
        }
    }

    #[test]
    fn rejects_tool_attempts_and_truncated_responses() {
        for raw in [
            r#"{"type":"result","subtype":"success","is_error":false,"permission_denials":[{}],"result":"partial"}"#,
            r#"{"type":"result","subtype":"success","is_error":false,"stop_reason":"tool_use","result":"partial"}"#,
            r#"{"type":"result","subtype":"success","is_error":false,"stop_reason":"max_tokens","result":"partial"}"#,
        ] {
            assert!(parse_stdout(raw.as_bytes()).is_err());
        }
    }

    #[test]
    fn rejects_malformed_blank_multi_record_and_oversized_stdout() {
        assert!(parse_stdout(b"not-json").is_err());
        assert!(parse_stdout(&[0xff]).is_err());
        assert!(parse_stdout(&vec![b' '; MAX_JSON_BYTES + 1]).is_err());
        let blank = br#"{"type":"result","subtype":"success","is_error":false,"result":" \n"}"#;
        assert!(parse_stdout(blank).is_err());
        let multi = br#"{"type":"result","subtype":"success","is_error":false,"result":"text"} {}"#;
        assert!(parse_stdout(multi).is_err());
    }
}
