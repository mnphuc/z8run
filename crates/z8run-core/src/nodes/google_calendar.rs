//! One read-only page of Google Calendar v3 events, from a fixed HTTPS origin.

use crate::egress::{self, EgressClient, EgressError};
use crate::engine::{NodeExecutor, NodeExecutorFactory};
use crate::error::{Z8Error, Z8Result};
use crate::message::FlowMessage;
use chrono::{DateTime, Duration as Window, FixedOffset};
use reqwest::{header, Url};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::time::Duration;

const KIND: &str = "google-calendar";
const ORIGIN: &str = "https://www.googleapis.com";
const MAX_BYTES: usize = 256 * 1024;
const MAX_PAGE_SIZE: u32 = 100;
const MAX_PAGE_TOKEN_BYTES: usize = 2048;
const TIMEOUT: Duration = Duration::from_secs(10);
const FIELDS: &str =
    "kind,nextPageToken,items(id,summary,status,start(date,dateTime,timeZone),end(date,dateTime,timeZone))";

#[derive(Deserialize)]
#[serde(default, rename_all = "camelCase", deny_unknown_fields)]
struct Config {
    calendar_id: String,
    time_min: String,
    time_max: String,
    page_size: u32,
    page_token: String,
    token: String,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            calendar_id: "primary".into(),
            time_min: String::new(),
            time_max: String::new(),
            page_size: 50,
            page_token: String::new(),
            token: String::new(),
        }
    }
}

fn invalid(reason: &'static str) -> Z8Error {
    Z8Error::Internal(format!("Google Calendar: {reason}"))
}

fn page_token_valid(token: &str) -> bool {
    token.len() <= MAX_PAGE_TOKEN_BYTES && token.bytes().all(|b| b.is_ascii_graphic())
}

impl Config {
    fn validate(&self) -> Z8Result<()> {
        if self.calendar_id.is_empty()
            || self.calendar_id.len() > 256
            || matches!(self.calendar_id.as_str(), "." | "..")
            || !self
                .calendar_id
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"@._+#-".contains(&b))
        {
            return Err(invalid("enter a literal calendar ID or primary"));
        }

        let timestamp = |value: &str| {
            if !(20..=35).contains(&value.len()) {
                return None;
            }
            DateTime::<FixedOffset>::parse_from_rfc3339(value)
                .ok()
                .filter(|date| date.timestamp_subsec_nanos() == 0)
        };
        match (timestamp(&self.time_min), timestamp(&self.time_max)) {
            (Some(min), Some(max))
                if max > min && max.signed_duration_since(min) <= Window::days(31) => {}
            _ => {
                return Err(invalid(
                    "enter two whole-second RFC3339 timestamps in increasing order, no more than 31 days apart",
                ));
            }
        }

        if !(1..=MAX_PAGE_SIZE).contains(&self.page_size) || !page_token_valid(&self.page_token) {
            return Err(invalid("invalid page size or opaque page token"));
        }
        if self.token.is_empty()
            || self.token.len() > 4096
            || !self
                .token
                .trim_end_matches('=')
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"-._~+/".contains(&b))
            || self.token.trim_end_matches('=').is_empty()
        {
            return Err(invalid("set a readable Vault OAuth access token"));
        }
        Ok(())
    }

    fn url(&self, origin: &Url) -> Url {
        let mut url = origin.clone();
        url.path_segments_mut()
            .expect("fixed hierarchical Google API origin")
            .clear()
            .extend(["calendar", "v3", "calendars", &self.calendar_id, "events"]);
        let mut query = url.query_pairs_mut();
        query
            .append_pair("timeMin", &self.time_min)
            .append_pair("timeMax", &self.time_max)
            .append_pair("maxResults", &self.page_size.to_string())
            .append_pair("singleEvents", "true")
            .append_pair("orderBy", "startTime")
            .append_pair("showDeleted", "false")
            .append_pair("fields", FIELDS);
        if !self.page_token.is_empty() {
            query.append_pair("pageToken", &self.page_token);
        }
        drop(query);
        url
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct EventPage {
    kind: String,
    #[serde(default)]
    items: Vec<Event>,
    next_page_token: Option<String>,
}

#[derive(Deserialize, Serialize)]
struct Event {
    id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    summary: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    status: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    start: Option<EventTime>,
    #[serde(skip_serializing_if = "Option::is_none")]
    end: Option<EventTime>,
}

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
struct EventTime {
    #[serde(skip_serializing_if = "Option::is_none")]
    date: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    date_time: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    time_zone: Option<String>,
}

#[derive(Clone, Copy)]
struct Failure {
    code: &'static str,
    message: &'static str,
    status: Option<u16>,
}

impl Failure {
    const fn local(code: &'static str, message: &'static str) -> Self {
        Self {
            code,
            message,
            status: None,
        }
    }

    fn http(status: u16) -> Self {
        let (code, message) = match status {
            300..=399 => (
                "redirect_refused",
                "Google Calendar redirect was not followed",
            ),
            401 => (
                "unauthorized",
                "Google Calendar rejected the OAuth access token",
            ),
            403 => ("forbidden", "Google Calendar denied access to this request"),
            404 => (
                "not_found",
                "Google Calendar could not find or grant access to the calendar",
            ),
            429 => ("rate_limited", "Google Calendar rate limit reached"),
            _ => (
                "calendar_error",
                "Google Calendar returned an unexpected status",
            ),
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

const TIMEOUT_FAILURE: Failure = Failure::local("timeout", "Google Calendar request timed out");
const NETWORK_FAILURE: Failure =
    Failure::local("network_error", "Could not reach or read Google Calendar");
const INVALID_RESPONSE: Failure = Failure::local(
    "invalid_response",
    "Google Calendar returned an invalid event page",
);

struct CalendarNode {
    config: Config,
    #[cfg(test)]
    mock: Option<(EgressClient, Url)>,
}

impl CalendarNode {
    async fn fetch(&self, client: &EgressClient, origin: &Url) -> Result<Value, Failure> {
        let url = self.config.url(origin);
        let response = client
            .get(url.as_str())
            .map_err(|_| {
                Failure::local(
                    "egress_blocked",
                    "Google Calendar destination is not permitted",
                )
            })?
            .header(header::ACCEPT, "application/json")
            .bearer_auth(&self.config.token)
            .timeout(TIMEOUT)
            .send()
            .await
            .map_err(|error| {
                if error.is_timeout() {
                    TIMEOUT_FAILURE
                } else {
                    NETWORK_FAILURE
                }
            })?;
        if !response.status().is_success() {
            return Err(Failure::http(response.status().as_u16()));
        }

        let bytes = client
            .read_bytes_with_limit(response, MAX_BYTES)
            .await
            .map_err(|error| match error {
                EgressError::TooLarge(_) => Failure::local(
                    "response_too_large",
                    "Google Calendar response exceeded the byte limit",
                ),
                EgressError::Http(ref error) if error.is_timeout() => TIMEOUT_FAILURE,
                _ => NETWORK_FAILURE,
            })?;
        let page: EventPage = serde_json::from_slice(&bytes).map_err(|_| INVALID_RESPONSE)?;
        if page.kind != "calendar#events"
            || page.items.len() > self.config.page_size as usize
            || page.items.iter().any(|event| event.id.is_empty())
            || page
                .next_page_token
                .as_deref()
                .is_some_and(|token| !page_token_valid(token))
        {
            return Err(INVALID_RESPONSE);
        }
        Ok(json!({
            "events": page.items,
            "nextPageToken": page.next_page_token.filter(|token| !token.is_empty()),
        }))
    }
}

#[async_trait::async_trait]
impl NodeExecutor for CalendarNode {
    async fn process(&self, message: FlowMessage) -> Z8Result<Vec<FlowMessage>> {
        self.validate().await?;
        let client = egress::client_without_redirects();
        let origin = Url::parse(ORIGIN).expect("fixed Google Calendar API origin");
        #[cfg(test)]
        let (client, origin) = self
            .mock
            .as_ref()
            .map_or((client, &origin), |(c, u)| (c, u));
        #[cfg(not(test))]
        let origin = &origin;
        let (port, payload) = match self.fetch(client, origin).await {
            Ok(payload) => ("output", payload),
            Err(failure) => ("error", failure.payload()),
        };
        Ok(vec![message.derive(message.source_node, port, payload)])
    }

    async fn configure(&mut self, config: Value) -> Z8Result<()> {
        self.config = serde_json::from_value(config)
            .map_err(|_| invalid("unsupported or malformed configuration"))?;
        Ok(())
    }

    async fn validate(&self) -> Z8Result<()> {
        self.config.validate()
    }

    fn node_type(&self) -> &str {
        KIND
    }
}

pub struct GoogleCalendarNodeFactory;

#[async_trait::async_trait]
impl NodeExecutorFactory for GoogleCalendarNodeFactory {
    async fn create(&self, config: Value) -> Z8Result<Box<dyn NodeExecutor>> {
        let mut node = CalendarNode {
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

    fn fixture_config() -> Value {
        json!({
            "calendarId":"holiday#info@group.v.calendar.google.com",
            "timeMin":"2026-12-20T09:00:00+07:00",
            "timeMax":"2026-12-21T09:00:00+07:00",
            "pageSize":25,
            "pageToken":"opaque+/=?&value",
            "token":"calendar_fixture_only",
        })
    }

    #[derive(Clone)]
    struct MockFactory(EgressClient, Url);

    #[async_trait::async_trait]
    impl NodeExecutorFactory for MockFactory {
        async fn create(&self, config: Value) -> Z8Result<Box<dyn NodeExecutor>> {
            let mut node = CalendarNode {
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

    async fn serve(
        replies: Vec<(&'static str, &'static str, String)>,
    ) -> (MockFactory, JoinHandle<Vec<String>>) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let origin = Url::parse(&format!("http://{}", listener.local_addr().unwrap())).unwrap();
        let task = tokio::spawn(async move {
            let mut captured = Vec::new();
            for (status, headers, body) in replies {
                let (mut stream, _) = listener.accept().await.unwrap();
                let mut request = Vec::new();
                let mut chunk = [0; 1024];
                while !request.ends_with(b"\r\n\r\n") {
                    let count = stream.read(&mut chunk).await.unwrap();
                    assert!(count > 0 && request.len() < 16 * 1024);
                    request.extend_from_slice(&chunk[..count]);
                }
                captured.push(String::from_utf8(request).unwrap());
                let wire = format!(
                    "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n{headers}\r\n{shown}",
                    body.len(),
                    shown = if body.len() > MAX_BYTES { "" } else { &body },
                );
                stream.write_all(wire.as_bytes()).await.unwrap();
            }
            captured
        });
        let client = EgressClient::without_redirects(EgressPolicy::strict("127.0.0.1"));
        (MockFactory(client, origin), task)
    }

    #[test]
    fn validates_dates_path_and_bounds_before_network() {
        let good: Config = serde_json::from_value(fixture_config()).unwrap();
        good.validate().unwrap();
        let url = good.url(&Url::parse(ORIGIN).unwrap());
        assert_eq!(url.scheme(), "https");
        assert_eq!(url.host_str(), Some("www.googleapis.com"));
        assert_eq!(
            url.path(),
            "/calendar/v3/calendars/holiday%23info@group.v.calendar.google.com/events"
        );
        let query: std::collections::HashMap<_, _> = url.query_pairs().collect();
        assert_eq!(query["timeMin"], good.time_min);
        assert_eq!(query["timeMax"], good.time_max);
        assert_eq!(query["pageToken"], good.page_token);
        assert_eq!(query["fields"], FIELDS);
        assert!(!url.as_str().contains(&good.token));

        for (field, value) in [
            ("calendarId", json!("https://unexpected.invalid")),
            ("calendarId", json!("..")),
            ("calendarId", json!("wrong%2fpath")),
            ("calendarId", json!("ID?x=y")),
            ("timeMin", json!("2026-12-20T09:00:00")),
            ("timeMin", json!("2026-12-20T09:00:00.500Z")),
            ("timeMax", json!("2026-12-20T01:30:00Z")), // earlier in absolute time
            ("timeMax", json!("2027-02-01T00:00:00Z")),
            ("pageSize", json!(0)),
            ("pageSize", json!(101)),
            ("pageToken", json!("x".repeat(MAX_PAGE_TOKEN_BYTES + 1))),
            ("pageToken", json!("with\nnewline")),
            ("token", json!("")),
            ("token", json!("vault:unresolved")),
            ("token", json!("bad\r\nheader")),
            ("url", json!("https://elsewhere.invalid")),
            ("method", json!("POST")),
        ] {
            let mut config = fixture_config();
            config[field] = value;
            assert!(
                serde_json::from_value::<Config>(config).map_or(true, |c| c.validate().is_err()),
                "accepted {field}"
            );
        }
    }

    #[tokio::test]
    async fn workflow_engine_routes_calendar_page_without_private_response_fields() {
        let response = json!({
            "kind":"calendar#events",
            "nextPageToken":"next+?",
            "nextSyncToken":"not exposed",
            "items":[{"id":"event_fixture","summary":"Fixture event","status":"confirmed",
                "start":{"dateTime":"2026-12-20T12:00:00+07:00","timeZone":"Asia/Ho_Chi_Minh"},
                "end":{"date":"2026-12-21"},"description":"not exposed",
                "attendees":[{"email":"fixture@example.test"}]}],
        })
        .to_string();
        let (mock, server) = serve(vec![("200 OK", "", response)]).await;
        let engine = FlowEngine::new();
        crate::nodes::register_builtin_nodes(&engine).await;
        assert!(engine.has_node_type(KIND).await);
        engine.register_node_type(Arc::new(mock)).await;
        let node = Node::new("Calendar", KIND)
            .with_output("output", PortType::Object)
            .with_output("error", PortType::Any)
            .with_config(fixture_config());
        let sink = Node::new("Read output", "debug").with_input("input", PortType::Any);
        let output_id = sink.id;
        let edge = Edge::new(node.id, "output", sink.id, "input");
        let mut flow = Flow::new("Calendar test");
        let id = flow.id;
        flow.add_node(node);
        flow.add_node(sink);
        flow.edges.push(edge);
        let mut events = engine.subscribe_events();
        let trace_id = engine.execute(flow).await.unwrap();

        let payload = tokio::time::timeout(Duration::from_secs(3), async {
            let mut observed = None;
            loop {
                match events.recv().await.unwrap() {
                    EngineEvent::NodeCompleted {
                        flow_id,
                        node_id,
                        output_preview,
                        ..
                    } if flow_id == id && node_id == output_id => observed = output_preview,
                    EngineEvent::FlowCompleted { trace_id: done, .. } if trace_id == done => {
                        break observed.expect("debug node received output")
                    }
                    EngineEvent::FlowError {
                        trace_id: failed,
                        error,
                        ..
                    } if trace_id == failed => panic!("{error}"),
                    _ => {}
                }
            }
        })
        .await
        .unwrap();
        assert_eq!(
            payload,
            json!({
                "events":[{"id":"event_fixture","summary":"Fixture event","status":"confirmed",
                    "start":{"dateTime":"2026-12-20T12:00:00+07:00","timeZone":"Asia/Ho_Chi_Minh"},
                    "end":{"date":"2026-12-21"}}],
                "nextPageToken":"next+?",
            })
        );
        let requests = server.await.unwrap();
        assert_eq!(
            requests.len(),
            1,
            "one workflow invocation reads exactly one page"
        );
        let request = &requests[0];
        assert!(request.starts_with(
            "GET /calendar/v3/calendars/holiday%23info@group.v.calendar.google.com/events?"
        ));
        assert!(request.contains("pageToken=opaque%2B%2F%3D%3F%26value"));
        assert!(request
            .to_ascii_lowercase()
            .contains("authorization: bearer calendar_fixture_only"));
        assert!(!request
            .lines()
            .next()
            .unwrap()
            .contains("calendar_fixture_only"));
    }

    #[tokio::test]
    async fn handles_empty_pages_and_sanitizes_http_response_failures() {
        let (factory, server) = serve(vec![
            ("200 OK", "", r#"{"kind":"calendar#events"}"#.into()),
            (
                "302 Found",
                "Location: /must-not-follow\r\n",
                "private upstream body".into(),
            ),
            ("401 Unauthorized", "", "private upstream body".into()),
            ("403 Forbidden", "", "private upstream body".into()),
            ("429 Too Many Requests", "", "private upstream body".into()),
            ("200 OK", "", "x".repeat(MAX_BYTES + 1)),
            (
                "200 OK",
                "",
                r#"{"kind":"unsupported","items":[{"id":"private upstream body"}]}"#.into(),
            ),
        ])
        .await;
        let node = factory.create(fixture_config()).await.unwrap();
        for (code, status) in [
            (None, None),
            (Some("redirect_refused"), Some(302)),
            (Some("unauthorized"), Some(401)),
            (Some("forbidden"), Some(403)),
            (Some("rate_limited"), Some(429)),
            (Some("response_too_large"), None),
            (Some("invalid_response"), None),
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
                assert_eq!(result[0].payload["status"], json!(status));
                let payload = result[0].payload.to_string();
                assert!(!payload.contains("private upstream body"));
                assert!(!payload.contains("calendar_fixture_only"));
                assert!(!payload.contains("opaque"));
            } else {
                assert_eq!(result[0].source_port, "output");
                assert_eq!(result[0].payload, json!({"events":[],"nextPageToken":null}));
            }
        }
        let requests = server.await.unwrap();
        assert_eq!(requests.len(), 7);
        assert!(requests
            .iter()
            .all(|request| request.starts_with("GET /calendar/v3/calendars/")));
    }
}
