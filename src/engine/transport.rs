mod json;
mod redaction;

use std::{
    collections::VecDeque,
    fmt,
    io::Read,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

use base64::{
    Engine as _,
    engine::{DecodePaddingMode, GeneralPurpose, GeneralPurposeConfig},
};
use flate2::read::MultiGzDecoder;

use reqwest::header::{ACCEPT, ACCEPT_ENCODING, AUTHORIZATION, CONTENT_ENCODING, CONTENT_TYPE, HeaderValue};
use reqwest::{Method, Url};
use serde_json::{Value, json};

use self::redaction::SigningRedactions;
use super::response::{
    Error, RequestDetails, SearchResponse, TransportError, check_engine_error, engine_error, object,
};

type RequestCustomizer = dyn Fn(&mut reqwest::Request) -> Result<(), Error> + Send + Sync;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Engine {
    #[default]
    Elasticsearch,
    OpenSearch,
}

#[derive(Clone)]
enum Authentication {
    Basic { username: String, password: String },
    Authorization(HeaderValue),
}

struct Node {
    url: Url,
    retry_after: Option<Instant>,
}

/// An asynchronous engine client. Clones share node health and HTTP connections.
#[derive(Clone)]
#[must_use]
pub struct Client {
    nodes: Arc<Mutex<VecDeque<Node>>>,
    http: reqwest::Client,
    redirects_disabled: bool,
    engine: Engine,
    authentication: Option<Authentication>,
    request_customizer: Option<Arc<RequestCustomizer>>,
    serverless: bool,
    http_errors: bool,
    pub(super) collection_hooks: Vec<std::sync::Arc<dyn super::CollectionHook>>,
}

impl fmt::Debug for Client {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("Client")
            .field("engine", &self.engine)
            .field("serverless", &self.serverless)
            .field("http_errors", &self.http_errors)
            .finish_non_exhaustive()
    }
}

#[derive(Clone, Debug)]
pub struct MultiSearchRequest {
    pub header: Value,
    pub body: Value,
}

impl MultiSearchRequest {
    pub fn new(index: &str, body: Value) -> Self {
        Self {
            header: if index.is_empty() || !body["pit"].is_null() {
                json!({})
            } else {
                json!({ "index": index })
            },
            body,
        }
    }
}

pub(super) enum Body<'a> {
    Empty,
    Json(&'a Value),
    Ndjson(String),
}

const MAX_GZIP_DECOMPRESSED_BYTES: u64 = 128 * 1024 * 1024;

pub(super) struct Response {
    pub status: u16,
    pub json: Value,
    request: reqwest::Request,
    body: reqwest::Body,
    pub(super) signing_redactions: Option<SigningRedactions>,
    drop_response_body: bool,
}

impl Response {
    fn body_bytes(&self) -> &[u8] {
        self.body.as_bytes().expect("buffered engine response")
    }

    pub fn check(&self) -> Result<(), Error> {
        check_engine_error(self.status, &self.json).map_err(|error| self.diagnostics(error))
    }

    pub(super) fn multi_get_item_error(&self, item: &Value) -> Error {
        let status = item["status"]
            .as_u64()
            .and_then(|code| u16::try_from(code).ok())
            .unwrap_or(0);
        self.diagnostics(engine_error(status, item.clone()))
    }

    pub fn diagnostics(&self, mut error: Error) -> Error {
        let body = if let Some(redactions) = &self.signing_redactions {
            if let Error::Engine(engine) = &mut error {
                redactions.apply(&mut engine.payload);
                for text in [&mut engine.kind, &mut engine.reason].into_iter().flatten() {
                    redactions.text(text);
                }
            }
            (!self.drop_response_body).then(|| redactions.response_body(self.body_bytes()))
        } else {
            Some(String::from_utf8_lossy(self.body_bytes()).into_owned())
        };
        request_diagnostics(error, &self.request, body, self.signing_redactions.as_ref())
    }

    pub fn into_error(mut self) -> Error {
        let error = engine_error(self.status, self.json.take());
        self.diagnostics(error)
    }

    pub fn into_search(mut self) -> Result<SearchResponse, Error> {
        SearchResponse::decode(self.status, self.json.take()).map_err(|error| self.diagnostics(error))
    }
}

impl Client {
    /// Connect to an Elastic Cloud deployment using its Cloud ID and encoded API key.
    pub fn for_cloud(cloud_id: &str, api_key: &str) -> Result<Self, Error> {
        let invalid = || Error::InvalidInput("Cloud ID not valid");
        let (_, encoded) = cloud_id.split_once(':').ok_or_else(invalid)?;
        let decoder = GeneralPurpose::new(
            &base64::alphabet::STANDARD,
            GeneralPurposeConfig::new().with_decode_padding_mode(DecodePaddingMode::Indifferent),
        );
        let encoded: Vec<_> = encoded.bytes().filter(|b| !b.is_ascii_whitespace()).collect();
        let decoded = decoder.decode(encoded).map_err(|_| invalid())?;
        let mut parts = std::str::from_utf8(&decoded).map_err(|_| invalid())?.split('$');
        let domain = parts.next().ok_or_else(invalid)?;
        let node = parts.next().ok_or_else(invalid)?;
        let (domain, domain_port) = domain.split_once(':').unwrap_or((domain, ""));
        let (node, node_port) = node.split_once(':').unwrap_or((node, ""));
        for label in std::iter::once(node).chain(domain.split('.')) {
            if label.is_empty() || !label.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-') {
                return Err(invalid());
            }
        }
        let mut endpoint = format!("https://{node}.{domain}");
        let port = if node_port.is_empty() { domain_port } else { node_port };
        if !port.is_empty() {
            if !port.bytes().all(|b| b.is_ascii_digit()) || port.parse::<u16>().is_err() {
                return Err(invalid());
            }
            endpoint.push(':');
            endpoint.push_str(port);
        }
        Self::new(&endpoint, Engine::Elasticsearch)?.with_api_key(api_key)
    }

    pub fn for_serverless(endpoint: &str, api_key: &str) -> Result<Self, Error> {
        Ok(Self::new(endpoint, Engine::Elasticsearch)?
            .with_api_key(api_key)?
            .with_serverless())
    }

    pub fn new(endpoint: &str, engine: Engine) -> Result<Self, Error> {
        Self::from_hosts([endpoint], engine)
    }

    /// Rotate through hosts in order. Pass a comma-separated setting as `hosts.split(',')`.
    /// After a connection failure, later calls skip that host for one second.
    /// The caller receives the original failure, including for writes.
    pub fn from_hosts<'a>(hosts: impl IntoIterator<Item = &'a str>, engine: Engine) -> Result<Self, Error> {
        Self::with_http_builder(
            hosts,
            engine,
            reqwest::Client::builder().timeout(Duration::from_secs(30)),
        )
    }

    /// Configure an HTTP pool, including TLS settings. Sigmie disables redirects before building it.
    pub fn with_http_builder<'a>(
        hosts: impl IntoIterator<Item = &'a str>,
        engine: Engine,
        builder: reqwest::ClientBuilder,
    ) -> Result<Self, Error> {
        let http = builder
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .map_err(Error::transport)?;
        let mut client = Self::with_pool(hosts, engine, http)?;
        client.redirects_disabled = true;
        Ok(client)
    }

    /// Supply a preconfigured HTTP client for unsigned requests.
    pub fn with_http_client(endpoint: &str, engine: Engine, http: reqwest::Client) -> Result<Self, Error> {
        Self::with_pool([endpoint], engine, http)
    }

    /// Use a configured HTTP client for unsigned requests with a separate set of live engine nodes.
    pub fn with_pool<'a>(
        hosts: impl IntoIterator<Item = &'a str>,
        engine: Engine,
        http: reqwest::Client,
    ) -> Result<Self, Error> {
        let nodes: VecDeque<_> = hosts
            .into_iter()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|host| parse_endpoint(host).map(|url| Node { url, retry_after: None }))
            .collect::<Result<_, _>>()?;
        if nodes.is_empty() {
            return Err(Error::InvalidInput("expected at least one engine host"));
        }
        Ok(Self {
            nodes: Arc::new(Mutex::new(nodes)),
            http,
            redirects_disabled: false,
            engine,
            authentication: None,
            request_customizer: None,
            serverless: false,
            http_errors: false,
            collection_hooks: Vec::new(),
        })
    }

    /// Return HTTP 4xx and 5xx statuses as transport errors before decoding the engine response.
    /// The error includes the redacted request details and response body.
    /// The default lets callers interpret statuses such as a missing index on HEAD.
    pub fn with_http_errors(mut self, enabled: bool) -> Self {
        self.http_errors = enabled;
        self
    }

    pub fn with_basic_auth(mut self, username: impl Into<String>, password: impl Into<String>) -> Self {
        self.authentication = Some(Authentication::Basic {
            username: username.into(),
            password: password.into(),
        });
        self
    }

    pub fn with_api_key(self, key: &str) -> Result<Self, Error> {
        self.with_authorization("ApiKey", key)
    }

    pub fn with_bearer_token(self, token: &str) -> Result<Self, Error> {
        self.with_authorization("Bearer", token)
    }

    /// Customize the built request before dispatch. The callback sees Sigmie's headers,
    /// URL, query parameters, and serialized body. Callback errors pass through before dispatch.
    /// Use a client from `new`, `from_hosts`, or `with_http_builder` so signed
    /// requests stop at redirects. Mark custom credential headers with
    /// `HeaderValue::set_sensitive`. Sigmie also recognizes standard credential
    /// headers and redacts query parameters added by the callback.
    pub fn with_request_customizer(
        mut self,
        customize: impl Fn(&mut reqwest::Request) -> Result<(), Error> + Send + Sync + 'static,
    ) -> Self {
        self.request_customizer = Some(Arc::new(customize));
        self
    }

    fn with_authorization(mut self, scheme: &str, credential: &str) -> Result<Self, Error> {
        if credential.is_empty() || credential.bytes().any(|byte| byte.is_ascii_whitespace()) {
            return Err(Error::InvalidInput("invalid authentication credential"));
        }
        let mut header = HeaderValue::from_str(&format!("{scheme} {credential}"))
            .map_err(|_| Error::InvalidInput("invalid authentication credential"))?;
        header.set_sensitive(true);
        self.authentication = Some(Authentication::Authorization(header));
        Ok(self)
    }

    pub fn engine(&self) -> Engine {
        self.engine
    }

    /// Omit dedicated-cluster shard and replica settings for managed indices.
    pub fn with_serverless(mut self) -> Self {
        self.serverless = true;
        self
    }

    pub fn is_serverless(&self) -> bool {
        self.serverless
    }

    pub async fn info(&self) -> Result<Value, Error> {
        Ok(self.send(Method::GET, "/", &[], Body::Empty).await?.json)
    }

    pub async fn is_connected(&self) -> bool {
        self.info().await.is_ok()
    }

    fn next_node(&self) -> Result<Url, Error> {
        let mut nodes = self.nodes.lock().expect("node pool lock");
        let now = Instant::now();
        let next = nodes
            .iter()
            .position(|node| node.retry_after.is_none_or(|retry_after| retry_after <= now))
            .ok_or(Error::NoLiveNodes)?;
        let url = nodes[next].url.clone();
        nodes.rotate_left(next + 1);
        Ok(url)
    }

    pub async fn search(&self, index: &str, body: &Value) -> Result<SearchResponse, Error> {
        object(body)?;
        let index = if body["pit"].is_null() { index } else { "" };
        let path = target(index, "_search")?;
        let response = self.send(Method::POST, &path, &[], Body::Json(body)).await?;
        response.into_search()
    }

    pub async fn multi_search(&self, requests: &[MultiSearchRequest]) -> Result<Vec<SearchResponse>, Error> {
        if requests.is_empty() {
            return Ok(Vec::new());
        }

        let mut ndjson = String::new();
        for request in requests {
            object(&request.header)?;
            object(&request.body)?;
            push_line(&mut ndjson, &request.header);
            push_line(&mut ndjson, &request.body);
        }
        let mut response = self.send(Method::POST, "/_msearch", &[], Body::Ndjson(ndjson)).await?;
        let Some(Value::Array(items)) = response.json.get_mut("responses").map(Value::take) else {
            return Err(Error::InvalidResponse("expected multi-search responses"));
        };
        if items.len() != requests.len() {
            return Err(Error::InvalidResponse(
                "multi-search response count differs from request",
            ));
        }

        items
            .into_iter()
            .map(|item| {
                let status = item["status"]
                    .as_u64()
                    .and_then(|status| u16::try_from(status).ok())
                    .unwrap_or(response.status);
                if !item["error"].is_null() {
                    return Err(response.diagnostics(engine_error(status, item)));
                }
                SearchResponse::decode(status, item).map_err(|error| response.diagnostics(error))
            })
            .collect()
    }

    pub(super) async fn send(
        &self,
        method: Method,
        path: &str,
        query: &[(&str, &str)],
        body: Body<'_>,
    ) -> Result<Response, Error> {
        let response = self.exchange(method, path, query, body).await?;
        response.check()?;
        Ok(response)
    }

    pub(super) async fn exchange(
        &self,
        method: Method,
        path: &str,
        query: &[(&str, &str)],
        body: Body<'_>,
    ) -> Result<Response, Error> {
        if self.request_customizer.is_some() && !self.redirects_disabled {
            return Err(Error::InvalidInput(
                "request customization requires a Sigmie client with redirects disabled. Use with_http_builder",
            ));
        }
        let node = self.next_node()?;
        let mut url = node.clone();
        let full_path = format!("{}{path}", url.path().trim_end_matches('/'));
        url.set_path(&full_path);

        let mut request = self
            .http
            .request(method, url)
            .header(ACCEPT, "application/json")
            .header(ACCEPT_ENCODING, "gzip")
            .query(query);
        request = match body {
            Body::Empty => request,
            Body::Json(body) => request.json(body),
            Body::Ndjson(body) => request.header(CONTENT_TYPE, "application/x-ndjson").body(body),
        };
        request = match &self.authentication {
            Some(Authentication::Basic { username, password }) => request.basic_auth(username, Some(password)),
            Some(Authentication::Authorization(header)) => request.header(AUTHORIZATION, header.clone()),
            None => request,
        };
        let mut request = request.build().map_err(Error::transport)?;
        let original = request
            .try_clone()
            .expect("JSON and NDJSON engine request bodies can be cloned");
        if let Some(customize) = &self.request_customizer {
            customize(&mut request)?;
        }
        let drop_response_body = self.request_customizer.is_some();
        let redactions = (drop_response_body || self.authentication.is_some())
            .then(|| SigningRedactions::new(&original, &mut request));
        let head = request.method() == Method::HEAD;
        let response = self.http.execute(request).await.map_err(|error| {
            if error.is_connect() {
                let retry_after = Instant::now() + Duration::from_secs(1);
                for host in self
                    .nodes
                    .lock()
                    .expect("node pool lock")
                    .iter_mut()
                    .filter(|host| host.url == node)
                {
                    host.retry_after = Some(retry_after);
                }
            }
            Error::transport(error)
        })?;
        let status_error = if self.http_errors {
            response.error_for_status_ref().err()
        } else {
            None
        };
        let status = response.status().as_u16();
        let gzip = response
            .headers()
            .get(CONTENT_ENCODING)
            .is_some_and(|encoding| encoding.as_bytes().eq_ignore_ascii_case(b"gzip"));
        let bytes = response.bytes().await.map_err(Error::transport)?;
        let body = if gzip && !bytes.is_empty() && !head {
            match decompress_gzip(bytes.as_ref(), MAX_GZIP_DECOMPRESSED_BYTES) {
                Ok(decoded) => reqwest::Body::from(decoded),
                Err(GzipError::TooLarge) => {
                    return Err(request_diagnostics(
                        engine_error(
                            status,
                            json!({
                                "type": "gzip_response_too_large",
                                "reason": format!("decompressed gzip response exceeded {MAX_GZIP_DECOMPRESSED_BYTES} bytes"),
                            }),
                        ),
                        &original,
                        None,
                        redactions.as_ref(),
                    ));
                }
                Err(GzipError::Invalid) if status_error.is_some() => reqwest::Body::from(bytes),
                Err(GzipError::Invalid) => {
                    return Err(request_diagnostics(
                        engine_error(status, json!({ "type": "invalid_gzip_response" })),
                        &original,
                        None,
                        redactions.as_ref(),
                    ));
                }
            }
        } else {
            reqwest::Body::from(bytes)
        };
        let bytes = body.as_bytes().expect("buffered engine response");
        if let Some(error) = status_error {
            let response_body = match &redactions {
                Some(redactions) => redactions.response_body(bytes),
                None => String::from_utf8_lossy(bytes).into_owned(),
            };
            return Err(Error::Transport(TransportError::with_response(
                error,
                request_details(&original, redactions.as_ref()),
                response_body,
            )));
        }
        let json = if head || bytes.is_empty() {
            Value::Null
        } else {
            decode_json(status, bytes).map_err(|error| {
                let response_body = if drop_response_body {
                    None
                } else if let Some(redactions) = &redactions {
                    Some(redactions.response_body(bytes))
                } else {
                    Some(String::from_utf8_lossy(bytes).into_owned())
                };
                request_diagnostics(error, &original, response_body, redactions.as_ref())
            })?
        };
        Ok(Response {
            status,
            json,
            request: original,
            body,
            signing_redactions: redactions,
            drop_response_body,
        })
    }

    pub(super) async fn exists(&self, path: &str) -> Result<bool, Error> {
        let response = self.exchange(Method::HEAD, path, &[], Body::Empty).await?;
        if response.status == 404 {
            return Ok(false);
        }
        response.check()?;
        Ok(true)
    }
}

fn request_details(request: &reqwest::Request, redactions: Option<&SigningRedactions>) -> RequestDetails {
    let mut body = request.body().and_then(reqwest::Body::as_bytes).and_then(|bytes| {
        let content_type = request
            .headers()
            .get(CONTENT_TYPE)
            .and_then(|value| value.to_str().ok());
        if content_type.is_some_and(|value| value.eq_ignore_ascii_case("application/x-ndjson")) {
            Some(Value::Array(
                bytes
                    .split(|&byte| byte == b'\n')
                    .filter(|line| !line.is_empty())
                    .map(serde_json::from_slice)
                    .collect::<Result<_, _>>()
                    .ok()?,
            ))
        } else {
            serde_json::from_slice(bytes).ok()
        }
    });
    let mut uri = request.url().to_string();
    if let Some(redactions) = redactions {
        redactions.text(&mut uri);
        if let Some(body) = &mut body {
            redactions.apply(body);
        }
    }
    RequestDetails {
        method: request.method().to_string(),
        uri,
        body,
    }
}

#[derive(Debug)]
enum GzipError {
    Invalid,
    TooLarge,
}

fn decompress_gzip(bytes: &[u8], limit: u64) -> Result<Vec<u8>, GzipError> {
    let mut decoded = Vec::new();
    MultiGzDecoder::new(bytes)
        .take(limit.saturating_add(1))
        .read_to_end(&mut decoded)
        .map_err(|_| GzipError::Invalid)?;
    if decoded.len() as u64 > limit {
        return Err(GzipError::TooLarge);
    }
    Ok(decoded)
}

fn request_diagnostics(
    mut error: Error,
    request: &reqwest::Request,
    response: Option<String>,
    redactions: Option<&SigningRedactions>,
) -> Error {
    let Error::Engine(engine) = &mut error else {
        return error;
    };
    engine.request = Some(request_details(request, redactions));
    engine.response_body = response;
    error
}

fn parse_endpoint(host: &str) -> Result<Url, Error> {
    let invalid = Error::InvalidInput("expected an HTTP or HTTPS host without credentials, query, or fragment");
    let absolute;
    let url = if host.contains("://") {
        host
    } else {
        if host.starts_with('/') {
            return Err(invalid);
        }
        absolute = format!("http://{host}");
        &absolute
    };
    let endpoint = Url::parse(url).ok().filter(|url| {
        matches!(url.scheme(), "http" | "https")
            && url.host().is_some()
            && url.username().is_empty()
            && url.password().is_none()
            && url.query().is_none()
            && url.fragment().is_none()
    });
    endpoint.ok_or(invalid)
}

pub(super) fn push_line(ndjson: &mut String, value: &Value) {
    ndjson.push_str(&value.to_string());
    ndjson.push('\n');
}

pub(super) fn target(index: &str, endpoint: &str) -> Result<String, Error> {
    if index.is_empty() {
        return Ok(format!("/{endpoint}"));
    }

    let index = segment(index, true)?;
    if endpoint.is_empty() {
        return Ok(format!("/{index}"));
    }

    Ok(format!("/{index}/{endpoint}"))
}

pub(super) fn segment(value: &str, index_expression: bool) -> Result<String, Error> {
    if matches!(value, "" | "." | "..") {
        return Err(Error::InvalidInput("empty or dot-only URL path segment"));
    }
    let mut encoded = String::new();
    for byte in value.bytes() {
        if byte.is_ascii_alphanumeric()
            || matches!(byte, b'-' | b'.' | b'_' | b'~')
            || (index_expression && matches!(byte, b'*' | b','))
        {
            encoded.push(char::from(byte));
        } else {
            use std::fmt::Write as _;
            write!(&mut encoded, "%{byte:02X}").expect("writing to a String cannot fail");
        }
    }
    Ok(encoded)
}

pub(super) fn require_target(index: &str) -> Result<(), Error> {
    if index.is_empty() {
        return Err(Error::InvalidInput("expected a nonempty index or alias"));
    }
    Ok(())
}

fn decode_json(status: u16, bytes: &[u8]) -> Result<Value, Error> {
    match json::decode(bytes) {
        Ok(value) => Ok(value),
        Err(_) if !(200..300).contains(&status) => Ok(Value::String(String::from_utf8_lossy(bytes).into_owned())),
        Err(error) => Err(engine_error(
            status,
            json!({
                "type": "invalid_json_response",
                "reason": error.to_string(),
            }),
        )),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use base64::engine::general_purpose::STANDARD;

    #[test]
    fn cloud_id_selects_the_elasticsearch_endpoint_and_api_key() {
        for (domain, elasticsearch, expected_port) in [
            ("us-east-1.aws.found.io", "abc", 443),
            ("us-east-1.aws.found.io:9243", "abc", 9243),
            ("us-east-1.aws.found.io:9242", "abc:9243", 9243),
        ] {
            let payload = STANDARD.encode(format!("{domain}${elasticsearch}$kibana:9244"));
            let client = Client::for_cloud(&format!("deploy:{payload}"), "test-key").unwrap();
            let endpoint = client.next_node().unwrap();
            assert_eq!(endpoint.host_str(), Some("abc.us-east-1.aws.found.io"));
            assert_eq!(endpoint.port_or_known_default(), Some(expected_port));
            assert_eq!(endpoint.scheme(), "https");
            assert!(
                matches!(client.authentication, Some(Authentication::Authorization(h)) if h == "ApiKey test-key" && h.is_sensitive())
            );
        }
    }

    #[test]
    fn malformed_cloud_ids_are_rejected_before_authorization() {
        for content in [
            "example.com$",
            "$abc",
            "example.com",
            "example.com$node/path",
            "example.com$abc:9243@other.example",
            "example.com$abc:65536",
        ] {
            let id = format!("deploy:{}", STANDARD.encode(content));
            assert!(matches!(
                Client::for_cloud(&id, "test-key"),
                Err(Error::InvalidInput("Cloud ID not valid"))
            ));
        }
        assert!(Client::for_cloud("deploy:!=", "test-key").is_err());
    }

    #[test]
    fn serverless_client_uses_the_supplied_host_and_key() {
        let client = Client::for_serverless("https://serverless.example", "test-key").unwrap();
        assert_eq!(client.engine(), Engine::Elasticsearch);
        assert!(client.is_serverless());
        assert_eq!(client.next_node().unwrap().host_str(), Some("serverless.example"));
        assert!(matches!(client.authentication, Some(Authentication::Authorization(h)) if h == "ApiKey test-key"));
    }

    #[test]
    fn gzip_decompression_rejects_payloads_above_the_size_limit() {
        use flate2::{Compression, write::GzEncoder};
        use std::io::Write as _;

        let mut encoder = GzEncoder::new(Vec::new(), Compression::best());
        encoder.write_all(&vec![b'a'; 4096]).unwrap();
        let compressed = encoder.finish().unwrap();
        assert!(compressed.len() < 128);
        assert!(matches!(decompress_gzip(&compressed, 1024), Err(GzipError::TooLarge)));
        assert_eq!(decompress_gzip(&compressed, 4096).unwrap().len(), 4096);
    }
}
