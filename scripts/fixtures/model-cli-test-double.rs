use std::io::Read;
fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let claude = args.iter().any(|a| a == "--bare");
    assert!(std::env::var("Z8_MODEL_CLI_TOKEN").is_err());
    assert!(std::env::var("Z8_FAKE_UNRELATED_ENV").is_err());
    assert!(std::fs::read_dir(".").unwrap().next().is_none());
    assert!(std::env::var(if claude {"ANTHROPIC_API_KEY"} else {"CODEX_API_KEY"}).is_ok());
    assert!(std::env::var(if claude {"CODEX_API_KEY"} else {"ANTHROPIC_API_KEY"}).is_err());
    if claude {
        assert!(args.windows(2).any(|a| a[0] == "--tools" && a[1].is_empty()));
    } else {
        assert_eq!(args.last().unwrap(), "-");
        assert!(args.windows(2).any(|a| a[0] == "--disable" && a[1] == "shell_tool"));
    }
    let mut prompt = String::new();
    std::io::stdin().read_to_string(&mut prompt).unwrap();
    assert!(!args.iter().any(|a| a.contains("Tiếng Việt")));
    if prompt == "synthetic raw error" {
        println!("DO NOT EXPOSE STDOUT");
        std::process::exit(1);
    }
    if prompt == "synthetic timeout" { std::thread::sleep(std::time::Duration::from_secs(15)); }
    if prompt == "synthetic output limit" { print!("{}", "x".repeat(2 * 1024 * 1024)); return; }
    assert!(prompt.contains("Tiếng Việt"));
    if claude {
        println!(r#"{{"type":"result","subtype":"success","is_error":false,"result":"Claude trả lời tiếng Việt","stop_reason":"end_turn","permission_denials":[]}}"#);
    } else {
        println!(r#"{{"type":"thread.started","thread_id":"fixture"}}"#);
        println!(r#"{{"type":"turn.started"}}"#);
        println!(r#"{{"type":"item.completed","item":{{"type":"agent_message","text":"Codex trả lời tiếng Việt"}}}}"#);
        println!(r#"{{"type":"turn.completed"}}"#);
    }
}
