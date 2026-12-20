//! Read-only Facebook Pages Graph API connector. Graph destination and fields are fixed.
use crate::egress::{self, EgressClient, EgressError};
use crate::engine::{NodeExecutor, NodeExecutorFactory};
use crate::error::{Z8Error, Z8Result};
use crate::message::FlowMessage;
use reqwest::{header, Url};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::time::Duration;

const KIND: &str = "facebook-pages";
const GRAPH_ORIGIN: &str = "https://graph.facebook.com";
const GRAPH_VERSION: &str = "v26.0";
const FIELDS: &str = "id,name,category,link";
const MAX_RESPONSE_BYTES: usize = 128 * 1024;

#[derive(Deserialize)]
#[serde(default, rename_all = "camelCase", deny_unknown_fields)]
struct Config {
    page_id: String,
    token: String,
    timeout: u64,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            page_id: String::new(),
            token: String::new(),
            timeout: 5000,
        }
    }
}

fn config_error(message: &'static str) -> Z8Error {
    Z8Error::Internal(format!("Facebook Pages: {message}"))
}

impl Config {
    fn validate(&self) -> Z8Result<()> {
        if self.page_id.is_empty()
            || self.page_id.len() > 32
            || self.page_id.starts_with('0')
            || !self.page_id.bytes().all(|byte| byte.is_ascii_digit())
        {
            return Err(config_error("enter a numeric Facebook Page ID as text"));
        }
        if self.token.is_empty()
            || self.token.starts_with("vault:")
            || self.token.len() > 4096
            || !self
                .token
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || b"-._~+/=".contains(&byte))
        {
            return Err(config_error(
                "a valid Page access token from Vault is required",
            ));
        }
        if !(100..=15_000).contains(&self.timeout) {
            return Err(config_error("timeout must be 100–15000 milliseconds"));
        }
        Ok(())
    }

    fn url(&self, origin: &Url) -> Url {
        let mut url = origin.clone();
        url.path_segments_mut()
            .expect("the Graph API URL is hierarchical")
            .clear()
            .extend([GRAPH_VERSION, self.page_id.as_str()]);
        url.query_pairs_mut().clear().append_pair("fields", FIELDS);
        url
    }
}

#[derive(Deserialize, Serialize)]
struct Page {
    id: String,
    name: String,
    category: Option<String>,
    link: Option<String>,
}

#[derive(Deserialize)]
struct GraphErrorPayload {
    error: GraphError,
}

#[derive(Deserialize)]
struct GraphError {
    code: u32,
}

struct Failure {
    code: &'static str,
    message: &'static str,
    status: Option<u16>,
    graph_code: Option<u32>,
}

impl Failure {
    fn local(code: &'static str, message: &'static str) -> Self {
        Self {
            code,
            message,
            status: None,
            graph_code: None,
        }
    }

    fn upstream(status: u16, graph_code: Option<u32>) -> Self {
        let (code, message) = match (status, graph_code) {
            (300..=399, _) => (
                "redirect_refused",
                "Facebook redirected the request; no redirect was followed",
            ),
            (429, _) | (_, Some(4 | 17 | 32 | 341 | 613)) => {
                ("rate_limited", "Facebook Graph API rate limit reached")
            }
            (401, _) | (_, Some(102 | 190)) => (
                "unauthorized",
                "Facebook rejected or expired the Page access token",
            ),
            (403, _) | (_, Some(10 | 200..=299)) => (
                "forbidden",
                "The app or Page access token lacks the required permission",
            ),
            (404, _) => (
                "not_found",
                "Facebook could not find or grant access to the Page",
            ),
            _ => ("graph_error", "Facebook Graph API rejected the request"),
        };
        Self {
            code,
            message,
            status: Some(status),
            graph_code,
        }
    }

    fn payload(self) -> Value {
        json!({"code":self.code,"error":self.message,"status":self.status,"graph_code":self.graph_code})
    }
}

struct FacebookPagesNode {
    config: Config,
    #[cfg(test)]
    mock: Option<(EgressClient, Url)>,
}

impl FacebookPagesNode {
    async fn get_page(&self, client: &EgressClient, origin: &Url) -> Result<Page, Failure> {
        let url = self.config.url(origin);
        let response = client
            .get(url.as_str())
            .map_err(|_| {
                Failure::local(
                    "egress_blocked",
                    "Facebook Graph destination is not permitted",
                )
            })?
            .header(header::ACCEPT, "application/json")
            .bearer_auth(&self.config.token)
            .timeout(Duration::from_millis(self.config.timeout))
            .send()
            .await
            .map_err(|err| {
                if err.is_timeout() {
                    Failure::local("timeout", "Facebook Graph request timed out")
                } else {
                    Failure::local("network_error", "Could not connect to Facebook Graph API")
                }
            })?;
        let status = response.status().as_u16();
        if response.status().is_redirection() {
            return Err(Failure::upstream(status, None));
        }
        let bytes = client
            .read_bytes_with_limit(response, MAX_RESPONSE_BYTES)
            .await
            .map_err(|err| {
                let mut failure = match err {
                    EgressError::TooLarge(_) => Failure::local(
                        "response_too_large",
                        "Facebook Graph response exceeded the byte limit",
                    ),
                    EgressError::Http(ref err) if err.is_timeout() => {
                        Failure::local("timeout", "Facebook Graph request timed out")
                    }
                    _ => Failure::local(
                        "network_error",
                        "Could not read the Facebook Graph response",
                    ),
                };
                failure.status = Some(status);
                failure
            })?;
        let graph_code = serde_json::from_slice::<GraphErrorPayload>(&bytes)
            .ok()
            .map(|value| value.error.code);
        if status != 200 || graph_code.is_some() {
            return Err(Failure::upstream(status, graph_code));
        }
        let invalid = || Failure {
            code: "invalid_response",
            message: "Facebook returned an invalid Page response",
            status: Some(status),
            graph_code: None,
        };
        let page: Page = serde_json::from_slice(&bytes).map_err(|_| invalid())?;
        if page.id != self.config.page_id || page.name.trim().is_empty() {
            return Err(invalid());
        }
        Ok(page)
    }
}

#[async_trait::async_trait]
impl NodeExecutor for FacebookPagesNode {
    async fn configure(&mut self, config: Value) -> Z8Result<()> {
        self.config = serde_json::from_value(config)
            .map_err(|_| config_error("unsupported or invalid configuration"))?;
        Ok(())
    }

    async fn validate(&self) -> Z8Result<()> {
        self.config.validate()
    }

    async fn process(&self, msg: FlowMessage) -> Z8Result<Vec<FlowMessage>> {
        self.validate().await?;
        let client = egress::client_without_redirects();
        let origin = Url::parse(GRAPH_ORIGIN).expect("fixed Graph origin");
        #[cfg(test)]
        let (client, origin) = self
            .mock
            .as_ref()
            .map_or((client, &origin), |(c, u)| (c, u));
        #[cfg(not(test))]
        let origin = &origin;
        let (port, payload) = match self.get_page(client, origin).await {
            Ok(page) => ("output", json!({"page":page})),
            Err(error) => ("error", error.payload()),
        };
        Ok(vec![msg.derive(msg.source_node, port, payload)])
    }

    fn node_type(&self) -> &str {
        KIND
    }
}

pub struct FacebookPagesNodeFactory;

#[async_trait::async_trait]
impl NodeExecutorFactory for FacebookPagesNodeFactory {
    async fn create(&self, config: Value) -> Z8Result<Box<dyn NodeExecutor>> {
        let mut node = FacebookPagesNode {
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

    const PAGE_ID: &str = "12345678901234567890123";
    const FAKE_TOKEN: &str = "meta_loopback_fixture";

    fn config() -> Value {
        json!({"pageId":PAGE_ID,"token":FAKE_TOKEN})
    }

    #[derive(Clone)]
    struct MockFactory(EgressClient, Url);

    #[async_trait::async_trait]
    impl NodeExecutorFactory for MockFactory {
        async fn create(&self, config: Value) -> Z8Result<Box<dyn NodeExecutor>> {
            let mut node = FacebookPagesNode {
                config: Config::default(),
                mock: Some((self.0.clone(), self.1.clone())),
            };
            node.configure(config).await?;
            Ok(Box::new(node))
        }

        fn node_type(&self) -> &str {
            KIND
        }
    }

    async fn mock(
        responses: Vec<(&'static str, &'static str, String)>,
    ) -> (MockFactory, JoinHandle<Vec<String>>) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let origin = Url::parse(&format!("http://{}", listener.local_addr().unwrap())).unwrap();
        let task = tokio::spawn(async move {
            let mut captured = Vec::new();
            for (status, headers, body) in responses {
                let (mut stream, _) = listener.accept().await.unwrap();
                let mut request = Vec::new();
                let mut buf = [0; 1024];
                while !request.ends_with(b"\r\n\r\n") {
                    let len = stream.read(&mut buf).await.unwrap();
                    assert!(len > 0 && request.len() < 8192);
                    request.extend_from_slice(&buf[..len]);
                }
                captured.push(String::from_utf8(request).unwrap());
                let payload = if body.len() > MAX_RESPONSE_BYTES {
                    ""
                } else {
                    body.as_str()
                };
                let wire = format!(
                    "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n{headers}\r\n{payload}",
                    body.len(),
                );
                stream.write_all(wire.as_bytes()).await.unwrap();
            }
            captured
        });
        (
            MockFactory(
                EgressClient::without_redirects(EgressPolicy::strict("127.0.0.1")),
                origin,
            ),
            task,
        )
    }

    #[test]
    fn config_only_accepts_text_page_id_and_valid_token_on_fixed_origin() {
        let cfg: Config = serde_json::from_value(config()).unwrap();
        cfg.validate().unwrap();
        let url = cfg.url(&Url::parse(GRAPH_ORIGIN).unwrap());
        assert_eq!(
            url.as_str(),
            format!(
                "https://graph.facebook.com/v26.0/{PAGE_ID}?fields=id%2Cname%2Ccategory%2Clink"
            )
        );
        for (key, value) in [
            ("pageId", json!("me")),
            ("pageId", json!("001")),
            ("pageId", json!("1/2")),
            ("pageId", json!("1?fields=access_token")),
            ("pageId", json!(10)),
            ("token", json!("")),
            ("token", json!("vault:unresolved")),
            ("token", json!("token\r\nInjected")),
            ("timeout", json!(20000)),
            ("baseUrl", json!("https://example.invalid")),
        ] {
            let mut value_to_test = config();
            value_to_test[key] = value;
            if let Ok(invalid) = serde_json::from_value::<Config>(value_to_test) {
                assert!(invalid.validate().is_err(), "invalid {key} was accepted");
            }
        }
    }

    #[tokio::test]
    async fn real_flow_routes_normalized_page_from_mock_graph() {
        let upstream = json!({"id":PAGE_ID,"name":"Example Page","category":"Local business",
            "link":"https://www.facebook.com/example-page","access_token":"must not be echoed"})
        .to_string();
        let (factory, requests) = mock(vec![("200 OK", "", upstream)]).await;
        let engine = FlowEngine::new();
        crate::nodes::register_builtin_nodes(&engine).await;
        assert!(engine.has_node_type(KIND).await);
        engine.register_node_type(Arc::new(factory)).await;
        let page = Node::new("Get Page", KIND)
            .with_output("output", PortType::Object)
            .with_config(config());
        let downstream = Node::new("Output", "debug").with_input("input", PortType::Any);
        let downstream_id = downstream.id;
        let edge = Edge::new(page.id, "output", downstream_id, "input");
        let mut flow = Flow::new("Read Facebook Page");
        let flow_id = flow.id;
        flow.add_node(page);
        flow.add_node(downstream);
        flow.edges.push(edge);
        let mut events = engine.subscribe_events();
        engine.execute(flow).await.unwrap();
        let downstream_payload = tokio::time::timeout(Duration::from_secs(3), async {
            loop {
                match events.recv().await.unwrap() {
                    EngineEvent::NodeCompleted {
                        flow_id: fid,
                        node_id,
                        output_preview,
                        ..
                    } if fid == flow_id && node_id == downstream_id => {
                        break output_preview.unwrap()
                    }
                    EngineEvent::FlowError {
                        flow_id: fid,
                        error,
                        ..
                    } if fid == flow_id => panic!("{error}"),
                    _ => {}
                }
            }
        })
        .await
        .unwrap();
        assert_eq!(
            downstream_payload,
            json!({"page":{"id":PAGE_ID,"name":"Example Page",
            "category":"Local business","link":"https://www.facebook.com/example-page"}})
        );
        let requests = requests.await.unwrap();
        let request_line = requests[0].lines().next().unwrap();
        assert_eq!(
            request_line,
            format!("GET /v26.0/{PAGE_ID}?fields=id%2Cname%2Ccategory%2Clink HTTP/1.1")
        );
        assert!(requests[0].contains(&format!("authorization: Bearer {FAKE_TOKEN}")));
        assert!(!request_line.contains(FAKE_TOKEN));
    }

    #[tokio::test]
    async fn graph_error_outputs_drop_raw_upstream_messages_and_redirects() {
        let error = |code| {
            json!({"error":{"code":code,
            "message":"private request details","error_user_msg":"private user info"}})
            .to_string()
        };
        let (factory, requests) = mock(vec![
            ("400 Bad Request", "", error(190)),
            ("400 Bad Request", "", error(10)),
            ("400 Bad Request", "", error(32)),
            ("302 Found", "Location: /do-not-follow\r\n", String::new()),
            ("200 OK", "", "x".repeat(MAX_RESPONSE_BYTES + 1)),
            (
                "200 OK",
                "",
                json!({"id":"999","name":"Wrong Page"}).to_string(),
            ),
        ])
        .await;
        let mut node = FacebookPagesNode {
            config: Config::default(),
            mock: Some((factory.0, factory.1)),
        };
        node.configure(config()).await.unwrap();
        for (expected, status, code) in [
            ("unauthorized", 400, Some(190)),
            ("forbidden", 400, Some(10)),
            ("rate_limited", 400, Some(32)),
            ("redirect_refused", 302, None),
            ("response_too_large", 200, None),
            ("invalid_response", 200, None),
        ] {
            let input = FlowMessage::new(
                uuid::Uuid::now_v7(),
                "input",
                Value::Null,
                uuid::Uuid::now_v7(),
            );
            let result = node.process(input).await.unwrap();
            let result = &result[0];
            assert_eq!(result.source_port, "error");
            assert_eq!(result.payload["code"], expected);
            assert_eq!(result.payload["status"], status);
            assert_eq!(result.payload["graph_code"], json!(code));
            let serialized = result.payload.to_string();
            assert!(!serialized.contains("private request"));
            assert!(!serialized.contains("private user"));
            assert!(!serialized.contains(FAKE_TOKEN));
        }
        assert_eq!(requests.await.unwrap().len(), 6);
    }
}
