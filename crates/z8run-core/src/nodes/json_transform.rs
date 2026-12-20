//! JSON Transform node: parse, stringify, extract fields or filter JSON arrays.
//!
//! Actions:
//! - `parse`: Parse a JSON string into an object.
//! - `stringify`: Convert an object into a JSON string.
//! - `extract`: Extract a nested field using dot-notation path.
//! - `filter_array_eq`: Keep rows whose nested field exactly matches a string (max 256 rows).
//!
//! Config example:
//! ```json
//! { "action": "parse" }
//! { "action": "extract", "path": "data.users" }
//! ```

use crate::engine::NodeExecutor;
use crate::error::Z8Result;
use crate::message::FlowMessage;
use crate::node_factory;
use crate::utils::node_helpers::require_one_of;
use serde_json::Value;
use tracing::debug;

use super::switch::json_path_lookup;
use crate::configure_fields;

pub struct JsonTransformNode {
    name: String,
    action: String, // "parse" | "stringify" | "extract"
    path: String,   // dot-notation path for extract or filter
    equals: Option<String>,
}

#[async_trait::async_trait]
impl NodeExecutor for JsonTransformNode {
    async fn process(&self, msg: FlowMessage) -> Z8Result<Vec<FlowMessage>> {
        debug!(node = %self.name, action = %self.action, "JSON transform");

        let result = match self.action.as_str() {
            "parse" => {
                // Expect payload to be a string containing JSON
                match msg.payload.as_str() {
                    Some(s) => match serde_json::from_str::<Value>(s) {
                        Ok(parsed) => parsed,
                        Err(e) => {
                            let err = serde_json::json!({
                                "error": format!("Failed to parse JSON: {}", e),
                                "input": msg.payload
                            });
                            let out = msg.derive(msg.source_node, "error", err);
                            return Ok(vec![out]);
                        }
                    },
                    None => {
                        // If it's already an object/array, pass through
                        if msg.payload.is_object() || msg.payload.is_array() {
                            msg.payload.clone()
                        } else {
                            let err = serde_json::json!({
                                "error": "Expected a JSON string to parse",
                                "input": msg.payload
                            });
                            let out = msg.derive(msg.source_node, "error", err);
                            return Ok(vec![out]);
                        }
                    }
                }
            }
            "stringify" => {
                if msg.payload.is_string() {
                    // Already a string, pass through
                    msg.payload.clone()
                } else {
                    Value::String(serde_json::to_string(&msg.payload).unwrap_or_default())
                }
            }
            "extract" => {
                if self.path.is_empty() {
                    msg.payload.clone()
                } else {
                    json_path_lookup(&msg.payload, &self.path)
                }
            }
            "filter_array_eq" => filter_array_eq(
                &msg.payload,
                &self.path,
                self.equals.as_deref().unwrap_or_default(),
            )?,
            other => {
                let err = serde_json::json!({
                    "error": format!("Unknown action: {}", other),
                    "supported": ["parse", "stringify", "extract", "filter_array_eq"]
                });
                let out = msg.derive(msg.source_node, "error", err);
                return Ok(vec![out]);
            }
        };

        debug!(node = %self.name, "Transform complete");
        let out = msg.derive(msg.source_node, "output", result);
        Ok(vec![out])
    }

    async fn configure(&mut self, config: Value) -> Z8Result<()> {
        configure_fields!(config, self,
            "name" => name: str,
            "action" => action: str,
            "path" => path: str,
        );
        self.equals = config
            .get("equals")
            .and_then(Value::as_str)
            .map(str::to_owned);
        Ok(())
    }

    async fn validate(&self) -> Z8Result<()> {
        require_one_of(
            &self.action,
            &["parse", "stringify", "extract", "filter_array_eq"],
            "Invalid JSON transform action",
        )?;
        if self.action == "extract" && self.path.is_empty() {
            return Err(crate::error::Z8Error::Internal(
                "Extract action requires a 'path' field".to_string(),
            ));
        }
        if self.action == "filter_array_eq"
            && !valid_array_filter(&self.path, self.equals.as_deref().unwrap_or_default())
        {
            return Err(filter_error(
                "Expected a short object field path and matching text",
            ));
        }
        Ok(())
    }

    fn node_type(&self) -> &str {
        "json"
    }
}

/// Validated by both the draft catalogue and the executable node.
pub fn valid_array_filter(path: &str, equals: &str) -> bool {
    path.len() <= 128
        && path.split('.').all(|part| {
            !part.is_empty()
                && part.len() <= 48
                && !matches!(part, "__proto__" | "prototype" | "constructor")
                && part
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
        })
        && !equals.is_empty()
        && equals.len() <= 128
        && !equals.starts_with("vault:")
        && !equals.chars().any(char::is_control)
}

fn filter_error(message: &str) -> crate::error::Z8Error {
    crate::error::Z8Error::Internal(message.to_string())
}

fn filter_array_eq(payload: &Value, path: &str, equals: &str) -> Z8Result<Value> {
    if !valid_array_filter(path, equals) {
        return Err(filter_error(
            "Expected a short object field path and matching text",
        ));
    }
    let rows = payload
        .as_array()
        .filter(|rows| rows.len() <= 256)
        .ok_or_else(|| filter_error("JSON array filter requires an array with at most 256 rows"))?;
    let selected = rows
        .iter()
        .filter(|row| {
            path.split('.')
                .try_fold(*row, |parent, field| parent.as_object()?.get(field))
                .and_then(Value::as_str)
                == Some(equals)
        })
        .cloned()
        .collect();
    Ok(Value::Array(selected))
}

node_factory!(JsonTransformNodeFactory, JsonTransformNode, "json", {     name: String::new(),
action: "parse".to_string(), path: String::new(), equals: None });

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn test_parse_string_to_object() {
        let node = JsonTransformNode {
            name: "test".into(),
            action: "parse".into(),
            path: String::new(),
            equals: None,
        };
        let msg = FlowMessage::new(
            uuid::Uuid::now_v7(),
            "input",
            Value::String(r#"{"name":"z8run","version":1}"#.into()),
            uuid::Uuid::now_v7(),
        );
        let results = node.process(msg).await.unwrap();
        assert_eq!(results.len(), 1);
        assert_eq!(results[0].payload["name"], "z8run");
        assert_eq!(results[0].payload["version"], 1);
        assert_eq!(results[0].source_port, "output");
    }

    #[tokio::test]
    async fn test_stringify_object() {
        let node = JsonTransformNode {
            name: "test".into(),
            action: "stringify".into(),
            path: String::new(),
            equals: None,
        };
        let msg = FlowMessage::new(
            uuid::Uuid::now_v7(),
            "input",
            serde_json::json!({"key": "value"}),
            uuid::Uuid::now_v7(),
        );
        let results = node.process(msg).await.unwrap();
        assert_eq!(results.len(), 1);
        assert!(results[0].payload.is_string());
    }

    #[tokio::test]
    async fn test_extract_nested_field() {
        let node = JsonTransformNode {
            name: "test".into(),
            action: "extract".into(),
            path: "data.users".into(),
            equals: None,
        };
        let msg = FlowMessage::new(
            uuid::Uuid::now_v7(),
            "input",
            serde_json::json!({"data": {"users": [1, 2, 3]}}),
            uuid::Uuid::now_v7(),
        );
        let results = node.process(msg).await.unwrap();
        assert_eq!(results[0].payload, serde_json::json!([1, 2, 3]));
    }

    #[test]
    fn array_filter_exact_order_bound_and_missing_fields() {
        let input = serde_json::json!([
            {"id": 1, "info":{"status":"paid"}}, {"id": 2, "info":{"status":"Paid"}},
            {"id": 3, "info":{"status":"paid"}}, {"id": 4, "info":{"status":true}},
            {"id": 5}, null
        ]);
        assert_eq!(
            filter_array_eq(&input, "info.status", "paid").unwrap(),
            serde_json::json!([input[0], input[2]])
        );
        assert_eq!(
            filter_array_eq(&input, "missing", "paid").unwrap(),
            serde_json::json!([])
        );
        assert!(filter_array_eq(&serde_json::json!({}), "status", "paid").is_err());
        assert!(filter_array_eq(&Value::Array(vec![Value::Null; 257]), "status", "paid").is_err());
        assert!(filter_array_eq(&input, "status", "vault:forbidden").is_err());
    }

    #[tokio::test]
    async fn test_parse_invalid_json_goes_to_error() {
        let node = JsonTransformNode {
            name: "test".into(),
            action: "parse".into(),
            path: String::new(),
            equals: None,
        };
        let msg = FlowMessage::new(
            uuid::Uuid::now_v7(),
            "input",
            Value::String("not valid json{".into()),
            uuid::Uuid::now_v7(),
        );
        let results = node.process(msg).await.unwrap();
        assert_eq!(results[0].source_port, "error");
    }
}
