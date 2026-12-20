//! Facebook Pages webhook contract for explicitly opted-in published hooks.

use axum::http::{HeaderMap, StatusCode};
use hmac::{Hmac, Mac};
use serde_json::{json, Value};
use sha2::Sha256;
use std::collections::{HashMap, HashSet};
use subtle::ConstantTimeEq;
use uuid::Uuid;
use z8run_storage::credential_vault::CredentialVault;

pub(crate) const AUTH_TYPE: &str = "facebook-page";
pub(crate) const CONFIG_ERROR: &str =
    "Facebook webhook requires POST, a literal Page ID and two distinct Vault references";

const MAX_EVENTS: usize = 1000;
type Rejection = (StatusCode, &'static str);

pub(crate) struct Config<'a> {
    page: &'a str,
    secret_key: &'a str,
    verify_key: &'a str,
}

fn digits(s: &str) -> bool {
    !s.is_empty() && s.len() <= 32 && s.bytes().all(|ch| ch.is_ascii_digit())
}

fn vault_key(value: &Value) -> Option<&str> {
    let key = value.as_str()?.strip_prefix("vault:")?;
    (!key.is_empty()
        && key.len() <= 128
        && key
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.')))
    .then_some(key)
}

impl<'a> Config<'a> {
    pub(crate) fn read(config: &'a Value) -> Option<Self> {
        let page = config["facebookPageId"].as_str().filter(|id| digits(id))?;
        let secret_key = vault_key(&config["authToken"])?;
        let verify_key = vault_key(&config["facebookVerifyToken"])?;
        (secret_key != verify_key).then_some(Self {
            page,
            secret_key,
            verify_key,
        })
    }

    pub(crate) async fn challenge<'q>(
        &self,
        query: &'q HashMap<String, String>,
        owner: Uuid,
        vault: &dyn CredentialVault,
    ) -> Result<&'q str, Rejection> {
        let invalid = (
            StatusCode::FORBIDDEN,
            "Invalid Facebook verification request",
        );
        if query.get("hub.mode").map(String::as_str) != Some("subscribe") {
            return Err(invalid);
        }
        let token = query.get("hub.verify_token").ok_or(invalid)?;
        let challenge = query
            .get("hub.challenge")
            .filter(|s| digits(s))
            .ok_or(invalid)?;
        let expected = credential(vault, owner, self.verify_key).await?;
        if !bool::from(expected.as_bytes().ct_eq(token.as_bytes())) {
            return Err(invalid);
        }
        Ok(challenge)
    }

    pub(crate) async fn authenticate(
        &self,
        headers: &HeaderMap,
        body: &[u8],
        owner: Uuid,
        vault: &dyn CredentialVault,
    ) -> Result<Option<Value>, Rejection> {
        let secret = credential(vault, owner, self.secret_key).await?;
        if !verify_signature(secret.as_bytes(), headers, body) {
            return Err((
                StatusCode::UNAUTHORIZED,
                "Invalid Facebook webhook signature",
            ));
        }
        events(body, self.page)
    }
}

async fn credential(
    vault: &dyn CredentialVault,
    owner: Uuid,
    key: &str,
) -> Result<zeroize::Zeroizing<String>, Rejection> {
    vault
        .retrieve(owner, key)
        .await
        .ok()
        .filter(|value| !value.is_empty() && value.len() <= 1024)
        .map(zeroize::Zeroizing::new)
        .ok_or((
            StatusCode::INTERNAL_SERVER_ERROR,
            "Facebook webhook credential is unavailable",
        ))
}

fn verify_signature(secret: &[u8], headers: &HeaderMap, body: &[u8]) -> bool {
    let mut values = headers.get_all("x-hub-signature-256").iter();
    let Some(signature) = values
        .next()
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.strip_prefix("sha256="))
        .filter(|signature| signature.len() == 64)
        .and_then(|v| hex::decode(v).ok())
    else {
        return false;
    };
    if values.next().is_some() {
        return false;
    }
    let Ok(mut mac) = Hmac::<Sha256>::new_from_slice(secret) else {
        return false;
    };
    mac.update(body);
    mac.verify_slice(&signature).is_ok()
}

fn id(value: &Value) -> Option<&str> {
    value.as_str().filter(|id| {
        !id.is_empty()
            && id.len() <= 256
            && id
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.' | b'$' | b':'))
    })
}

fn text(value: &Value) -> Option<&str> {
    value
        .as_str()
        .filter(|text| !text.is_empty() && text.len() <= 16_384)
}

fn message_event<'a>(event: &'a Value, page: &str) -> Option<(&'a str, Value)> {
    let message = &event["message"];
    if event["recipient"]["id"].as_str() != Some(page) || message["is_echo"].as_bool() == Some(true)
    {
        return None;
    }
    let sender = event["sender"]["id"]
        .as_str()
        .filter(|sender| *sender != page && digits(sender))?;
    let event_id = id(&message["mid"])?;
    let text = text(&message["text"])?;
    Some((
        event_id,
        json!({"kind":"message","event_id":event_id,"sender_id":sender,"text":text}),
    ))
}

fn comment_event<'a>(change: &'a Value, page: &str) -> Option<(&'a str, Value)> {
    let value = &change["value"];
    if change["field"].as_str() != Some("feed")
        || value["item"].as_str() != Some("comment")
        || value["verb"].as_str() != Some("add")
    {
        return None;
    }
    // Without a known actor we cannot safely tell a visitor from the Page itself.
    value["from"]["id"]
        .as_str()
        .filter(|sender| *sender != page && digits(sender))?;
    let comment_id = id(&value["comment_id"])?;
    let post_id = id(&value["post_id"])?;
    let text = text(&value["message"])?;
    Some((
        comment_id,
        json!({"kind":"comment","event_id":comment_id,"comment_id":comment_id,"post_id":post_id,"text":text}),
    ))
}

fn events(body: &[u8], page: &str) -> Result<Option<Value>, Rejection> {
    let invalid = (StatusCode::BAD_REQUEST, "Invalid Facebook Page payload");
    let body: Value = serde_json::from_slice(body).map_err(|_| invalid)?;
    if body["object"].as_str() != Some("page") {
        return Err(invalid);
    }
    let entries = body["entry"].as_array().ok_or(invalid)?;
    if entries.len() > MAX_EVENTS {
        return Err(invalid);
    }
    let mut out = Vec::new();
    let mut observed = HashSet::new();
    let mut count = 0;
    for entry in entries {
        if entry["id"].as_str() != Some(page) {
            continue;
        }

        type Normalize = for<'a> fn(&'a Value, &str) -> Option<(&'a str, Value)>;
        let normalizers: [(&str, Normalize); 2] =
            [("messaging", message_event), ("changes", comment_event)];
        for (field, normalize) in normalizers {
            if let Some(items) = entry.get(field) {
                let items = items.as_array().ok_or(invalid)?;
                count += items.len();
                if count > MAX_EVENTS {
                    return Err(invalid);
                }
                for item in items {
                    if let Some((id, event)) = normalize(item, page) {
                        if observed.insert((field, id.to_string())) {
                            out.push(event);
                        }
                    }
                }
            }
        }
    }
    Ok((!out.is_empty()).then(|| json!({"page_id":page,"events":out})))
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::http::HeaderValue;

    #[test]
    fn signature_is_required_for_the_exact_raw_body() {
        let secret = b"disposable webhook test";
        let body = r#"{ "text": "Tiếng Việt" }"#.as_bytes();
        let mut mac = Hmac::<Sha256>::new_from_slice(secret).unwrap();
        mac.update(body);
        let signed = HeaderValue::from_str(&format!(
            "sha256={}",
            hex::encode(mac.finalize().into_bytes())
        ))
        .unwrap();
        let mut headers = HeaderMap::new();
        assert!(!verify_signature(secret, &headers, body));
        headers.insert("x-signature", signed.clone());
        assert!(!verify_signature(secret, &headers, body));
        headers.insert("x-hub-signature-256", signed.clone());
        assert!(verify_signature(secret, &headers, body));
        assert!(!verify_signature(secret, &headers, b"{}"));
        headers.append("x-hub-signature-256", signed);
        assert!(!verify_signature(secret, &headers, body));
    }

    #[test]
    fn normalizes_one_page_and_skips_own_activity_and_duplicate_ids() {
        let message = json!({
            "sender": {"id": "73"}, "recipient": {"id": "42"},
            "message": {"mid": "m_abc", "text": "Xin chào"}
        });
        let echo = json!({
            "sender": {"id": "42"}, "recipient": {"id": "73"},
            "message": {"mid": "m_echo", "text": "Không", "is_echo": true}
        });
        let comment = json!({
            "field": "feed", "value": {
                "item": "comment", "verb": "add", "message": "Bình luận",
                "from": {"id": "77"}, "comment_id": "20_30", "post_id": "42_20"
            }
        });
        let mut own_comment = comment.clone();
        own_comment["value"]["from"]["id"] = json!("42");
        own_comment["value"]["comment_id"] = json!("20_31");
        let mixed = json!({
            "object":"page", "entry":[
                {"id":"99","changes":[comment.clone()]},
                {"id":"42","messaging":[message.clone(), message, echo], "changes":[comment, own_comment]}
            ]
        });
        let actual = events(&serde_json::to_vec(&mixed).unwrap(), "42").unwrap();
        assert_eq!(
            actual,
            Some(json!({
                "page_id":"42",
                "events":[
                    {"kind":"message","event_id":"m_abc","sender_id":"73","text":"Xin chào"},
                    {"kind":"comment","event_id":"20_30","comment_id":"20_30","post_id":"42_20","text":"Bình luận"}
                ]
            }))
        );
    }

    #[test]
    fn ignores_other_pages_and_rejects_invalid_or_oversized_batches() {
        let other = br#"{"object":"page","entry":[{"id":"99","changes":[]}]}"#;
        assert_eq!(events(other, "42").unwrap(), None);
        assert!(events(b"{}", "42").is_err());
        let batch =
            json!({"object":"page","entry":[{"id":"42","messaging":vec![Value::Null;1001]}]});
        assert!(events(&serde_json::to_vec(&batch).unwrap(), "42").is_err());
    }
}
