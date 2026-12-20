//! Read-only Google Sheets Values Get / Batch Get connector.
use crate::egress::{self, EgressClient, EgressError};
use crate::engine::{NodeExecutor, NodeExecutorFactory};
use crate::error::{Z8Error, Z8Result};
use crate::message::FlowMessage;
use reqwest::{header, Url};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::time::Duration;

const KIND: &str = "google-sheets";
const ORIGIN: &str = "https://sheets.googleapis.com";
const MAX_BYTES: usize = 1024 * 1024;

#[derive(Clone, Copy, Default, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
enum Render {
    #[default]
    FormattedValue,
    UnformattedValue,
    Formula,
}

impl Render {
    fn as_str(self) -> &'static str {
        match self {
            Self::FormattedValue => "FORMATTED_VALUE",
            Self::UnformattedValue => "UNFORMATTED_VALUE",
            Self::Formula => "FORMULA",
        }
    }
}

#[derive(Deserialize)]
#[serde(default, rename_all = "camelCase", deny_unknown_fields)]
struct Config {
    spreadsheet_id: String,
    range: String,
    value_render_option: Render,
    token: String,
    timeout: u64,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            spreadsheet_id: String::new(),
            range: String::new(),
            value_render_option: Render::default(),
            token: String::new(),
            timeout: 5000,
        }
    }
}

fn config_error(message: &'static str) -> Z8Error {
    Z8Error::Internal(format!("Google Sheets: {message}"))
}

impl Config {
    fn validate(&self) -> Z8Result<()> {
        if self.spreadsheet_id.is_empty()
            || self.spreadsheet_id.len() > 256
            || !self
                .spreadsheet_id
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || b"-_".contains(&c))
        {
            return Err(config_error("enter a literal spreadsheet ID, not a URL"));
        }
        let count = self.ranges().count();
        if count == 0
            || count > 8
            || self.range.len() > 2048
            || self.ranges().any(|range| {
                range.trim().is_empty()
                    || range.len() > 1024
                    || matches!(range, "." | "..")
                    || range.chars().any(char::is_control)
                    || range.trim_start().starts_with("vault:")
                    || range.contains("{{")
            })
        {
            return Err(config_error(
                "enter up to eight literal A1 or R1C1 ranges, one per line",
            ));
        }
        let base = self.token.trim_end_matches('=');
        if base.is_empty()
            || self.token.len() > 4096
            || !base
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || b"-._~+/".contains(&c))
        {
            return Err(config_error(
                "provide a Google OAuth access token from Vault",
            ));
        }
        if !(100..=15_000).contains(&self.timeout) {
            return Err(config_error("timeout must be 100–15000 milliseconds"));
        }
        Ok(())
    }

    fn ranges(&self) -> impl Iterator<Item = &str> {
        self.range.lines()
    }

    fn batch(&self) -> bool {
        self.ranges().nth(1).is_some()
    }

    fn url(&self, root: &Url) -> Url {
        let mut url = root.clone();
        {
            let mut path = url
                .path_segments_mut()
                .expect("Google Sheets API root is hierarchical");
            path.clear()
                .extend(["v4", "spreadsheets", &self.spreadsheet_id]);
            if self.batch() {
                path.push("values:batchGet");
            } else {
                path.extend(["values", self.ranges().next().expect("validated range")]);
            }
        }
        {
            let mut query = url.query_pairs_mut();
            if self.batch() {
                for range in self.ranges() {
                    query.append_pair("ranges", range);
                }
            }
            query
                .append_pair("majorDimension", "ROWS")
                .append_pair("valueRenderOption", self.value_render_option.as_str());
        }
        url
    }
}

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
struct Values {
    range: String,
    #[serde(default = "rows")]
    major_dimension: String,
    #[serde(default)]
    values: Vec<Vec<Value>>,
}

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
struct BatchValues {
    spreadsheet_id: String,
    value_ranges: Vec<Values>,
}

impl Values {
    fn valid(&self) -> bool {
        !self.range.trim().is_empty()
            && self.major_dimension == "ROWS"
            && !self
                .values
                .iter()
                .flatten()
                .any(|v| v.is_object() || v.is_array())
    }
}

fn rows() -> String {
    "ROWS".into()
}

#[derive(Clone, Copy)]
struct Failure {
    code: &'static str,
    error: &'static str,
    status: Option<u16>,
}

impl Failure {
    const fn local(code: &'static str, error: &'static str) -> Self {
        Self {
            code,
            error,
            status: None,
        }
    }

    fn status(status: u16) -> Self {
        let (code, error) = match status {
            400 => (
                "invalid_range",
                "Google Sheets rejected the requested range",
            ),
            401 => (
                "unauthorized",
                "Google rejected the access token; it may have expired",
            ),
            403 => (
                "forbidden",
                "Google denied access; check spreadsheet sharing and token scope",
            ),
            404 => (
                "not_found",
                "Google could not find or grant access to the spreadsheet",
            ),
            429 => ("rate_limited", "Google Sheets rate limit reached"),
            300..=399 => (
                "redirect_refused",
                "Google Sheets redirect was not followed",
            ),
            _ => (
                "google_error",
                "Google Sheets returned an unexpected status",
            ),
        };
        Self {
            code,
            error,
            status: Some(status),
        }
    }

    fn payload(self) -> Value {
        json!({"code": self.code, "error": self.error, "status": self.status})
    }
}

const INVALID_RESPONSE: Failure = Failure::local(
    "invalid_response",
    "Google Sheets returned an invalid value range",
);

struct GoogleSheetsNode {
    config: Config,
    #[cfg(test)]
    mock: Option<(EgressClient, Url)>,
}

impl GoogleSheetsNode {
    async fn fetch(&self, client: &EgressClient, origin: &Url) -> Result<Value, Failure> {
        let url = self.config.url(origin);
        let response = client
            .get(url.as_str())
            .map_err(|_| {
                Failure::local(
                    "egress_blocked",
                    "Google Sheets destination is not permitted",
                )
            })?
            .header(header::ACCEPT, "application/json")
            .bearer_auth(&self.config.token)
            .timeout(Duration::from_millis(self.config.timeout))
            .send()
            .await
            .map_err(|error| {
                if error.is_timeout() {
                    Failure::local("timeout", "Google Sheets request timed out")
                } else {
                    Failure::local("network_error", "Could not connect to Google Sheets")
                }
            })?;
        if !response.status().is_success() {
            // Do not forward the provider's body, headers, or URLs.
            return Err(Failure::status(response.status().as_u16()));
        }
        let bytes = client
            .read_bytes_with_limit(response, MAX_BYTES)
            .await
            .map_err(|error| match error {
                EgressError::TooLarge(_) => Failure::local(
                    "response_too_large",
                    "Google Sheets returned too many bytes; use a smaller range",
                ),
                EgressError::Http(ref error) if error.is_timeout() => {
                    Failure::local("timeout", "Google Sheets request timed out")
                }
                _ => Failure::local("network_error", "Could not read the Google Sheets response"),
            })?;
        if self.config.batch() {
            let result: BatchValues =
                serde_json::from_slice(&bytes).map_err(|_| INVALID_RESPONSE)?;
            if result.spreadsheet_id != self.config.spreadsheet_id
                || result.value_ranges.len() != self.config.ranges().count()
                || !result.value_ranges.iter().all(Values::valid)
            {
                return Err(INVALID_RESPONSE);
            }
            serde_json::to_value(result).map_err(|_| INVALID_RESPONSE)
        } else {
            let result: Values = serde_json::from_slice(&bytes).map_err(|_| INVALID_RESPONSE)?;
            if !result.valid() {
                return Err(INVALID_RESPONSE);
            }
            serde_json::to_value(result).map_err(|_| INVALID_RESPONSE)
        }
    }
}

#[async_trait::async_trait]
impl NodeExecutor for GoogleSheetsNode {
    async fn process(&self, msg: FlowMessage) -> Z8Result<Vec<FlowMessage>> {
        self.validate().await?;
        let client = egress::client_without_redirects();
        let origin = Url::parse(ORIGIN).expect("fixed Google Sheets API origin");
        #[cfg(test)]
        let (client, origin) = self
            .mock
            .as_ref()
            .map_or((client, &origin), |(c, u)| (c, u));
        #[cfg(not(test))]
        let origin = &origin;
        let (port, output) = match self.fetch(client, origin).await {
            Ok(output) => ("output", output),
            Err(error) => ("error", error.payload()),
        };
        Ok(vec![msg.derive(msg.source_node, port, output)])
    }

    async fn configure(&mut self, config: Value) -> Z8Result<()> {
        self.config = serde_json::from_value(config)
            .map_err(|_| config_error("unsupported or invalid configuration"))?;
        Ok(())
    }

    async fn validate(&self) -> Z8Result<()> {
        self.config.validate()
    }

    fn node_type(&self) -> &str {
        KIND
    }
}

pub struct GoogleSheetsNodeFactory;

#[async_trait::async_trait]
impl NodeExecutorFactory for GoogleSheetsNodeFactory {
    async fn create(&self, config: Value) -> Z8Result<Box<dyn NodeExecutor>> {
        let mut node = GoogleSheetsNode {
            config: Config::default(),
            #[cfg(test)]
            mock: None,
        };
        node.configure(config).await?;
        Ok(Box::new(node))
    }

    fn node_type(&self) -> &str {
        KIND
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::egress::EgressPolicy;
    use crate::engine::{EngineEvent, FlowEngine};
    use crate::flow::{Edge, Flow};
    use crate::node::{Node, PortType};
    use std::sync::Arc;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;
    use tokio::task::JoinHandle;

    fn workflow_config() -> Value {
        json!({
            "spreadsheetId":"example_book-123",
            "range":"'Q1 Data/Europe'!A1:B2",
            "valueRenderOption":"UNFORMATTED_VALUE",
            "token":"fixture-token",
        })
    }

    struct LoopbackFactory {
        client: EgressClient,
        origin: Url,
    }

    #[async_trait::async_trait]
    impl NodeExecutorFactory for LoopbackFactory {
        async fn create(&self, config: Value) -> Z8Result<Box<dyn NodeExecutor>> {
            let mut node = GoogleSheetsNode {
                config: Config::default(),
                mock: Some((self.client.clone(), self.origin.clone())),
            };
            node.configure(config).await?;
            Ok(Box::new(node))
        }

        fn node_type(&self) -> &str {
            KIND
        }
    }

    type Reply = (&'static str, &'static str, String);

    async fn server(replies: Vec<Reply>) -> (LoopbackFactory, JoinHandle<Vec<String>>) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let origin = Url::parse(&format!("http://{}", listener.local_addr().unwrap())).unwrap();
        let task = tokio::spawn(async move {
            let mut seen = Vec::new();
            for (status, headers, payload) in replies {
                let (mut stream, _) = listener.accept().await.unwrap();
                let mut req = Vec::new();
                let mut buf = [0u8; 1024];
                while !req.ends_with(b"\r\n\r\n") {
                    let read = stream.read(&mut buf).await.unwrap();
                    assert!(read > 0 && req.len() < 8192);
                    req.extend_from_slice(&buf[..read]);
                }
                seen.push(String::from_utf8(req).unwrap());
                let body = if payload.len() > MAX_BYTES {
                    ""
                } else {
                    &payload
                };
                let response = format!("HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n{headers}\r\n{body}", payload.len());
                stream.write_all(response.as_bytes()).await.unwrap();
            }
            seen
        });
        let client = EgressClient::without_redirects(EgressPolicy::strict("127.0.0.1"));
        (LoopbackFactory { client, origin }, task)
    }

    #[test]
    fn request_path_preserves_range_as_one_escaped_segment_on_fixed_https_host() {
        let mut data = workflow_config();
        data["range"] = json!("'Q1 Data/?#% Europe'!A1:B2");
        let cfg: Config = serde_json::from_value(data).unwrap();
        cfg.validate().unwrap();
        let url = cfg.url(&Url::parse(ORIGIN).unwrap());
        assert_eq!(url.scheme(), "https");
        assert_eq!(url.host_str(), Some("sheets.googleapis.com"));
        assert_eq!(url.fragment(), None);
        let parts: Vec<_> = url.path_segments().unwrap().collect();
        assert_eq!(
            &parts[..4],
            ["v4", "spreadsheets", "example_book-123", "values"]
        );
        assert_eq!(parts.len(), 5);
        assert!(parts[4].contains("%2F%3F%23%25"));
        assert_eq!(
            url.query().unwrap(),
            "majorDimension=ROWS&valueRenderOption=UNFORMATTED_VALUE"
        );
        for (key, value) in [
            ("url", json!("https://elsewhere.invalid")),
            ("spreadsheetId", json!("../private")),
            ("range", json!("..")),
            ("range", json!("{{dynamic.range}}")),
            ("range", json!("vault:fixture")),
            ("range", json!("A1\n\nB2")),
            ("token", json!("vault:unresolved")),
            ("token", json!("")),
            ("token", json!("token\nnotallowed")),
            ("timeout", json!(15001)),
            ("valueRenderOption", json!("unknown")),
        ] {
            let mut data = workflow_config();
            data[key] = value;
            if let Ok(cfg) = serde_json::from_value::<Config>(data) {
                assert!(cfg.validate().is_err(), "{key}");
            }
        }
    }

    async fn run_engine(factory: LoopbackFactory, config: Value) -> Value {
        let engine = FlowEngine::new();
        crate::nodes::register_builtin_nodes(&engine).await;
        assert!(engine.has_node_type(KIND).await);
        engine.register_node_type(Arc::new(factory)).await;
        let read = Node::new("Read rows", KIND)
            .with_output("output", PortType::Object)
            .with_config(config);
        let sink = Node::new("Receive rows", "debug").with_input("input", PortType::Any);
        let sink_id = sink.id;
        let edge = Edge::new(read.id, "output", sink_id, "input");
        let mut flow = Flow::new("Sheets read");
        let flow_id = flow.id;
        flow.add_node(read);
        flow.add_node(sink);
        flow.edges.push(edge);

        let mut events = engine.subscribe_events();
        engine.execute(flow).await.unwrap();
        tokio::time::timeout(Duration::from_secs(3), async {
            loop {
                match events.recv().await.unwrap() {
                    EngineEvent::NodeCompleted {
                        flow_id: id,
                        node_id,
                        output_preview,
                        ..
                    } if id == flow_id && node_id == sink_id => break output_preview.unwrap(),
                    EngineEvent::FlowError {
                        flow_id: id, error, ..
                    } if id == flow_id => panic!("{error}"),
                    _ => {}
                }
            }
        })
        .await
        .unwrap()
    }

    #[tokio::test]
    async fn real_workflow_engine_reads_typed_sheet_rows_from_local_mock() {
        let (factory, server) = server(vec![(
            "200 OK",
            "",
            json!({"range":"'Q1 Data/Europe'!A1:B2","majorDimension":"ROWS",
                   "values":[["Coffee","Available"],[2,true]],"extra":"do not emit"})
            .to_string(),
        )])
        .await;
        let output = run_engine(factory, workflow_config()).await;
        assert_eq!(
            output,
            json!({"range":"'Q1 Data/Europe'!A1:B2",
            "majorDimension":"ROWS","values":[["Coffee","Available"],[2,true]]})
        );
        let requests = server.await.unwrap();
        assert!(requests[0].starts_with("GET /v4/spreadsheets/example_book-123/values/"));
        assert!(requests[0].contains("Q1%20Data%2FEurope"));
        assert!(requests[0].contains("authorization: Bearer fixture-token"));
    }

    #[tokio::test]
    async fn real_engine_reads_multiple_tabs_in_one_request() {
        let mut config = workflow_config();
        config["range"] = json!("'Q1 Data/Europe'!A1:B2\r\n'Inputs & Outputs'!C2:C3");
        let config_typed: Config = serde_json::from_value(config.clone()).unwrap();
        config_typed.validate().unwrap();
        let url = config_typed.url(&Url::parse(ORIGIN).unwrap());
        assert_eq!(
            url.path(),
            "/v4/spreadsheets/example_book-123/values:batchGet"
        );
        assert_eq!(url.host_str(), Some("sheets.googleapis.com"));
        let (factory, requests) = server(vec![(
            "200 OK",
            "",
            json!({
                "spreadsheetId":"example_book-123", "ignored":"not output",
                "valueRanges":[
                    {"range":"'Q1 Data/Europe'!A1:B2", "values":[["Coffee"],[2,true]]},
                    {"range":"'Inputs & Outputs'!C2:C3", "majorDimension":"ROWS"}
                ]
            })
            .to_string(),
        )])
        .await;
        assert_eq!(
            run_engine(factory, config).await,
            json!({
                "spreadsheetId":"example_book-123",
                "valueRanges":[
                    {"range":"'Q1 Data/Europe'!A1:B2", "values":[["Coffee"],[2,true]],"majorDimension":"ROWS"},
                    {"range":"'Inputs & Outputs'!C2:C3", "values":[], "majorDimension":"ROWS"}
                ]
            })
        );
        let requests = requests.await.unwrap();
        assert_eq!(requests.len(), 1);
        assert_eq!(
            requests[0].lines().next().unwrap(),
            format!("GET {}?{} HTTP/1.1", url.path(), url.query().unwrap())
        );
        assert!(!requests[0]
            .lines()
            .next()
            .unwrap()
            .contains("fixture-token"));
        assert!(requests[0].contains("authorization: Bearer fixture-token"));
        let params: Vec<_> = url
            .query_pairs()
            .filter(|(name, _)| name == "ranges")
            .map(|(_, value)| value.into_owned())
            .collect();
        assert_eq!(
            params,
            ["'Q1 Data/Europe'!A1:B2", "'Inputs & Outputs'!C2:C3"]
        );
    }

    #[tokio::test]
    async fn batch_rejects_partial_result_wrong_book_and_unbounded_input() {
        let (factory, requests) = server(vec![
            (
                "200 OK",
                "",
                json!({"spreadsheetId":"other","valueRanges":[{"range":"A1"},{"range":"B1"}]})
                    .to_string(),
            ),
            (
                "200 OK",
                "",
                json!({"spreadsheetId":"example_book-123","valueRanges":[{"range":"A1"}]})
                    .to_string(),
            ),
        ])
        .await;
        let mut config = workflow_config();
        config["range"] = json!("A1\nB1");
        let node = GoogleSheetsNode {
            config: serde_json::from_value(config.clone()).unwrap(),
            mock: Some((factory.client, factory.origin)),
        };
        for _ in 0..2 {
            let msg = FlowMessage::new(
                uuid::Uuid::now_v7(),
                "input",
                Value::Null,
                uuid::Uuid::now_v7(),
            );
            let result = node.process(msg).await.unwrap();
            assert_eq!(result[0].source_port, "error");
            assert_eq!(result[0].payload["code"], "invalid_response");
        }
        assert_eq!(requests.await.unwrap().len(), 2);
        for ranges in [
            vec!["A1"; 9].join("\n"),
            format!("{}\n{}", "X".repeat(1024), "X".repeat(1024)),
            "A1\n{{B1}}".into(),
        ] {
            config["range"] = json!(ranges);
            assert!(serde_json::from_value::<Config>(config.clone())
                .unwrap()
                .validate()
                .is_err());
        }
    }

    #[tokio::test]
    async fn node_refuses_redirects_oversized_invalid_and_private_errors() {
        let private = "fake-provider-response-not-for-output";
        let (factory, server) = server(vec![
            ("401 Unauthorized", "", private.into()),
            ("403 Forbidden", "", private.into()),
            ("429 Too Many Requests", "", private.into()),
            (
                "302 Found",
                "Location: /must-not-follow\r\n",
                private.into(),
            ),
            ("200 OK", "", "X".repeat(MAX_BYTES + 1)),
            (
                "200 OK",
                "",
                json!({"range":"A1","values":[[{}]]}).to_string(),
            ),
            ("200 OK", "", json!({"range":"A1:B2"}).to_string()),
        ])
        .await;
        let node = GoogleSheetsNode {
            config: serde_json::from_value(workflow_config()).unwrap(),
            mock: Some((factory.client, factory.origin)),
        };
        for code in [
            Some("unauthorized"),
            Some("forbidden"),
            Some("rate_limited"),
            Some("redirect_refused"),
            Some("response_too_large"),
            Some("invalid_response"),
            None,
        ] {
            let msg = FlowMessage::new(
                uuid::Uuid::now_v7(),
                "input",
                json!({}),
                uuid::Uuid::now_v7(),
            );
            let result = node.process(msg).await.unwrap();
            if let Some(code) = code {
                assert_eq!(result[0].source_port, "error");
                assert_eq!(result[0].payload["code"], code);
                assert!(!result[0].payload.to_string().contains(private));
            } else {
                assert_eq!(result[0].source_port, "output");
                assert_eq!(result[0].payload["values"], json!([]));
            }
        }
        assert_eq!(server.await.unwrap().len(), 7);
    }
}
