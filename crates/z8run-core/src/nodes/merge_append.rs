//! Append the items of two input streams in port order. The scheduler waits
//! for upstream stages, and the engine drains the two inboxes in order.

use crate::engine::NodeExecutor;
use crate::error::{Z8Error, Z8Result};
use crate::message::FlowMessage;
use crate::node_factory;
use serde_json::Value;

pub(crate) const NODE_TYPE: &str = "merge-append";

pub(crate) fn input_index(port: &str) -> Option<usize> {
    match port {
        "input-1" => Some(0),
        "input-2" => Some(1),
        _ => None,
    }
}

pub(crate) fn valid_config(value: &Value) -> bool {
    value.is_null() || value.as_object().is_some_and(|config| config.is_empty())
}

pub(crate) const CONFIG_ERROR: &str = "Merge Append does not accept configuration settings";

pub struct MergeAppendNode {}

#[async_trait::async_trait]
impl NodeExecutor for MergeAppendNode {
    async fn process(&self, msg: FlowMessage) -> Z8Result<Vec<FlowMessage>> {
        let mut output = FlowMessage::new(msg.source_node, "output", msg.payload, msg.trace_id);
        output.metadata = msg.metadata;
        Ok(vec![output])
    }

    async fn configure(&mut self, value: Value) -> Z8Result<()> {
        if !valid_config(&value) {
            return Err(Z8Error::Internal(CONFIG_ERROR.into()));
        }
        Ok(())
    }

    async fn validate(&self) -> Z8Result<()> {
        Ok(())
    }

    fn node_type(&self) -> &str {
        NODE_TYPE
    }
}

node_factory!(MergeAppendNodeFactory, MergeAppendNode, "merge-append", {});

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use uuid::Uuid;

    #[tokio::test]
    async fn keeps_payload_trace_and_metadata_on_a_new_output() {
        let node = MergeAppendNode {};
        let msg = FlowMessage::new(
            Uuid::now_v7(),
            "second",
            json!({"sku":"same","orderId":"B"}),
            Uuid::now_v7(),
        )
        .with_metadata("lineage", json!({"orderId":"B"}));
        let id = msg.id;
        let trace_id = msg.trace_id;
        let mut result = node.process(msg).await.unwrap();
        assert_eq!(result.len(), 1);
        let output = result.pop().unwrap();
        assert_ne!(output.id, id);
        assert_eq!(output.trace_id, trace_id);
        assert_eq!(output.source_port, "output");
        assert_eq!(output.payload, json!({"sku":"same","orderId":"B"}));
        assert_eq!(output.metadata["lineage"]["orderId"], json!("B"));
    }
}

#[cfg(test)]
mod workflow_tests {
    use super::*;
    use crate::engine::EngineEvent;
    use crate::scheduler::ExecutionPlan;
    use crate::{Flow, FlowEngine, Node, PortType};
    use serde_json::json;
    use std::time::Duration;
    use uuid::Uuid;

    struct Fixture {
        flow: Flow,
        input_2: Uuid,
        merge: Uuid,
        sink: Uuid,
    }

    impl Fixture {
        fn new(skip_second: bool) -> Self {
            let extract = |field| {
                Node::new(field, "json")
                    .with_output("output", PortType::Any)
                    .with_config(json!({"action":"extract","path":field}))
            };
            let split = |name| {
                Node::new(name, "split-out")
                    .with_input("input", PortType::Any)
                    .with_output("output", PortType::Any)
                    .with_config(
                        json!({"field":"lines","itemField":"line","includeFields":"orderId"}),
                    )
            };
            let delay = Node::new("one more stage", "debug")
                .with_input("input", PortType::Any)
                .with_output("output", PortType::Any);
            let first_root = extract("first");
            let first = split("split first");
            let second_root = extract("second");
            let second = if skip_second {
                Node::new("not taken", "if-else")
                    .with_input("input", PortType::Any)
                    .with_output("true", PortType::Any)
                    .with_output("false", PortType::Any)
                    .with_config(json!({"field":"orderId","operator":"eq","value":"neither"}))
            } else {
                split("split second")
            };
            let merge_node = Node::new("append", NODE_TYPE)
                .with_input("input-1", PortType::Any)
                .with_input("input-2", PortType::Any)
                .with_output("output", PortType::Any);
            let output = Node::new("output", "debug").with_input("input", PortType::Any);
            let (a, a1, a2, b, input_2, merge, sink) = (
                first_root.id,
                delay.id,
                first.id,
                second_root.id,
                second.id,
                merge_node.id,
                output.id,
            );

            let mut flow = Flow::new("Merge orders");
            for node in [
                first_root,
                delay,
                first,
                second_root,
                second,
                merge_node,
                output,
            ] {
                flow.add_node(node);
            }
            flow.connect(a, "output", a1, "input").unwrap();
            flow.connect(a1, "output", a2, "input").unwrap();
            flow.connect(a2, "output", merge, "input-1").unwrap();
            flow.connect(b, "output", input_2, "input").unwrap();
            // With no connection on the false port, generic legacy pass-through
            // used to deliver the wrong branch if it had a single connection.
            let port = if skip_second { "true" } else { "output" };
            flow.connect(input_2, port, merge, "input-2").unwrap();
            flow.connect(merge, "output", sink, "input").unwrap();
            Self {
                flow,
                input_2,
                merge,
                sink,
            }
        }

        async fn run(self, first_lines: Value, second_lines: Value) -> Vec<Value> {
            let engine = FlowEngine::new();
            crate::nodes::register_builtin_nodes(&engine).await;
            let trace = Uuid::now_v7();
            let payload = json!({
                "first":{"orderId":"A","lines":first_lines},
                "second":{"orderId":"B","lines":second_lines},
            });
            let mut events = engine.subscribe_events();
            let trigger = FlowMessage::new(Uuid::now_v7(), "input", payload, trace);
            engine
                .execute_with_trigger(self.flow, Some(trigger))
                .await
                .unwrap();
            tokio::time::timeout(Duration::from_secs(3), async {
                let mut outputs = Vec::new();
                loop {
                    match events.recv().await.unwrap() {
                        EngineEvent::MessageSent {
                            from_node,
                            to_node,
                            payload_preview,
                            ..
                        } if (from_node, to_node) == (self.merge, self.sink) => {
                            outputs.push(payload_preview.unwrap());
                        }
                        EngineEvent::FlowCompleted { trace_id, .. } if trace_id == trace => {
                            break outputs;
                        }
                        EngineEvent::FlowError { error, .. } => panic!("{error}"),
                        _ => {}
                    }
                }
            })
            .await
            .expect("workflow did not reach a terminal state")
        }
    }

    #[tokio::test]
    async fn appends_by_port_not_arrival_order_and_preserves_explicit_order_ids() {
        let fixture = Fixture::new(false);
        // Input 2 has fewer stages so its shared SKU reaches the merge first.
        let actual = fixture
            .run(
                json!([{"sku":"shared"},{"sku":"extra"}]),
                json!([{"sku":"shared"}]),
            )
            .await;
        assert_eq!(
            actual,
            vec![
                json!({"orderId":"A","line":{"sku":"shared"}}),
                json!({"orderId":"A","line":{"sku":"extra"}}),
                json!({"orderId":"B","line":{"sku":"shared"}}),
            ]
        );
    }

    #[tokio::test]
    async fn connected_empty_inputs_emit_only_received_items() {
        let first_only = Fixture::new(false)
            .run(json!([{"sku":"shared"}]), json!([]))
            .await;
        assert_eq!(
            first_only,
            vec![json!({"orderId":"A","line":{"sku":"shared"}})]
        );
        let second_only = Fixture::new(false)
            .run(json!([]), json!([{"sku":"shared"}]))
            .await;
        assert_eq!(
            second_only,
            vec![json!({"orderId":"B","line":{"sku":"shared"}})]
        );
        assert!(Fixture::new(false)
            .run(json!([]), json!([]))
            .await
            .is_empty());
        let conditional = Fixture::new(true)
            .run(json!([{"sku":"shared"}]), json!([]))
            .await;
        assert_eq!(conditional, first_only);
    }

    #[test]
    fn rejects_missing_disabled_duplicate_and_unknown_inputs_before_any_stage_runs() {
        let mut missing = Fixture::new(false);
        missing
            .flow
            .edges
            .retain(|edge| edge.from_node != missing.input_2);
        let mut disabled = Fixture::new(false);
        disabled
            .flow
            .find_node_mut(disabled.input_2)
            .unwrap()
            .enabled = false;
        let mut duplicate = Fixture::new(false);
        let edge = duplicate.flow.incoming_edges(duplicate.merge)[0].clone();
        duplicate.flow.edges.push(edge);
        let mut unknown = Fixture::new(false);
        unknown
            .flow
            .edges
            .iter_mut()
            .find(|edge| edge.from_node == unknown.input_2)
            .unwrap()
            .to_port = "input-3".into();
        for fixture in [missing, disabled, duplicate, unknown] {
            assert!(matches!(
                ExecutionPlan::compile(&fixture.flow),
                Err(Z8Error::InvalidConfig { node_id, .. }) if node_id == fixture.merge,
            ));
        }
    }

    #[test]
    fn rejects_invented_source_ports_and_options() {
        let mut source = Fixture::new(false);
        source
            .flow
            .edges
            .iter_mut()
            .find(|edge| edge.from_node == source.input_2)
            .unwrap()
            .from_port = "invented".into();
        assert!(matches!(
            ExecutionPlan::compile(&source.flow),
            Err(Z8Error::PortNotFound { node_id, .. }) if node_id == source.input_2,
        ));
        let mut settings = Fixture::new(false);
        settings.flow.find_node_mut(settings.merge).unwrap().config = json!({"mode":"combine"});
        assert!(matches!(
            ExecutionPlan::compile(&settings.flow),
            Err(Z8Error::InvalidConfig { node_id, .. }) if node_id == settings.merge,
        ));
    }

    #[tokio::test]
    async fn ordinary_receiver_also_keeps_all_predecessors_at_unequal_depths() {
        let mut fixture = Fixture::new(false);
        fixture
            .flow
            .find_node_mut(fixture.merge)
            .unwrap()
            .node_type
            .0 = "debug".into();
        let actual = fixture
            .run(json!([{"sku":"shared"}]), json!([{"sku":"shared"}]))
            .await;
        // Unlike a Merge Append node, an ordinary inbox remains arrival-ordered.
        assert_eq!(
            actual,
            vec![
                json!({"orderId":"B","line":{"sku":"shared"}}),
                json!({"orderId":"A","line":{"sku":"shared"}}),
            ]
        );
    }
}
