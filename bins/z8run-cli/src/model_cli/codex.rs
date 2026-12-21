//! Codex CLI wire format for the operator-isolated text-only worker.
//!
//! These switches are defense in depth, not an isolation boundary. The worker
//! must use an empty working directory, dedicated home/login, no host mounts or
//! system MCP configuration, and restricted egress. Keep execpolicy loaded.

use serde_json::Value;

/// No prompt, paths, credentials or workflow-supplied flags belong in argv.
/// The caller sends UTF-8 prompt text on stdin and closes the pipe.
/// https://developers.openai.com/codex/cli/reference/
pub(super) const ARGS: &[&str] = &[
    "exec",
    "--strict-config",
    "--json",
    "--ephemeral",
    "--ignore-user-config",
    "--skip-git-repo-check",
    "--sandbox",
    "read-only",
    "--color",
    "never",
    "--disable",
    "shell_tool",
    "--disable",
    "shell_snapshot",
    "--disable",
    "hooks",
    "--disable",
    "apps",
    "--disable",
    "multi_agent",
    "--disable",
    "goals",
    "--disable",
    "memories",
    "--disable",
    "view_image",
    "-c",
    r#"approval_policy="never""#,
    "-c",
    r#"web_search="disabled""#,
    "-c",
    "mcp_servers={}",
    "-",
];

const MAX_STDOUT_BYTES: usize = 1024 * 1024;

/// Extract the last completed assistant message only after a completed turn.
/// Any unexpected item (including tools) makes a run unusable. This is a
/// post-run assertion; the worker's isolation still has to prevent side effects
/// before this function ever sees the log.
/// https://developers.openai.com/codex/noninteractive/
pub(super) fn parse_stdout(stdout: &[u8]) -> Result<String, &'static str> {
    if stdout.len() > MAX_STDOUT_BYTES {
        return Err("Codex output exceeded the text-mode limit");
    }
    let stdout = std::str::from_utf8(stdout).map_err(|_| "Invalid UTF-8 from Codex")?;
    let (mut thread, mut started, mut completed) = (false, false, false);
    let mut final_text = None;
    for line in stdout.lines().filter(|line| !line.trim().is_empty()) {
        if completed {
            return Err("Unexpected output after the Codex turn completed");
        }
        let event: Value =
            serde_json::from_str(line).map_err(|_| "Invalid JSONL event from Codex")?;
        match event["type"].as_str() {
            Some("thread.started") if !thread && !started => thread = true,
            Some("turn.started") if !started => started = true,
            Some("turn.completed") if started => completed = true,
            Some("error" | "turn.failed") => return Err("Codex did not finish successfully"),
            Some(kind @ ("item.started" | "item.updated" | "item.completed")) if started => {
                let item = &event["item"];
                match item["type"].as_str() {
                    Some("reasoning") => {}
                    Some("agent_message") if kind == "item.completed" => {
                        final_text = Some(
                            item["text"]
                                .as_str()
                                .ok_or("Codex assistant message was not text")?
                                .to_owned(),
                        );
                    }
                    Some("agent_message") => {}
                    _ => return Err("Unexpected Codex activity in text-only mode"),
                }
            }
            _ => return Err("Unexpected Codex JSONL event"),
        }
    }
    if !completed {
        return Err("Codex output ended before the turn completed");
    }
    final_text
        .filter(|text| !text.trim().is_empty())
        .ok_or("Codex returned no assistant text")
}

#[cfg(test)]
mod tests {
    use super::*;

    const START: &str =
        "{\"type\":\"thread.started\",\"thread_id\":\"synthetic\"}\n{\"type\":\"turn.started\"}\n";
    const MESSAGE: &str = "{\"type\":\"item.completed\",\"item\":{\"type\":\"agent_message\",\"text\":\"Đã trả lời\"}}\n";
    const DONE: &str = "{\"type\":\"turn.completed\",\"usage\":{}}\n";

    #[test]
    fn argv_is_fixed_and_prompt_uses_stdin() {
        assert_eq!(ARGS.first(), Some(&"exec"));
        assert_eq!(ARGS.last(), Some(&"-"));
        for argument in [
            "--ignore-user-config",
            "--ephemeral",
            "shell_tool",
            "read-only",
            "mcp_servers={}",
        ] {
            assert!(ARGS.contains(&argument));
        }
        assert!(!ARGS.iter().any(|arg| arg.starts_with("--dangerously")));
        assert!(!ARGS.contains(&"--ignore-rules"));
    }

    #[test]
    fn returns_only_last_completed_text_with_crlf_and_reasoning() {
        let commentary = "{\"type\":\"item.completed\",\"item\":{\"type\":\"agent_message\",\"text\":\"not the answer\"}}\n";
        let reasoning = "{\"type\":\"item.completed\",\"item\":{\"type\":\"reasoning\",\"text\":\"private trace\"}}\n";
        let stream = format!("{START}{commentary}{reasoning}{MESSAGE}{DONE}").replace('\n', "\r\n");
        assert_eq!(parse_stdout(stream.as_bytes()), Ok("Đã trả lời".into()));
    }

    #[test]
    fn fails_closed_on_tools_unknown_items_and_provider_errors() {
        for item in [
            "command_execution",
            "mcp_tool_call",
            "file_change",
            "web_search",
            "unknown",
        ] {
            let stream = format!(
                "{START}{{\"type\":\"item.started\",\"item\":{{\"type\":\"{item}\"}}}}\n{MESSAGE}{DONE}"
            );
            assert_eq!(
                parse_stdout(stream.as_bytes()),
                Err("Unexpected Codex activity in text-only mode")
            );
        }
        let stream = format!(
            "{START}{MESSAGE}{{\"type\":\"turn.failed\",\"error\":{{\"message\":\"private detail\"}}}}\n"
        );
        assert_eq!(
            parse_stdout(stream.as_bytes()),
            Err("Codex did not finish successfully")
        );
    }

    #[test]
    fn rejects_truncated_empty_oversized_and_corrupt_streams() {
        for stream in [
            format!("{START}{MESSAGE}"),
            format!("{START}{DONE}"),
            format!("{START}not JSON\n{MESSAGE}{DONE}"),
            format!("{START}{MESSAGE}{DONE}{MESSAGE}"),
        ] {
            assert!(parse_stdout(stream.as_bytes()).is_err());
        }
        assert!(parse_stdout(&[0xff]).is_err());
        assert!(parse_stdout(&vec![b' '; MAX_STDOUT_BYTES + 1]).is_err());
    }
}
