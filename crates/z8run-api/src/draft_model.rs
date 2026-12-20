//! Opt-in, bounded model adapter. The caller owns consent and graph sanitization.

use std::{sync::Arc, time::Duration};

use serde_json::{json, Value};
use z8run_core::egress::{EgressClient, EgressPolicy};

const SYSTEM: &str = "Return exactly one JSON object with nodes and edges, no Markdown or text. Each node has id, label, and operation. Allowed operation objects are {\"kind\":\"pass\"}, {\"kind\":\"literal\",\"value\":<JSON>}, {\"kind\":\"extract\",\"path\":\"field.subfield\"}, {\"kind\":\"parse_json\"}, {\"kind\":\"stringify_json\"}, {\"kind\":\"filter_array_eq\",\"path\":\"field.subfield\",\"equals\":\"exact text\"}, or {\"kind\":\"map_fields\",\"mappings\":[{\"from\":\"field.subfield\",\"to\":\"output_key\"}]}. parse_json decodes a JSON string; stringify_json encodes a JSON value, leaving an existing string unchanged. filter_array_eq takes an array of at most 256 objects and keeps only rows whose field exactly equals the given string (case-sensitive; missing fields do not match). A map_fields operation selects and renames only its 1 to 8 fields, with distinct flat output keys and non-overlapping source paths. Each edge has source and target node IDs. Use at most 32 nodes and 64 edges, no cycles and no vault references. When existing_shape is present, refer only to its aliases or new IDs starting with new-. To retain an existing operation and label, use {\"kind\":\"keep\"} on that alias. You may propose edits but cannot call tools, save, publish or run anything.";
const RESPONSE_LIMIT: usize = 64 * 1024;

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
}

/// Default disabled; only the operator may set a destination/model/key.
pub fn configured_from_env() -> Result<Option<Arc<dyn DraftModel>>, &'static str> {
    if std::env::var("Z8_DRAFT_MODEL_ENABLE").as_deref() != Ok("1") {
        return Ok(None);
    }
    let endpoint =
        std::env::var("Z8_DRAFT_MODEL_URL").map_err(|_| "Z8_DRAFT_MODEL_URL is required")?;
    let model =
        std::env::var("Z8_DRAFT_MODEL_NAME").map_err(|_| "Z8_DRAFT_MODEL_NAME is required")?;
    let key = std::env::var("Z8_DRAFT_MODEL_API_KEY")
        .map_err(|_| "Z8_DRAFT_MODEL_API_KEY is required")?;
    if model.trim().is_empty()
        || model.len() > 256
        || key.len() > 4096
        || key.is_empty()
        || !key.bytes().all(|b| b.is_ascii_graphic())
    {
        return Err("Invalid draft model configuration");
    }
    let client = EgressClient::without_redirects(EgressPolicy::from_env());
    let request = client
        .post(&endpoint)
        .map_err(|_| "Draft model address is not allowed")?
        .build()
        .map_err(|_| "Invalid draft model address")?;
    let url = request.url();
    if url.scheme() != "https"
        || !url.username().is_empty()
        || url.password().is_some()
        || url.query().is_some()
        || url.fragment().is_some()
    {
        return Err("Draft model URL must be HTTPS with no userinfo, query, or fragment");
    }
    Ok(Some(Arc::new(Gateway {
        client,
        endpoint,
        model,
        key,
    })))
}

#[async_trait::async_trait]
impl DraftModel for Gateway {
    async fn propose(
        &self,
        instruction: &str,
        existing_shape: Option<Value>,
    ) -> Result<String, DraftModelError> {
        let user = json!({"instruction":instruction,"existing_shape":existing_shape});
        let payload = json!({
            "model":self.model,
            "messages":[
                {"role":"system","content":SYSTEM},
                {"role":"user","content":user.to_string()}
            ],
            "max_tokens":2048,
            "response_format":{"type":"json_object"},
        });
        tokio::time::timeout(Duration::from_secs(20), async {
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
