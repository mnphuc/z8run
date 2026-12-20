//! Read-only compatibility inventory for exported n8n workflows.
//!
//! Candidates are leads for migration, not a promise that a node can be imported
//! or that the resulting workflow will behave the same.

use anyhow::{bail, Result};
use serde_json::{json, Value};
use std::{collections::BTreeSet, fs::File, io::Read as _, path::Path};

const MAX_EXPORT_BYTES: usize = 16 * 1024 * 1024;

fn candidate(node_type: &str) -> Option<&'static str> {
    Some(match node_type.strip_prefix("n8n-nodes-base.")? {
        "scheduleTrigger" => "cron-trigger",
        "webhook" => "webhook-trigger",
        "httpRequest" => "http-request",
        "if" => "if-else",
        "switch" => "switch",
        "filter" => "filter",
        "set" => "mapper",
        "aggregate" => "aggregator",
        _ => return None,
    })
}

fn nonempty_object(value: Option<&Value>) -> bool {
    value
        .and_then(Value::as_object)
        .is_some_and(|object| !object.is_empty())
}

fn has_expression(value: Option<&Value>) -> bool {
    let mut pending: Vec<_> = value.into_iter().collect();
    while let Some(value) = pending.pop() {
        match value {
            Value::String(s) if s.starts_with('=') || s.contains("{{") => return true,
            Value::Array(values) => pending.extend(values),
            Value::Object(values) => pending.extend(values.values()),
            _ => {}
        }
    }
    false
}

fn audit_workflow(workflow: &Value, ordinal: usize) -> Result<Value> {
    let (Some(nodes), Some(connections)) = (
        workflow.get("nodes").and_then(Value::as_array),
        workflow.get("connections").and_then(Value::as_object),
    ) else {
        bail!("Workflow #{ordinal}: expected nodes and connections.");
    };

    let mut mapped = 0;
    let mut credentials = false;
    let mut expressions = false;
    let mut node_reports = Vec::with_capacity(nodes.len());
    for (index, node) in nodes.iter().enumerate() {
        let j = index + 1;
        let Some(node_type) = node.get("type").and_then(Value::as_str).filter(|s| {
            !s.trim_matches(|c: char| c == '\u{FEFF}' || (c != '\u{0085}' && c.is_whitespace()))
                .is_empty()
        }) else {
            bail!("Workflow #{ordinal}, node #{j}: missing node type.");
        };
        let candidate = candidate(node_type);
        mapped += usize::from(candidate.is_some());
        let requires_credentials = nonempty_object(node.get("credentials"));
        let has_expressions = has_expression(node.get("parameters"));
        credentials |= requires_credentials;
        expressions |= has_expressions;

        node_reports.push(json!({
            "node": j,
            "type": node_type,
            "typeVersion": node.get("typeVersion").filter(|v| v.is_number()),
            "candidate": candidate,
            "requiresCredentials": requires_credentials,
            "hasExpressions": has_expressions,
            "disabled": node.get("disabled").and_then(Value::as_bool) == Some(true),
        }));
    }

    let mut connection_types = BTreeSet::new();
    for edge_types in connections.values() {
        let Some(edge_types) = edge_types.as_object() else {
            bail!("Workflow #{ordinal}: invalid connections.");
        };
        connection_types.extend(edge_types.keys().map(String::as_str));
    }
    let mut connection_types: Vec<_> = connection_types.into_iter().collect();
    // JavaScript sort() uses UTF-16 code units, unlike Rust's string ordering.
    connection_types.sort_by(|a, b| a.encode_utf16().cmp(b.encode_utf16()));
    let unmapped = nodes.len() - mapped;
    let mut blockers = Vec::new();
    if unmapped != 0 {
        blockers.push("unmapped-node-types");
    }
    if credentials {
        blockers.push("credentials-to-reconfigure");
    }
    if expressions {
        blockers.push("expressions-to-review");
    }
    if connection_types
        .iter()
        .any(|edge_type| *edge_type != "main")
    {
        blockers.push("non-main-connections");
    }
    if nonempty_object(workflow.get("settings")) {
        blockers.push("workflow-settings-to-review");
    }
    Ok(json!({
        "workflow": ordinal,
        "candidates": mapped,
        "unmapped": unmapped,
        "connectionTypes": connection_types,
        "blockers": blockers,
        "nodes": node_reports,
    }))
}

/// Creates the former n8n audit script's JSON-compatible migration inventory.
/// Never evaluates workflow expressions or reads credential values for output.
pub fn audit_n8n_export(input: &Value) -> Result<Value> {
    let workflows = input
        .as_array()
        .map_or(std::slice::from_ref(input), Vec::as_slice);
    if workflows.is_empty() {
        bail!("Expected at least one n8n workflow.");
    }
    workflows
        .iter()
        .enumerate()
        .map(|(i, workflow)| audit_workflow(workflow, i + 1))
        .collect::<Result<Vec<_>>>()
        .map(Value::Array)
}

/// Reads a bounded regular JSON export without exposing its path, parse
/// details, or contents on error. Allows one UTF-8 BOM, like the old CLI.
pub fn read_and_audit_n8n_export(path: &Path) -> Result<Value> {
    let generic = || anyhow::anyhow!("Cannot read a valid JSON export.");
    let mut bytes = Vec::new();
    if !std::fs::metadata(path).map_err(|_| generic())?.is_file() {
        return Err(generic());
    }
    let file = File::open(path).map_err(|_| generic())?;
    if !file.metadata().map_err(|_| generic())?.is_file() {
        return Err(generic());
    }
    file.take((MAX_EXPORT_BYTES + 1) as u64)
        .read_to_end(&mut bytes)
        .map_err(|_| generic())?;
    let input = parse_bytes(&bytes)?;
    audit_n8n_export(&input)
}

fn parse_bytes(bytes: &[u8]) -> Result<Value> {
    if bytes.len() > MAX_EXPORT_BYTES {
        bail!("Cannot read a valid JSON export: 16 MiB limit.");
    }
    let data = bytes.strip_prefix(b"\xEF\xBB\xBF").unwrap_or(bytes);
    serde_json::from_slice(data).map_err(|_| anyhow::anyhow!("Cannot read a valid JSON export."))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reports_candidates_and_ordered_blockers_without_config_or_credential_values() {
        let input = json!({
            "name": "private-name",
            "nodes": [
                {
                    "type": "n8n-nodes-base.httpRequest",
                    "typeVersion": 4.2,
                    "credentials": { "api": { "id": "private-id" } },
                    "parameters": { "headers": [{ "value":"={{ $json.token }}",
                                                    "literal":"private-value"}] }
                },
                {"type": "@n8n/n8n-nodes-langchain.agent", "disabled": true}
            ],
            "connections": { "private-node": { "ai_tool":[[]], "main":[[]] } },
            "settings": { "errorWorkflow": "private-settings" }
        });
        let report = audit_n8n_export(&input).unwrap();
        assert_eq!(
            report,
            json!([{
                "workflow": 1,
                "candidates": 1,
                "unmapped": 1,
                "connectionTypes": ["ai_tool","main"],
                "blockers": ["unmapped-node-types","credentials-to-reconfigure",
                             "expressions-to-review","non-main-connections",
                             "workflow-settings-to-review"],
                "nodes": [{
                    "node": 1,"type": "n8n-nodes-base.httpRequest","typeVersion": 4.2,
                    "candidate": "http-request","requiresCredentials": true,
                    "hasExpressions": true, "disabled": false
                },{
                    "node": 2,"type": "@n8n/n8n-nodes-langchain.agent","typeVersion": null,
                    "candidate": null,"requiresCredentials": false,
                    "hasExpressions": false, "disabled": true
                }]
            }])
        );
        let output = report.to_string();
        assert!(!output.contains("private-"));
        assert!(!output.contains("$json"));
    }

    #[test]
    fn detects_expression_values_but_not_keys_and_requires_boolean_disabled() {
        let report = audit_n8n_export(&json!({
            "nodes":[
                {"type":"n8n-nodes-base.set", "parameters":{"{{ key }}":"safe"}, "disabled":"true",
                 "typeVersion":"3.5", "credentials":[]},
                {"type":"n8n-nodes-base.webhook", "parameters":[["prefix {{ value }}"]]},
                {"type":"n8n-nodes-base.filter", "parameters":"=value"}
            ],
            "connections":{}, "settings":[{"id":"ignored"}]
        }))
        .unwrap();
        let nodes = report[0]["nodes"].as_array().unwrap();
        assert_eq!(nodes[0]["hasExpressions"], false);
        assert_eq!(nodes[0]["disabled"], false);
        assert_eq!(nodes[0]["typeVersion"], Value::Null);
        assert_eq!(nodes[0]["requiresCredentials"], false);
        assert_eq!(nodes[1]["hasExpressions"], true);
        assert_eq!(nodes[2]["hasExpressions"], true);
        assert_eq!(report[0]["blockers"], json!(["expressions-to-review"]));
    }

    #[test]
    fn batch_and_connection_reporting_preserve_order_and_deduplicate() {
        let report = audit_n8n_export(&json!([
            {"nodes": [],"connections": {"A": {"main": [[]], "\u{E000}": null},
                                         "B": {"main": [[]], "\u{10000}": null}}},
            {"nodes":[{"type":"n8n-nodes-base.scheduleTrigger"}],"connections":{}}
        ]))
        .unwrap();
        assert_eq!(report[0]["workflow"], 1);
        assert_eq!(report[1]["workflow"], 2);
        assert_eq!(
            report[0]["connectionTypes"],
            json!(["main", "\u{10000}", "\u{E000}"])
        );
        assert_eq!(report[1]["nodes"][0]["candidate"], "cron-trigger");
    }

    #[test]
    fn malformed_reports_do_not_echo_untrusted_values() {
        for (input, expected) in [
            (json!([]), "Expected at least one n8n workflow."),
            (
                json!([{"nodes":[],"connections":{}}, "private-value"]),
                "Workflow #2: expected nodes and connections.",
            ),
            (
                json!({"nodes":[{"type":" \u{FEFF}"}],"connections":{}}),
                "Workflow #1, node #1: missing node type.",
            ),
            (
                json!({"nodes":[],"connections":{"private-value":[]}}),
                "Workflow #1: invalid connections.",
            ),
        ] {
            assert_eq!(audit_n8n_export(&input).unwrap_err().to_string(), expected);
        }
    }

    #[test]
    fn parser_accepts_one_bom_and_redacts_invalid_json_and_oversize() {
        assert_eq!(parse_bytes(b"\xEF\xBB\xBF{}").unwrap(), json!({}));
        assert_eq!(
            parse_bytes(b"private-value").unwrap_err().to_string(),
            "Cannot read a valid JSON export."
        );
        let too_large = vec![b' '; MAX_EXPORT_BYTES + 1];
        assert_eq!(
            parse_bytes(&too_large).unwrap_err().to_string(),
            "Cannot read a valid JSON export: 16 MiB limit."
        );
    }
}
