//! Shared test harness: a temp config + data dir, a fake factory and a fake `gh`,
//! and helpers to drive the in-process router. Every integration test builds on this.
#![allow(dead_code)] // each test binary uses a different subset

use std::ffi::OsString;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

use axum::Router;
use axum::body::Body;
use axum::http::{Request, StatusCode, header};
use http_body_util::BodyExt;
use tempfile::TempDir;
use tidepoold::{Daemon, Options};
use tower::ServiceExt;

/// The Target Repo the harness config lists.
pub const REPO: &str = "acme/widgets";

pub struct Harness {
    pub dir: TempDir,
    /// `<dir>/tidepool.toml`
    pub config: PathBuf,
    /// `<dir>/data` (not created; the daemon creates it)
    pub data: PathBuf,
    /// `<dir>/factory`: a fake sandcastle-factory checkout
    pub factory: PathBuf,
    /// `<dir>/bin`: holds the fake `gh`; put first on PATH by [`Harness::path`]
    pub bin: PathBuf,
    /// `<dir>/gh-calls`: one file per `gh` call, argv NUL-separated
    gh_calls: PathBuf,
}

impl Harness {
    /// A fresh setup: config listing [`REPO`], a factory whose `tsx` exits 0 silently,
    /// and a `gh` that logs its argv and exits 0 silently.
    pub fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().to_path_buf();
        let h = Harness {
            config: root.join("tidepool.toml"),
            data: root.join("data"),
            factory: root.join("factory"),
            bin: root.join("bin"),
            gh_calls: root.join("gh-calls"),
            dir,
        };
        fs::create_dir_all(h.factory.join("node_modules/.bin")).unwrap();
        fs::create_dir_all(h.factory.join("src")).unwrap();
        fs::write(h.factory.join(".env"), "").unwrap();
        fs::create_dir_all(&h.bin).unwrap();
        fs::create_dir_all(&h.gh_calls).unwrap();
        fs::write(
            &h.config,
            format!("factory = {:?}\nrepos = [{REPO:?}]\n", h.factory),
        )
        .unwrap();
        h.factory_scenario("exit 0");
        h.gh_script("exit 0");
        h
    }

    /// Options for an in-process daemon on this setup.
    pub fn options(&self) -> Options {
        Options {
            config: self.config.clone(),
            data: self.data.clone(),
            path: Some(self.path()),
        }
    }

    /// Start an in-process daemon. Retries the data-dir lock for up to 1 s: a child
    /// that another test thread is forking holds a copy of a just-dropped daemon's
    /// lock fd until it execs, so an immediate in-process restart can briefly see
    /// "another tidepoold". (Real restarts are new processes; they never hit this.)
    pub fn start(&self) -> Daemon {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(1);
        loop {
            match Daemon::start(self.options()) {
                Ok(d) => return d,
                Err(e)
                    if e.to_string().contains("another tidepoold")
                        && std::time::Instant::now() < deadline =>
                {
                    std::thread::sleep(std::time::Duration::from_millis(10))
                }
                Err(e) => panic!("{e:#}"),
            }
        }
    }

    /// PATH with the fake `gh` first. Pass to child processes instead of mutating
    /// the test process's PATH (tests run in parallel threads).
    pub fn path(&self) -> OsString {
        let mut p = OsString::from(&self.bin);
        p.push(":");
        p.push(std::env::var_os("PATH").unwrap_or_default());
        p
    }

    /// Replace the fake factory's `node_modules/.bin/tsx` with a `/bin/sh` script.
    /// It runs with cwd = factory and receives the Captain argv
    /// (`--env-file=.env src/main.ts <owner>/<repo> <issue> --events`).
    /// Example: `r#"echo '{"type":"result","outcome":"pr_opened"}'; exit 0"#`.
    pub fn factory_scenario(&self, sh: &str) {
        write_script(&self.factory.join("node_modules/.bin/tsx"), sh);
    }

    /// Replace the fake `gh`'s behaviour. The argv is always logged first;
    /// `sh` then decides output and exit code, e.g.
    /// `r#"[ "$1 $2" = "issue create" ] && echo https://github.com/acme/widgets/issues/7"#`.
    pub fn gh_script(&self, sh: &str) {
        let log = format!(
            "n=0; while ! (set -C; : > {dir:?}/$n) 2>/dev/null; do n=$((n+1)); done\n\
             printf '%s\\0' \"$@\" > {dir:?}/$n\n",
            dir = self.gh_calls
        );
        write_script(&self.bin.join("gh"), &format!("{log}{sh}"));
    }

    /// Every `gh` call so far, in order, as argv (without the program name).
    pub fn gh_calls(&self) -> Vec<Vec<String>> {
        let mut calls: Vec<(usize, Vec<String>)> = fs::read_dir(&self.gh_calls)
            .unwrap()
            .map(|e| {
                let e = e.unwrap();
                let n = e.file_name().to_str().unwrap().parse().unwrap();
                let raw = fs::read_to_string(e.path()).unwrap();
                let args = raw.split_terminator('\0').map(String::from).collect();
                (n, args)
            })
            .collect();
        calls.sort();
        calls.into_iter().map(|(_, a)| a).collect()
    }

    /// Run the real `tidepoold` binary against this setup with extra args, expecting
    /// it to exit (a startup refusal). Panics if it is still running after 10 s.
    pub fn run_bin(&self, args: &[&str]) -> std::process::Output {
        use std::process::{Command, Stdio};
        let mut child = Command::new(env!("CARGO_BIN_EXE_tidepoold"))
            .arg("--config")
            .arg(&self.config)
            .arg("--data")
            .arg(&self.data)
            .args(args)
            .env("PATH", self.path())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        while child.try_wait().unwrap().is_none() {
            if std::time::Instant::now() > deadline {
                child.kill().unwrap();
                panic!("tidepoold {args:?} still running after 10 s; expected it to exit");
            }
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        child.wait_with_output().unwrap()
    }
}

fn write_script(path: &Path, body: &str) {
    fs::write(path, format!("#!/bin/sh\n{body}\n")).unwrap();
    fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
}

/// Send one request to the router; returns status and body text.
pub async fn send(router: &Router, req: Request<Body>) -> (StatusCode, String) {
    let res = router.clone().oneshot(req).await.unwrap();
    let status = res.status();
    let body = res.into_body().collect().await.unwrap().to_bytes();
    (status, String::from_utf8_lossy(&body).into_owned())
}

pub async fn get(router: &Router, uri: &str) -> (StatusCode, String) {
    send(router, Request::get(uri).body(Body::empty()).unwrap()).await
}

/// Log in with `token` via `GET /login`; returns the `name=value` pair to send as `Cookie`.
pub async fn login(router: &Router, token: &str) -> String {
    let req = Request::get(format!("/login?token={token}"))
        .body(Body::empty())
        .unwrap();
    let res = router.clone().oneshot(req).await.unwrap();
    assert_eq!(res.status(), StatusCode::SEE_OTHER, "login refused");
    let set = res.headers()[header::SET_COOKIE].to_str().unwrap();
    set.split(';').next().unwrap().to_string()
}

/// A started daemon plus a logged-in device. Use for every authenticated request:
/// `let s = h.session().await; s.get("/api/...").await`.
pub struct Session {
    pub daemon: Daemon,
    pub router: Router,
    /// `tidepool=<hmac>`, ready for a `Cookie` header.
    pub cookie: String,
}

impl Harness {
    /// Start the daemon and log in with its setup token.
    pub async fn session(&self) -> Session {
        let daemon = self.start();
        let router = daemon.router();
        let cookie = login(&router, &daemon.token).await;
        Session {
            daemon,
            router,
            cookie,
        }
    }
}

impl Session {
    /// [`send`] with the session cookie added.
    pub async fn send(&self, mut req: Request<Body>) -> (StatusCode, String) {
        req.headers_mut()
            .insert(header::COOKIE, self.cookie.parse().unwrap());
        send(&self.router, req).await
    }

    pub async fn get(&self, uri: &str) -> (StatusCode, String) {
        self.send(Request::get(uri).body(Body::empty()).unwrap())
            .await
    }
}
