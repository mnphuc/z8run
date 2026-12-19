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
    #[serde(rename = "oauth2_client_credentials")]
    OAuth2ClientCredentials(ClientCredentials),
}

impl HttpAuth {
    fn configured(&self) -> bool {
        !matches!(self, Self::None)
    }

    fn apply(&self, request: RequestBuilder) -> RequestBuilder {
        match self {
            Self::None | Self::OAuth2ClientCredentials(_) => request,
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
            Self::OAuth2ClientCredentials(oauth) => oauth.usable(),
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

/// OAuth 2.0 client credentials (RFC 6749 §§2.3.1 and 4.4).
/// No user delegation, refresh token, persisted access token, or cross-run cache.
#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct ClientCredentials {
    token_url: String,
    client_id: String,
    client_secret: String,
    #[serde(default)]
    scope: String,
}

impl ClientCredentials {
    fn endpoint(&self) -> Option<Url> {
        let url = Url::parse(&self.token_url).ok()?;
        (self.token_url.starts_with("https://")
            && !self
                .token_url
                .chars()
                .any(|c| c.is_whitespace() || c.is_control())
            && !self.token_url.contains(['{', '}', '@', '\\'])
            && url.host().is_some()
            && url.username().is_empty()
            && url.password().is_none()
            && url.query().is_none()
            && url.fragment().is_none())
        .then_some(url)
    }

    fn usable(&self) -> bool {
        let credential = |value: &str| {
            !value.trim().is_empty()
                && value.len() <= 4096
                && !value.starts_with("vault:")
                && !value.chars().any(char::is_control)
        };
        self.endpoint().is_some()
            && credential(&self.client_id)
            && credential(&self.client_secret)
            && self.scope.len() <= 1024
            && (self.scope.is_empty()
                || self.scope.split(' ').all(|segment| {
                    !segment.is_empty()
                        && segment
                            .bytes()
                            .all(|b| matches!(b, 0x21 | 0x23..=0x5b | 0x5d..=0x7e))
                }))
    }

    fn request(&self, request: RequestBuilder) -> RequestBuilder {
        // RFC 6749 requires form encoding each component before Basic encoding.
        let encode = |value: &str| {
            url::form_urlencoded::byte_serialize(value.as_bytes()).collect::<String>()
        };
        let mut form = vec![("grant_type", "client_credentials")];
        if !self.scope.is_empty() {
            form.push(("scope", &self.scope));
        }
        request
            .basic_auth(encode(&self.client_id), Some(encode(&self.client_secret)))
            .header(reqwest::header::ACCEPT, "application/json")
            .form(&form)
    }

    async fn exchange(
        &self,
        client: &EgressClient,
        request: RequestBuilder,
    ) -> Result<String, &'static str> {
        let response = self
            .request(request)
            .send()
            .await
            .map_err(|_| "OAuth token request failed")?;
        if !response.status().is_success() {
            return Err("OAuth token endpoint rejected the request");
        }
        let body = client
            .read_bytes_with_limit(response, 16 * 1024)
            .await
            .map_err(|_| "Could not read a bounded OAuth token response")?;
        Self::parse_token(&body).ok_or("OAuth token endpoint did not return a valid bearer token")
    }

    fn parse_token(body: &[u8]) -> Option<String> {
        #[derive(serde::Deserialize)]
        struct Token {
            access_token: String,
            token_type: String,
        }
        let token: Token = serde_json::from_slice(body).ok()?;
        // RFC 6750 bearer syntax, with a separate bound for the request header.
        let value = token.access_token.trim_end_matches('=');
        (token.token_type.eq_ignore_ascii_case("bearer")
            && token.access_token.len() <= 8192
            && !value.is_empty()
            && value
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"-._~+/".contains(&b)))
        .then_some(token.access_token)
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

    fn request_headers(
        &self,
        mut request: RequestBuilder,
        oauth_token: Option<&str>,
    ) -> RequestBuilder {
        if let Value::Object(headers) = &self.headers {
            for (key, value) in headers {
                if let Some(text) = value.as_str() {
                    request = request.header(key.as_str(), text);
                }
            }
        }
        if let Some(token) = oauth_token {
            request.bearer_auth(token)
        } else {
            self.auth.apply(request)
        }
    }

    async fn pages(
        &self,
        client: &EgressClient,
        pagination: &Pagination,
        base: &Url,
        oauth_token: Option<&str>,
    ) -> Result<Value, String> {
        let mut items = Vec::new();
        let mut bytes = 0;
        for i in 0..pagination.max_pages {
            let url = pagination.url(base, pagination.start_page + i);
            let request = client.get(url.as_str()).map_err(|e| e.to_string())?;
            let response = self
                .request_headers(request, oauth_token)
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

    async fn process_request(&self, msg: FlowMessage) -> Z8Result<Vec<FlowMessage>> {
        // Resolve URL templates: e.g. "https://api.example.com/{req.body.id}"
        let resolved_url = resolve_template(&self.url, &msg.payload);

        info!(
            node = %self.name,
            method = %self.method,
            url = %sanitize_url(&resolved_url),
            "HTTP Request outbound"
        );

        let mut oauth_token = None;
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
            if let HttpAuth::OAuth2ClientCredentials(oauth) = &self.auth {
                let error =
                    |reason| Ok(vec![self.error_output(&msg, &resolved_url, reason, false)]);
                if self.validate().await.is_err() {
                    return error("Invalid OAuth HTTP Request configuration");
                }
                let Some(endpoint) = oauth.endpoint() else {
                    return error("OAuth requires a fixed HTTPS token endpoint");
                };
                let client = crate::egress::client_without_redirects();
                if client.policy().check_url(&base).is_err() {
                    return error("OAuth resource URL was blocked by the egress policy");
                }
                let Ok(request) = client.post(endpoint.as_str()) else {
                    return error("OAuth token endpoint was blocked by the egress policy");
                };
                match oauth.exchange(client, request).await {
                    Ok(token) => oauth_token = Some(token),
                    Err(reason) => return error(reason),
                }
            }
            if let Some(pagination) = &self.pagination {
                let client = crate::egress::client_without_redirects();
                return Ok(vec![match tokio::time::timeout(
                    Duration::from_millis(self.timeout_ms),
                    self.pages(client, pagination, &base, oauth_token.as_deref()),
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

        request = self.request_headers(request, oauth_token.as_deref());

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
}

#[async_trait::async_trait]
impl NodeExecutor for HttpRequestNode {
    async fn process(&self, msg: FlowMessage) -> Z8Result<Vec<FlowMessage>> {
        if !matches!(&self.auth, HttpAuth::OAuth2ClientCredentials(_)) {
            return self.process_request(msg).await;
        }
        match tokio::time::timeout(
            Duration::from_millis(self.timeout_ms),
            self.process_request(msg.clone()),
        )
        .await
        {
            Ok(result) => result,
            Err(_) => Ok(vec![self.error_output(
                &msg,
                &self.url,
                "OAuth HTTP request exceeded its total timeout",
                true,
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
        if matches!(&self.auth, HttpAuth::OAuth2ClientCredentials(oauth) if !oauth.usable()) {
            return Err(crate::Z8Error::Internal(
                "OAuth requires a static HTTPS token URL, resolved credentials and valid scope"
                    .into(),
            ));
        }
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

    fn oauth_fixture() -> ClientCredentials {
        ClientCredentials {
            token_url: "https://issuer.example/connect/token".into(),
            client_id: "app:name".into(),
            client_secret: "s e+c".into(),
            scope: "items.read items.write".into(),
        }
    }

    #[test]
    fn oauth_checks_endpoint_credentials_and_token_format() {
        let mut oauth = oauth_fixture();
        assert!(oauth.usable());
        for url in [
            "http://issuer.example/token",
            "https://{issuer}/token",
            "https://issuer.example/{tenant}/token",
            "https://user:secret@issuer.example/token",
            "https://issuer.example/token?secret=fixture",
            "https://issuer.example/token#fragment",
        ] {
            oauth.token_url = url.into();
            assert!(!oauth.usable(), "{url}");
        }
        oauth = oauth_fixture();
        oauth.client_secret = "vault:missing".into();
        assert!(!oauth.usable());
        oauth = oauth_fixture();
        oauth.scope = "items.read  items.write".into();
        assert!(!oauth.usable());
        assert!(serde_json::from_value::<HttpAuth>(serde_json::json!({
            "type":"oauth2_client_credentials",
            "token_url":"https://issuer.example/token",
            "client_id":"id",
            "client_secret":"secret",
        }))
        .unwrap()
        .usable());
        for response in [
            r#"{"access_token":"abc","token_type":"MAC"}"#,
            r#"{"access_token":"abc def","token_type":"Bearer"}"#,
            r#"{"access_token":"abc=def","token_type":"Bearer"}"#,
            r#"{"access_token":"===","token_type":"Bearer"}"#,
            r#"{"access_token":"abc"}"#,
        ] {
            assert!(ClientCredentials::parse_token(response.as_bytes()).is_none());
        }
    }

    #[tokio::test]
    async fn oauth_process_refuses_insecure_destination_or_conflicting_headers() {
        for (resource, issuer, headers, reason) in [
            (
                "http://resource.example/items",
                "https://issuer.example/token",
                Value::Null,
                "fixed origin",
            ),
            (
                "https://{target}/items",
                "https://issuer.example/token",
                Value::Null,
                "fixed origin",
            ),
            (
                "https://resource.example/items",
                "http://issuer.example/token",
                Value::Null,
                "Invalid OAuth HTTP Request configuration",
            ),
            (
                "https://resource.example/items",
                "https://issuer.example/token",
                serde_json::json!({"aUthorizatioN":"fixture-custom"}),
                "Invalid OAuth HTTP Request configuration",
            ),
        ] {
            let mut oauth = oauth_fixture();
            oauth.token_url = issuer.into();
            let node = HttpRequestNode {
                name: "fixture".into(),
                url: resource.into(),
                method: "GET".into(),
                headers,
                body_path: String::new(),
                timeout_ms: 2000,
                auth: HttpAuth::OAuth2ClientCredentials(oauth),
                pagination: None,
            };
            let msg = FlowMessage::new(
                uuid::Uuid::now_v7(),
                "out",
                serde_json::json!({"target":"resource.example"}),
                uuid::Uuid::now_v7(),
            );
            let out = node.process(msg).await.unwrap();
            assert_eq!(out[0].source_port, "error");
            assert!(out[0].payload["error"].as_str().unwrap().contains(reason));
            assert!(!out[0].payload.to_string().contains("fixture-custom"));
            assert!(!out[0].payload.to_string().contains("issuer.example"));
        }
    }

    #[tokio::test]
    async fn oauth_exchange_sends_only_basic_and_form_then_pages_use_bearer() {
        let oauth = oauth_fixture();
        let client =
            EgressClient::without_redirects(crate::egress::EgressPolicy::strict("127.0.0.1"));
        let token_json = "\r\n{\"access_token\":\"fixture+/=\",\"token_type\":\"bearer\",\"refresh_token\":\"not-returned\"}";
        let (base, server) =
            staged_responses(vec![("200 OK", token_json), ("200 OK", "\r\n[1]")]).await;
        let (token, output) = tokio::time::timeout(Duration::from_secs(3), async {
            let token = oauth
                .exchange(
                    &client,
                    client.post(base.join("/token").unwrap().as_str()).unwrap(),
                )
                .await
                .unwrap();
            // Test a real resource request builder with the token obtained from
            // the mock; the complete processing path separately enforces HTTPS.
            let node = HttpRequestNode {
                name: "fixture".into(),
                url: base.to_string(),
                method: "GET".into(),
                headers: Value::Null,
                body_path: String::new(),
                timeout_ms: 2000,
                auth: HttpAuth::OAuth2ClientCredentials(oauth_fixture()),
                pagination: None,
            };
            let pagination = Pagination {
                page_param: "page".into(),
                size_param: "size".into(),
                page_size: 2,
                start_page: 1,
                max_pages: 2,
                items_path: String::new(),
            };
            let output = node
                .pages(&client, &pagination, &base, Some(&token))
                .await
                .unwrap();
            (token, output)
        })
        .await
        .unwrap();
        assert_eq!(token, "fixture+/=");
        assert_eq!(output["body"], serde_json::json!([1]));
        let requests = server.await.unwrap();
        assert!(requests[0].starts_with("POST /token HTTP/1.1\r\n"));
        assert!(requests[0].contains("authorization: Basic YXBwJTNBbmFtZTpzK2UlMkJj\r\n"));
        assert!(requests[0].ends_with("grant_type=client_credentials&scope=items.read+items.write"));
        assert!(requests[1].contains("authorization: Bearer fixture+/=\r\n"));
        assert!(!requests[1].contains("Basic"));
        assert!(!requests[1].contains("not-returned"));
    }

    #[tokio::test]
    async fn oauth_errors_never_return_token_endpoint_body() {
        let oauth = oauth_fixture();
        for (status, body, limit, expected) in [
            (
                "307 Temporary Redirect\r\nLocation: /never",
                "\r\nprivate-fixture",
                16384,
                "OAuth token endpoint rejected the request",
            ),
            (
                "401 Unauthorized",
                "\r\nprivate-fixture",
                16384,
                "OAuth token endpoint rejected the request",
            ),
            (
                "200 OK",
                "\r\nprivate-fixture",
                8,
                "Could not read a bounded OAuth token response",
            ),
        ] {
            let client = EgressClient::without_redirects(
                crate::egress::EgressPolicy::strict("127.0.0.1").with_max_response_bytes(limit),
            );
            let (base, server) = staged_responses(vec![(status, body)]).await;
            let error = tokio::time::timeout(
                Duration::from_secs(3),
                oauth.exchange(&client, client.post(base.as_str()).unwrap()),
            )
            .await
            .unwrap()
            .unwrap_err();
            assert_eq!(error, expected);
            assert_eq!(server.await.unwrap().len(), 1);
        }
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
                loop {
                    if let Some(i) = headers.windows(4).position(|w| w == b"\r\n\r\n") {
                        let len = std::str::from_utf8(&headers[..i])
                            .unwrap()
                            .lines()
                            .filter_map(|line| line.split_once(':'))
                            .find(|(key, _)| key.eq_ignore_ascii_case("content-length"))
                            .map_or(0, |(_, value)| value.trim().parse::<usize>().unwrap());
                        if headers.len() >= i + 4 + len {
                            break;
                        }
                    }
                    let size = stream.read(&mut bytes).await.unwrap();
                    assert!(size > 0 && headers.len() < 8192);
                    headers.extend_from_slice(&bytes[..size]);
                }
                requests.push(String::from_utf8(headers).unwrap());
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
        let report = tokio::time::timeout(
            Duration::from_secs(3),
            node.pages(&client, &pages, &base, None),
        )
        .await
        .unwrap()
        .unwrap();
        assert_eq!(report["body"], serde_json::json!([1, 2, 3]));
        assert_eq!(report["pages"], 2);
        let requests = server.await.unwrap();
        assert_eq!(
            requests
                .iter()
                .map(|request| request.lines().next().unwrap())
                .collect::<Vec<_>>(),
            [
                "GET /items?other=x&page=1&size=2 HTTP/1.1",
                "GET /items?other=x&page=2&size=2 HTTP/1.1"
            ]
        );

        pages.max_pages = 1;
        let (base, server) =
            staged_responses(vec![("200 OK", "\r\n{\"data\":{\"items\":[1,2]}}")]).await;
        let error = tokio::time::timeout(
            Duration::from_secs(3),
            node.pages(&client, &pages, &base, None),
        )
        .await
        .unwrap()
        .unwrap_err();
        assert!(error.contains("maxPages"));
        server.await.unwrap();

        let (base, server) =
            staged_responses(vec![("302 Found\r\nLocation: /no-follow", "\r\n")]).await;
        let error = tokio::time::timeout(
            Duration::from_secs(3),
            node.pages(&client, &pages, &base, None),
        )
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
        let error = tokio::time::timeout(
            Duration::from_secs(3),
            node.pages(&limited, &pages, &base, None),
        )
        .await
        .unwrap()
        .unwrap_err();
        assert!(error.contains("byte budget"));
        server.await.unwrap();
    }
}
