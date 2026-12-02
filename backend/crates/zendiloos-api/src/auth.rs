//! Session cookies, the session's second secret, CSRF protection and the
//! extractors that authenticate a request.
//!
//! A handler is protected by taking [`Auth`] (or [`AuthAllowPending`], or
//! [`LinkAuth`] for what the browser loads by its address) as its first
//! argument. A test checks that every route not explicitly public answers
//! 401 without a session.
//!
//! The cookie alone is no credential: browsers send it to every port of the
//! host name, so a service on another port of the NAS (an app's web
//! interface) gets it too. Every request also shows the session's CSRF
//! token, which only the page that signed in knows (it keeps it per origin,
//! scheme, host and port): in the `X-CSRF-Token` header, or on a WebSocket
//! upgrade, which takes no headers from a browser, as the protocol
//! `zendiloos.csrf.<token>`. Addresses the browser loads itself carry the
//! session's link token instead, which only reads take.

use axum::extract::FromRequestParts;
use axum::http::request::Parts;
use axum::http::{HeaderMap, Method, header};
use axum_extra::extract::CookieJar;
use axum_extra::extract::cookie::{Cookie, SameSite};
use serde::Deserialize;
use utoipa::IntoParams;
use zendiloos_identity::application::{AuthContext, Credentials, SessionProof, SignedIn};
use zendiloos_identity::domain::Permission;
use zendiloos_kernel::Secret;

use crate::error::ApiError;
use crate::state::ApiState;

/// Header carrying the session's CSRF token, with every request of a
/// session.
pub const CSRF_HEADER: &str = "x-csrf-token";

/// The WebSocket protocol that carries the CSRF token on an upgrade, before
/// the token: `zendiloos.csrf.<token>`. The server answers with another
/// protocol the page names along with it: [`SOCKET_PROTOCOL`], or `binary`
/// for the VM console.
pub const CSRF_PROTOCOL_PREFIX: &str = "zendiloos.csrf.";

/// The protocol the live and terminal sockets answer with.
pub const SOCKET_PROTOCOL: &str = "zendiloos";

/// With `Secure`, the `__Host-` prefix makes browsers refuse the cookie
/// unless it is host-only, `Secure` and for path `/`.
fn cookie_name(secure: bool) -> &'static str {
    if secure { "__Host-zendiloos_session" } else { "zendiloos_session" }
}

/// The cookie that carries a new session's token. It has no `Max-Age`, so
/// it ends with the browser session; idle timeout and lifetime are enforced
/// on the server.
pub(crate) fn session_cookie(signed_in: &SignedIn, secure: bool) -> Cookie<'static> {
    Cookie::build((cookie_name(secure), signed_in.token.expose().to_owned()))
        .http_only(true)
        .secure(secure)
        .same_site(SameSite::Strict)
        .path("/")
        .build()
}

/// Tells the browser to drop the session cookie.
pub(crate) fn removal_cookie(secure: bool) -> Cookie<'static> {
    let mut cookie =
        Cookie::build((cookie_name(secure), "")).http_only(true).secure(secure).path("/").build();
    cookie.make_removal();
    cookie
}

/// Rejects requests a browser sent on behalf of another site. Needed even
/// before login: otherwise a foreign page could sign the victim into an
/// account the attacker controls.
pub(crate) fn check_same_origin(headers: &HeaderMap) -> Result<(), ApiError> {
    let header = |name| headers.get(name).and_then(|value| value.to_str().ok());
    if let Some(site) = header("sec-fetch-site")
        && !matches!(site, "same-origin" | "none")
    {
        return Err(ApiError::CsrfRejected);
    }
    if let Some(origin) = header(header::ORIGIN.as_str()) {
        let origin_host = origin.split_once("://").map(|(_, host)| host);
        if origin_host.is_none() || origin_host != header(header::HOST.as_str()) {
            return Err(ApiError::CsrfRejected);
        }
    }
    Ok(())
}

/// The session token from the request's cookie, if any.
fn session_token(headers: &HeaderMap, secure: bool) -> Option<Secret> {
    CookieJar::from_headers(headers).get(cookie_name(secure)).map(|cookie| Secret::new(cookie.value()))
}

fn is_websocket_upgrade(headers: &HeaderMap) -> bool {
    headers.get(header::UPGRADE).is_some_and(|value| value.as_bytes().eq_ignore_ascii_case(b"websocket"))
}

/// The CSRF token the request carries: the header, or on a WebSocket
/// upgrade the protocol named after it.
fn csrf_token(headers: &HeaderMap) -> Option<Secret> {
    if let Some(sent) = headers.get(CSRF_HEADER) {
        return sent.to_str().ok().map(Secret::new);
    }
    if !is_websocket_upgrade(headers) {
        return None;
    }
    headers
        .get_all(header::SEC_WEBSOCKET_PROTOCOL)
        .iter()
        .filter_map(|value| value.to_str().ok())
        .flat_map(|value| value.split(','))
        .find_map(|protocol| protocol.trim().strip_prefix(CSRF_PROTOCOL_PREFIX))
        .map(Secret::new)
}

/// The query parameter of the routes [`LinkAuth`] guards, for the OpenAPI
/// document.
#[derive(Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
pub struct LinkToken {
    /// The session's link token, as the sign-in gave it, in an address the
    /// browser loads by itself; otherwise the `X-CSRF-Token` header.
    #[param(format = Password)]
    pub link_token: Option<String>,
}

/// What the request shows of its session: the cookie and the CSRF token.
pub(crate) fn credentials(headers: &HeaderMap, secure: bool) -> Option<Credentials> {
    let token = session_token(headers, secure)?;
    Some(Credentials { token, proof: SessionProof::CsrfToken(csrf_token(headers)?) })
}

/// The cookie and the link token in the address, for a read.
fn link_credentials(parts: &Parts, secure: bool) -> Option<Credentials> {
    if !matches!(parts.method, Method::GET | Method::HEAD) {
        return None;
    }
    let token = session_token(&parts.headers, secure)?;
    let axum::extract::Query(query) = axum::extract::Query::<LinkToken>::try_from_uri(&parts.uri).ok()?;
    Some(Credentials { token, proof: SessionProof::LinkToken(Secret::new(query.link_token?)) })
}

/// Set by the web interface on reads nobody asked for just now.
const BACKGROUND_HEADER: &str = "x-zendiloos-background";

async fn authenticate(
    parts: &Parts,
    state: &ApiState,
    allow_pending: bool,
    link: bool,
) -> Result<AuthContext, ApiError> {
    let secure = state.secure_cookies;
    let credentials = credentials(&parts.headers, secure)
        .or_else(|| if link { link_credentials(parts, secure) } else { None })
        .ok_or(ApiError::Unauthenticated)?;
    // A read the page made on its own (polling, nobody at it for a while)
    // does not count as activity: an open window alone keeps no session.
    let background = parts.method.is_safe() && parts.headers.contains_key(BACKGROUND_HEADER);
    let auth = if background {
        state.identity.authenticate.verify(&credentials).await?
    } else {
        state.identity.authenticate.execute(&credentials).await?
    };

    if !parts.method.is_safe() {
        check_same_origin(&parts.headers)?;
    }
    if auth.account.password_change_required && !allow_pending {
        return Err(ApiError::PasswordChangeRequired);
    }
    Ok(auth)
}

/// The signed-in caller. Rejects the request unless it carries a valid
/// session and its CSRF token, and the account has no pending password
/// change.
pub struct Auth(pub AuthContext);

impl Auth {
    pub fn require(&self, permission: Permission) -> Result<(), ApiError> {
        if self.0.can(permission) { Ok(()) } else { Err(ApiError::Forbidden) }
    }
}

impl FromRequestParts<ApiState> for Auth {
    type Rejection = ApiError;

    async fn from_request_parts(parts: &mut Parts, state: &ApiState) -> Result<Self, Self::Rejection> {
        authenticate(parts, state, false, false).await.map(Self)
    }
}

/// Like [`Auth`], for routes that read what the browser loads by its
/// address (a download, a preview, an icon) and so cannot send the CSRF
/// token: the session's link token in the `link_token` query parameter
/// does instead. Only for `GET` routes that change nothing.
pub struct LinkAuth(pub Auth);

impl FromRequestParts<ApiState> for LinkAuth {
    type Rejection = ApiError;

    async fn from_request_parts(parts: &mut Parts, state: &ApiState) -> Result<Self, Self::Rejection> {
        authenticate(parts, state, false, true).await.map(|auth| Self(Auth(auth)))
    }
}

/// Like [`Auth`], but also lets accounts with a pending password change
/// through. Only for what they need to change it: the session itself, the
/// password change, and logout.
pub struct AuthAllowPending(pub AuthContext);

impl FromRequestParts<ApiState> for AuthAllowPending {
    type Rejection = ApiError;

    async fn from_request_parts(parts: &mut Parts, state: &ApiState) -> Result<Self, Self::Rejection> {
        authenticate(parts, state, true, false).await.map(Self)
    }
}

/// Requests that sign someone in must come from our own pages.
pub struct SameOrigin;

impl<S: Send + Sync> FromRequestParts<S> for SameOrigin {
    type Rejection = ApiError;

    async fn from_request_parts(parts: &mut Parts, _state: &S) -> Result<Self, Self::Rejection> {
        check_same_origin(&parts.headers).map(|()| Self)
    }
}

#[cfg(test)]
mod tests {
    use axum::http::HeaderValue;

    use super::*;

    fn headers(pairs: &[(&'static str, &'static str)]) -> HeaderMap {
        pairs.iter().map(|(k, v)| (header::HeaderName::from_static(k), HeaderValue::from_static(v))).collect()
    }

    #[test]
    fn same_origin_requests_pass() {
        assert!(check_same_origin(&headers(&[])).is_ok(), "non-browser clients send neither header");
        assert!(
            check_same_origin(&headers(&[("host", "nas.local"), ("origin", "https://nas.local")])).is_ok()
        );
        assert!(check_same_origin(&headers(&[("sec-fetch-site", "same-origin")])).is_ok());
    }

    #[test]
    fn the_csrf_token_comes_as_a_header_or_on_an_upgrade_as_a_protocol() {
        let token = |pairs: &[(&'static str, &'static str)]| {
            csrf_token(&headers(pairs)).map(|token| token.expose().to_owned())
        };
        assert_eq!(token(&[("x-csrf-token", "a")]), Some("a".into()));
        let upgrade = [("upgrade", "websocket"), ("sec-websocket-protocol", "binary, zendiloos.csrf.b")];
        assert_eq!(token(&upgrade), Some("b".into()));
        assert_eq!(token(&[("sec-websocket-protocol", "zendiloos.csrf.b")]), None, "only on an upgrade");
        assert_eq!(token(&[("upgrade", "websocket"), ("sec-websocket-protocol", "binary")]), None);
        assert_eq!(token(&[]), None);
    }

    #[test]
    fn cross_site_requests_are_rejected() {
        for headers in [
            headers(&[("host", "nas.local"), ("origin", "https://evil.example")]),
            headers(&[("host", "nas.local"), ("origin", "null")]),
            headers(&[("host", "nas.local:8443"), ("origin", "https://nas.local")]),
            headers(&[("sec-fetch-site", "cross-site")]),
            headers(&[("sec-fetch-site", "same-site")]),
        ] {
            assert!(matches!(check_same_origin(&headers), Err(ApiError::CsrfRejected)), "{headers:?}");
        }
    }
}
