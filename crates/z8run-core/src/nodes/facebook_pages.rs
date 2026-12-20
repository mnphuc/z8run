//! Facebook Pages and Messenger Graph API connector. Destinations and fields are fixed.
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
const PAGE_FIELDS: &str = "id,name,category,link";
const POST_FIELDS: &str = "id,message,created_time";
const MAX_ITEMS: usize = 25;
const COMMENT_FIELDS: &str = "id,message,created_time";

#[derive(Clone, Copy, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
enum Action {
    #[default]
    GetPage,
    ListPublishedPosts,
    ListComments,
    ReplyToComment,
    ReplyOnMessenger,
    PublishTextPost,
}
const MAX_RESPONSE_BYTES: usize = 128 * 1024;

#[derive(Deserialize)]
#[serde(default, rename_all = "camelCase", deny_unknown_fields)]
struct Config {
    page_id: String,
    action: Action,
    limit: usize,
    post_id: String,
    comment_id: String,
    recipient_id: String,
    message: String,
    token: String,
    timeout: u64,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            page_id: String::new(),
            action: Action::default(),
            limit: 10,
            post_id: String::new(),
            comment_id: String::new(),
            recipient_id: String::new(),
            message: String::new(),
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
        if !valid_id(&self.page_id) {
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
        if matches!(
            self.action,
            Action::ListPublishedPosts | Action::ListComments
        ) && !(1..=MAX_ITEMS).contains(&self.limit)
        {
            return Err(config_error("item limit must be between 1 and 25"));
        }
        if !(100..=15_000).contains(&self.timeout) {
            return Err(config_error("timeout must be 100–15000 milliseconds"));
        }
        Ok(())
    }

    // Empty editable fields deliberately take only the matching top-level
    // workflow value. Action, Page ID, Graph origin and token are always fixed.
    fn request<'a>(&'a self, origin: &Url, input: &'a Value) -> Result<Request, Failure> {
        let invalid = Failure::local(
            "invalid_input",
            "Supply matching text IDs and a non-empty reply or post message",
        );
        fn field<'a>(fixed: &'a str, input: &'a Value, key: &str) -> &'a str {
            if fixed.is_empty() {
                input.get(key).and_then(Value::as_str).unwrap_or_default()
            } else {
                fixed
            }
        }
        if matches!(
            self.action,
            Action::ListComments | Action::ReplyToComment | Action::ReplyOnMessenger
        ) && input
            .get("page_id")
            .is_some_and(|page| page.as_str() != Some(self.page_id.as_str()))
        {
            return Err(invalid);
        }
        let post_id = field(&self.post_id, input, "post_id");
        let comment_id = field(&self.comment_id, input, "comment_id");
        let recipient = field(&self.recipient_id, input, "sender_id");
        // Deliberately do not default to a webhook's incoming "text" field:
        // an operator must supply the reply or map an upstream value to reply_text.
        let message = field(&self.message, input, "reply_text");
        let post = post_id
            .split_once('_')
            .filter(|(page, post)| *page == self.page_id && valid_id(post));
        let mut url = origin.clone();
        let mut body = None;
        {
            let mut path = url
                .path_segments_mut()
                .expect("fixed Graph origin is hierarchical");
            path.clear();
            match self.action {
                Action::GetPage => path.extend(["v26.0", self.page_id.as_str()]),
                Action::ListPublishedPosts => {
                    path.extend(["v27.0", self.page_id.as_str(), "published_posts"])
                }
                Action::ListComments => {
                    if post.is_none() {
                        return Err(invalid);
                    }
                    path.extend(["v27.0", post_id, "comments"])
                }
                Action::ReplyToComment => {
                    let Some((_, parent)) = post else {
                        return Err(invalid);
                    };
                    if !comment_id
                        .split_once('_')
                        .is_some_and(|(owner, id)| owner == parent && valid_id(id))
                        || !self.valid_message(message, 8_192)
                    {
                        return Err(invalid);
                    }
                    body = Some(WriteBody::Form(message.to_owned()));
                    path.extend(["v27.0", comment_id, "comments"])
                }
                Action::ReplyOnMessenger => {
                    if !valid_id(recipient)
                        || recipient == self.page_id
                        || !self.valid_message(message, 2_000)
                    {
                        return Err(invalid);
                    }
                    body = Some(WriteBody::Json(json!({
                        "recipient":{"id":recipient},
                        "messaging_type":"RESPONSE",
                        "message":{"text":message}
                    })));
                    path.extend(["v27.0", self.page_id.as_str(), "messages"])
                }
                Action::PublishTextPost => {
                    if !self.valid_message(message, 16_384) {
                        return Err(invalid);
                    }
                    body = Some(WriteBody::Form(message.to_owned()));
                    path.extend(["v27.0", self.page_id.as_str(), "feed"])
                }
            };
        }
        let fields = match self.action {
            Action::GetPage => Some(PAGE_FIELDS),
            Action::ListPublishedPosts => Some(POST_FIELDS),
            Action::ListComments => Some(COMMENT_FIELDS),
            _ => None,
        };
        if let Some(fields) = fields {
            let mut query = url.query_pairs_mut();
            query.clear().append_pair("fields", fields);
            if !matches!(self.action, Action::GetPage) {
                query.append_pair("limit", &self.limit.to_string());
            }
        }
        Ok(Request {
            url,
            body,
            expected_recipient: recipient.to_owned(),
            post_fragment: post.map(|(_, id)| id.to_owned()),
        })
    }

    fn valid_message(&self, message: &str, limit: usize) -> bool {
        !message.trim().is_empty()
            && message.len() <= limit
            && !message.contains('\0')
            && !message.contains(&self.token)
    }
}

enum WriteBody {
    Form(String),
    Json(Value),
}

struct Request {
    url: Url,
    body: Option<WriteBody>,
    expected_recipient: String,
    post_fragment: Option<String>,
}

fn valid_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 32
        && !id.starts_with('0')
        && id.bytes().all(|byte| byte.is_ascii_digit())
}

#[derive(Deserialize)]
struct PostPage {
    data: Vec<Post>,
    paging: Option<Paging>,
}

#[derive(Deserialize)]
struct Paging {
    // Provider URLs/cursors can carry credentials. Only read whether there is
    // another page; never persist, follow, or expose the supplied URL.
    next: Option<String>,
}

#[derive(Deserialize, Serialize)]
struct Post {
    id: String,
    message: Option<String>,
    created_time: Option<String>,
}

#[derive(Deserialize, Serialize)]
struct Page {
    id: String,
    name: String,
    category: Option<String>,
    link: Option<String>,
}

#[derive(Deserialize)]
struct CreatedObject {
    id: String,
}

#[derive(Deserialize)]
struct MessengerResult {
    recipient_id: String,
    message_id: String,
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
            (429, _) | (_, Some(4 | 17 | 32 | 341 | 613 | 80001)) => {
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
    async fn fetch(
        &self,
        client: &EgressClient,
        origin: &Url,
        input: &Value,
    ) -> Result<Value, Failure> {
        let request = self.config.request(origin, input)?;
        let response_builder = match &request.body {
            None => client.get(request.url.as_str()),
            Some(_) => client.post(request.url.as_str()),
        };
        let response_builder = response_builder
            .map_err(|_| {
                Failure::local(
                    "egress_blocked",
                    "Facebook Graph destination is not permitted",
                )
            })?
            .header(header::ACCEPT, "application/json")
            .bearer_auth(&self.config.token)
            .timeout(Duration::from_millis(self.config.timeout));
        let response_builder = match &request.body {
            None => response_builder,
            Some(WriteBody::Json(body)) => response_builder.json(body),
            Some(WriteBody::Form(message)) => response_builder.form(&[("message", message)]),
        };
        let response = response_builder.send().await.map_err(|err| {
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
        if !(200..300).contains(&status) || graph_code.is_some() {
            return Err(Failure::upstream(status, graph_code));
        }
        let invalid = || Failure {
            code: "invalid_response",
            message: "Facebook returned an invalid Graph response",
            status: Some(status),
            graph_code: None,
        };
        match self.config.action {
            Action::GetPage => {
                let page: Page = serde_json::from_slice(&bytes).map_err(|_| invalid())?;
                if page.id != self.config.page_id || page.name.trim().is_empty() {
                    return Err(invalid());
                }
                Ok(json!({"page":page}))
            }
            Action::ListPublishedPosts | Action::ListComments => {
                let is_comment = matches!(self.config.action, Action::ListComments);
                let owner = if is_comment {
                    request.post_fragment.as_deref().ok_or_else(invalid)?
                } else {
                    self.config.page_id.as_str()
                };
                let mut page: PostPage = serde_json::from_slice(&bytes).map_err(|_| invalid())?;
                let has_more = page.data.len() > self.config.limit
                    || page
                        .paging
                        .is_some_and(|paging| paging.next.is_some_and(|next| !next.is_empty()));
                page.data.truncate(self.config.limit);
                for post in &mut page.data {
                    if !post
                        .id
                        .split_once('_')
                        .is_some_and(|(prefix, id)| prefix == owner && valid_id(id))
                    {
                        return Err(invalid());
                    }
                    if post.id.contains(&self.config.token) {
                        return Err(invalid());
                    }
                    // Don't allow an upstream echo of the credential in the
                    // two free-form properties we intentionally expose.
                    if post
                        .message
                        .as_deref()
                        .is_some_and(|m| m.contains(&self.config.token))
                    {
                        post.message = None;
                    }
                    if post
                        .created_time
                        .as_deref()
                        .is_some_and(|date| date.contains(&self.config.token))
                    {
                        post.created_time = None;
                    }
                }
                if is_comment {
                    Ok(json!({"comments":page.data,"has_more":has_more}))
                } else {
                    Ok(json!({"posts":page.data,"has_more":has_more}))
                }
            }
            Action::ReplyToComment | Action::PublishTextPost => {
                let created: CreatedObject =
                    serde_json::from_slice(&bytes).map_err(|_| invalid())?;
                let expected_prefix = request
                    .post_fragment
                    .as_deref()
                    .filter(|_| matches!(self.config.action, Action::ReplyToComment))
                    .unwrap_or(&self.config.page_id);
                // Graph can return either the bare new object ID or a scoped ID.
                if !(valid_id(&created.id)
                    || created
                        .id
                        .split_once('_')
                        .is_some_and(|(prefix, id)| prefix == expected_prefix && valid_id(id)))
                    || created.id.contains(&self.config.token)
                {
                    return Err(invalid());
                }
                Ok(json!({"id":created.id}))
            }
            Action::ReplyOnMessenger => {
                let sent: MessengerResult =
                    serde_json::from_slice(&bytes).map_err(|_| invalid())?;
                if sent.recipient_id != request.expected_recipient
                    || sent.recipient_id.contains(&self.config.token)
                    || sent.message_id.is_empty()
                    || sent.message_id.len() > 512
                    || !sent
                        .message_id
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || b"-_+=./:".contains(&b))
                    || sent.message_id.contains(&self.config.token)
                {
                    return Err(invalid());
                }
                Ok(json!({"recipient_id":sent.recipient_id,"message_id":sent.message_id}))
            }
        }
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
        let (port, payload) = match self.fetch(client, origin, &msg.payload).await {
            Ok(payload) => ("output", payload),
            Err(error) => ("error", error.payload()),
        };
        Ok(vec![msg.derive(msg.source_node, port, payload)])
    }

    fn requires_exact_output_ports(&self) -> bool {
        true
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
                loop {
                    if let Some(pos) = request.windows(4).position(|w| w == b"\r\n\r\n") {
                        let headers = String::from_utf8_lossy(&request[..pos]);
                        let length = headers
                            .lines()
                            .find_map(|line| {
                                let (name, value) = line.split_once(':')?;
                                name.eq_ignore_ascii_case("content-length")
                                    .then(|| value.trim().parse::<usize>().unwrap())
                            })
                            .unwrap_or(0);
                        if request.len() >= pos + 4 + length {
                            break;
                        }
                    }
                    let len = stream.read(&mut buf).await.unwrap();
                    assert!(len > 0 && request.len() < 128 * 1024);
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
        let url = cfg
            .request(&Url::parse(GRAPH_ORIGIN).unwrap(), &Value::Null)
            .ok()
            .unwrap()
            .url;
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

    async fn run_engine(factory: MockFactory, config: Value) -> Value {
        run_engine_with_input(factory, config, None).await
    }

    async fn run_engine_with_input(
        factory: MockFactory,
        config: Value,
        input: Option<Value>,
    ) -> Value {
        let engine = FlowEngine::new();
        crate::nodes::register_builtin_nodes(&engine).await;
        assert!(engine.has_node_type(KIND).await);
        engine.register_node_type(Arc::new(factory)).await;
        let page = Node::new("Facebook Pages", KIND)
            .with_output("output", PortType::Object)
            .with_config(config);
        let downstream = Node::new("Output", "debug").with_input("input", PortType::Any);
        let downstream_id = downstream.id;
        let edge = Edge::new(page.id, "output", downstream_id, "input");
        let mut flow = Flow::new("Read Facebook Page");
        let flow_id = flow.id;
        flow.add_node(page);
        flow.add_node(downstream);
        flow.edges.push(edge);
        let mut events = engine.subscribe_events();
        let trigger = input.map(|payload| {
            FlowMessage::new(uuid::Uuid::now_v7(), "input", payload, uuid::Uuid::now_v7())
        });
        engine.execute_with_trigger(flow, trigger).await.unwrap();
        tokio::time::timeout(Duration::from_secs(3), async {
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
        .unwrap()
    }

    #[tokio::test]
    async fn real_flow_routes_normalized_page_from_mock_graph() {
        let upstream = json!({"id":PAGE_ID,"name":"Example Page","category":"Local business",
            "link":"https://www.facebook.com/example-page","access_token":"must not be echoed"})
        .to_string();
        let (factory, requests) = mock(vec![("200 OK", "", upstream)]).await;
        let downstream_payload = run_engine(factory, config()).await;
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

    fn posts_config(limit: usize) -> Value {
        json!({"action":"listPublishedPosts","limit":limit,"pageId":PAGE_ID,"token":FAKE_TOKEN})
    }

    #[test]
    fn published_posts_rejects_custom_endpoints_fields_and_out_of_range_limits() {
        let config: Config = serde_json::from_value(posts_config(25)).unwrap();
        config.validate().unwrap();
        assert_eq!(config.request(&Url::parse(GRAPH_ORIGIN).unwrap(), &Value::Null).ok().unwrap().url.as_str(),
            format!("https://graph.facebook.com/v27.0/{PAGE_ID}/published_posts?fields=id%2Cmessage%2Ccreated_time&limit=25"));
        for limit in [0, 26, 100] {
            let config: Config = serde_json::from_value(posts_config(limit)).unwrap();
            assert!(config.validate().is_err());
        }
        for (field, value) in [
            ("action", json!("publish")),
            ("limit", json!("5")),
            ("fields", json!("access_token")),
            ("cursor", json!("raw-cursor")),
            ("baseUrl", json!("https://another.example.test")),
        ] {
            let mut config = posts_config(1);
            config[field] = value;
            assert!(serde_json::from_value::<Config>(config).is_err());
        }
    }

    #[tokio::test]
    async fn real_flow_routes_one_bounded_page_of_published_posts_without_graph_secrets() {
        let first_id = format!("{PAGE_ID}_100");
        let second_id = format!("{PAGE_ID}_101");
        let upstream = json!({
            "data":[
                {"id":first_id,"message":"An ordinary published post","created_time":"2026-12-20T09:00:00+0000","from":{"id":"private"}, "access_token":FAKE_TOKEN},
                {"id":second_id,"message":format!("Provider echoed {FAKE_TOKEN}")},
                {"id":format!("{PAGE_ID}_102"),"message":"Unexpected extra row"}
            ],
            "paging": {"cursors":{"after":"raw cursor"}, "next":format!("https://example.test/?access_token={FAKE_TOKEN}")},
            "summary": {"raw": "private info"}
        }).to_string();
        let (factory, requests) = mock(vec![("200 OK", "", upstream)]).await;
        let result = run_engine(factory, posts_config(2)).await;
        assert_eq!(
            result,
            json!({"posts":[
            {"id":first_id,"message":"An ordinary published post","created_time":"2026-12-20T09:00:00+0000"},
            {"id":second_id,"message":null,"created_time":null}
        ],"has_more":true})
        );
        assert!(!result.to_string().contains(FAKE_TOKEN));
        let captured = requests.await.unwrap();
        assert_eq!(captured.len(), 1);
        assert_eq!(captured[0].lines().next().unwrap(),
            format!("GET /v27.0/{PAGE_ID}/published_posts?fields=id%2Cmessage%2Ccreated_time&limit=2 HTTP/1.1"));
        assert!(captured[0].contains(&format!("authorization: Bearer {FAKE_TOKEN}")));
    }

    #[tokio::test]
    async fn list_handles_empty_page_wrong_page_and_provider_quota() {
        let (factory, requests) = mock(vec![
            (
                "200 OK",
                "",
                json!({"data":[],"paging":{"cursors":{"after":"not a next URL"}}}).to_string(),
            ),
            ("200 OK", "", json!({"data":[{"id":"222_333"}]}).to_string()),
            ("200 OK", "", json!({"data":null}).to_string()),
            (
                "400 Bad Request",
                "",
                json!({"error":{"code":80001,"message":FAKE_TOKEN}}).to_string(),
            ),
        ])
        .await;
        let mut node = FacebookPagesNode {
            config: Config::default(),
            mock: Some((factory.0, factory.1)),
        };
        node.configure(posts_config(3)).await.unwrap();
        for (port, payload) in [
            ("output", json!({"posts":[],"has_more":false})),
            ("error", json!({"code":"invalid_response","status":200})),
            ("error", json!({"code":"invalid_response","status":200})),
            (
                "error",
                json!({"code":"rate_limited","status":400,"graph_code":80001}),
            ),
        ] {
            let result = node
                .process(FlowMessage::new(
                    uuid::Uuid::now_v7(),
                    "input",
                    Value::Null,
                    uuid::Uuid::now_v7(),
                ))
                .await
                .unwrap();
            assert_eq!(result[0].source_port, port);
            for (key, value) in payload.as_object().unwrap() {
                assert_eq!(&result[0].payload[key], value);
            }
            assert!(!result[0].payload.to_string().contains(FAKE_TOKEN));
        }
        assert_eq!(requests.await.unwrap().len(), 4);
    }

    fn action_config(action: &str) -> Value {
        json!({"action":action,"pageId":PAGE_ID,"token":FAKE_TOKEN,"limit":1})
    }

    #[tokio::test]
    async fn graph_actions_execute_via_workflow_and_use_fixed_method_path_and_bodies() {
        let parent_id = format!("{PAGE_ID}_123");
        let comment_id = "123_456";
        let (factory, requests) = mock(vec![
            (
                "200 OK",
                "",
                json!({"data":[{"id":comment_id,"message":"Text","from":{"id":"ignored"}},
                    {"id":"123_457","message":"Not exposed"}],
                    "paging":{"next":"https://example.test/?access_token=do-not-follow"}})
                .to_string(),
            ),
            (
                "200 OK",
                "",
                json!({"id":"123_600","unused":"ignored"}).to_string(),
            ),
            (
                "200 OK",
                "",
                json!({"recipient_id":"789","message_id":"m_001","unused":"ignored"}).to_string(),
            ),
            (
                "200 OK",
                "",
                json!({"id":format!("{PAGE_ID}_999")}).to_string(),
            ),
        ])
        .await;

        let mut list = action_config("listComments");
        list["postId"] = json!(parent_id);
        let listed = run_engine(factory.clone(), list).await;
        assert_eq!(
            listed,
            json!({"comments":[{"id":comment_id,"message":"Text","created_time":null}],"has_more":true})
        );

        assert_eq!(
            run_engine_with_input(
                factory.clone(),
                action_config("replyToComment"),
                Some(json!({"page_id":PAGE_ID,"post_id":parent_id,"comment_id":comment_id,"reply_text":"Xin chào!"})),
            ).await,
            json!({"id":"123_600"})
        );
        assert_eq!(
            run_engine_with_input(
                factory.clone(),
                action_config("replyOnMessenger"),
                Some(json!({"page_id":PAGE_ID,"sender_id":"789","reply_text":"Cảm ơn"})),
            )
            .await,
            json!({"recipient_id":"789","message_id":"m_001"})
        );

        let mut publish = action_config("publishTextPost");
        publish["message"] = json!("Page update");
        assert_eq!(
            run_engine(factory, publish).await,
            json!({"id":format!("{PAGE_ID}_999")})
        );

        let requests = requests.await.unwrap();
        assert_eq!(requests.len(), 4);
        assert_eq!(
            requests[0].lines().next().unwrap(),
            format!("GET /v27.0/{parent_id}/comments?fields=id%2Cmessage%2Ccreated_time&limit=1 HTTP/1.1")
        );
        assert_eq!(
            requests[1].lines().next().unwrap(),
            format!("POST /v27.0/{comment_id}/comments HTTP/1.1")
        );
        assert_eq!(
            requests[2].lines().next().unwrap(),
            format!("POST /v27.0/{PAGE_ID}/messages HTTP/1.1")
        );
        assert_eq!(
            requests[3].lines().next().unwrap(),
            format!("POST /v27.0/{PAGE_ID}/feed HTTP/1.1")
        );
        for request in &requests {
            assert!(request.contains(&format!("authorization: Bearer {FAKE_TOKEN}")));
            assert!(!request.lines().next().unwrap().contains(FAKE_TOKEN));
        }
        let body =
            |request: &str| -> String { request.split_once("\r\n\r\n").unwrap().1.to_owned() };
        assert_eq!(body(&requests[1]), "message=Xin+ch%C3%A0o%21");
        assert_eq!(
            serde_json::from_str::<Value>(&body(&requests[2])).unwrap(),
            json!({"recipient":{"id":"789"},"messaging_type":"RESPONSE","message":{"text":"Cảm ơn"}})
        );
        assert_eq!(body(&requests[3]), "message=Page+update");
    }

    #[test]
    fn dynamic_reply_must_use_scoped_ids_matching_page_and_explicit_reply_text() {
        let origin = Url::parse(GRAPH_ORIGIN).unwrap();
        let reply: Config = serde_json::from_value(action_config("replyToComment")).unwrap();
        let inbox: Config = serde_json::from_value(action_config("replyOnMessenger")).unwrap();
        let post = format!("{PAGE_ID}_123");
        let valid_comment =
            json!({"page_id":PAGE_ID,"post_id":post,"comment_id":"123_456","reply_text":"Cảm ơn"});
        assert!(reply.request(&origin, &valid_comment).is_ok());
        for (key, invalid) in [
            ("page_id", json!("999")),
            ("post_id", json!("999_123")),
            ("post_id", json!("123")),
            ("comment_id", json!("234_456")),
            ("comment_id", json!("123_456/messages")),
            ("reply_text", json!(" ")),
            ("reply_text", json!(FAKE_TOKEN)),
            ("reply_text", json!("x".repeat(8_193))),
        ] {
            let mut input = valid_comment.clone();
            input[key] = invalid;
            assert!(reply.request(&origin, &input).is_err(), "{key}");
        }
        for input in [
            json!({"sender_id":"789","text":"Incoming text is not a reply"}),
            json!({"page_id":"999","sender_id":"789","reply_text":"Reply"}),
            json!({"sender_id":789,"reply_text":"Reply"}),
            json!({"sender_id":PAGE_ID,"reply_text":"Page echo"}),
            json!({"sender_id":"789","reply_text":"x".repeat(2001)}),
        ] {
            assert!(inbox.request(&origin, &input).is_err());
        }
        assert!(inbox
            .request(
                &origin,
                &json!({"page_id":PAGE_ID,"sender_id":"789","reply_text":"Reply"}),
            )
            .is_ok());
    }

    #[tokio::test]
    async fn side_effect_failure_does_not_fall_through_to_only_wired_success_edge() {
        let (factory, requests) = mock(vec![
            (
                "429 Too Many Requests",
                "",
                json!({"error":{"code":4}}).to_string(),
            ),
            (
                "429 Too Many Requests",
                "",
                json!({"error":{"code":4}}).to_string(),
            ),
        ])
        .await;
        for has_error_edge in [false, true] {
            let engine = FlowEngine::new();
            crate::nodes::register_builtin_nodes(&engine).await;
            engine.register_node_type(Arc::new(factory.clone())).await;
            let mut flow = Flow::new("Facebook failure routes explicitly");
            let mut config = action_config("publishTextPost");
            config["message"] = json!("Test only");
            let action = Node::new("Facebook Pages", KIND)
                .with_output("output", PortType::Object)
                .with_output("error", PortType::Any)
                .with_config(config);
            let downstream = Node::new("Observe", "debug").with_input("input", PortType::Any);
            let downstream_id = downstream.id;
            let selected = if has_error_edge { "error" } else { "output" };
            flow.edges
                .push(Edge::new(action.id, selected, downstream.id, "input"));
            flow.add_node(action);
            flow.add_node(downstream);
            let flow_id = flow.id;
            let mut events = engine.subscribe_events();
            engine.execute(flow).await.unwrap();
            tokio::time::timeout(Duration::from_secs(3), async {
                let mut ran_downstream = false;
                loop {
                    match events.recv().await.unwrap() {
                        EngineEvent::NodeCompleted {
                            flow_id: fid,
                            node_id,
                            output_preview,
                            ..
                        } if fid == flow_id && node_id == downstream_id => {
                            ran_downstream = true;
                            assert_eq!(output_preview.unwrap()["code"], "rate_limited");
                        }
                        EngineEvent::FlowCompleted { flow_id: fid, .. } if fid == flow_id => {
                            assert!(has_error_edge && ran_downstream);
                            break;
                        }
                        EngineEvent::FlowError { flow_id: fid, .. } if fid == flow_id => {
                            assert!(!has_error_edge && !ran_downstream);
                            break;
                        }
                        _ => {}
                    }
                }
            })
            .await
            .unwrap();
        }
        assert_eq!(requests.await.unwrap().len(), 2);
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
