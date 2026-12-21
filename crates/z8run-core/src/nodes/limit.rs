//! Keep a bounded number of elements at one end of a JSON array.
use crate::engine::NodeExecutor;
use crate::error::{Z8Error, Z8Result};
use crate::message::FlowMessage;
use crate::node_factory;
use serde::Deserialize;
use serde_json::Value;
use std::num::NonZeroU32;

#[derive(Clone, Copy, Default, Deserialize)]
#[serde(rename_all = "lowercase")]
enum Keep {
    #[default]
    First,
    Last,
}

#[derive(Deserialize)]
#[serde(default, rename_all = "camelCase")]
struct LimitConfig {
    max_items: NonZeroU32,
    keep: Keep,
}

impl Default for LimitConfig {
    fn default() -> Self {
        Self {
            max_items: NonZeroU32::MIN,
            keep: Keep::First,
        }
    }
}

pub struct LimitNode {
    config: LimitConfig,
}

#[async_trait::async_trait]
impl NodeExecutor for LimitNode {
    async fn process(&self, mut msg: FlowMessage) -> Z8Result<Vec<FlowMessage>> {
        let Value::Array(mut items) = std::mem::take(&mut msg.payload) else {
            return Err(Z8Error::Internal("Limit requires an array payload".into()));
        };
        let max = self.config.max_items.get() as usize;
        match self.config.keep {
            Keep::First => items.truncate(max),
            Keep::Last => {
                let discard = items.len().saturating_sub(max);
                items.drain(..discard);
            }
        }
        let mut output = msg.derive(msg.source_node, "output", Value::Array(items));
        output.metadata = msg.metadata;
        Ok(vec![output])
    }

    async fn configure(&mut self, value: Value) -> Z8Result<()> {
        if value.is_null() {
            self.config = LimitConfig::default();
        } else {
            self.config = serde_json::from_value(value).map_err(|_| {
                Z8Error::Internal(
                    "Limit expects a positive 32-bit maxItems and keep: first or last".into(),
                )
            })?;
        }
        Ok(())
    }

    async fn validate(&self) -> Z8Result<()> {
        // The typed configuration rules out invalid states.
        Ok(())
    }

    fn node_type(&self) -> &str {
        "limit"
    }
}

node_factory!(LimitNodeFactory, LimitNode, "limit", {
    config: LimitConfig::default()
});

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use uuid::Uuid;

    fn message(payload: Value) -> FlowMessage {
        FlowMessage::new(Uuid::now_v7(), "upstream", payload, Uuid::now_v7())
            .with_metadata("fixture", json!("observable"))
    }

    #[tokio::test]
    async fn keeps_order_on_both_ends_and_handles_small_inputs() {
        let mut node = LimitNode {
            config: LimitConfig::default(),
        };
        let data = json!([null,false,0,{"label":"tiếng Việt"},["nested"]]);
        for (config, input, expected) in [
            (json!({}), data.clone(), json!([null])),
            (json!({"maxItems":2}), data.clone(), json!([null, false])),
            (
                json!({"maxItems":2,"keep":"last"}),
                data.clone(),
                json!([{"label":"tiếng Việt"},["nested"]]),
            ),
            (json!({"maxItems":10,"keep":"last"}), data.clone(), data),
            (json!({"maxItems":2}), json!([]), json!([])),
        ] {
            node.configure(config).await.unwrap();
            let msg = message(input);
            let trace = msg.trace_id;
            let [out]: [FlowMessage; 1] = node.process(msg).await.unwrap().try_into().unwrap();
            assert_eq!(out.payload, expected);
            assert_eq!(out.trace_id, trace);
            assert_eq!(out.metadata["fixture"], "observable");
            assert_eq!(out.source_port, "output");
        }
    }

    #[tokio::test]
    async fn rejects_wrong_types_and_invalid_configuration() {
        let mut node = LimitNode {
            config: LimitConfig::default(),
        };
        assert!(node.process(message(json!({"items":[1]}))).await.is_err());
        for bad in [
            json!({"maxItems":0}),
            json!({"maxItems":-1}),
            json!({"maxItems":1.5}),
            json!({"maxItems":"2"}),
            json!({"maxItems":4294967296u64}),
            json!({"keep":"random"}),
        ] {
            assert!(node.configure(bad).await.is_err());
        }
    }
}
