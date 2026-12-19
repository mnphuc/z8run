//! HTTP Request node: makes outbound HTTP calls to external APIs.
//!
//! Supports all HTTP methods, custom headers, body extraction from
//! the incoming message payload, URL template interpolation, and
//! configurable timeout.
//!
//! Outputs:
//!   - "response" port: successful HTTP response (any status code)
//!   - "error" port: network/timeout/parse errors

use super::switch::json_path_lookup;
use crate::configure_fields;
use crate::egress::EgressClient;
use crate::engine::NodeExecutor;
use crate::error::Z8Result;
use crate::message::FlowMessage;
use crate::node_factory;
use crate::utils::node_helpers::require_non_empty;
use reqwest::{RequestBuilder, Url};
use serde_json::Value;
use std::time::Duration;
use tracing::{info, warn};

/// Regex for `{path.to.field}` placeholders in URLs.
fn resolve_template(template: &str, data: &serde_json::Value) -> String {
    let re = regex::Regex::new(r"\{([^}]+)\}").unwrap();
    re.replace_all(template, |caps: &regex::Captures| {
        let path = &caps[1];
        let val = json_path_lookup(data, path);
        match &val {
            serde_json::Value::String(s) => s.clone(),
            serde_json::Value::Null => String::new(),
            other => other.to_string().trim_matches('"').to_string(),
        }
    })
    .to_string()
}

/// Returns a log-safe version of a URL for server-side logging: keeps only
/// scheme + host + path, dropping the query string, fragment, and any
/// `user:pass@` userinfo so tokens/credentials/PII don't leak into logs.
fn sanitize_url(url: &str) -> String {
    let without_query = url.split(['?', '#']).next().unwrap_or(url);
    match without_query.split_once("://") {
        Some((scheme, rest)) => {
            let (authority, path) = match rest.split_once('/') {
                Some((a, p)) => (a, Some(p)),
                None => (rest, None),
            };
            // Strip `user:pass@` userinfo from the authority component.
            let host = authority
                .rsplit_once('@')
                .map(|(_, h)| h)
                .unwrap_or(authority);
            match path {
                Some(p) => format!("{scheme}://{host}/{p}"),
                None => format!("{scheme}://{host}"),
            }
        }
        None => without_query.to_string(),
    }
}

const MAX_COLLECTED_BYTES: usize = 1024 * 1024;

#[derive(Default, serde::Deserialize)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
enum HttpAuth {
    #[default]
    None,
    Bearer {
        token: String,
    },
    Basic {
        username: String,
        password: String,
    },
}

impl HttpAuth {
    fn configured(&self) -> bool {
        !matches!(self, Self::None)
    }

    fn apply(&self, request: RequestBuilder) -> RequestBuilder {
        match self {
            Self::None => request,
            Self::Bearer { token } => request.bearer_auth(token),
            Self::Basic { username, password } => request.basic_auth(username, Some(password)),
        }
    }

    fn usable(&self) -> bool {
        let resolved =
            |s: &str| !s.is_empty() && !s.starts_with("vault:") && !s.chars().any(char::is_control);
        match self {
            Self::None => true,
            Self::Bearer { token } => resolved(token) && !token.chars().any(char::is_whitespace),
            Self::Basic { username, password } => {
                resolved(username) && !username.contains(':') && resolved(password)
            }
        }
    }

    fn fixed_origin(template: &str, actual: &Url, require_https: bool) -> bool {
        let Some((scheme, rest)) = template.split_once("://") else {
            return false;
        };
        let endpoint = rest.split(['/', '?', '#']).next().unwrap_or_default();
        if endpoint.contains(['{', '}', '@', '\\'])
            || (require_https && actual.scheme() != "https")
            || !actual.username().is_empty()
            || actual.password().is_some()
        {
            return false;
        }
        matches!(scheme, "https" | "http")
            && Url::parse(&format!("{scheme}://{endpoint}"))
                .is_ok_and(|base| base.origin() == actual.origin())
    }
}

#[derive(serde::Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Pagination {
    page_param: String,
    size_param: String,
    page_size: u32,
    start_page: u32,
    max_pages: u32,
    #[serde(default)]
    items_path: String,
}

impl Pagination {
    fn safe(&self) -> bool {
        let parameter = |s: &str| {
            !s.is_empty()
                && s.len() <= 64
                && s.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
        };
        parameter(&self.page_param)
            && parameter(&self.size_param)
            && self.page_param != self.size_param
            && (1..=100).contains(&self.page_size)
            && (1..=20).contains(&self.max_pages)
            && self.start_page <= 1
    }

    fn url(&self, base: &Url, page: u32) -> Url {
        let mut result = base.clone();
        let pairs: Vec<_> = base
            .query_pairs()
            .filter(|(k, _)| *k != self.page_param && *k != self.size_param)
            .collect();
        result
            .query_pairs_mut()
            .clear()
            .extend_pairs(pairs)
            .append_pair(&self.page_param, &page.to_string())
            .append_pair(&self.size_param, &self.page_size.to_string());
        result
    }
}

pub struct HttpRequestNode {
    name: String,
    url: String,
    method: String,
    headers: serde_json::Value,
    body_path: String,
    timeout_ms: u64,
    auth: HttpAuth,
    pagination: Option<Pagination>,
}

impl HttpRequestNode {
    fn error_output(
        &self,
        msg: &FlowMessage,
        url: &str,
        error: &str,
        timeout: bool,
    ) -> FlowMessage {
        warn!(
            node = %self.name,
            error = %error,
            url = %sanitize_url(url),
            "HTTP Request failed"
        );
        let payload = serde_json::json!({
            "error": error,
            "url": if self.auth.configured() || self.pagination.is_some() { sanitize_url(url) } else { url.to_string() },
            "timeout": timeout,
        });
        msg.derive(msg.source_node, "error", payload)
    }

    fn request_headers(&self, mut request: RequestBuilder) -> RequestBuilder {
        if let Value::Object(headers) = &self.headers {
            for (key, value) in headers {
                if let Some(text) = value.as_str() {
                    request = request.header(key.as_str(), text);
                }
            }
        }
        self.auth.apply(request)
    }

    async fn pages(
        &self,
        client: &EgressClient,
        pagination: &Pagination,
        base: &Url,
    ) -> Result<Value, String> {
        let mut items = Vec::new();
        let mut bytes = 0;
        for i in 0..pagination.max_pages {
            let url = pagination.url(base, pagination.start_page + i);
            let request = client.get(url.as_str()).map_err(|e| e.to_string())?;
            let response = self
                .request_headers(request)
                .send()
                .await
                .map_err(|e| crate::egress::describe(&e))?;
            let status = response.status();
            if !status.is_success() {
                return Err(format!("Pagination stopped at HTTP {}", status.as_u16()));
            }
            let body = client
                .read_bytes_with_limit(response, MAX_COLLECTED_BYTES - bytes)
                .await
                .map_err(|error| match error {
                    crate::egress::EgressError::TooLarge(_) => {
                        "Pagination exceeded its response byte budget".to_string()
                    }
                    _ => "Could not read a bounded pagination response".to_string(),
                })?;
            bytes += body.len();
            let doc: Value = serde_json::from_slice(&body)
                .map_err(|_| "Pagination expected JSON".to_string())?;
            let value = if pagination.items_path.is_empty() {
                doc
            } else {
                json_path_lookup(&doc, &pagination.items_path)
            };
            let Value::Array(mut page) = value else {
                return Err("Pagination expected an items array".into());
            };
            if page.len() > pagination.page_size as usize {
                return Err("API returned more items than the requested page size".into());
            }
            let finished = page.len() < pagination.page_size as usize;
            items.append(&mut page);
            if finished {
                return Ok(
                    serde_json::json!({ "status": status.as_u16(), "body": items, "pages": i + 1, "url": sanitize_url(base.as_str()) }),
                );
            }
        }
        Err(
            "Pagination reached maxPages without a short page; no partial result was emitted"
                .into(),
        )
    }
}

#[async_trait::async_trait]
impl NodeExecutor for HttpRequestNode {
    async fn process(&self, msg: FlowMessage) -> Z8Result<Vec<FlowMessage>> {
        // Resolve URL templates: e.g. "https://api.example.com/{req.body.id}"
        let resolved_url = resolve_template(&self.url, &msg.payload);

        info!(
            node = %self.name,
            method = %self.method,
            url = %sanitize_url(&resolved_url),
            "HTTP Request outbound"
        );

        if self.auth.configured() || self.pagination.is_some() {
            let Ok(base) = Url::parse(&resolved_url) else {
                return Ok(vec![self.error_output(
                    &msg,
                    &resolved_url,
                    "Invalid HTTP URL",
                    false,
                )]);
            };
            let sends_header = self
                .headers
                .as_object()
                .is_some_and(|headers| !headers.is_empty());
            if !HttpAuth::fixed_origin(&self.url, &base, self.auth.configured() || sends_header) {
                return Ok(vec![self.error_output(
                    &msg,
                    &resolved_url,
                    "HTTP pagination requires a fixed origin; authenticated requests require HTTPS",
                    false,
                )]);
            }
            if let Some(pagination) = &self.pagination {
                let client = crate::egress::client_without_redirects();
                return Ok(vec![match tokio::time::timeout(
                    Duration::from_millis(self.timeout_ms),
                    self.pages(client, pagination, &base),
                )
                .await
                {
                    Ok(Ok(payload)) => msg.derive(msg.source_node, "response", payload),
                    Ok(Err(error)) => self.error_output(&msg, &resolved_url, &error, false),
                    Err(_) => self.error_output(
                        &msg,
                        &resolved_url,
                        "Pagination exceeded its total timeout",
                        true,
                    ),
                }]);
            }
        }

        let client = if self.auth.configured() {
            crate::egress::client_without_redirects()
        } else {
            crate::egress::client()
        };
        let method = match self.method.as_str() {
            "POST" => reqwest::Method::POST,
            "PUT" => reqwest::Method::PUT,
            "PATCH" => reqwest::Method::PATCH,
            "DELETE" => reqwest::Method::DELETE,
            "HEAD" => reqwest::Method::HEAD,
            _ => reqwest::Method::GET,
        };

        // Refused destinations (egress policy, bad URL) go out the error port
        // like any other request failure.
        let mut request = match client.request(method, &resolved_url) {
            Ok(request) => request,
            Err(e) => {
                return Ok(vec![self.error_output(
                    &msg,
                    &resolved_url,
                    &e.to_string(),
                    false,
                )])
            }
        };

        // Set timeout
        request = request.timeout(std::time::Duration::from_millis(self.timeout_ms));

        request = self.request_headers(request);

        // Extract body from the incoming message payload using body_path
        if !self.body_path.is_empty() && self.method != "GET" && self.method != "HEAD" {
            let body_value = json_path_lookup(&msg.payload, &self.body_path);
            if !body_value.is_null() {
                request = request
                    .header("Content-Type", "application/json")
                    .json(&body_value);
            }
        }

        // Execute the request
        match request.send().await {
            Ok(response) => {
                let status = response.status().as_u16();
                let resp_headers: serde_json::Map<String, serde_json::Value> = response
                    .headers()
                    .iter()
                    .filter_map(|(name, value)| {
                        value
                            .to_str()
                            .ok()
                            .map(|v| (name.to_string(), serde_json::Value::String(v.to_string())))
                    })
                    .collect();

                // Parse response body as JSON, fallback to string. Bodies over
                // the egress size cap are reported on the error port.
                let body_text = match client.read_text(response).await {
                    Ok(text) => text,
                    Err(e) => {
                        return Ok(vec![self.error_output(
                            &msg,
                            &resolved_url,
                            &e.to_string(),
                            false,
                        )]);
                    }
                };
                let body_json: serde_json::Value =
                    serde_json::from_str(&body_text).unwrap_or(if body_text.is_empty() {
                        serde_json::Value::Null
                    } else {
                        serde_json::Value::String(body_text)
                    });

                info!(
                    node = %self.name,
                    status = status,
                    url = %sanitize_url(&resolved_url),
                    "HTTP Request completed"
                );

                let payload = serde_json::json!({
                    "status": status,
                    "headers": resp_headers,
                    "body": body_json,
                    "url": if self.auth.configured() { sanitize_url(&resolved_url) } else { resolved_url },
                });

                let out = msg.derive(msg.source_node, "response", payload);
                Ok(vec![out])
            }
            Err(e) => Ok(vec![self.error_output(
                &msg,
                &resolved_url,
                &crate::egress::describe(&e),
                e.is_timeout(),
            )]),
        }
    }

    async fn configure(&mut self, config: serde_json::Value) -> Z8Result<()> {
        configure_fields!(config, self,
            "name" => name: str,
            "url" => url: str,
            "method" => method: str_upper,
            "bodyPath" => body_path: str,
            "timeout" => timeout_ms: u64,
            "headers" => headers: value,
        );
        if let Some(auth) = config.get("auth") {
            self.auth = serde_json::from_value::<Option<HttpAuth>>(auth.clone())
                .map_err(|_| crate::Z8Error::Internal("Invalid HTTP auth configuration".into()))?
                .unwrap_or_default();
        }
        if let Some(pagination) = config.get("pagination") {
            self.pagination = serde_json::from_value(pagination.clone()).map_err(|_| {
                crate::Z8Error::Internal("Invalid HTTP pagination configuration".into())
            })?;
        }
        Ok(())
    }

    async fn validate(&self) -> Z8Result<()> {
        require_non_empty(&self.url, "HTTP Request node requires a URL")?;
        if !self.auth.usable()
            || (self.auth.configured()
                && self.headers.as_object().is_some_and(|h| {
                    h.keys().any(|k| {
                        k.eq_ignore_ascii_case("authorization") || k.eq_ignore_ascii_case("host")
                    })
                }))
        {
            return Err(crate::Z8Error::Internal(
                "Missing HTTP credentials or conflicting Authorization/Host header".into(),
            ));
        }
        if self.pagination.as_ref().is_some_and(|p| {
            self.method != "GET"
                || !p.safe()
                || self
                    .headers
                    .as_object()
                    .is_some_and(|h| h.keys().any(|k| k.eq_ignore_ascii_case("host")))
        }) {
            return Err(crate::Z8Error::Internal(
                "Pagination requires GET, safe page parameters and no custom Host header".into(),
            ));
        }
        Ok(())
    }

    fn node_type(&self) -> &str {
        "http-request"
    }
}

node_factory!(HttpRequestNodeFactory, HttpRequestNode, "http-request", {
    name: "HTTP Request".to_string(),
    url: String::new(),
    method: "GET".to_string(),
    headers: serde_json::json!({}),
    body_path: "req.body".to_string(),
    timeout_ms: 5000,
    auth: HttpAuth::None,
    pagination: None
});

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_resolve_template() {
        let data = serde_json::json!({
            "req": {
                "body": { "id": 42, "name": "test" },
                "query": { "city": "London" }
            }
        });

        let url = "https://api.example.com/users/{req.body.id}?city={req.query.city}";
        let resolved = resolve_template(url, &data);
        assert_eq!(resolved, "https://api.example.com/users/42?city=London");
    }

    #[test]
    fn test_resolve_template_missing_field() {
        let data = serde_json::json!({"req": {}});
        let url = "https://api.example.com/{req.body.id}";
        let resolved = resolve_template(url, &data);
        assert_eq!(resolved, "https://api.example.com/");
    }

    #[test]
    fn test_resolve_template_no_placeholders() {
        let data = serde_json::json!({});
        let url = "https://api.example.com/static";
        let resolved = resolve_template(url, &data);
        assert_eq!(resolved, "https://api.example.com/static");
    }

    #[test]
    fn test_sanitize_url_drops_query() {
        let url = "https://api.example.com/users/42?token=secret&city=London";
        assert_eq!(sanitize_url(url), "https://api.example.com/users/42");
    }

    #[test]
    fn test_sanitize_url_drops_userinfo() {
        let url = "https://user:pass@api.example.com/path?x=1";
        assert_eq!(sanitize_url(url), "https://api.example.com/path");
    }

    #[tokio::test]
    async fn internal_destinations_go_to_the_error_port() {
        // Default (strict) policy: the URL template can't be steered at
        // cloud metadata or loopback.
        for target in [
            "169.254.169.254/latest/meta-data",
            "localhost:7700/api/v1/flows",
        ] {
            let node = HttpRequestNode {
                name: "req".into(),
                url: "http://{req.body.target}".into(),
                method: "GET".into(),
                headers: serde_json::json!({}),
                body_path: String::new(),
                timeout_ms: 2000,
                auth: HttpAuth::None,
                pagination: None,
            };
            let msg = FlowMessage::new(
                uuid::Uuid::now_v7(),
                "out",
                serde_json::json!({ "req": { "body": { "target": target } } }),
                uuid::Uuid::now_v7(),
            );
            let out = node.process(msg).await.unwrap();
            assert_eq!(out[0].source_port, "error", "{target}");
            let error = out[0].payload["error"].as_str().unwrap();
            assert!(
                error.contains("blocked by the egress policy"),
                "{target}: {error}"
            );
        }
    }

    #[test]
    fn test_sanitize_url_no_path_or_query() {
        let url = "https://api.example.com";
        assert_eq!(sanitize_url(url), "https://api.example.com");
    }

    #[test]
    fn configured_auth_builds_standard_headers_and_origin_is_fixed() {
        let client = crate::egress::client_without_redirects();
        let url = "https://example.com/api";
        let bearer = HttpAuth::Bearer {
            token: "fixture-token".into(),
        };
        let basic = HttpAuth::Basic {
            username: "a".into(),
            password: "b".into(),
        };
        assert_eq!(
            bearer
                .apply(client.get(url).unwrap())
                .build()
                .unwrap()
                .headers()["authorization"],
            "Bearer fixture-token"
        );
        assert_eq!(
            basic
                .apply(client.get(url).unwrap())
                .build()
                .unwrap()
                .headers()["authorization"],
            "Basic YTpi"
        );
        assert!(HttpAuth::fixed_origin(
            "https://example.com/{resource}",
            &Url::parse(url).unwrap(),
            true
        ));
        for rejected in [
            "http://example.com/api",
            "https://another.example/api",
            "https://user@example.com/api",
        ] {
            assert!(!HttpAuth::fixed_origin(
                "https://example.com/api",
                &Url::parse(rejected).unwrap(),
                true
            ));
        }
        assert!(!HttpAuth::fixed_origin(
            "https://{host}/api",
            &Url::parse(url).unwrap(),
            true
        ));
        assert!(!HttpAuth::Bearer {
            token: "vault:unresolved".into()
        }
        .usable());
    }

    async fn staged_responses(
        replies: Vec<(&'static str, &'static str)>,
    ) -> (Url, tokio::task::JoinHandle<Vec<String>>) {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = Url::parse(&format!(
            "http://{}/items?other=x&page=99&page=98",
            listener.local_addr().unwrap()
        ))
        .unwrap();
        let task = tokio::spawn(async move {
            let mut requests = Vec::new();
            for (status, body) in replies {
                let (mut stream, _) = listener.accept().await.unwrap();
                let mut headers = Vec::new();
                let mut bytes = [0u8; 512];
                while !headers.ends_with(b"\r\n\r\n") {
                    let size = stream.read(&mut bytes).await.unwrap();
                    assert!(size > 0 && headers.len() < 8192);
                    headers.extend_from_slice(&bytes[..size]);
                }
                requests.push(
                    String::from_utf8(headers)
                        .unwrap()
                        .lines()
                        .next()
                        .unwrap()
                        .to_string(),
                );
                let response = format!("HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\nContent-Type: application/json\r\n{body}", body.len() - 2);
                stream.write_all(response.as_bytes()).await.unwrap();
            }
            requests
        });
        (base, task)
    }

    #[tokio::test]
    async fn pagination_collects_short_page_and_does_not_follow_redirects() {
        let client =
            EgressClient::without_redirects(crate::egress::EgressPolicy::strict("127.0.0.1"));
        let node = HttpRequestNode {
            name: "fixture".into(),
            url: String::new(),
            method: "GET".into(),
            headers: Value::Null,
            body_path: String::new(),
            timeout_ms: 2000,
            auth: HttpAuth::None,
            pagination: None,
        };
        let mut pages = Pagination {
            page_param: "page".into(),
            size_param: "size".into(),
            page_size: 2,
            start_page: 1,
            max_pages: 3,
            items_path: "data.items".into(),
        };
        let (base, server) = staged_responses(vec![
            ("200 OK", "\r\n{\"data\":{\"items\":[1,2]}}"),
            ("200 OK", "\r\n{\"data\":{\"items\":[3]}}"),
        ])
        .await;
        let report =
            tokio::time::timeout(Duration::from_secs(3), node.pages(&client, &pages, &base))
                .await
                .unwrap()
                .unwrap();
        assert_eq!(report["body"], serde_json::json!([1, 2, 3]));
        assert_eq!(report["pages"], 2);
        let requests = server.await.unwrap();
        assert_eq!(
            requests,
            [
                "GET /items?other=x&page=1&size=2 HTTP/1.1",
                "GET /items?other=x&page=2&size=2 HTTP/1.1"
            ]
        );

        pages.max_pages = 1;
        let (base, server) =
            staged_responses(vec![("200 OK", "\r\n{\"data\":{\"items\":[1,2]}}")]).await;
        let error =
            tokio::time::timeout(Duration::from_secs(3), node.pages(&client, &pages, &base))
                .await
                .unwrap()
                .unwrap_err();
        assert!(error.contains("maxPages"));
        server.await.unwrap();

        let (base, server) =
            staged_responses(vec![("302 Found\r\nLocation: /no-follow", "\r\n")]).await;
        let error =
            tokio::time::timeout(Duration::from_secs(3), node.pages(&client, &pages, &base))
                .await
                .unwrap()
                .unwrap_err();
        assert_eq!(error, "Pagination stopped at HTTP 302");
        assert_eq!(server.await.unwrap().len(), 1);

        let limited = EgressClient::without_redirects(
            crate::egress::EgressPolicy::strict("127.0.0.1").with_max_response_bytes(8),
        );
        let (base, server) =
            staged_responses(vec![("200 OK", "\r\n{\"data\":{\"items\":[1]}}")]).await;
        let error =
            tokio::time::timeout(Duration::from_secs(3), node.pages(&limited, &pages, &base))
                .await
                .unwrap()
                .unwrap_err();
        assert!(error.contains("byte budget"));
        server.await.unwrap();
    }
}
