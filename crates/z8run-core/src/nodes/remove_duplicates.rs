//! Stable deduplication of one JSON array, with no cross-message history.
use crate::engine::NodeExecutor;
use crate::error::{Z8Error, Z8Result};
use crate::message::FlowMessage;
use crate::node_factory;
use serde::Deserialize;
use serde_json::Value;
use std::collections::HashSet;

const MAX_ITEMS: usize = 10_000;
const MAX_FIELD_BYTES: usize = 256;

#[derive(Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
struct DedupeConfig {
    dedupe_field: String,
}

pub struct RemoveDuplicatesNode {
    config: DedupeConfig,
}

fn invalid(reason: &str) -> Z8Error {
    Z8Error::Internal(reason.to_owned())
}

impl RemoveDuplicatesNode {
    fn key<'a>(&self, item: &'a Value) -> Z8Result<&'a Value> {
        if self.config.dedupe_field.is_empty() {
            return Ok(item);
        }
        // Literal top-level property, not a JSON path. Null is a present value.
        item.as_object()
            .and_then(|fields| fields.get(&self.config.dedupe_field))
            .ok_or_else(|| invalid("Remove Duplicates requires the selected field on every item"))
    }
}

#[async_trait::async_trait]
impl NodeExecutor for RemoveDuplicatesNode {
    async fn process(&self, mut msg: FlowMessage) -> Z8Result<Vec<FlowMessage>> {
        let Value::Array(items) = std::mem::take(&mut msg.payload) else {
            return Err(invalid("Remove Duplicates requires an array payload"));
        };
        if items.len() > MAX_ITEMS {
            return Err(invalid(
                "Remove Duplicates accepts up to 10000 items per input",
            ));
        }

        // Borrow keys while finding first occurrences; never clone complete
        // items or let hash table iteration order change workflow output order.
        let keep = {
            let mut seen = HashSet::with_capacity(items.len());
            items
                .iter()
                .map(|item| self.key(item).map(|key| seen.insert(key)))
                .collect::<Z8Result<Vec<_>>>()?
        };
        let unique = items
            .into_iter()
            .zip(keep)
            .filter_map(|(item, keep)| keep.then_some(item))
            .collect();
        let mut output = msg.derive(msg.source_node, "output", Value::Array(unique));
        output.metadata = msg.metadata;
        Ok(vec![output])
    }

    async fn configure(&mut self, value: Value) -> Z8Result<()> {
        self.config = if value.is_null() {
            DedupeConfig::default()
        } else {
            serde_json::from_value(value)
                .map_err(|_| invalid("Remove Duplicates expects a string dedupeField"))?
        };
        self.validate().await
    }

    async fn validate(&self) -> Z8Result<()> {
        if self.config.dedupe_field.len() > MAX_FIELD_BYTES {
            return Err(invalid(
                "Remove Duplicates field name must fit within 256 bytes",
            ));
        }
        Ok(())
    }

    fn node_type(&self) -> &str {
        "remove-duplicates"
    }
}

node_factory!(
    RemoveDuplicatesNodeFactory,
    RemoveDuplicatesNode,
    "remove-duplicates",
    {
        config: DedupeConfig::default()
    }
);

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use uuid::Uuid;

    fn node() -> RemoveDuplicatesNode {
        RemoveDuplicatesNode {
            config: DedupeConfig::default(),
        }
    }

    fn message(payload: Value) -> FlowMessage {
        FlowMessage::new(Uuid::now_v7(), "upstream", payload, Uuid::now_v7())
            .with_metadata("fixture", json!("dedupe"))
    }

    #[tokio::test]
    async fn keeps_first_structurally_equal_values_and_array_order() {
        let input = serde_json::from_str(
            r#"[null,{"b":2,"a":1},{"a":1,"b":2},[0,1],[1,0],[0,1],false,0,1,1.0,"1",null]"#,
        )
        .unwrap();
        let msg = message(input);
        let trace = msg.trace_id;
        let [output]: [FlowMessage; 1] = node().process(msg).await.unwrap().try_into().unwrap();
        assert_eq!(
            output.payload,
            json!([null, {"a":1,"b":2}, [0, 1], [1, 0], false, 0, 1, 1.0, "1"])
        );
        assert_eq!(output.trace_id, trace);
        assert_eq!(output.metadata["fixture"], "dedupe");
        assert_eq!(output.source_port, "output");
    }

    #[tokio::test]
    async fn literal_key_accepts_null_and_keeps_complete_first_row() {
        let mut node = node();
        node.configure(json!({"dedupeField":"item.id"}))
            .await
            .unwrap();
        let payload = json!([
            {"item.id":null,"name":"first null"},
            {"item.id":null,"name":"later null"},
            {"item.id":17,"name":"first number"},
            {"item.id":17,"name":"later number"},
            {"item.id":"17","name":"string"},
        ]);
        let output = node.process(message(payload.clone())).await.unwrap();
        assert_eq!(
            output[0].payload,
            json!([payload[0], payload[2], payload[4]])
        );
        // The executor carries no state between separate input messages.
        let replay = node.process(message(payload)).await.unwrap();
        assert_eq!(replay[0].payload, output[0].payload);
        for bad in [json!([{}]), json!([false]), json!([{"item":{"id":17}}])] {
            assert!(node.process(message(bad)).await.is_err());
        }
    }

    #[tokio::test]
    async fn handles_empty_input_and_rejects_invalid_shape_and_size() {
        let mut node = node();
        let output = node.process(message(json!([]))).await.unwrap();
        assert_eq!(output[0].payload, json!([]));
        assert!(node.process(message(json!({"items":[1,1]}))).await.is_err());
        assert!(node
            .process(message(Value::Array(vec![Value::Null; MAX_ITEMS + 1])))
            .await
            .is_err());
        assert!(node.configure(json!({"dedupeField":42})).await.is_err());
        assert!(node
            .configure(json!({"dedupeField":"a".repeat(MAX_FIELD_BYTES + 1)}))
            .await
            .is_err());
    }
}
