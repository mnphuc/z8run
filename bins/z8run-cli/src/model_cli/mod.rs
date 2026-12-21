//! Explicitly started completion gateway for a separate operator-owned worker.
//! The workflow server never launches either model CLI or loads their API keys.

mod claude;
mod codex;

use axum::{
    extract::{DefaultBodyLimit, State},
    http::{header, HeaderMap, StatusCode},
    response::{IntoResponse, Response},
    routing::post,
    Json, Router,
};
use clap::ValueEnum;
use serde::Deserialize;
use serde_json::json;
use std::{path::PathBuf, process::Stdio, sync::Arc, time::Duration};
use subtle::ConstantTimeEq;
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpListener,
    process::Command,
    sync::Semaphore,
    time::timeout,
};

const MAX_BODY: usize = 64 * 1024;
const MAX_RESULT: usize = 1024 * 1024;

#[derive(Clone, Copy, ValueEnum)]
pub(crate) enum Provider {
    Codex,
    Claude,
}

impl Provider {
    fn model_id(self) -> &'static str {
        match self {
            Self::Codex => "codex-cli",
            Self::Claude => "claude-cli",
        }
    }

    fn key_name(self) -> &'static str {
        match self {
            Self::Codex => "CODEX_API_KEY",
            Self::Claude => "ANTHROPIC_API_KEY",
        }
    }

    fn arguments(self) -> &'static [&'static str] {
        match self {
            Self::Codex => codex::ARGS,
            Self::Claude => claude::ARGS,
        }
    }

    fn parse(self, output: &[u8]) -> Result<String, &'static str> {
        match self {
            Self::Codex => codex::parse_stdout(output),
            Self::Claude => claude::parse_stdout(output),
        }
    }
}

struct Worker {
    provider: Provider,
    binary: PathBuf,
    token: String,
    model_key: String,
    deadline: Duration,
    slots: Semaphore,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Completion {
    model: String,
    messages: Vec<Message>,
    stream: bool,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Message {
    role: String,
    content: String,
}

impl Completion {
    fn prompt(self, provider: Provider) -> Option<String> {
        if self.stream || self.model != provider.model_id() {
            return None;
        }
        let (system, message) = match self.messages.as_slice() {
            [user] if user.role == "user" => (None, user),
            [system, user] if system.role == "system" && user.role == "user" => {
                (Some(system.content.as_str()), user)
            }
            _ => return None,
        };
        if message.content.trim().is_empty() {
            return None;
        }
        // Keep instructions and data in the stdin payload (never as flags).
        if let Some(system) = system {
            Some(format!(
                "Instructions:\n{system}\n\nInput:\n{}",
                message.content
            ))
        } else {
            Some(message.content.clone())
        }
    }
}

fn error(status: StatusCode, message: &str) -> Response {
    (status, Json(json!({"error": message}))).into_response()
}

async fn complete(
    State(worker): State<Arc<Worker>>,
    headers: HeaderMap,
    body: axum::body::Bytes,
) -> Response {
    let authorized = headers
        .get(header::AUTHORIZATION)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.strip_prefix("Bearer "))
        .is_some_and(|value| value.as_bytes().ct_eq(worker.token.as_bytes()).into());
    if !authorized {
        return error(StatusCode::UNAUTHORIZED, "Invalid bridge token");
    }
    let Some(prompt) = serde_json::from_slice::<Completion>(&body)
        .ok()
        .and_then(|request| request.prompt(worker.provider))
    else {
        return error(
            StatusCode::BAD_REQUEST,
            "Expected one text prompt for this CLI model without streaming",
        );
    };
    let Ok(_slot) = worker.slots.try_acquire() else {
        return error(StatusCode::TOO_MANY_REQUESTS, "Model worker is busy");
    };
    match timeout(worker.deadline, run_one(&worker, prompt)).await {
        Err(_) => error(StatusCode::GATEWAY_TIMEOUT, "Model CLI timed out"),
        Ok(Err(_)) => error(
            StatusCode::BAD_GATEWAY,
            "Model CLI did not return a valid text result",
        ),
        Ok(Ok(text)) => Json(json!({
            "choices": [{"message": {"role": "assistant", "content": text}}]
        }))
        .into_response(),
    }
}

async fn run_one(worker: &Worker, prompt: String) -> anyhow::Result<String> {
    let work = tempfile::tempdir()?;
    let home = work.path().join("home");
    let empty = work.path().join("work");
    std::fs::create_dir(&home)?;
    std::fs::create_dir(&empty)?;

    let mut child = Command::new(&worker.binary)
        .args(worker.provider.arguments())
        .current_dir(empty)
        .env_clear()
        .env("HOME", &home)
        .env("CODEX_HOME", home.join(".codex"))
        .env("CLAUDE_CONFIG_DIR", home.join(".claude"))
        .env("CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC", "1")
        .env("ENABLE_CLAUDEAI_MCP_SERVERS", "false")
        .env("DISABLE_UPDATES", "1")
        .env("XDG_CONFIG_HOME", home.join(".config"))
        .env("XDG_CACHE_HOME", home.join(".cache"))
        .env("TMPDIR", work.path())
        .env("PATH", "/usr/local/bin:/usr/bin:/bin")
        .env("LANG", "C.UTF-8")
        .env(worker.provider.key_name(), &worker.model_key)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true)
        .spawn()?;
    let mut stdin = child
        .stdin
        .take()
        .ok_or_else(|| anyhow::anyhow!("missing stdin"))?;
    let mut stdout = child
        .stdout
        .take()
        .ok_or_else(|| anyhow::anyhow!("missing stdout"))?;
    let send = async move {
        stdin.write_all(prompt.as_bytes()).await?;
        stdin.shutdown().await
    };
    let receive = async {
        let mut out = Vec::new();
        (&mut stdout)
            .take(MAX_RESULT as u64 + 1)
            .read_to_end(&mut out)
            .await?;
        if out.len() > MAX_RESULT {
            return Err(std::io::Error::other("model result too large"));
        }
        Ok(out)
    };
    let (_, out) = tokio::try_join!(send, receive)?;
    anyhow::ensure!(
        child.wait().await?.success(),
        "CLI returned a nonzero status"
    );
    worker.provider.parse(&out).map_err(anyhow::Error::msg)
}

pub(crate) async fn serve(
    provider: Provider,
    binary: PathBuf,
    port: u16,
    timeout_secs: u64,
    acknowledge_isolated_worker: bool,
) -> anyhow::Result<()> {
    anyhow::ensure!(cfg!(target_os = "linux"), "Model CLI worker is Linux-only");
    anyhow::ensure!(
        acknowledge_isolated_worker,
        "Run on a dedicated isolated worker and pass --acknowledge-isolated-worker"
    );
    let process_status = std::fs::read_to_string("/proc/self/status")?;
    let non_root = process_status
        .lines()
        .find_map(|line| line.strip_prefix("Uid:"))
        .and_then(|line| line.split_whitespace().nth(1))
        .and_then(|uid| uid.parse::<u32>().ok())
        .is_some_and(|uid| uid != 0);
    anyhow::ensure!(non_root, "Model CLI worker must run as non-root");
    anyhow::ensure!(
        (1..=120).contains(&timeout_secs),
        "timeout must be 1-120 seconds"
    );
    anyhow::ensure!(binary.is_absolute(), "CLI executable path must be absolute");
    let binary = binary.canonicalize()?;
    anyhow::ensure!(binary.is_file(), "CLI executable must be a file");
    let token = std::env::var("Z8_MODEL_CLI_TOKEN")
        .map_err(|_| anyhow::anyhow!("Set Z8_MODEL_CLI_TOKEN in the worker environment"))?;
    anyhow::ensure!(
        (32..=128).contains(&token.len())
            && token
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_'),
        "Bridge token must be 32-128 URL-safe characters"
    );
    let model_key = std::env::var(provider.key_name())
        .ok()
        .filter(|s| !s.trim().is_empty())
        .ok_or_else(|| anyhow::anyhow!("Set {} in the worker environment", provider.key_name()))?;
    let worker = Arc::new(Worker {
        provider,
        binary,
        token,
        model_key,
        deadline: Duration::from_secs(timeout_secs),
        slots: Semaphore::new(1),
    });
    let listener = TcpListener::bind(("127.0.0.1", port)).await?;
    eprintln!("Model CLI worker listening on {}", listener.local_addr()?);
    let app = Router::new()
        .route("/v1/chat/completions", post(complete))
        .layer(DefaultBodyLimit::max(MAX_BODY))
        .with_state(worker);
    axum::serve(listener, app).await?;
    Ok(())
}
