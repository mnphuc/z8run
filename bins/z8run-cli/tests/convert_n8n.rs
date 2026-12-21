use serde_json::{json, Value};
use std::{
    fs,
    path::{Path, PathBuf},
    process::{Command, Output},
    sync::atomic::{AtomicUsize, Ordering},
};

const EXAMPLE: &str = include_str!("../../../scripts/fixtures/n8n-webhook.json");
static NEXT_ID: AtomicUsize = AtomicUsize::new(0);

fn invoke(path: &Path) -> Output {
    Command::new(env!("CARGO_BIN_EXE_z8run"))
        .args(["convert-n8n", "--"])
        .arg(path)
        .env("PATH", "")
        .output()
        .unwrap()
}

fn fixture(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../scripts/fixtures")
        .join(name)
}

fn convert_bytes(input: &[u8]) -> Output {
    let path = std::env::temp_dir().join(format!(
        "z8run-convert-test-{}-{}.json",
        std::process::id(),
        NEXT_ID.fetch_add(1, Ordering::Relaxed),
    ));
    fs::write(&path, input).unwrap();
    let result = invoke(&path);
    fs::remove_file(path).unwrap();
    result
}

fn converted(output: Output) -> Value {
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(output.stderr.is_empty());
    serde_json::from_slice(&output.stdout).unwrap()
}

#[test]
fn native_command_converts_all_supported_fixtures_with_empty_path() {
    for (name, path, code, kind) in [
        ("n8n-webhook.json", "/migration-check", 201, "function"),
        (
            "n8n-webhook-edit-fields.json",
            "/migration-edit-fields",
            202,
            "function",
        ),
        (
            "n8n-webhook-static-json.json",
            "/migration-static-json",
            202,
            "function",
        ),
        (
            "n8n-webhook-projection.json",
            "/migration-project-field",
            202,
            "mapper",
        ),
        (
            "n8n-webhook-multi-projection.json",
            "/migration-project-fields",
            202,
            "mapper",
        ),
        (
            "n8n-webhook-nested-projection.json",
            "/migration-nested-fields",
            202,
            "mapper",
        ),
        (
            "n8n-webhook-direct-projection.json",
            "/migration-direct-json",
            202,
            "mapper",
        ),
        (
            "n8n-webhook-last-node.json",
            "/migration-last-node",
            202,
            "function",
        ),
        (
            "n8n-webhook-last-projection.json",
            "/migration-last-json",
            202,
            "mapper",
        ),
    ] {
        let export = converted(invoke(&fixture(name)));
        assert_eq!(export["export_format"], 1, "{name}");
        let flow = &export["flow"];
        assert_eq!(
            flow["canvas_nodes"][0]["data"]["config"]["path"], path,
            "{name}"
        );
        assert_eq!(flow["canvas_nodes"][1]["data"]["type"], kind, "{name}");
        assert_eq!(
            flow["canvas_nodes"][2]["data"]["config"]["statusCode"], code,
            "{name}"
        );
        assert_eq!(flow["canvas_edges"].as_array().unwrap().len(), 2, "{name}");
    }
}

#[test]
fn literal_json_and_nested_projection_preserve_typed_values() {
    let body = converted(invoke(&fixture("n8n-webhook-static-json.json")));
    assert_eq!(
        body["flow"]["canvas_nodes"][1]["data"]["config"]["outputValue"],
        json!({"order":{"lines":[{"sku":"A-1","quantity":2}],"paid":false},"tags":["việt",0],"note":null,"message":""}),
    );
    let projection = converted(invoke(&fixture("n8n-webhook-nested-projection.json")));
    assert_eq!(
        projection["flow"]["canvas_nodes"][1]["data"]["config"]["mappings"][0],
        json!({"from":"body.customer.profile.name","to":"customerName","default":null}),
    );
}

#[test]
fn unsupported_or_invalid_exports_emit_nothing_and_do_not_repeat_input() {
    for mutate in [
        |flow: &mut Value| flow["nodes"][0]["credentials"] = json!({"demo":"synthetic-secret"}),
        |flow: &mut Value| {
            flow["nodes"][1]["parameters"]["responseBody"] = json!("={{ synthetic-secret }}")
        },
        |flow: &mut Value| {
            flow["nodes"][1]["parameters"]["responseBody"] =
                json!("{\"safe\":\"vault:synthetic-secret\"}")
        },
        |flow: &mut Value| flow["nodes"][1]["parameters"]["options"]["responseCode"] = json!(204),
        |flow: &mut Value| flow["nodes"][0]["parameters"]["path"] = json!("/synthetic-secret"),
        |flow: &mut Value| flow["settings"]["saveManualExecutions"] = json!(true),
    ] {
        let mut export = serde_json::from_str(EXAMPLE).unwrap();
        mutate(&mut export);
        let result = convert_bytes(&serde_json::to_vec(&export).unwrap());
        assert!(!result.status.success());
        assert!(result.stdout.is_empty());
        assert!(!String::from_utf8_lossy(&result.stderr).contains("synthetic-secret"));
    }
    assert!(!convert_bytes(b"not an export").status.success());
    assert!(!convert_bytes(&vec![b' '; 8 * 1024 * 1024 + 1])
        .status
        .success());
}

#[test]
fn imports_utf8_bom_without_reading_server_settings() {
    let mut bytes = vec![0xef, 0xbb, 0xbf];
    bytes.extend_from_slice(EXAMPLE.as_bytes());
    assert_eq!(converted(convert_bytes(&bytes))["export_format"], 1);
}

#[test]
fn static_response_arrays_preserve_one_item_and_typed_values() {
    for (name, path, body) in [
        (
            "n8n-webhook-last-all-entries.json",
            "/migration-last-all-entries",
            json!([{"order":{"lines":[{"sku":"A-1","qty":0}],"paid":false},"labels":["tiếng Việt",null,""]}]),
        ),
        (
            "n8n-webhook-response-all-items.json",
            "/migration-response-all-items",
            json!([{"service":"migration","count":3,"active":false}]),
        ),
    ] {
        let export = converted(invoke(&fixture(name)));
        let flow = &export["flow"];
        assert_eq!(flow["canvas_nodes"][0]["data"]["config"]["path"], path);
        assert_eq!(
            flow["canvas_nodes"][1]["data"]["config"],
            json!({"outputValue": body})
        );
        assert_eq!(flow["canvas_nodes"][2]["data"]["config"]["statusCode"], 202);
        assert_eq!(flow["canvas_edges"].as_array().unwrap().len(), 2);
    }
}

#[test]
fn array_responses_do_not_widen_import_validation() {
    let load = |name| serde_json::from_slice::<Value>(&fs::read(fixture(name)).unwrap()).unwrap();
    let mut last = load("n8n-webhook-last-all-entries.json");
    last["nodes"][1]["parameters"]["jsonOutput"] =
        json!(r#"={{ ({"val": $json.body?.value ?? null}) }}"#);
    let mut reply = load("n8n-webhook-response-all-items.json");
    reply["nodes"][2]["typeVersion"] = json!(1.4);
    let mut wrapped = load("n8n-webhook-response-all-items.json");
    wrapped["nodes"][2]["parameters"]["options"]["responseKey"] = json!("data");
    let mut credential = load("n8n-webhook-last-all-entries.json");
    credential["nodes"][0]["credentials"] = json!({"demo":"synthetic-array-secret"});
    let mut binary = load("n8n-webhook-last-all-entries.json");
    binary["nodes"][0]["parameters"]["responseData"] = json!("firstEntryBinary");
    let mut branching = load("n8n-webhook-response-all-items.json");
    branching["connections"]["Edit Fields"]["main"][0]
        .as_array_mut()
        .unwrap()
        .push(json!({"node":"Respond to Webhook","type":"main","index":0}));
    for (export, reason) in [
        (
            last,
            "Array webhook responses currently require fixed Edit Fields values",
        ),
        (reply, "Respond to Webhook 1.5"),
        (wrapped, "no extra options"),
        (credential, "no credentials"),
        (binary, "All Entries"),
        (branching, "Expected a single main connection"),
    ] {
        let result = convert_bytes(&serde_json::to_vec(&export).unwrap());
        assert!(!result.status.success());
        assert!(result.stdout.is_empty());
        let error = String::from_utf8_lossy(&result.stderr);
        assert!(error.contains(reason), "{error}");
        assert!(!error.contains("synthetic-array-secret"));
    }
}
