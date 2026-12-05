mod common;

use std::io::{BufRead, BufReader};
use std::os::unix::fs::PermissionsExt;
use std::process::{Command, Stdio};

use axum::Router;
use axum::body::Body;
use axum::http::{Request, StatusCode, header};
use axum::response::Response;
use common::{Harness, authed, get, login, send};
use http_body_util::BodyExt;
use tower::ServiceExt;

/// Start the real binary, return the login URL it prints, then stop it.
fn printed_login_url(h: &Harness) -> String {
    let mut child = Command::new(env!("CARGO_BIN_EXE_tidepoold"))
        .arg("--config")
        .arg(&h.config)
        .arg("--data")
        .arg(&h.data)
        .args(["--listen", "127.0.0.1:0"])
        .env("PATH", h.path())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let line = BufReader::new(child.stdout.take().unwrap())
        .lines()
        .map(Result::unwrap)
        .find(|l| l.contains("/login?token="));
    child.kill().unwrap();
    child.wait().unwrap();
    line.expect("no login URL printed")
}

#[test]
fn login_url_is_printed_on_every_start_with_a_kept_token() {
    let h = Harness::new();
    let first = printed_login_url(&h);
    let token = std::fs::read_to_string(h.data.join("token")).unwrap();
    assert!(token.trim().len() >= 32, "{token:?}");
    assert!(
        first.contains(&format!("/login?token={}", token.trim())),
        "{first}"
    );
    let mode = std::fs::metadata(h.data.join("token"))
        .unwrap()
        .permissions()
        .mode();
    assert_eq!(mode & 0o777, 0o600);

    let second = printed_login_url(&h);
    assert!(
        second.contains(&format!("/login?token={}", token.trim())),
        "{second}"
    );
}

async fn login_response(router: &Router, uri: &str, proto: Option<&str>) -> Response {
    let mut req = Request::get(uri);
    if let Some(p) = proto {
        req = req.header("x-forwarded-proto", p);
    }
    router
        .clone()
        .oneshot(req.body(Body::empty()).unwrap())
        .await
        .unwrap()
}

#[tokio::test]
async fn login_sets_an_httponly_strict_cookie_and_redirects_to_the_page() {
    let h = Harness::new();
    let d = h.start();
    let res = login_response(&d.router(), &format!("/login?token={}", d.token), None).await;
    assert_eq!(res.status(), StatusCode::SEE_OTHER);
    assert_eq!(res.headers()[header::LOCATION], "/");
    let cookie = res.headers()[header::SET_COOKIE].to_str().unwrap();
    assert!(cookie.contains("HttpOnly"), "{cookie}");
    assert!(cookie.contains("SameSite=Strict"), "{cookie}");
    assert!(
        !cookie.contains("Secure"),
        "Safari drops Secure over http: {cookie}"
    );
    assert!(
        !cookie.contains(&d.token),
        "cookie must not carry the token: {cookie}"
    );

    let pair = cookie.split(';').next().unwrap();
    let req = Request::get("/")
        .header(header::COOKIE, pair)
        .body(Body::empty())
        .unwrap();
    let (status, body) = send(&d.router(), req).await;
    assert_eq!(status, StatusCode::OK);
    assert!(body.contains("<html"), "{body}");
}

#[tokio::test]
async fn cookie_is_secure_only_behind_an_https_proxy() {
    let h = Harness::new();
    let d = h.start();
    let uri = format!("/login?token={}", d.token);
    let res = login_response(&d.router(), &uri, Some("https")).await;
    assert!(
        res.headers()[header::SET_COOKIE]
            .to_str()
            .unwrap()
            .contains("; Secure")
    );
    let res = login_response(&d.router(), &uri, Some("http")).await;
    assert!(
        !res.headers()[header::SET_COOKIE]
            .to_str()
            .unwrap()
            .contains("Secure")
    );
}

#[tokio::test]
async fn api_without_a_valid_cookie_is_401() {
    let h = Harness::new();
    let d = h.start();
    let post = Request::post("/api/tasks")
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(r#"{"repo":"acme/widgets","message":"hi"}"#))
        .unwrap();
    assert_eq!(send(&d.router(), post).await.0, StatusCode::UNAUTHORIZED);
    for uri in ["/api", "/api/tasks", "/api/tasks/stream"] {
        assert_eq!(
            get(&d.router(), uri).await.0,
            StatusCode::UNAUTHORIZED,
            "{uri}"
        );
        let req = Request::get(uri)
            .header(header::COOKIE, "tidepool=forged")
            .body(Body::empty())
            .unwrap();
        assert_eq!(
            send(&d.router(), req).await.0,
            StatusCode::UNAUTHORIZED,
            "{uri}"
        );
    }
    assert_ne!(
        get(&authed(&d).await, "/api/tasks").await.0,
        StatusCode::UNAUTHORIZED
    );
}

#[tokio::test]
async fn page_without_a_valid_cookie_gets_the_paste_token_form() {
    let h = Harness::new();
    let d = h.start();
    for uri in ["/", "/some/page", "/login?token=wrong", "/login"] {
        let res = login_response(&d.router(), uri, None).await;
        assert!(res.headers().get(header::SET_COOKIE).is_none(), "{uri}");
        let body = res.into_body().collect().await.unwrap().to_bytes();
        let body = String::from_utf8_lossy(&body);
        assert!(body.contains(r#"<form action="/login""#), "{uri}: {body}");
        assert!(body.contains(r#"name="token""#), "{uri}: {body}");
    }
}

#[tokio::test]
async fn deleting_the_token_and_restarting_logs_out_every_device() {
    let h = Harness::new();
    let d = h.start();
    let old_token = d.token.clone();
    let old_cookie = login(&d.router(), &d.token).await;
    drop(d);

    std::fs::remove_file(h.data.join("token")).unwrap();
    let d = h.start();
    assert_ne!(d.token, old_token);
    let req = Request::get("/api/tasks")
        .header(header::COOKIE, &old_cookie)
        .body(Body::empty())
        .unwrap();
    assert_eq!(send(&d.router(), req).await.0, StatusCode::UNAUTHORIZED);
    let res = login_response(&d.router(), &format!("/login?token={old_token}"), None).await;
    assert_eq!(res.status(), StatusCode::UNAUTHORIZED);
}
