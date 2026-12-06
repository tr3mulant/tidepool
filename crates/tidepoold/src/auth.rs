//! Setup-token access: `GET /login?token=…` sets a session cookie derived from the
//! token (HMAC), so rotating the token invalidates every cookie.

use std::collections::HashMap;
use std::fmt::Write;
use std::sync::Arc;

use axum::extract::{Query, Request, State};
use axum::http::{HeaderMap, StatusCode, header};
use axum::middleware::Next;
use axum::response::{Html, IntoResponse, Response};
use hmac::{Hmac, Mac};
use sha2::Sha256;

const COOKIE: &str = "tidepool";

/// The page's theme: the form uses the same tokens, defined in one place.
const THEME: &str = include_str!("../../../web/src/theme.css");

#[derive(Clone)]
pub struct Auth {
    token: Arc<str>,
    /// Expected cookie value: hex HMAC-SHA256 keyed by the token.
    session: Arc<str>,
}

impl Auth {
    pub fn new(token: &str) -> Self {
        let mut mac = Hmac::<Sha256>::new_from_slice(token.as_bytes()).unwrap();
        mac.update(b"tidepool session");
        let session = hex(&mac.finalize().into_bytes());
        Auth {
            token: token.into(),
            session: session.into(),
        }
    }
}

/// Lowercase hex of `bytes`.
pub fn hex(bytes: &[u8]) -> String {
    bytes.iter().fold(String::with_capacity(bytes.len() * 2), |mut s, b| {
        let _ = write!(s, "{b:02x}"); // writing to a String can't fail
        s
    })
}

/// Wraps the whole router: `/login` is open; everything else needs the cookie.
/// Without it, `/api…` gets 401 and page routes get the paste-token form.
pub async fn require(State(auth): State<Auth>, req: Request, next: Next) -> Response {
    let path = req.uri().path();
    if path == "/login" {
        return login(&auth, &req);
    }
    if has_session(&auth, req.headers()) {
        return next.run(req).await;
    }
    if path == "/api" || path.starts_with("/api/") {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    form("")
}

fn login(auth: &Auth, req: &Request) -> Response {
    let query: HashMap<String, String> = Query::try_from_uri(req.uri()).map(|Query(q)| q).unwrap_or_default();
    let Some(token) = query.get("token") else {
        return form("");
    };
    if !ct_eq(token.as_bytes(), auth.token.as_bytes()) {
        return form("That token doesn't match. Copy the login URL tidepoold printed at start.");
    }
    // Browsers drop `Secure` cookies over http://localhost in Safari (see #43), so
    // only mark it Secure when a TLS-terminating proxy (tailscale serve) says so.
    let https = req.headers().get("x-forwarded-proto").is_some_and(|v| v == "https");
    let cookie = format!(
        "{COOKIE}={}; Path=/; HttpOnly; SameSite=Strict{}",
        auth.session,
        if https { "; Secure" } else { "" }
    );
    (
        StatusCode::SEE_OTHER,
        [(header::LOCATION, "/".to_string()), (header::SET_COOKIE, cookie)],
    )
        .into_response()
}

fn has_session(auth: &Auth, headers: &HeaderMap) -> bool {
    headers
        .get_all(header::COOKIE)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .flat_map(|v| v.split(';'))
        .filter_map(|c| c.trim().strip_prefix(COOKIE)?.strip_prefix('='))
        .any(|v| ct_eq(v.as_bytes(), auth.session.as_bytes()))
}

/// Constant-time equality, so timing doesn't leak how much of a guess matched.
fn ct_eq(a: &[u8], b: &[u8]) -> bool {
    a.len() == b.len() && a.iter().zip(b).fold(0, |acc, (x, y)| acc | (x ^ y)) == 0
}

fn form(error: &str) -> Response {
    let error = if error.is_empty() {
        String::new()
    } else {
        format!(r#"<p class="error">{error}</p>"#)
    };
    let html = format!(
        r#"<!doctype html>
<html lang="en">
<head>
<meta charset="utf-8">
<meta name="viewport" content="width=device-width, initial-scale=1">
<title>tidepool: log in</title>
<style>
{THEME}
body {{ min-height: 100vh; display: grid; place-items: center; }}
form {{ display: grid; gap: 12px; padding: 24px; margin: 16px; background: var(--surface); border: 1px solid var(--border); border-radius: 8px; max-width: 420px; }}
p {{ margin: 0; color: var(--muted); }}
input {{ padding: 8px; border-radius: 4px; border: 1px solid var(--border); background: var(--bg); color: var(--text); }}
button {{ padding: 8px; color: var(--on-accent); background: var(--accent); border-color: var(--accent); }}
</style>
</head>
<body>
<form action="/login" method="get">
<label for="token">Setup token</label>
<p>Paste the token from the login URL tidepoold printed at start.</p>
{error}
<input id="token" name="token" type="password" autocomplete="off" required autofocus>
<button type="submit">Log in</button>
</form>
</body>
</html>
"#
    );
    (StatusCode::UNAUTHORIZED, Html(html)).into_response()
}
