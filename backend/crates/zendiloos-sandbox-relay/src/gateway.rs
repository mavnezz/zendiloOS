//! The key gateway: plain HTTP/1.1 from inside the guest
//! (`http://127.0.0.1:3129/anthropic`, `/openai`), made an HTTPS request to
//! the provider with the sandbox's key in the provider's header. The key
//! never enters the guest, and goes only to its provider's host: the route
//! names the provider, and nothing the guest sends changes where a route
//! goes. Only what the agents send passes: `GET`, `POST` and `HEAD`, below
//! the paths their clients use (a `TRACE` would have the provider's server
//! send the request back, key and all). No TLS is intercepted and no
//! certificate of ours is in the guest.
//!
//! What the agents send (docs/architecture.md, 4.18): Claude Code puts an
//! API key in `x-api-key` and a subscription token in
//! `Authorization: Bearer` (with the beta `oauth-2025-04-20`), Codex its key
//! in `authorization: Bearer`. Whatever placeholder came is replaced; a
//! sandbox given no key for a provider passes the guest's own credentials
//! on unchanged (a login inside the sandbox). Bodies stream both ways, so
//! server-sent events reach the agent as they come. A request with both
//! `Content-Length` and `Transfer-Encoding` is read chunked, its length
//! dropped, and the guest's connection closed after the answer (hyper, as
//! RFC 9112, 6.3 asks): nothing hidden in its body is read as a request.

use std::collections::HashMap;
use std::convert::Infallible;
use std::pin::Pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::task::{Context, Poll};
use std::time::Duration;

use http_body_util::BodyExt;
use http_body_util::combinators::BoxBody;
use hyper::body::{Body, Bytes, Frame, Incoming as IncomingBody, SizeHint};
use hyper::client::conn::http1::SendRequest;
use hyper::header::{self, HeaderMap, HeaderName, HeaderValue};
use hyper::{Method, Request, Response, StatusCode, Uri, Version};
use hyper_util::rt::{TokioIo, TokioTimer};
use rustls::pki_types::ServerName;
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::net::TcpStream;
use tokio::sync::Mutex;
use zendiloos_sandbox_proto::control::{Key, KeyKind, Keys, Outcome, Reason, Service};
use zendiloos_sandbox_proto::log_name;

use crate::Relay;
use crate::connections::Began;
use crate::listener::Incoming;

/// The longest request head (request line and headers) a guest may send;
/// longer ones are answered 431. Claude Code's are about 2 KiB.
pub const MAX_HEAD: usize = 32 * 1024;
/// The most headers in a request.
const MAX_HEADERS: usize = 100;
/// How long a guest may take to send a request's head.
const HEAD_TIMEOUT: Duration = Duration::from_secs(30);
/// How long the provider may take to accept a connection and TLS.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(15);
/// The beta a subscription token needs.
const OAUTH_BETA: &str = "oauth-2025-04-20";

/// A provider the gateway has a route for.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
enum Provider {
    Anthropic,
    Openai,
}

impl Provider {
    /// The provider a path's first segment names, and the rest of it.
    fn route(path: &str) -> Option<(Self, &str)> {
        let rest = path.strip_prefix('/')?;
        let (first, rest) = match rest.find('/') {
            Some(slash) => (&rest[..slash], &rest[slash..]),
            None => (rest, ""),
        };
        match first {
            "anthropic" => Some((Self::Anthropic, rest)),
            "openai" => Some((Self::Openai, rest)),
            _ => None,
        }
    }

    /// Whether the provider's clients use `path` (what follows the route,
    /// without the query): version 1 of the API, and `/api/hello` (Claude
    /// Code's first request). Only what such paths are made of passes:
    /// segments of letters, digits, `.`, `_`, `~` and `-` between single
    /// slashes, none of them `.` or `..`, and no percent-escape at all, so
    /// that no server reads another path into it than the one checked here
    /// (a `..;` a Java server cuts at the semicolon, an escape decoded twice
    /// or as overlong UTF-8, a NUL).
    fn allows(self, path: &str) -> bool {
        let used = match self {
            Self::Anthropic => path.starts_with("/v1/") || path == "/api/hello",
            Self::Openai => path.starts_with("/v1/"),
        };
        let plain = path.bytes().all(|byte| byte.is_ascii_alphanumeric() || b"._~-/".contains(&byte));
        let segments = path
            .strip_prefix('/')
            .is_some_and(|rest| rest.split('/').all(|segment| !matches!(segment, "" | "." | "..")));
        used && plain && segments
    }

    fn key(self, keys: &Keys) -> Option<&Key> {
        match self {
            Self::Anthropic => keys.anthropic.as_ref(),
            Self::Openai => keys.openai.as_ref(),
        }
    }
}

/// Where a route goes: the provider's API, or a test's stand-in.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Upstream {
    https: bool,
    host: String,
    port: u16,
    /// A path the route's paths go below, without a trailing slash.
    base: String,
}

impl Upstream {
    /// `https://api.anthropic.com`, or `http://127.0.0.1:8080/base` for a
    /// test.
    pub fn parse(url: &str) -> Result<Self, String> {
        let uri: Uri = url.parse().map_err(|_| format!("not a URL: {url}"))?;
        let https = match uri.scheme_str() {
            Some("https") => true,
            Some("http") => false,
            _ => return Err(format!("not http or https: {url}")),
        };
        let host = uri.host().ok_or_else(|| format!("no host: {url}"))?;
        let host = host.trim_start_matches('[').trim_end_matches(']').to_owned();
        let port = uri.port_u16().unwrap_or(if https { 443 } else { 80 });
        if uri.query().is_some() {
            return Err(format!("a query: {url}"));
        }
        Ok(Self { https, host, port, base: uri.path().trim_end_matches('/').to_owned() })
    }

    /// The `Host` header's value.
    fn authority(&self) -> String {
        let host = if self.host.contains(':') { format!("[{}]", self.host) } else { self.host.clone() };
        if self.port == if self.https { 443 } else { 80 } { host } else { format!("{host}:{}", self.port) }
    }

    /// The request's target at the provider, in origin form.
    fn target(&self, rest: &str, query: Option<&str>) -> Option<Uri> {
        let mut target = format!("{}{rest}", self.base);
        if target.is_empty() {
            target.push('/');
        }
        if let Some(query) = query {
            target.push('?');
            target.push_str(query);
        }
        target.parse().ok()
    }

    fn destination(&self) -> String {
        format!("{}:{}", self.host, self.port)
    }
}

/// The upstream of each route.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Upstreams {
    pub anthropic: Upstream,
    pub openai: Upstream,
}

impl Upstreams {
    /// The providers' APIs.
    pub fn providers() -> Self {
        let api =
            |host: &str| Upstream { https: true, host: host.to_owned(), port: 443, base: String::new() };
        Self { anthropic: api("api.anthropic.com"), openai: api("api.openai.com") }
    }

    fn of(&self, provider: Provider) -> &Upstream {
        match provider {
            Provider::Anthropic => &self.anthropic,
            Provider::Openai => &self.openai,
        }
    }
}

/// One guest connection: its CID, and a connection to each provider it
/// used, kept for its next request.
struct Link {
    cid: u32,
    senders: Mutex<HashMap<Provider, SendRequest<Counted<IncomingBody>>>>,
}

type Reply = BoxBody<Bytes, hyper::Error>;

pub(crate) async fn handle<S>(relay: Arc<Relay>, incoming: Incoming<S>)
where
    S: AsyncRead + AsyncWrite + Unpin + Send + 'static,
{
    let began = Began::now();
    let Incoming { stream, cid } = incoming;
    let Some(sandbox) = relay.registry.get(cid) else {
        relay.log.record(began.refused(None, cid, Service::Gateway, Outcome::Refused, Reason::UnknownPeer));
        return;
    };
    let Some(_permit) = relay.gateway_limit.take(cid) else {
        let id = Some(sandbox.id.as_str());
        relay.log.record(began.refused(id, cid, Service::Gateway, Outcome::Refused, Reason::TooMany));
        return;
    };
    drop(sandbox);
    let link = Arc::new(Link { cid, senders: Mutex::default() });
    let service =
        hyper::service::service_fn(move |request| forward(Arc::clone(&relay), Arc::clone(&link), request));
    let _ = hyper::server::conn::http1::Builder::new()
        .timer(TokioTimer::new())
        .header_read_timeout(HEAD_TIMEOUT)
        .max_buf_size(MAX_HEAD)
        .max_headers(MAX_HEADERS)
        .serve_connection(TokioIo::new(stream), service)
        .await;
}

async fn forward(
    relay: Arc<Relay>,
    link: Arc<Link>,
    request: Request<IncomingBody>,
) -> Result<Response<Reply>, Infallible> {
    let began = Began::now();
    let cid = link.cid;
    let name = Some(log_name(format!("{} {}", request.method(), request.uri().path()).as_bytes()));
    let refused = |sandbox: Option<&str>, outcome, reason, destination: Option<String>| {
        let mut entry = began.refused(sandbox, cid, Service::Gateway, outcome, reason);
        entry.name = name.clone();
        entry.destination = destination;
        entry
    };
    // Looked up first, so that the refusals below name the sandbox.
    let sandbox = relay.registry.get(cid);
    let id = sandbox.as_ref().map(|sandbox| sandbox.id.as_str());
    let route = Provider::route(request.uri().path());
    if !matches!(*request.method(), Method::GET | Method::POST | Method::HEAD) {
        relay.log.record(refused(id, Outcome::Refused, Reason::NoRoute, None));
        let provider = route.map(|(provider, _)| provider);
        return Ok(error(StatusCode::FORBIDDEN, provider, "the gateway passes GET, POST and HEAD only"));
    }
    let Some((provider, rest)) = route else {
        relay.log.record(refused(id, Outcome::Refused, Reason::NoRoute, None));
        return Ok(error(
            StatusCode::NOT_FOUND,
            None,
            "no route for this path: the gateway serves /anthropic and /openai",
        ));
    };
    if !provider.allows(rest) {
        relay.log.record(refused(id, Outcome::Refused, Reason::NoRoute, None));
        return Ok(error(StatusCode::FORBIDDEN, Some(provider), "not a path of the provider's API"));
    }
    let Some(sandbox) = sandbox.as_deref() else {
        relay.log.record(refused(None, Outcome::Refused, Reason::UnknownPeer, None));
        return Ok(error(StatusCode::FORBIDDEN, Some(provider), "this sandbox is not running"));
    };
    let upstream = relay.upstreams.of(provider);
    let destination = Some(upstream.destination());
    let Some(target) = upstream.target(rest, request.uri().query()) else {
        relay.log.record(refused(id, Outcome::Refused, Reason::BadRequest, destination));
        return Ok(error(StatusCode::BAD_REQUEST, Some(provider), "not a path the gateway can pass on"));
    };
    let (parts, body) = request.into_parts();
    let Some(headers) = upstream_headers(&parts.headers, provider, provider.key(&sandbox.keys), upstream)
    else {
        relay.log.record(refused(id, Outcome::Failed, Reason::BadRequest, destination));
        return Ok(error(
            StatusCode::INTERNAL_SERVER_ERROR,
            Some(provider),
            "the sandbox's key cannot be sent",
        ));
    };
    let up = Arc::new(AtomicU64::new(0));
    let mut outgoing = Request::new(Counted { inner: body, count: Arc::clone(&up) });
    *outgoing.method_mut() = parts.method;
    *outgoing.uri_mut() = target;
    *outgoing.version_mut() = Version::HTTP_11;
    *outgoing.headers_mut() = headers;
    match send(&relay, &link, provider, outgoing).await {
        Ok(response) => {
            let (parts, body) = response.into_parts();
            let mut entry = began.entry(id, cid, Service::Gateway);
            entry.destination = destination;
            entry.name = name;
            entry.status = Some(parts.status.as_u16());
            let body = Logged {
                inner: Counted { inner: body, count: Arc::default() },
                up,
                began,
                entry: Some(entry),
                relay: Arc::clone(&relay),
            };
            let mut reply = Response::new(body.boxed());
            *reply.status_mut() = parts.status;
            *reply.headers_mut() = end_to_end(&parts.headers);
            Ok(reply)
        }
        Err(reason) => {
            relay.log.record(refused(id, Outcome::Failed, reason, destination));
            let message = format!("cannot reach {}", upstream.host);
            Ok(error(StatusCode::BAD_GATEWAY, Some(provider), &message))
        }
    }
}

/// Sends `request` over the link's connection to the provider, made anew
/// if there is none or it closed; a request the closed connection never
/// took is sent once more over a new one.
async fn send(
    relay: &Relay,
    link: &Link,
    provider: Provider,
    request: Request<Counted<IncomingBody>>,
) -> Result<Response<IncomingBody>, Reason> {
    let upstream = relay.upstreams.of(provider);
    let mut senders = link.senders.lock().await;
    let kept = match senders.remove(&provider) {
        Some(mut sender) => sender.ready().await.is_ok().then_some(sender),
        None => None,
    };
    let mut sender = match kept {
        Some(sender) => sender,
        None => connect(relay, upstream).await?,
    };
    let response = match sender.try_send_request(request).await {
        Ok(response) => response,
        Err(mut failed) => {
            let request = failed.take_message().ok_or(Reason::Unreachable)?;
            sender = connect(relay, upstream).await?;
            sender.send_request(request).await.map_err(|_| Reason::Unreachable)?
        }
    };
    senders.insert(provider, sender);
    Ok(response)
}

trait Io: AsyncRead + AsyncWrite + Unpin + Send {}
impl<T: AsyncRead + AsyncWrite + Unpin + Send> Io for T {}

async fn connect(relay: &Relay, upstream: &Upstream) -> Result<SendRequest<Counted<IncomingBody>>, Reason> {
    let opened = async {
        let tcp = TcpStream::connect((upstream.host.as_str(), upstream.port))
            .await
            .map_err(|_| Reason::Unreachable)?;
        let _ = tcp.set_nodelay(true);
        let io: Box<dyn Io> = if upstream.https {
            let name = ServerName::try_from(upstream.host.clone()).map_err(|_| Reason::Unreachable)?;
            let connector = tokio_rustls::TlsConnector::from(Arc::clone(&relay.tls));
            Box::new(connector.connect(name, tcp).await.map_err(|_| Reason::Unreachable)?)
        } else {
            Box::new(tcp)
        };
        Ok(io)
    };
    let io = tokio::time::timeout(CONNECT_TIMEOUT, opened).await.map_err(|_| Reason::Timeout)??;
    let (sender, connection) =
        hyper::client::conn::http1::handshake(TokioIo::new(io)).await.map_err(|_| Reason::Unreachable)?;
    tokio::spawn(async move {
        let _ = connection.await;
    });
    Ok(sender)
}

/// Headers that concern one connection only, never passed on; `Host` is
/// the provider's, `Expect` is answered by each side itself.
const HOP_BY_HOP: [&str; 11] = [
    "connection",
    "keep-alive",
    "proxy-connection",
    "proxy-authenticate",
    "proxy-authorization",
    "te",
    "trailer",
    "transfer-encoding",
    "upgrade",
    "host",
    "expect",
];

/// The headers without those of one connection, and those the
/// `Connection` header names.
fn end_to_end(headers: &HeaderMap) -> HeaderMap {
    let listed: Vec<String> = headers
        .get_all(header::CONNECTION)
        .iter()
        .filter_map(|value| value.to_str().ok())
        .flat_map(|value| value.split(','))
        .map(|name| name.trim().to_ascii_lowercase())
        .collect();
    let mut kept = HeaderMap::with_capacity(headers.len());
    for (name, value) in headers {
        if !HOP_BY_HOP.contains(&name.as_str()) && !listed.iter().any(|listed| listed == name.as_str()) {
            kept.append(name.clone(), value.clone());
        }
    }
    kept
}

/// The headers for the provider: the guest's end-to-end headers, the
/// provider's `Host`, and the sandbox's key in place of whatever credential
/// the guest sent. `None` only if the key cannot be a header value, which
/// a checked key always can.
fn upstream_headers(
    guest: &HeaderMap,
    provider: Provider,
    key: Option<&Key>,
    upstream: &Upstream,
) -> Option<HeaderMap> {
    let mut headers = end_to_end(guest);
    headers.insert(header::HOST, HeaderValue::from_str(&upstream.authority()).ok()?);
    let Some(key) = key else { return Some(headers) };
    let x_api_key = HeaderName::from_static("x-api-key");
    headers.remove(header::AUTHORIZATION);
    headers.remove(&x_api_key);
    let secret = key.secret.expose();
    let (name, mut value) = match (provider, key.kind) {
        (Provider::Anthropic, KeyKind::ApiKey) => (x_api_key, HeaderValue::from_str(secret).ok()?),
        (_, _) => (header::AUTHORIZATION, HeaderValue::from_str(&format!("Bearer {secret}")).ok()?),
    };
    value.set_sensitive(true);
    headers.insert(name, value);
    match (provider, key.kind) {
        (Provider::Anthropic, KeyKind::Token) => with_oauth_beta(&mut headers, true),
        (Provider::Anthropic, KeyKind::ApiKey) => with_oauth_beta(&mut headers, false),
        (Provider::Openai, _) => {}
    }
    Some(headers)
}

/// A subscription token works only with the beta `oauth-2025-04-20`, which
/// Claude Code sends with its own token: added where it is missing (an
/// agent holding an API key's placeholder). An API key goes without it: an
/// agent that still holds a token's placeholder (its key changed while it
/// ran) sends it, and the API would take the request for a token's.
fn with_oauth_beta(headers: &mut HeaderMap, wanted: bool) {
    let beta = HeaderName::from_static("anthropic-beta");
    let betas: Vec<String> = headers
        .get_all(&beta)
        .iter()
        .filter_map(|value| value.to_str().ok())
        .flat_map(|value| value.split(','))
        .map(|name| name.trim().to_owned())
        .filter(|name| !name.is_empty())
        .collect();
    if betas.iter().any(|name| name == OAUTH_BETA) == wanted {
        return;
    }
    let kept: Vec<String> = if wanted {
        betas.into_iter().chain([OAUTH_BETA.to_owned()]).collect()
    } else {
        betas.into_iter().filter(|name| name != OAUTH_BETA).collect()
    };
    if kept.is_empty() {
        headers.remove(&beta);
    } else if let Ok(value) = HeaderValue::from_str(&kept.join(",")) {
        headers.insert(beta, value);
    }
}

/// An answer of the gateway's own, in the provider's shape so the agent
/// shows its message.
fn error(status: StatusCode, provider: Option<Provider>, message: &str) -> Response<Reply> {
    let message = format!("zendiloOS gateway: {message}");
    let body = match provider {
        Some(Provider::Anthropic) => {
            serde_json::json!({"type": "error", "error": {"type": "api_error", "message": message}})
        }
        Some(Provider::Openai) => {
            serde_json::json!({"error": {"message": message, "type": "server_error", "param": null, "code": null}})
        }
        None => serde_json::json!({"error": message}),
    };
    let body =
        http_body_util::Full::new(Bytes::from(body.to_string())).map_err(|never| match never {}).boxed();
    let mut response = Response::new(body);
    *response.status_mut() = status;
    response.headers_mut().insert(header::CONTENT_TYPE, HeaderValue::from_static("application/json"));
    response
}

/// A body that counts the bytes it passes.
struct Counted<B> {
    inner: B,
    count: Arc<AtomicU64>,
}

impl<B: Body<Data = Bytes> + Unpin> Body for Counted<B> {
    type Data = Bytes;
    type Error = B::Error;

    fn poll_frame(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
    ) -> Poll<Option<Result<Frame<Bytes>, B::Error>>> {
        let polled = Pin::new(&mut self.inner).poll_frame(cx);
        if let Poll::Ready(Some(Ok(frame))) = &polled
            && let Some(data) = frame.data_ref()
        {
            self.count.fetch_add(data.len() as u64, Ordering::Relaxed);
        }
        polled
    }

    fn is_end_stream(&self) -> bool {
        self.inner.is_end_stream()
    }

    fn size_hint(&self) -> SizeHint {
        self.inner.size_hint()
    }
}

/// The provider's answer on its way to the guest; its log entry is made
/// when it is done or given up, with the bytes that went each way.
struct Logged {
    inner: Counted<IncomingBody>,
    up: Arc<AtomicU64>,
    began: Began,
    entry: Option<zendiloos_sandbox_proto::control::Connection>,
    relay: Arc<Relay>,
}

impl Body for Logged {
    type Data = Bytes;
    type Error = hyper::Error;

    fn poll_frame(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
    ) -> Poll<Option<Result<Frame<Bytes>, hyper::Error>>> {
        Pin::new(&mut self.inner).poll_frame(cx)
    }

    fn is_end_stream(&self) -> bool {
        self.inner.is_end_stream()
    }

    fn size_hint(&self) -> SizeHint {
        self.inner.size_hint()
    }
}

impl Drop for Logged {
    fn drop(&mut self) {
        if let Some(mut entry) = self.entry.take() {
            entry.duration_ms = self.began.elapsed_ms();
            entry.up = self.up.load(Ordering::Relaxed);
            entry.down = self.inner.count.load(Ordering::Relaxed);
            self.relay.log.record(entry);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use zendiloos_sandbox_proto::control::Secret;

    fn key(kind: KeyKind) -> Key {
        Key { kind, secret: Secret::new("REAL-KEY".to_owned()).unwrap() }
    }

    fn guest(pairs: &[(&str, &str)]) -> HeaderMap {
        let mut headers = HeaderMap::new();
        for (name, value) in pairs {
            headers.append(
                HeaderName::from_bytes(name.as_bytes()).unwrap(),
                HeaderValue::from_str(value).unwrap(),
            );
        }
        headers
    }

    fn anthropic() -> Upstream {
        Upstreams::providers().anthropic
    }

    #[test]
    fn routes_name_their_provider() {
        assert_eq!(Provider::route("/anthropic/v1/messages"), Some((Provider::Anthropic, "/v1/messages")));
        assert_eq!(Provider::route("/anthropic"), Some((Provider::Anthropic, "")));
        assert_eq!(Provider::route("/openai/v1/responses"), Some((Provider::Openai, "/v1/responses")));
        for path in ["/anthropicx/v1", "/", "", "anthropic/v1", "/github/x", "/Anthropic/v1"] {
            assert_eq!(Provider::route(path), None, "{path}");
        }
    }

    #[test]
    fn only_the_paths_the_agents_use_pass() {
        for path in ["/v1/messages", "/v1/messages/count_tokens", "/v1/models", "/api/hello"] {
            assert!(Provider::Anthropic.allows(path), "{path}");
        }
        assert!(Provider::Openai.allows("/v1/responses"));
        for path in [
            "",
            "/",
            "/v1",
            "/v2/messages",
            "/api/hello/x",
            "/api/oauth/token",
            "/admin",
            "/v1/../admin",
            "/v1/./messages",
            "/v1/%2e%2e/admin",
            "/v1/%2E%2E/admin",
            "/v1/..%2fadmin",
            "/v1/..%5cadmin",
            "/v1/..\\admin",
            // A Java server cuts a segment at its semicolon.
            "/v1/..;/admin",
            "/v1/.;/x",
            // Escapes decoded twice, or overlong UTF-8 for a dot, or a NUL.
            "/v1/%252e%252e/admin",
            "/v1/%c0%ae%c0%ae/admin",
            "/v1/x/..%00/y",
            "/v1/messages%3fbeta=true",
            // Empty segments, and what no path of theirs has.
            "/v1//messages",
            "/v1/messages/",
            "//v1/messages",
            "/v1/a:b",
            "/v1/a@b",
            "/v1/a+b",
            "/v1/a,b",
            "/v1/\u{e4}",
            "/v1/a b",
        ] {
            assert!(!Provider::Anthropic.allows(path), "{path}");
            assert!(!Provider::Openai.allows(path), "{path}");
        }
        assert!(!Provider::Openai.allows("/api/hello"));
    }

    /// The requests Claude Code and Codex send, as hyper hands them over:
    /// the query is not the path's.
    #[test]
    fn what_claude_code_and_codex_send_passes() {
        for target in [
            "/anthropic/v1/messages?beta=true",
            "/anthropic/v1/messages/count_tokens?beta=true",
            "/anthropic/v1/models?limit=1000",
            "/anthropic/api/hello",
            "/openai/v1/responses",
            "/openai/v1/models",
            "/openai/v1/models/gpt-5.1-codex",
        ] {
            let uri: Uri = target.parse().unwrap();
            let (provider, rest) = Provider::route(uri.path()).unwrap();
            assert!(provider.allows(rest), "{target}");
        }
    }

    #[test]
    fn upstreams_and_their_targets() {
        let api = anthropic();
        assert_eq!(api.authority(), "api.anthropic.com");
        assert_eq!(api.destination(), "api.anthropic.com:443");
        assert_eq!(api.target("/v1/messages", Some("beta=true")).unwrap(), "/v1/messages?beta=true");
        assert_eq!(api.target("", None).unwrap(), "/");
        let test = Upstream::parse("http://127.0.0.1:8080/fake/").unwrap();
        assert_eq!(test.authority(), "127.0.0.1:8080");
        assert_eq!(test.target("/v1/x", None).unwrap(), "/fake/v1/x");
        let six = Upstream::parse("https://[::1]:8443").unwrap();
        assert_eq!(six.authority(), "[::1]:8443");
        assert_eq!(Upstream::parse("https://api.openai.com").unwrap(), Upstreams::providers().openai);
        assert_eq!(Upstream::parse("http://example.com").unwrap().authority(), "example.com");
        for bad in ["ftp://x", "/relative", "http://x/?q=1", "not a url"] {
            assert!(Upstream::parse(bad).is_err(), "{bad}");
        }
        assert_eq!(api.target("/a b", None), None);
    }

    #[test]
    fn an_api_key_replaces_the_placeholder() {
        let sent = guest(&[
            ("x-api-key", "placeholder"),
            ("anthropic-version", "2023-06-01"),
            ("host", "127.0.0.1:3129"),
            ("connection", "keep-alive, x-private"),
            ("x-private", "1"),
            ("transfer-encoding", "chunked"),
            ("content-type", "application/json"),
        ]);
        let headers =
            upstream_headers(&sent, Provider::Anthropic, Some(&key(KeyKind::ApiKey)), &anthropic()).unwrap();
        assert_eq!(headers["x-api-key"], "REAL-KEY");
        assert!(headers["x-api-key"].is_sensitive());
        assert_eq!(headers.get_all("x-api-key").iter().count(), 1);
        assert!(headers.get("authorization").is_none());
        assert_eq!(headers["host"], "api.anthropic.com");
        assert_eq!(headers["anthropic-version"], "2023-06-01");
        assert_eq!(headers["content-type"], "application/json");
        for gone in ["connection", "x-private", "transfer-encoding"] {
            assert!(headers.get(gone).is_none(), "{gone}");
        }
        assert!(!format!("{headers:?}").contains("REAL-KEY"));
    }

    #[test]
    fn a_token_goes_as_bearer_with_its_beta() {
        let sent = guest(&[
            ("authorization", "Bearer placeholder"),
            ("anthropic-beta", "claude-code-20250219,oauth-2025-04-20"),
        ]);
        let headers =
            upstream_headers(&sent, Provider::Anthropic, Some(&key(KeyKind::Token)), &anthropic()).unwrap();
        assert_eq!(headers["authorization"], "Bearer REAL-KEY");
        assert_eq!(headers["anthropic-beta"], "claude-code-20250219,oauth-2025-04-20");
        // A placeholder of the other kind: the beta is added.
        let sent = guest(&[("x-api-key", "placeholder"), ("anthropic-beta", "claude-code-20250219")]);
        let headers =
            upstream_headers(&sent, Provider::Anthropic, Some(&key(KeyKind::Token)), &anthropic()).unwrap();
        assert!(headers.get("x-api-key").is_none());
        assert_eq!(headers["anthropic-beta"], "claude-code-20250219,oauth-2025-04-20");
        let headers = upstream_headers(
            &HeaderMap::new(),
            Provider::Anthropic,
            Some(&key(KeyKind::Token)),
            &anthropic(),
        )
        .unwrap();
        assert_eq!(headers["anthropic-beta"], "oauth-2025-04-20");
    }

    /// A token's placeholder (the sandbox started with a token, then was
    /// given an API key): the key goes as `x-api-key`, without the beta.
    #[test]
    fn an_api_key_goes_without_the_tokens_beta() {
        let sent = guest(&[
            ("authorization", "Bearer placeholder"),
            ("anthropic-beta", "claude-code-20250219, oauth-2025-04-20"),
        ]);
        let headers =
            upstream_headers(&sent, Provider::Anthropic, Some(&key(KeyKind::ApiKey)), &anthropic()).unwrap();
        assert_eq!(headers["x-api-key"], "REAL-KEY");
        assert!(headers.get("authorization").is_none());
        assert_eq!(headers["anthropic-beta"], "claude-code-20250219");
        let sent = guest(&[("authorization", "Bearer placeholder"), ("anthropic-beta", "oauth-2025-04-20")]);
        let headers =
            upstream_headers(&sent, Provider::Anthropic, Some(&key(KeyKind::ApiKey)), &anthropic()).unwrap();
        assert!(headers.get("anthropic-beta").is_none());
        // Without a key of the sandbox's, what the guest sent stays as it is.
        let headers = upstream_headers(&sent, Provider::Anthropic, None, &anthropic()).unwrap();
        assert_eq!(headers["anthropic-beta"], "oauth-2025-04-20");
        assert_eq!(headers["authorization"], "Bearer placeholder");
    }

    #[test]
    fn openai_takes_a_bearer_key() {
        let sent = guest(&[("authorization", "Bearer placeholder"), ("x-api-key", "stray")]);
        let openai = Upstreams::providers().openai;
        let headers =
            upstream_headers(&sent, Provider::Openai, Some(&key(KeyKind::ApiKey)), &openai).unwrap();
        assert_eq!(headers["authorization"], "Bearer REAL-KEY");
        assert!(headers["authorization"].is_sensitive());
        assert!(headers.get("x-api-key").is_none());
        assert_eq!(headers["host"], "api.openai.com");
    }

    #[test]
    fn without_a_key_the_guests_own_credentials_pass() {
        let sent = guest(&[("authorization", "Bearer own-login")]);
        let headers = upstream_headers(&sent, Provider::Anthropic, None, &anthropic()).unwrap();
        assert_eq!(headers["authorization"], "Bearer own-login");
    }

    #[test]
    fn answers_of_its_own_in_the_providers_shape() {
        let anthropic = error(StatusCode::BAD_GATEWAY, Some(Provider::Anthropic), "cannot reach x");
        assert_eq!(anthropic.status(), StatusCode::BAD_GATEWAY);
        assert_eq!(anthropic.headers()["content-type"], "application/json");
        let openai = error(StatusCode::FORBIDDEN, Some(Provider::Openai), "no");
        assert_eq!(openai.status(), StatusCode::FORBIDDEN);
        let none = error(StatusCode::NOT_FOUND, None, "no route");
        assert_eq!(none.status(), StatusCode::NOT_FOUND);
    }
}
