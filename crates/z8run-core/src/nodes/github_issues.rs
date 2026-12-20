//! Bounded, read-only GitHub Issues connector. The API origin is not configurable.
use crate::egress::{self, EgressClient, EgressError};
use crate::engine::{NodeExecutor, NodeExecutorFactory};
use crate::error::{Z8Error, Z8Result};
use crate::message::FlowMessage;
use reqwest::{header, Url};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::time::Duration;

const KIND: &str = "github-issues";
const MAX_BYTES: usize = 1024 * 1024;
const MAX_PAGE: u32 = 100;
const MAX_PER_PAGE: u32 = 50;

#[derive(Default, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Action {
    #[default]
    List,
    Get,
}

#[derive(Default, Deserialize)]
#[serde(rename_all = "lowercase")]
enum IssueState {
    #[default]
    Open,
    Closed,
    All,
}

impl IssueState {
    fn as_str(&self) -> &'static str {
        match self {
            Self::Open => "open",
            Self::Closed => "closed",
            Self::All => "all",
        }
    }
}

#[derive(Deserialize)]
#[serde(default, rename_all = "camelCase", deny_unknown_fields)]
struct Config {
    action: Action,
    owner: String,
    repository: String,
    state: IssueState,
    page: u32,
    per_page: u32,
    issue_number: u32,
    token: String,
    timeout: u64,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            action: Action::List,
            owner: String::new(),
            repository: String::new(),
            state: IssueState::Open,
            page: 1,
            per_page: 20,
            issue_number: 0,
            token: String::new(),
            timeout: 5000,
        }
    }
}

fn config_error(message: &'static str) -> Z8Error {
    Z8Error::Internal(format!("GitHub Issues: {message}"))
}

impl Config {
    fn validate(&self) -> Z8Result<()> {
        if self.owner.is_empty()
            || self.owner.len() > 100
            || !self
                .owner
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || c == b'-')
        {
            return Err(config_error(
                "enter a literal GitHub owner or organization name",
            ));
        }
        if self.repository.is_empty()
            || self.repository.len() > 100
            || matches!(self.repository.as_str(), "." | "..")
            || !self
                .repository
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || b"-_.".contains(&c))
        {
            return Err(config_error("enter a literal GitHub repository name"));
        }
        if !(100..=15_000).contains(&self.timeout) {
            return Err(config_error("timeout must be 100–15000 milliseconds"));
        }
        if !self.token.is_empty()
            && (self.token.starts_with("vault:")
                || self.token.len() > 4096
                || !self
                    .token
                    .bytes()
                    .all(|c| c.is_ascii_alphanumeric() || c == b'_'))
        {
            return Err(config_error(
                "the token is invalid or its Vault reference could not be read",
            ));
        }
        match self.action {
            Action::List
                if !(1..=MAX_PAGE).contains(&self.page)
                    || !(1..=MAX_PER_PAGE).contains(&self.per_page) =>
            {
                return Err(config_error(
                    "List requires page 1–100 and 1–50 items per page",
                ));
            }
            Action::Get if !(1..=i32::MAX as u32).contains(&self.issue_number) => {
                return Err(config_error("Get requires a positive issue number"));
            }
            _ => {}
        }
        Ok(())
    }

    fn url(&self, root: &Url) -> Url {
        let mut url = root.clone();
        let mut parts = url
            .path_segments_mut()
            .expect("GitHub API root is hierarchical");
        parts
            .clear()
            .extend(["repos", &self.owner, &self.repository, "issues"]);
        if matches!(self.action, Action::Get) {
            parts.push(&self.issue_number.to_string());
        }
        drop(parts);
        if matches!(self.action, Action::List) {
            url.query_pairs_mut()
                .append_pair("state", self.state.as_str())
                .append_pair("page", &self.page.to_string())
                .append_pair("per_page", &self.per_page.to_string());
        }
        url
    }
}

#[derive(Deserialize, Serialize)]
struct Issue {
    number: u64,
    title: String,
    state: String,
    html_url: String,
    body: Option<String>,
    #[serde(skip_serializing)]
    pull_request: Option<Value>,
}

#[derive(Clone, Copy)]
struct RequestFailure {
    code: &'static str,
    message: &'static str,
    status: Option<u16>,
}

impl RequestFailure {
    const fn local(code: &'static str, message: &'static str) -> Self {
        Self {
            code,
            message,
            status: None,
        }
    }

    fn from_response(response: &reqwest::Response) -> Self {
        let status = response.status().as_u16();
        let (code, message) = match status {
            401 => ("unauthorized", "GitHub rejected the configured credential"),
            429 => ("rate_limited", "GitHub rate limit reached"),
            403 if response.headers().contains_key(header::RETRY_AFTER)
                || response
                    .headers()
                    .get("x-ratelimit-remaining")
                    .is_some_and(|value| value == "0") =>
            {
                ("rate_limited", "GitHub rate limit reached")
            }
            403 => ("forbidden", "GitHub denied access to the resource"),
            404 => (
                "not_found",
                "GitHub could not find or grant access to the resource",
            ),
            300..=399 => ("redirect_refused", "GitHub redirect was not followed"),
            _ => ("github_error", "GitHub returned an unexpected status"),
        };
        Self {
            code,
            message,
            status: Some(status),
        }
    }

    fn payload(self) -> Value {
        json!({"code": self.code, "error": self.message, "status": self.status})
    }
}

const BAD_RESPONSE: RequestFailure = RequestFailure::local(
    "invalid_response",
    "GitHub returned an invalid issue response",
);

fn has_next(headers: &header::HeaderMap) -> bool {
    headers
        .get_all(header::LINK)
        .iter()
        .filter_map(|value| value.to_str().ok())
        .any(|value| {
            value.split(',').any(|link| {
                link.split(';')
                    .skip(1)
                    .any(|attr| attr.trim() == "rel=\"next\"")
            })
        })
}

struct GithubIssuesNode {
    config: Config,
    #[cfg(test)]
    mock: Option<(EgressClient, Url)>,
}

impl GithubIssuesNode {
    async fn fetch(&self, client: &EgressClient, root: &Url) -> Result<Value, RequestFailure> {
        let config = &self.config;
        let url = config.url(root);
        let mut request = client
            .get(url.as_str())
            .map_err(|_| {
                RequestFailure::local("egress_blocked", "GitHub destination is not permitted")
            })?
            .header(
                header::USER_AGENT,
                concat!("z8run/", env!("CARGO_PKG_VERSION")),
            )
            .header(header::ACCEPT, "application/vnd.github+json")
            .header("x-github-api-version", "2026-03-10")
            .timeout(Duration::from_millis(config.timeout));
        if !config.token.is_empty() {
            request = request.bearer_auth(&config.token);
        }

        let response = request.send().await.map_err(|e| {
            if e.is_timeout() {
                RequestFailure::local("timeout", "GitHub request timed out")
            } else {
                RequestFailure::local("network_error", "Could not connect to GitHub")
            }
        })?;
        if !response.status().is_success() {
            return Err(RequestFailure::from_response(&response));
        }

        let next = has_next(response.headers());
        let bytes = client
            .read_bytes_with_limit(response, MAX_BYTES)
            .await
            .map_err(|error| match error {
                EgressError::TooLarge(_) => RequestFailure::local(
                    "response_too_large",
                    "GitHub response exceeded the byte limit",
                ),
                EgressError::Http(ref error) if error.is_timeout() => {
                    RequestFailure::local("timeout", "GitHub request timed out")
                }
                _ => RequestFailure::local("network_error", "Could not read the GitHub response"),
            })?;
        match config.action {
            Action::Get => {
                let issue: Issue = serde_json::from_slice(&bytes).map_err(|_| BAD_RESPONSE)?;
                if issue.pull_request.is_some() {
                    return Err(RequestFailure::local(
                        "not_an_issue",
                        "The requested number is a pull request",
                    ));
                }
                if issue.number != u64::from(config.issue_number) {
                    return Err(BAD_RESPONSE);
                }
                Ok(json!({"issue": issue}))
            }
            Action::List => {
                let mut issues: Vec<Issue> =
                    serde_json::from_slice(&bytes).map_err(|_| BAD_RESPONSE)?;
                if issues.len() > config.per_page as usize {
                    return Err(BAD_RESPONSE);
                }
                issues.retain(|issue| issue.pull_request.is_none());
                // Use pagination metadata only. No Link URL ever leaves this node or gets requested.
                let next_page = (next && config.page < MAX_PAGE).then_some(config.page + 1);
                Ok(
                    json!({"issues": issues, "page": config.page, "per_page": config.per_page,
                    "next_page": next_page, "page_limit_reached": next && config.page == MAX_PAGE}),
                )
            }
        }
    }
}

#[async_trait::async_trait]
impl NodeExecutor for GithubIssuesNode {
    async fn process(&self, msg: FlowMessage) -> Z8Result<Vec<FlowMessage>> {
        // Validate again in case a caller uses the executor without the engine's validation.
        self.validate().await?;
        let client = egress::client_without_redirects();
        let origin = Url::parse("https://api.github.com").expect("fixed GitHub API origin");
        #[cfg(test)]
        let (client, origin) = self
            .mock
            .as_ref()
            .map_or((client, &origin), |(c, u)| (c, u));
        #[cfg(not(test))]
        let origin = &origin;
        let (port, payload) = match self.fetch(client, origin).await {
            Ok(result) => ("output", result),
            Err(error) => ("error", error.payload()),
        };
        Ok(vec![msg.derive(msg.source_node, port, payload)])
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

pub struct GithubIssuesNodeFactory;

#[async_trait::async_trait]
impl NodeExecutorFactory for GithubIssuesNodeFactory {
    async fn create(&self, config: Value) -> Z8Result<Box<dyn NodeExecutor>> {
        let mut node = GithubIssuesNode {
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

    #[derive(Clone)]
    struct LoopbackFactory {
        client: EgressClient,
        origin: Url,
    }

    #[async_trait::async_trait]
    impl NodeExecutorFactory for LoopbackFactory {
        async fn create(&self, config: Value) -> Z8Result<Box<dyn NodeExecutor>> {
            let mut node = GithubIssuesNode {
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

    async fn server(
        replies: Vec<(&'static str, &'static str, String)>,
    ) -> (LoopbackFactory, JoinHandle<Vec<String>>) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let origin = Url::parse(&format!("http://{}", listener.local_addr().unwrap())).unwrap();
        let task = tokio::spawn(async move {
            let mut seen = Vec::new();
            for (status, headers, body) in replies {
                let (mut stream, _) = listener.accept().await.unwrap();
                let mut request = Vec::new();
                let mut buf = [0; 1024];
                while !request.ends_with(b"\r\n\r\n") {
                    let n = stream.read(&mut buf).await.unwrap();
                    assert!(n > 0 && request.len() < 8192);
                    request.extend_from_slice(&buf[..n]);
                }
                seen.push(String::from_utf8(request).unwrap());
                let response = format!(
                    "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n{headers}\r\n{body}",
                    body.len(),
                    body = if body.len() > MAX_BYTES { "" } else { &body }
                );
                stream.write_all(response.as_bytes()).await.unwrap();
            }
            seen
        });
        let client = EgressClient::without_redirects(EgressPolicy::strict("127.0.0.1"));
        (LoopbackFactory { client, origin }, task)
    }

    fn issue(number: u32, is_pr: bool) -> Value {
        let mut value = json!({"number":number,"title":"Fixture","state":"open",
            "html_url":"https://github.invalid/issue","body":"Example issue",
            "unrequested":"drop this metadata"});
        if is_pr {
            value["pull_request"] = json!({"url":"https://ignored.invalid"});
        }
        value
    }

    #[test]
    fn only_fixed_data_paths_and_valid_configs_are_accepted() {
        let root = Url::parse("https://api.github.com").unwrap();
        let cfg: Config = serde_json::from_value(json!({"owner":"example-inc",
            "repository":"repository.dev","action":"get","issueNumber":21}))
        .unwrap();
        cfg.validate().unwrap();
        assert_eq!(
            cfg.url(&root).as_str(),
            "https://api.github.com/repos/example-inc/repository.dev/issues/21"
        );
        for (key, value) in [
            ("owner", json!("bad/name")),
            ("repository", json!("..")),
            ("repository", json!("name?bad=yes")),
            ("repository", json!("name%2fother")),
            ("issueNumber", json!(0)),
            ("token", json!("vault:unresolved")),
            ("token", json!("non_header\nvalue")),
            ("timeout", json!(15001)),
            ("url", json!("https://elsewhere.invalid")),
        ] {
            let mut cfg =
                json!({"owner":"example-inc","repository":"one","action":"get","issueNumber":1});
            cfg[key] = value;
            if let Ok(cfg) = serde_json::from_value::<Config>(cfg) {
                assert!(cfg.validate().is_err(), "accepted forbidden {key}");
            }
        }
    }

    #[tokio::test]
    async fn engine_runs_a_mocked_connector_and_routes_its_output() {
        let items = json!([issue(8, true), issue(9, false)]).to_string();
        let (factory, server) = server(vec![(
            "200 OK",
            "Link: <http://ignored.invalid/private>; rel=\"next\"\r\n",
            items,
        )])
        .await;
        let engine = FlowEngine::new();
        crate::nodes::register_builtin_nodes(&engine).await;
        assert!(engine.has_node_type(KIND).await);
        engine.register_node_type(Arc::new(factory)).await;
        let issues = Node::new("GitHub Issues", KIND)
            .with_output("output", PortType::Object)
            .with_config(json!({"owner":"fixture-org","repository":"fixture.repo",
                "state":"all","perPage":2,"page":3,"token":"fixture_nonsecret"}));
        let output = Node::new("Receive issues", "debug").with_input("input", PortType::Any);
        let output_id = output.id;
        let edge = Edge::new(issues.id, "output", output_id, "input");
        let mut flow = Flow::new("Read GitHub issues");
        let flow_id = flow.id;
        flow.add_node(issues);
        flow.add_node(output);
        flow.edges.push(edge);
        let mut events = engine.subscribe_events();
        engine.execute(flow).await.unwrap();
        let value = tokio::time::timeout(Duration::from_secs(3), async {
            loop {
                match events.recv().await.unwrap() {
                    EngineEvent::NodeCompleted {
                        flow_id: fid,
                        node_id,
                        output_preview,
                        ..
                    } if fid == flow_id && node_id == output_id => break output_preview.unwrap(),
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
        assert_eq!(value["next_page"], 4);
        assert_eq!(value["issues"].as_array().unwrap().len(), 1);
        assert_eq!(value["issues"][0]["number"], 9);
        assert!(!value.to_string().contains("drop this metadata"));
        assert!(!value.to_string().contains("ignored.invalid"));
        let requests = server.await.unwrap();
        assert_eq!(requests.len(), 1);
        assert!(requests[0].starts_with(
            "GET /repos/fixture-org/fixture.repo/issues?state=all&page=3&per_page=2 "
        ));
        assert!(requests[0].contains("authorization: Bearer fixture_nonsecret"));
        assert!(requests[0].contains("x-github-api-version: 2026-03-10"));
    }

    #[tokio::test]
    async fn exact_issue_anonymous_get_and_sanitized_failure_outputs() {
        let (factory, server) = server(vec![
            ("200 OK", "", issue(9, false).to_string()),
            ("200 OK", "", issue(9, true).to_string()),
            (
                "403 Forbidden",
                "x-ratelimit-remaining: 0\r\n",
                "opaque private error".into(),
            ),
            (
                "302 Found",
                "Location: /must-not-follow\r\n",
                "opaque private error".into(),
            ),
            ("200 OK", "", "X".repeat(MAX_BYTES + 1)),
        ])
        .await;
        let node = GithubIssuesNode {
            config: serde_json::from_value(json!({
                "owner":"fixture-org","repository":"fixture.repo","action":"get","issueNumber":9
            }))
            .unwrap(),
            mock: Some((factory.client, factory.origin)),
        };
        for expected in [
            None,
            Some("not_an_issue"),
            Some("rate_limited"),
            Some("redirect_refused"),
            Some("response_too_large"),
        ] {
            let msg = FlowMessage::new(
                uuid::Uuid::now_v7(),
                "input",
                json!({}),
                uuid::Uuid::now_v7(),
            );
            let result = node.process(msg).await.unwrap();
            let result = &result[0];
            if let Some(code) = expected {
                assert_eq!(result.source_port, "error");
                assert_eq!(result.payload["code"], code);
                assert!(!result.payload.to_string().contains("opaque private error"));
            } else {
                assert_eq!(result.source_port, "output");
                assert_eq!(result.payload["issue"]["number"], 9);
            }
        }
        let requests = server.await.unwrap();
        assert_eq!(requests.len(), 5);
        for request in requests {
            assert!(request.starts_with("GET /repos/fixture-org/fixture.repo/issues/9 "));
            assert!(!request.to_ascii_lowercase().contains("authorization:"));
        }
    }
}
