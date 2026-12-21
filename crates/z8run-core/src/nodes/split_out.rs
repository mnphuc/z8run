//! Emits one object per element of an array field, optionally carrying
//! selected fields of that same input object into each output.
use crate::engine::NodeExecutor;
use crate::error::{Z8Error, Z8Result};
use crate::message::FlowMessage;
use crate::node_factory;
use serde::Deserialize;
use serde_json::{Map, Value};
use std::collections::HashSet;

const MAX_ITEMS: usize = 1_000;
const MAX_OUTPUT_BYTES: usize = 8 * 1024 * 1024;

#[derive(Deserialize)]
#[serde(default, rename_all = "camelCase")]
struct SplitConfig {
    field: String,
    item_field: String,
    include_fields: String,
}

impl Default for SplitConfig {
    fn default() -> Self {
        Self {
            field: "items".into(),
            item_field: "item".into(),
            include_fields: String::new(),
        }
    }
}

pub struct SplitOutNode {
    config: SplitConfig,
}

impl SplitOutNode {
    fn retained_fields(&self) -> impl Iterator<Item = &str> {
        self.config
            .include_fields
            .split(',')
            .map(str::trim)
            .filter(|key| !key.is_empty())
    }
}

fn bad_split(message: &str) -> Z8Error {
    Z8Error::Internal(message.into())
}

#[async_trait::async_trait]
impl NodeExecutor for SplitOutNode {
    async fn process(&self, mut input: FlowMessage) -> Z8Result<Vec<FlowMessage>> {
        let Value::Object(mut row) = std::mem::take(&mut input.payload) else {
            return Err(bad_split("Split Out requires an object payload"));
        };
        let Some(Value::Array(items)) = row.remove(&self.config.field) else {
            return Err(bad_split(
                "Split Out requires an array at the configured field",
            ));
        };
        if items.is_empty() {
            return Ok(Vec::new());
        }
        if items.len() > MAX_ITEMS {
            return Err(bad_split(
                "Split Out supports at most 1000 elements per input",
            ));
        }

        let retained: Map<String, Value> = self
            .retained_fields()
            .filter_map(|key| row.remove(key).map(|value| (key.to_owned(), value)))
            .collect();
        // Reject amplification before cloning the retained fields or metadata.
        let retained_bytes = serde_json::to_vec(&retained)?.len()
            + serde_json::to_vec(&input.metadata)?.len()
            + serde_json::to_vec(&self.config.item_field)?.len()
            + 4;
        let mut bytes = retained_bytes.saturating_mul(items.len());
        for item in &items {
            bytes = bytes.saturating_add(serde_json::to_vec(item)?.len());
            if bytes > MAX_OUTPUT_BYTES {
                return Err(bad_split("Split Out output exceeds its 8 MiB limit"));
            }
        }

        Ok(items
            .into_iter()
            .map(|value| {
                let mut payload = retained.clone();
                payload.insert(self.config.item_field.clone(), value);
                let mut output = input.derive(input.source_node, "output", Value::Object(payload));
                output.metadata = input.metadata.clone();
                output
            })
            .collect())
    }

    async fn configure(&mut self, config: Value) -> Z8Result<()> {
        self.config = if config.is_null() {
            SplitConfig::default()
        } else {
            serde_json::from_value(config)
                .map_err(|_| bad_split("Invalid Split Out configuration"))?
        };
        self.validate().await
    }

    async fn validate(&self) -> Z8Result<()> {
        let plain = |key: &str| !key.is_empty() && key.len() <= 128 && !key.contains(['.', ',']);
        if !plain(&self.config.field) || !plain(&self.config.item_field) {
            return Err(bad_split("Split Out requires top-level field names"));
        }
        let mut unique = HashSet::new();
        for key in self.retained_fields() {
            if !plain(key)
                || key == self.config.field
                || key == self.config.item_field
                || !unique.insert(key)
                || unique.len() > 16
            {
                return Err(bad_split(
                    "Split Out accepts up to 16 distinct retained fields without conflicts",
                ));
            }
        }
        Ok(())
    }

    fn node_type(&self) -> &str {
        "split-out"
    }
}

node_factory!(SplitOutNodeFactory, SplitOutNode, "split-out", {
    config: SplitConfig::default()
});

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine::{EngineEvent, NodeExecutorFactory};
    use crate::flow::{Edge, Flow};
    use crate::{FlowEngine, Node, PortType};
    use serde_json::json;
    use std::sync::Arc;
    use std::time::Duration;
    use uuid::Uuid;

    #[tokio::test]
    async fn retains_origin_through_downstream_mapping_in_a_real_flow() {
        let engine = FlowEngine::new();
        engine
            .register_node_type(Arc::new(crate::nodes::loop_node::LoopNodeFactory))
            .await;
        engine
            .register_node_type(Arc::new(SplitOutNodeFactory))
            .await;
        engine
            .register_node_type(Arc::new(crate::nodes::mapper::MapperNodeFactory))
            .await;
        engine
            .register_node_type(Arc::new(crate::nodes::debug::DebugNodeFactory))
            .await;

        let orders = Node::new("orders", "loop")
            .with_output("item", PortType::Object)
            .with_output("done", PortType::Object)
            .with_config(json!({"field":"orders"}));
        let unwrap = Node::new("order", "mapper")
            .with_input("input", PortType::Any)
            .with_output("output", PortType::Object)
            .with_config(json!({"mappings":[{"from":"item.orderId","to":"orderId"},{"from":"item.lines","to":"lines"}]}));
        let split = Node::new("split", "split-out")
            .with_input("input", PortType::Object)
            .with_output("output", PortType::Object)
            .with_config(json!({"field":"lines","itemField":"line","includeFields":"orderId"}));
        let map = Node::new("downstream", "mapper")
            .with_input("input", PortType::Object)
            .with_output("output", PortType::Object)
            .with_config(json!({"mappings":[{"from":"orderId","to":"originalOrder"},{"from":"line.sku","to":"sku"}]}));
        let sink = Node::new("sink", "debug").with_input("input", PortType::Any);
        let (o, u, s, m, d) = (orders.id, unwrap.id, split.id, map.id, sink.id);
        let mut flow = Flow::new("Synthetic order origins");
        for node in [orders, unwrap, split, map, sink] {
            flow.add_node(node);
        }
        // Both declared Loop ports are connected so the engine's single-edge
        // legacy pass-through cannot send its completion marker as an order.
        let done = Node::new("done", "debug").with_input("input", PortType::Any);
        let done_id = done.id;
        flow.add_node(done);
        for (from, port, to) in [
            (o, "item", u),
            (o, "done", done_id),
            (u, "output", s),
            (s, "output", m),
            (m, "output", d),
        ] {
            flow.edges.push(Edge::new(from, port, to, "input"));
        }

        let mut events = engine.subscribe_events();
        let trace = Uuid::now_v7();
        engine
            .execute_with_trigger(
                flow,
                Some(FlowMessage::new(
                    o,
                    "input",
                    json!({
                        "orders":[
                            {"orderId":"A","lines":[{"sku":"shared"},{"sku":"extra"}]},
                            {"orderId":"no-lines","lines":[]},
                            {"orderId":"B","lines":[{"sku":"shared"}]}
                        ]
                    }),
                    trace,
                )),
            )
            .await
            .unwrap();
        let outputs = tokio::time::timeout(Duration::from_secs(5), async {
            let mut outputs = Vec::new();
            loop {
                match events.recv().await.unwrap() {
                    EngineEvent::MessageSent {
                        from_node,
                        to_node,
                        payload_preview,
                        ..
                    } if from_node == m && to_node == d => outputs.push(payload_preview.unwrap()),
                    EngineEvent::FlowCompleted { trace_id, .. } if trace_id == trace => {
                        break outputs
                    }
                    EngineEvent::FlowError { error, .. } => panic!("{error}"),
                    _ => {}
                }
            }
        })
        .await
        .unwrap();
        assert_eq!(
            outputs,
            vec![
                json!({"originalOrder":"A","sku":"shared"}),
                json!({"originalOrder":"A","sku":"extra"}),
                json!({"originalOrder":"B","sku":"shared"}),
            ]
        );
    }

    #[tokio::test]
    async fn workflow_reports_full_buffer_instead_of_waiting_for_unscheduled_consumer() {
        let engine = FlowEngine::new();
        engine
            .register_node_type(Arc::new(SplitOutNodeFactory))
            .await;
        engine
            .register_node_type(Arc::new(crate::nodes::debug::DebugNodeFactory))
            .await;
        let start = Node::new("split", "split-out").with_output("output", PortType::Object);
        let sink = Node::new("sink", "debug").with_input("input", PortType::Any);
        let (split, sink_id) = (start.id, sink.id);
        let mut flow = Flow::new("Synthetic oversized batch");
        flow.edges
            .push(Edge::new(split, "output", sink_id, "input"));
        flow.add_node(start);
        flow.add_node(sink);
        let mut events = engine.subscribe_events();
        let message =
            FlowMessage::new(split, "input", json!({"items":vec![0;257]}), Uuid::now_v7());
        engine
            .execute_with_trigger(flow, Some(message))
            .await
            .unwrap();
        tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                match events.recv().await.unwrap() {
                    EngineEvent::FlowError { error, .. } => {
                        assert!(error.contains("Downstream buffer capacity exceeded"));
                        break;
                    }
                    EngineEvent::FlowCompleted { .. } => {
                        panic!("partial result appeared successful")
                    }
                    EngineEvent::NodeStarted { node_id, .. } if node_id == sink_id => {
                        panic!("the downstream node must not run on a partial result");
                    }
                    _ => {}
                }
            }
        })
        .await
        .unwrap();
    }

    #[tokio::test]
    async fn handles_empty_and_rejects_invalid_or_excessive_inputs() {
        let node = SplitOutNodeFactory
            .create(json!({"includeFields":"orderId,flag"}))
            .await
            .unwrap();
        let message = |payload| FlowMessage::new(Uuid::now_v7(), "input", payload, Uuid::now_v7());
        assert!(node
            .process(message(json!({"items":[]})))
            .await
            .unwrap()
            .is_empty());
        assert!(node.process(message(json!({"items":null}))).await.is_err());
        assert!(node.process(message(json!({}))).await.is_err());
        assert!(node
            .process(message(json!({"items":vec![Value::Null;1001]})))
            .await
            .is_err());
        assert!(node
            .process(message(
                json!({"items":vec![Value::Null;1000],"orderId":"x".repeat(9000)})
            ))
            .await
            .is_err());
        let output = node
            .process(message(
                json!({"items":[0,false,null],"orderId":"A","flag":false,"unwanted":true}),
            ))
            .await
            .unwrap();
        assert_eq!(
            output.into_iter().map(|m| m.payload).collect::<Vec<_>>(),
            vec![
                json!({"item":0,"orderId":"A","flag":false}),
                json!({"item":false,"orderId":"A","flag":false}),
                json!({"item":null,"orderId":"A","flag":false}),
            ]
        );
        assert!(SplitOutNodeFactory
            .create(json!({"includeFields":"item"}))
            .await
            .is_err());
        assert!(SplitOutNodeFactory
            .create(json!({"field":"nested.items"}))
            .await
            .is_err());
    }
}
