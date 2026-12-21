//! Offline conversion of the deliberately narrow, data-only n8n import format.
//! This module never evaluates source expressions, resolves Vault references,
//! contacts endpoints, or installs workflow nodes outside its explicit allowlist.
use anyhow::{bail, ensure, Context, Result};
use serde_json::{json, Map, Value};
use std::{
    collections::HashSet,
    fs::File,
    io::{Read, Write},
    path::Path,
};

const MAX_EXPORT_BYTES: u64 = 8 * 1024 * 1024;
const MAX_LITERAL_DEPTH: usize = 32;

pub fn write_converted_export(path: &Path, mut output: impl Write) -> Result<()> {
    let valid_file = "Cannot read a valid JSON export";
    ensure!(
        std::fs::metadata(path).context(valid_file)?.is_file(),
        valid_file
    );
    let file = File::open(path).context(valid_file)?;
    ensure!(file.metadata().context(valid_file)?.is_file(), valid_file);
    let mut bytes = Vec::new();
    file.take(MAX_EXPORT_BYTES + 1)
        .read_to_end(&mut bytes)
        .context("Cannot read a valid JSON export")?;
    ensure!(
        bytes.len() as u64 <= MAX_EXPORT_BYTES,
        "n8n JSON export exceeds 8 MiB"
    );
    let bytes = bytes.strip_prefix(&[0xEF, 0xBB, 0xBF]).unwrap_or(&bytes);
    let source: Value = serde_json::from_slice(bytes)
        .map_err(|_| anyhow::anyhow!("Cannot read a valid JSON export"))?;
    let destination = convert(&source)?;
    serde_json::to_writer_pretty(&mut output, &destination)?;
    writeln!(output)?;
    Ok(())
}

fn only(value: &Value, names: &[&str]) -> bool {
    value
        .as_object()
        .is_some_and(|object| object.keys().all(|key| names.contains(&key.as_str())))
}

fn absent_or_empty(value: Option<&Value>) -> bool {
    value.is_none_or(|value| only(value, &[]))
}

fn text(value: &Value) -> &str {
    value.as_str().unwrap_or_default()
}

fn is_version(value: &Value, allowed: &[f64]) -> bool {
    value
        .as_f64()
        .is_some_and(|number| allowed.contains(&number))
}

fn setting_default<'a>(value: &'a Value, fallback: &'a str) -> &'a str {
    if value.is_null() {
        fallback
    } else {
        text(value)
    }
}

fn reserved(key: &str) -> bool {
    matches!(key, "__proto__" | "constructor" | "prototype")
}

fn simple_key(value: &str, hyphen: bool) -> bool {
    let mut chars = value.bytes();
    value.len() <= 64
        && chars
            .next()
            .is_some_and(|byte| byte.is_ascii_alphabetic() || byte == b'_')
        && chars
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_' || (hyphen && byte == b'-'))
}

fn safe_path(path: &str) -> bool {
    path.split('/').all(|part| {
        !part.is_empty()
            && part
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-'))
    })
}

fn validate_static(value: &Value, field: &str, forbid_keys: bool) -> Result<()> {
    let mut pending = vec![(value, 0usize)];
    while let Some((item, depth)) = pending.pop() {
        ensure!(
            depth <= MAX_LITERAL_DEPTH,
            "{field} supports at most 32 nesting levels"
        );
        match item {
            Value::String(s) => ensure!(
                !(s.starts_with("vault:") || s.starts_with('=') || s.contains("{{")),
                "{field} contains an expression or vault reference"
            ),
            Value::Object(values) => {
                for (key, child) in values {
                    ensure!(
                        !forbid_keys || (!reserved(key) && !key.contains("{{")),
                        "{field} contains a reserved or expression key"
                    );
                    pending.push((child, depth + 1));
                }
            }
            Value::Array(values) => pending.extend(values.iter().map(|child| (child, depth + 1))),
            _ => {}
        }
    }
    Ok(())
}

// The source converter excludes inherited members of Object/Array/String/Number/
// Boolean from body paths. Keep that conservative restriction in native mode so
// an imported workflow cannot silently change JavaScript property lookup semantics.
const INHERITED_KEYS: &[&str] = &[
    "__defineGetter__",
    "__defineSetter__",
    "__lookupGetter__",
    "__lookupSetter__",
    "__proto__",
    "anchor",
    "at",
    "big",
    "blink",
    "bold",
    "charAt",
    "charCodeAt",
    "codePointAt",
    "concat",
    "constructor",
    "copyWithin",
    "endsWith",
    "entries",
    "every",
    "fill",
    "filter",
    "find",
    "findIndex",
    "findLast",
    "findLastIndex",
    "fixed",
    "flat",
    "flatMap",
    "fontcolor",
    "fontsize",
    "forEach",
    "hasOwnProperty",
    "includes",
    "indexOf",
    "isPrototypeOf",
    "isWellFormed",
    "italics",
    "join",
    "keys",
    "lastIndexOf",
    "length",
    "link",
    "localeCompare",
    "map",
    "match",
    "matchAll",
    "normalize",
    "padEnd",
    "padStart",
    "pop",
    "propertyIsEnumerable",
    "push",
    "reduce",
    "reduceRight",
    "repeat",
    "replace",
    "replaceAll",
    "reverse",
    "search",
    "shift",
    "slice",
    "small",
    "some",
    "sort",
    "splice",
    "split",
    "startsWith",
    "strike",
    "sub",
    "substr",
    "substring",
    "sup",
    "toExponential",
    "toFixed",
    "toLocaleLowerCase",
    "toLocaleString",
    "toLocaleUpperCase",
    "toLowerCase",
    "toPrecision",
    "toReversed",
    "toSorted",
    "toSpliced",
    "toString",
    "toUpperCase",
    "toWellFormed",
    "trim",
    "trimEnd",
    "trimLeft",
    "trimRight",
    "trimStart",
    "unshift",
    "valueOf",
    "values",
    "with",
];

// Match the same small grammar, not JavaScript: no calls, computed properties,
// escapes, arbitrary nesting, interpolation, or evaluation.
fn compile_projection(expression: &str, description: &str) -> Result<Transform> {
    let unsupported = || {
        anyhow::anyhow!(
            "{description} supports only 1–8 fixed body fields (up to three levels) with null fallbacks and unique output names"
        )
    };
    if expression.encode_utf16().count() > 2048 {
        return Err(unsupported());
    }
    let expression = expression
        .strip_prefix("={{")
        .ok_or_else(unsupported)?
        .strip_suffix("}}")
        .ok_or_else(unsupported)?
        .trim();
    let fields = expression
        .strip_prefix('(')
        .ok_or_else(unsupported)?
        .strip_suffix(')')
        .ok_or_else(unsupported)?
        .trim();
    let fields = fields
        .strip_prefix('{')
        .ok_or_else(unsupported)?
        .strip_suffix('}')
        .ok_or_else(unsupported)?;
    let mut names = HashSet::new();
    let mut mappings = Vec::new();
    for entry in fields.split(',') {
        let entry = entry.trim().strip_prefix('"').ok_or_else(unsupported)?;
        let (to, rest) = entry.split_once('"').ok_or_else(unsupported)?;
        let rest = rest
            .trim_start()
            .strip_prefix(':')
            .ok_or_else(unsupported)?
            .trim_start()
            .strip_prefix("$json.body?.")
            .ok_or_else(unsupported)?;
        let (from, fallback) = rest.split_once("??").ok_or_else(unsupported)?;
        let segments: Vec<_> = from.trim_end().split("?.").collect();
        if !simple_key(to, true)
            || reserved(to)
            || !names.insert(to)
            || mappings.len() >= 8
            || fallback.trim() != "null"
            || segments.len() > 3
            || segments.iter().any(|part| {
                !simple_key(part, false) || reserved(part) || INHERITED_KEYS.contains(part)
            })
        {
            return Err(unsupported());
        }
        mappings.push(
            json!({"from": format!("body.{}", segments.join(".")), "to": to, "default": null}),
        );
    }
    Ok(Transform::Projection(
        json!({"mappings": mappings, "passThrough": false}),
    ))
}

enum Transform {
    Literal(Value),
    Projection(Value),
}

impl Transform {
    fn render(self) -> (&'static str, &'static str, &'static str, Value) {
        match self {
            Self::Literal(body) => ("function", "Code", "any", json!({"outputValue": body})),
            Self::Projection(config) => ("mapper", "ArrowRightLeft", "object", config),
        }
    }
}

fn convert_set(node: &Value, method: &str) -> Result<Transform> {
    let params = &node["parameters"];
    if params["mode"] == "raw" {
        ensure!(
            is_version(&node["typeVersion"], &[3.5])
                && only(
                    params,
                    &["mode", "jsonOutput", "includeOtherFields", "options"]
                )
                && params
                    .get("includeOtherFields")
                    .is_none_or(|value| value == false)
                && absent_or_empty(params.get("options")),
            "Edit Fields JSON mode requires version 3.5 and no extra options or retained fields"
        );
        let raw = text(&params["jsonOutput"]);
        ensure!(
            params["jsonOutput"].is_string() && raw.encode_utf16().count() <= 16384,
            "Edit Fields JSON output must be JSON text of at most 16384 characters"
        );
        if raw.starts_with('=') {
            ensure!(
                method == "POST",
                "The fixed body field projection requires a POST webhook"
            );
            return compile_projection(raw, "Edit Fields JSON mode");
        }
        ensure!(
            !raw.contains("{{"),
            "Edit Fields JSON contains an expression"
        );
        let body: Value = serde_json::from_str(raw)
            .map_err(|_| anyhow::anyhow!("Edit Fields requires a valid literal JSON object"))?;
        ensure!(
            body.as_object()
                .is_some_and(|map| map.keys().all(|key| simple_key(key, true))),
            "Edit Fields requires a literal JSON object with simple top-level field names"
        );
        validate_static(&body, "Edit Fields JSON", true)?;
        return Ok(Transform::Literal(body));
    }

    let entries = params["assignments"]["assignments"].as_array();
    ensure!(
        is_version(&node["typeVersion"], &[3.3, 3.4, 3.5])
            && only(
                params,
                &["mode", "assignments", "includeOtherFields", "options"]
            )
            && setting_default(&params["mode"], "manual") == "manual"
            && (params["includeOtherFields"].is_null() || params["includeOtherFields"] == false)
            && absent_or_empty(params.get("options"))
            && only(&params["assignments"], &["assignments"])
            && entries.is_some_and(|items| (1..=32).contains(&items.len())),
        "Edit Fields must use versions 3.3–3.5, manual assignments, no retained input, and no custom options"
    );
    let mut body = Map::new();
    for entry in entries.context("Edit Fields assignments missing")? {
        let name = text(&entry["name"]);
        ensure!(
            only(entry, &["id", "name", "type", "value"])
                && simple_key(name, true)
                && !reserved(name)
                && !body.contains_key(name),
            "Edit Fields needs unique, simple top-level field names"
        );
        let value = &entry["value"];
        let typed = match text(&entry["type"]) {
            "string" => value.as_str().is_some_and(|value| !value.trim().is_empty()),
            "boolean" => value.is_boolean(),
            "number" => value.is_number(),
            _ => false,
        };
        ensure!(
            typed,
            "Edit Fields supports only fixed, typed text, number, and boolean values without coercion"
        );
        validate_static(value, "Edit Fields", false)?;
        body.insert(name.to_owned(), value.clone());
    }
    Ok(Transform::Literal(Value::Object(body)))
}

fn status(value: &Value) -> Option<u16> {
    let number = value.as_f64()?;
    if number.fract() != 0.0 || !(200.0..=599.0).contains(&number) {
        return None;
    }
    let code = number as u16;
    (!matches!(code, 204 | 205 | 304)).then_some(code)
}

fn last_node_status(options: Option<&Value>) -> Result<u16> {
    if absent_or_empty(options) {
        return Ok(200);
    }
    let options = options.context("Missing webhook response options")?;
    let collection = &options["responseCode"];
    let values = &collection["values"];
    if only(options, &["responseCode"]) && only(collection, &["values"]) {
        let response = &values["responseCode"];
        let fixed = status(response).filter(|code| {
            only(values, &["responseCode"])
                && matches!(code, 200 | 201 | 301 | 302 | 400 | 401 | 403 | 404)
        });
        let custom = status(&values["customCode"])
            .filter(|_| only(values, &["responseCode", "customCode"]) && response == "customCode");
        if let Some(code) = fixed.or(custom) {
            return Ok(code);
        }
    }
    bail!(
        "Last-node Webhook requires a literal response code that permits a body and no other options"
    )
}

fn validate_line(connections: &Value, chain: &[&Value]) -> Result<()> {
    let names: Vec<_> = chain
        .iter()
        .take(chain.len() - 1)
        .map(|node| text(&node["name"]))
        .collect();
    ensure!(
        only(connections, &names) && names.iter().all(|name| connections.get(*name).is_some()),
        "Expected exactly the connections of a linear webhook flow"
    );
    for (i, name) in names.iter().enumerate() {
        let source = &connections[*name];
        let main = &source["main"];
        let edge = &main[0][0];
        ensure!(
            only(source, &["main"])
                && main.as_array().is_some_and(|rows| rows.len() == 1)
                && main[0].as_array().is_some_and(|edges| edges.len() == 1)
                && only(edge, &["node", "type", "index"])
                && edge["node"] == chain[i + 1]["name"]
                && edge["type"] == "main"
                && edge["index"].as_f64() == Some(0.0),
            "Expected a single main connection to each next node at input 0"
        );
    }
    Ok(())
}

fn node_position(node: &Value, fallback: (f64, f64)) -> (f64, f64) {
    node["position"]
        .as_array()
        .filter(|coords| coords.len() == 2)
        .and_then(|coords| Some((coords[0].as_f64()?, coords[1].as_f64()?)))
        .unwrap_or(fallback)
}

fn port(id: &str, name: &str, kind: &str) -> Value {
    json!({"id":id,"name":name,"type":kind})
}

fn canvas_node(id: &str, position: (f64, f64), data: Value) -> Value {
    json!({"id":id,"type":"z8node","position":{"x":position.0,"y":position.1},"data":data})
}

fn edge(source: &str, target: &str) -> Value {
    json!({"id":format!("{source}-{target}"),"source":source,"target":target,
           "sourceHandle":"output","targetHandle":"input"})
}

fn convert(workflow: &Value) -> Result<Value> {
    let nodes = workflow["nodes"].as_array();
    let settings = &workflow["settings"];
    let workflow_name = text(&workflow["name"]);
    ensure!(
        workflow.is_object()
            && !workflow_name.trim().is_empty()
            && nodes.is_some_and(|nodes| matches!(nodes.len(), 2 | 3))
            && workflow["connections"].is_object()
            && (settings.is_null() || only(settings, &["executionOrder"]))
            && settings
                .get("executionOrder")
                .is_none_or(|value| value == "v1"),
        "Expected a two- or three-node workflow and no custom workflow settings"
    );
    let nodes = nodes.context("Workflow nodes missing")?;
    let mut seen = HashSet::new();
    for node in nodes {
        let name = text(&node["name"]);
        ensure!(
            node.is_object()
                && !name.trim().is_empty()
                && seen.insert(name)
                && node["parameters"].is_object()
                && absent_or_empty(node.get("credentials"))
                && [
                    "disabled",
                    "retryOnFail",
                    "executeOnce",
                    "continueOnFail",
                    "alwaysOutputData"
                ]
                .iter()
                .all(|key| node[*key].is_null() || node[*key] == false)
                && node
                    .get("onError")
                    .is_none_or(|value| value == "stopWorkflow"),
            "Nodes must be enabled, uniquely named and use no credentials or custom execution settings"
        );
    }
    let find = |kind| nodes.iter().find(|node| node["type"] == kind);
    let hook = find("n8n-nodes-base.webhook")
        .context("Unsupported webhook or response node type/version")?;
    let reply = find("n8n-nodes-base.respondToWebhook");
    let set = find("n8n-nodes-base.set");
    let params = &hook["parameters"];
    let last = params["responseMode"] == "lastNode";
    let hook_version = &hook["typeVersion"];
    let valid_shape = if last {
        is_version(hook_version, &[2.3]) && reply.is_none() && set.is_some() && nodes.len() == 2
    } else {
        set.is_some() == (nodes.len() == 3)
            && reply.is_some_and(|node| {
                is_version(&node["typeVersion"], &[1.0, 1.1, 1.2, 1.3, 1.4, 1.5])
            })
    };
    ensure!(
        valid_shape && is_version(hook_version, &[2.0, 2.1, 2.2, 2.3]),
        "Unsupported webhook or response node type/version"
    );
    let method = setting_default(&params["httpMethod"], "GET");
    let path = text(&params["path"]);
    let mut allowed = vec![
        "path",
        "httpMethod",
        "responseMode",
        "authentication",
        "options",
    ];
    if last {
        allowed.push("responseData");
    }
    ensure!(
        only(params, &allowed)
            && (last || absent_or_empty(params.get("options")))
            && setting_default(&params["authentication"], "none") == "none"
            && safe_path(path)
            && ["GET", "POST", "PUT", "PATCH", "DELETE"].contains(&method)
            && (last || params["responseMode"] == "responseNode"),
        "Webhook requires one literal path and method, no auth or extra options, and a supported response mode"
    );
    ensure!(
        !last
            || params
                .get("responseData")
                .is_none_or(|value| { value == "firstEntryJson" || value == "allEntries" }),
        "Last-node Webhook supports only First Entry JSON or All Entries"
    );
    let all_entries = last && params["responseData"] == "allEntries";
    let rp = reply.map(|node| &node["parameters"]);
    let status_code = if last {
        last_node_status(params.get("options"))?
    } else {
        let options = &rp.context("Missing webhook response")?["options"];
        ensure!(
            options.is_null() || only(options, &["responseCode"]),
            "Response must use a final HTTP status that permits a body and no extra options"
        );
        if options["responseCode"].is_null() {
            200
        } else {
            status(&options["responseCode"])
                .context("Response must use a final HTTP status that permits a body")?
        }
    };
    let transform = if let Some(set) = set {
        let all_incoming = rp.is_some_and(|value| value["respondWith"] == "allIncomingItems");
        ensure!(
            last || rp.is_some_and(|value| {
                only(value, &["respondWith", "options"])
                    && (value["respondWith"] == "firstIncomingItem"
                        || (all_incoming
                            && is_version(hook_version, &[2.3])
                            && reply.is_some_and(|node| is_version(&node["typeVersion"], &[1.5]))))
            }),
            "Edit Fields must feed First Incoming Item, or All Incoming Items on Webhook 2.3 and Respond to Webhook 1.5"
        );
        if last {
            validate_line(&workflow["connections"], &[hook, set])?;
        } else {
            validate_line(
                &workflow["connections"],
                &[hook, set, reply.context("Missing webhook response")?],
            )?;
        }
        let selected = convert_set(set, method)?;
        if all_entries || all_incoming {
            // In this linear slice a static Edit Fields node produces one
            // item, so its response array can be formed entirely offline.
            match selected {
                Transform::Literal(body) => Transform::Literal(Value::Array(vec![body])),
                Transform::Projection(_) => {
                    bail!("Array webhook responses currently require fixed Edit Fields values")
                }
            }
        } else {
            selected
        }
    } else {
        let reply = reply.context("Missing webhook response")?;
        let rp = &reply["parameters"];
        ensure!(
            only(rp, &["respondWith", "responseBody", "options"])
                && rp["respondWith"] == "json"
                && rp["responseBody"].is_string(),
            "Response must use literal JSON or a supported fixed body projection in JSON mode"
        );
        let raw = text(&rp["responseBody"]);
        validate_line(&workflow["connections"], &[hook, reply])?;
        if raw.starts_with("={{") {
            ensure!(
                is_version(hook_version, &[2.3])
                    && method == "POST"
                    && is_version(&reply["typeVersion"], &[1.5]),
                "Direct body projection requires Webhook 2.3 POST and Respond to Webhook 1.5"
            );
            compile_projection(raw, "Direct JSON response")?
        } else {
            let body: Value = serde_json::from_str(raw)
                .map_err(|_| anyhow::anyhow!("Invalid literal JSON response"))?;
            ensure!(body.is_object(), "Response must be a JSON object");
            validate_static(&body, "Response", true)?;
            Transform::Literal(body)
        }
    };
    let start = node_position(hook, (0.0, 0.0));
    let end = if last {
        let final_node =
            node_position(set.context("Missing final Edit Fields node")?, (230.0, 0.0));
        (start.0.max(final_node.0) + 230.0, final_node.1)
    } else {
        node_position(reply.context("Missing webhook response")?, (460.0, 0.0))
    };
    let middle = (start.0 / 2.0 + end.0 / 2.0, start.1 / 2.0 + end.1 / 2.0);
    ensure!(
        [start.0, start.1, end.0, end.1, middle.0, middle.1]
            .into_iter()
            .all(f64::is_finite),
        "Canvas position is out of range"
    );
    let (kind, icon, output_kind, config) = transform.render();
    let body_label = set.map_or(
        if kind == "mapper" {
            "Project response fields"
        } else {
            "Set response JSON"
        },
        |node| text(&node["name"]),
    );
    let response_label = reply.map_or("Webhook response", |node| text(&node["name"]));

    let input = port("input", "Input", "any");
    let canvas_nodes = [
        canvas_node(
            "n8n-hook",
            start,
            json!({
                "label":hook["name"],"type":"webhook-trigger","category":"input","icon":"Webhook",
                "config":{"method":method,"path":format!("/{path}"),"authType":"none","responseMode":"last_node"},
                "status":"idle","inputs":[],"outputs":[port("output","Output","object")]
            }),
        ),
        canvas_node(
            "n8n-body",
            set.map_or(middle, |node| node_position(node, middle)),
            json!({
                "label":body_label,"type":kind,"category":"process","icon":icon,"config":config,
                "status":"idle","inputs":[input],"outputs":[port("output","Output",output_kind)]
            }),
        ),
        canvas_node(
            "n8n-response",
            end,
            json!({
                "label":response_label,"type":"http-out","category":"output","icon":"Send",
                "config":{"statusCode":status_code},"status":"idle","inputs":[input],"outputs":[]
            }),
        ),
    ];
    Ok(json!({
        "export_format":1,
        "flow":{
            "name":workflow_name,
            "description":"Converted from n8n. Review before starting; webhook URL changes.",
            "version":"0.1.0",
            "canvas_nodes":canvas_nodes,
            "canvas_edges":[edge("n8n-hook","n8n-body"),edge("n8n-body","n8n-response")],
            "viewport":{"x":0,"y":0,"zoom":1}
        }
    }))
}
