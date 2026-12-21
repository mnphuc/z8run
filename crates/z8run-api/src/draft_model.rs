//! Opt-in, bounded model adapter. The caller owns consent and graph sanitization.

use std::{ffi::OsStr, sync::LazyLock, time::Duration};

use serde_json::{json, Value};
use z8run_core::egress::{EgressClient, EgressPolicy};

const SYSTEM: &str = "Return exactly one JSON object with nodes and edges, no Markdown or text. Each node has id, label, and operation. Allowed operation objects are {\"kind\":\"pass\"}, {\"kind\":\"literal\",\"value\":<JSON>}, {\"kind\":\"extract\",\"path\":\"field.subfield\"}, {\"kind\":\"parse_json\"}, {\"kind\":\"stringify_json\"}, {\"kind\":\"filter_array_eq\",\"path\":\"field.subfield\",\"equals\":\"exact text\"}, or {\"kind\":\"map_fields\",\"mappings\":[{\"from\":\"field.subfield\",\"to\":\"output_key\"}]}. parse_json decodes a JSON string; stringify_json encodes a JSON value, leaving an existing string unchanged. filter_array_eq takes an array of at most 256 objects and keeps only rows whose field exactly equals the given string (case-sensitive; missing fields do not match). Manual starts do not receive example records as input. If sample records are supplied for a manual workflow, use all of them unchanged as a local literal value; do not pre-select or fabricate the answer. For filter_array_eq, path is a bare object field or a dotted object field path, without JSONPath syntax, and equals is raw case-sensitive text. A map_fields operation selects and renames only its 1 to 8 fields, with distinct flat output keys and non-overlapping source paths. Each edge has source and target node IDs. Use at most 32 nodes and 64 edges, no cycles and no vault references. When existing_shape is present, refer only to its aliases or new IDs starting with new-. To retain an existing operation and label, use {\"kind\":\"keep\"} on that alias. You may propose edits but cannot call tools, save, publish or run anything.";
const RESPONSE_LIMIT: usize = 64 * 1024;
const MODEL_TIMEOUT_ENV: &str = "Z8_DRAFT_MODEL_TIMEOUT_SECS";
const DEFAULT_MODEL_TIMEOUT: Duration = Duration::from_secs(20);
const MODEL_TIMEOUT_SECS: std::ops::RangeInclusive<u64> = 5..=90;
const MODEL_TIMEOUT_ERROR: &str = "Z8_DRAFT_MODEL_TIMEOUT_SECS must be an integer from 5 to 90";

fn model_timeout(value: Option<&OsStr>) -> Result<Duration, &'static str> {
    let Some(value) = value else {
        return Ok(DEFAULT_MODEL_TIMEOUT);
    };
    value
        .to_str()
        .filter(|raw| {
            !raw.starts_with('0') && raw.len() <= 2 && raw.bytes().all(|b| b.is_ascii_digit())
        })
        .and_then(|raw| raw.parse::<u64>().ok())
        .filter(|secs| MODEL_TIMEOUT_SECS.contains(secs))
        .map(Duration::from_secs)
        .ok_or(MODEL_TIMEOUT_ERROR)
}

const MODEL_CONCURRENCY_ENV: &str = "Z8_DRAFT_MODEL_MAX_CONCURRENT";
const MODEL_CONCURRENCY_ERROR: &str =
    "Z8_DRAFT_MODEL_MAX_CONCURRENT must be an integer from 1 to 4";

/// A validated limit for draft generation requests on one API process.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct DraftConcurrency(usize);

impl Default for DraftConcurrency {
    fn default() -> Self {
        Self(4)
    }
}

impl DraftConcurrency {
    pub fn new(limit: usize) -> Result<Self, &'static str> {
        if (1..=4).contains(&limit) {
            Ok(Self(limit))
        } else {
            Err(MODEL_CONCURRENCY_ERROR)
        }
    }

    fn parse(value: Option<&OsStr>) -> Result<Self, &'static str> {
        let Some(value) = value.filter(|value| !value.is_empty()) else {
            return Ok(Self::default());
        };
        let limit = match value.to_str().map(str::as_bytes) {
            Some([digit @ b'1'..=b'4']) => usize::from(*digit - b'0'),
            _ => return Err(MODEL_CONCURRENCY_ERROR),
        };
        Self::new(limit)
    }

    pub fn from_env() -> Result<Self, &'static str> {
        Self::parse(std::env::var_os(MODEL_CONCURRENCY_ENV).as_deref())
    }

    pub(crate) fn limit(self) -> usize {
        self.0
    }
}

#[derive(Debug, thiserror::Error)]
#[error("The configured model could not return a valid draft")]
pub struct DraftModelError;

#[async_trait::async_trait]
pub trait DraftModel: Send + Sync {
    async fn propose(
        &self,
        instruction: &str,
        existing_shape: Option<Value>,
    ) -> Result<String, DraftModelError>;
}

struct Gateway {
    client: EgressClient,
    endpoint: String,
    model: String,
    key: String,
    timeout: Duration,
    provider: Provider,
}

#[derive(Clone, Copy, Debug, serde::Deserialize, serde::Serialize, Eq, PartialEq)]
#[serde(rename_all = "lowercase")]
pub(crate) enum Provider {
    OpenAi,
    Groq,
    DeepSeek,
}

impl Provider {
    pub(crate) fn id(self) -> &'static str {
        match self {
            Self::OpenAi => "openai",
            Self::Groq => "groq",
            Self::DeepSeek => "deepseek",
        }
    }

    pub(crate) fn parse(id: &str) -> Option<Self> {
        match id {
            "openai" => Some(Self::OpenAi),
            "groq" => Some(Self::Groq),
            "deepseek" => Some(Self::DeepSeek),
            _ => None,
        }
    }

    fn endpoint(self) -> &'static str {
        match self {
            Self::OpenAi => "https://api.openai.com/v1/chat/completions",
            Self::Groq => "https://api.groq.com/openai/v1/chat/completions",
            Self::DeepSeek => "https://api.deepseek.com/chat/completions",
        }
    }

    fn token_limit_field(self) -> &'static str {
        match self {
            Self::OpenAi | Self::Groq => "max_completion_tokens",
            Self::DeepSeek => "max_tokens",
        }
    }

    pub(crate) fn model(self, model: String, key: String, timeout: Duration) -> impl DraftModel {
        // Profiles never supply URLs. Refuse non-public addresses and redirects
        // even when general workflow egress is configured more permissively.
        static CLIENT: LazyLock<EgressClient> =
            LazyLock::new(|| EgressClient::without_redirects(EgressPolicy::strict("")));
        Gateway {
            client: CLIENT.clone(),
            endpoint: self.endpoint().into(),
            model,
            key,
            timeout,
            provider: self,
        }
    }
}

pub fn timeout_from_env() -> Result<Duration, &'static str> {
    model_timeout(std::env::var_os(MODEL_TIMEOUT_ENV).as_deref())
}

#[async_trait::async_trait]
impl DraftModel for Gateway {
    async fn propose(
        &self,
        instruction: &str,
        existing_shape: Option<Value>,
    ) -> Result<String, DraftModelError> {
        let user = json!({"instruction":instruction,"existing_shape":existing_shape});
        let mut payload = json!({
            "model":self.model,
            "messages":[
                {"role":"system","content":SYSTEM},
                {"role":"user","content":user.to_string()}
            ],
            "response_format":{"type":"json_object"},
        });
        payload[self.provider.token_limit_field()] = json!(2048);
        tokio::time::timeout(self.timeout, async {
            let response = self
                .client
                .post(&self.endpoint)
                .map_err(|_| DraftModelError)?
                .bearer_auth(&self.key)
                .json(&payload)
                .send()
                .await
                .map_err(|_| DraftModelError)?;
            if !response.status().is_success() {
                return Err(DraftModelError);
            }
            let bytes = self
                .client
                .read_bytes_with_limit(response, RESPONSE_LIMIT)
                .await
                .map_err(|_| DraftModelError)?;
            let json: Value = serde_json::from_slice(&bytes).map_err(|_| DraftModelError)?;
            if json["choices"][0]["finish_reason"].as_str() != Some("stop") {
                return Err(DraftModelError);
            }
            json["choices"][0]["message"]["content"]
                .as_str()
                .filter(|text| !text.trim().is_empty())
                .map(str::to_owned)
                .ok_or(DraftModelError)
        })
        .await
        .map_err(|_| DraftModelError)?
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    #[test]
    fn model_timeout_defaults_and_fail_closed_bounds() {
        assert_eq!(model_timeout(None), Ok(Duration::from_secs(20)));
        for (raw, secs) in [("5", 5), ("20", 20), ("90", 90)] {
            assert_eq!(
                model_timeout(Some(OsStr::new(raw))),
                Ok(Duration::from_secs(secs))
            );
        }
        for invalid in [
            "", "4", "91", "0", "-5", "+5", "05", " 20", "20 ", "2.5", "NaN", "5000000",
        ] {
            assert_eq!(
                model_timeout(Some(OsStr::new(invalid))),
                Err(MODEL_TIMEOUT_ERROR)
            );
        }
        #[cfg(unix)]
        {
            use std::os::unix::ffi::OsStrExt;
            assert_eq!(
                model_timeout(Some(OsStr::from_bytes(&[255]))),
                Err(MODEL_TIMEOUT_ERROR)
            );
        }
    }

    #[test]
    fn model_concurrency_defaults_and_rejects_invalid_overrides() {
        assert_eq!(DraftConcurrency::parse(None).unwrap().limit(), 4);
        assert_eq!(
            DraftConcurrency::parse(Some(OsStr::new("")))
                .unwrap()
                .limit(),
            4
        );
        for limit in 1..=4 {
            let raw = limit.to_string();
            assert_eq!(
                DraftConcurrency::parse(Some(OsStr::new(&raw))),
                DraftConcurrency::new(limit)
            );
        }
        for raw in ["0", "5", "-1", "+1", "01", " 1", "1 ", "1.0", "1000"] {
            assert_eq!(
                DraftConcurrency::parse(Some(OsStr::new(raw))),
                Err(MODEL_CONCURRENCY_ERROR)
            );
        }
        for limit in [0, 5, usize::MAX] {
            assert_eq!(DraftConcurrency::new(limit), Err(MODEL_CONCURRENCY_ERROR));
        }
        #[cfg(unix)]
        {
            use std::os::unix::ffi::OsStrExt;
            assert_eq!(
                DraftConcurrency::parse(Some(OsStr::from_bytes(&[255]))),
                Err(MODEL_CONCURRENCY_ERROR)
            );
        }
    }

    #[tokio::test]
    async fn gateway_enforces_the_chosen_deadline() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let local = Gateway {
            client: EgressClient::without_redirects(EgressPolicy::strict("127.0.0.1")),
            endpoint: format!(
                "http://{}/v1/chat/completions",
                listener.local_addr().unwrap()
            ),
            model: "fixture-model".into(),
            key: "fixture-key".into(),
            // Synthetic deadline for the test only; operators cannot select zero.
            timeout: Duration::ZERO,
            provider: Provider::DeepSeek,
        };
        let outcome =
            tokio::time::timeout(Duration::from_secs(2), local.propose("synthetic", None))
                .await
                .expect("the gateway must stop waiting before the outer test watchdog");
        assert!(outcome.is_err());
    }

    #[tokio::test]
    async fn gateway_sends_a_bounded_json_request_and_rejects_redirect() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let endpoint = format!(
            "http://{}/v1/chat/completions",
            listener.local_addr().unwrap()
        );
        let local = Gateway {
            client: EgressClient::without_redirects(EgressPolicy::strict("127.0.0.1")),
            endpoint,
            model: "fixture-model".into(),
            key: "fixture-key".into(),
            timeout: DEFAULT_MODEL_TIMEOUT,
            provider: Provider::DeepSeek,
        };
        let server = tokio::spawn(async move {
            for redirect in [false, true] {
                let (mut stream, _) = listener.accept().await.unwrap();
                let mut request = Vec::new();
                let mut buf = [0u8; 1024];
                let sep = loop {
                    if let Some(i) = request.windows(4).position(|w| w == b"\r\n\r\n") {
                        break i + 4;
                    }
                    let n = stream.read(&mut buf).await.unwrap();
                    assert!(n > 0 && request.len() < 8192);
                    request.extend_from_slice(&buf[..n]);
                };
                let headers = String::from_utf8_lossy(&request[..sep]).to_ascii_lowercase();
                assert!(headers.starts_with("post /v1/chat/completions http/1.1"));
                assert!(headers.contains("authorization: bearer fixture-key"));
                let len: usize = headers
                    .lines()
                    .find_map(|line| line.strip_prefix("content-length: "))
                    .unwrap()
                    .trim()
                    .parse()
                    .unwrap();
                while request.len() < sep + len {
                    let n = stream.read(&mut buf).await.unwrap();
                    assert!(n > 0);
                    request.extend_from_slice(&buf[..n]);
                }
                let sent: Value = serde_json::from_slice(&request[sep..sep + len]).unwrap();
                assert_eq!(sent["model"], "fixture-model");
                assert_eq!(sent["max_tokens"], 2048);
                assert_eq!(sent["response_format"]["type"], "json_object");
                let system = sent["messages"][0]["content"].as_str().unwrap();
                assert!(system.contains(r#"{"kind":"parse_json"}"#));
                assert!(system.contains(r#"{"kind":"stringify_json"}"#));
                assert!(system.contains("Manual starts do not receive example records as input"));
                assert!(system.contains("without JSONPath syntax"));
                assert!(sent["messages"][1]["content"]
                    .as_str()
                    .unwrap()
                    .contains("fixture instruction"));
                let message = if redirect {
                    "HTTP/1.1 307 Temporary Redirect\r\nLocation: /redirect\r\nContent-Length: 0\r\nConnection: close\r\n\r\n".to_string()
                } else {
                    let body = json!({"choices":[{"finish_reason":"stop","message":{"content":"{\"nodes\":[],\"edges\":[]}"}}]}).to_string();
                    format!(
                        "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                        body.len()
                    )
                };
                stream.write_all(message.as_bytes()).await.unwrap();
            }
        });
        assert_eq!(
            local.propose("fixture instruction", None).await.unwrap(),
            "{\"nodes\":[],\"edges\":[]}"
        );
        assert!(local.propose("fixture instruction", None).await.is_err());
        server.await.unwrap();
    }
}
