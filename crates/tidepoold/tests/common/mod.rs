//! Shared test harness: a temp config + data dir, a fake factory and a fake `gh`,
//! and helpers to drive the in-process router. Every integration test builds on this.
#![allow(dead_code)] // each test binary uses a different subset

use std::ffi::OsString;
use std::fs;
use std::path::{Path, PathBuf};

use axum::Router;
use axum::body::Body;
use axum::http::{HeaderValue, Request, StatusCode, header};
use http_body_util::BodyExt;
use tempfile::TempDir;
use tidepoold::{Daemon, Options};
use tower::ServiceExt;

/// The Target Repo the harness config lists.
pub const REPO: &str = "acme/widgets";

/// The first stdout line of a Frontend Protocol v1 factory.
pub const VERSION_LINE: &str = r#"{"type":"version","ts":"t","protocol":1}"#;

/// Waits for a SIGTERM the script traps. Short sleeps, not `sleep 60 & wait`: a SIGTERM
/// that lands before the `sleep` is forked, or in it before it execs, never reaches it;
/// the trap exits the script and the orphaned `sleep` holds the pipes open until the
/// grace period's SIGKILL.
pub const UNTIL_TERM: &str = "while :; do sleep 0.01; done";

/// The header every comment tidepool posts starts with.
pub const HARBOR_LOG: &str = "> [!NOTE]\n> 🌊 **[tidepool](https://github.com/tr3mulant/tidepool) harbor log**";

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
        fs::write(&h.config, format!("factory = {:?}\nrepos = [{REPO:?}]\n", h.factory)).unwrap();
        h.factory_scenario("exit 0");
        h.gh_script("exit 0");
        h.fake_bin("node", "exit 0");
        h.fake_bin("docker", "exit 0");
        h
    }

    /// Put a `/bin/sh` script named `name` in [`Harness::bin`] (first on PATH).
    /// The harness starts with `node` and `docker` fakes that exit 0, so preflight passes.
    pub fn fake_bin(&self, name: &str, sh: &str) {
        write_script(&self.bin.join(name), sh);
    }

    /// Options for an in-process daemon on this setup.
    pub fn options(&self) -> Options {
        Options {
            config: self.config.clone(),
            data: self.data.clone(),
            path: Some(self.path()),
            cancel_grace: std::time::Duration::from_secs(30),
        }
    }

    /// Start an in-process daemon. Retries the data-dir lock for up to 1 s: a child
    /// that another test thread is forking holds a copy of a just-dropped daemon's
    /// lock fd until it execs, so an immediate in-process restart can briefly see
    /// "another tidepoold". (Real restarts are new processes; they never hit this.)
    pub fn start(&self) -> Daemon {
        self.start_with(|_| {})
    }

    /// [`Harness::start`] with [`Harness::options`] adjusted first,
    /// e.g. `h.start_with(|o| o.cancel_grace = Duration::from_millis(200))`.
    pub fn start_with(&self, adjust: impl Fn(&mut Options)) -> Daemon {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(1);
        loop {
            let mut opts = self.options();
            adjust(&mut opts);
            match Daemon::start(opts) {
                Ok(d) => return d,
                Err(e) if e.to_string().contains("another tidepoold") && std::time::Instant::now() < deadline => {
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

    /// Replace the fake factory's `node_modules/.bin/tsx` with a `/bin/sh` script that
    /// prints the Frontend Protocol v1 `version` line, then runs `sh`.
    /// It runs with cwd = factory and receives the Captain argv
    /// (`--env-file=.env src/main.ts <owner>/<repo> <issue> --events --signature <text>`).
    /// Example: `r#"echo '{"type":"result","outcome":"pr_opened"}'; exit 0"#`.
    pub fn factory_scenario(&self, sh: &str) {
        self.factory_scenario_raw(&format!("echo '{VERSION_LINE}'\n{sh}"));
    }

    /// [`Harness::factory_scenario`] without the `version` line.
    pub fn factory_scenario_raw(&self, sh: &str) {
        write_script(&self.factory.join("node_modules/.bin/tsx"), sh);
    }

    /// Replace the fake `gh`'s behavior. The argv is always logged first;
    /// `sh` then decides output and exit code, e.g.
    /// `r#"[ "$1 $2" = "issue create" ] && echo https://github.com/acme/widgets/issues/7"#`.
    pub fn gh_script(&self, sh: &str) {
        let log = format!(
            "n=0; while ! (set -C; : > {dir:?}/$n) 2>/dev/null; do [ -d {dir:?} ] || exit 97; n=$((n+1)); done\n\
             printf '%s\\0' \"$@\" > {dir:?}/$n\n",
            dir = self.gh_calls
        );
        write_script(&self.bin.join("gh"), &format!("{log}{sh}"));
    }

    /// Every `gh` call so far, in order, as argv (without the program name),
    /// except startup preflight's `gh auth status`.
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
        calls
            .into_iter()
            .map(|(_, a)| a)
            .filter(|a| a[..] != ["auth", "status"])
            .collect()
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

/// Written by a `/bin/sh` child, never by this process: a write fd opened here is
/// copied into every child another test thread forks and stays open until that child
/// execs, so exec'ing the script in that window fails with ETXTBSY ("text file busy").
/// A temp file + rename doesn't help (the copied fd still points at the inode).
fn write_script(path: &Path, body: &str) {
    use std::io::Write;
    use std::process::{Command, Stdio};
    let mut sh = Command::new("/bin/sh")
        .args(["-c", r#"cat > "$1" && chmod 755 "$1""#, "sh"])
        .arg(path)
        .stdin(Stdio::piped())
        .spawn()
        .unwrap();
    let mut stdin = sh.stdin.take().unwrap();
    write!(stdin, "#!/bin/sh\n{body}\n").unwrap();
    drop(stdin);
    assert!(sh.wait().unwrap().success(), "writing {path:?} failed");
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

/// `d.router()` as a logged-in device: logs in via `/login`, then adds the session
/// cookie to every request. Use it for all API/page tests:
/// `let r = authed(&h.start()).await; send(&r, req).await`.
pub async fn authed(d: &Daemon) -> Router {
    let cookie = HeaderValue::from_str(&login(&d.router(), &d.token).await).unwrap();
    d.router()
        .layer(axum::middleware::map_request(move |mut req: Request<Body>| {
            let cookie = cookie.clone();
            async move {
                req.headers_mut().insert(header::COOKIE, cookie);
                req
            }
        }))
}

/// A Task's whole log, through `end` (once the Task has ended, its post-exit work included).
pub async fn log(router: &Router, id: &serde_json::Value) -> Vec<serde_json::Value> {
    let mut s = sse(router, &format!("/api/tasks/{id}/events")).await;
    let mut events = Vec::new();
    loop {
        let f = s.next().await;
        if f.event == "end" {
            return events;
        }
        events.push(f.data);
    }
}

/// An open SSE response, read one frame at a time.
pub struct Sse {
    body: Body,
    buf: String,
}

/// One SSE frame: its `event:` name, `id:` and `data:` parsed as JSON.
#[derive(Debug)]
pub struct Frame {
    pub event: String,
    pub id: Option<String>,
    pub data: serde_json::Value,
}

/// Open an SSE stream; panics unless it answers 200 `text/event-stream`.
pub async fn sse(router: &Router, uri: &str) -> Sse {
    sse_request(router, Request::get(uri).body(Body::empty()).unwrap()).await
}

/// Open an SSE stream resuming after `last_event_id` (sent as `Last-Event-ID`).
pub async fn sse_after(router: &Router, uri: &str, last_event_id: &str) -> Sse {
    let req = Request::get(uri).header("last-event-id", last_event_id);
    sse_request(router, req.body(Body::empty()).unwrap()).await
}

async fn sse_request(router: &Router, req: Request<Body>) -> Sse {
    let uri = req.uri().clone();
    let res = router.clone().oneshot(req).await.unwrap();
    assert_eq!(res.status(), StatusCode::OK, "{uri}");
    let ct = res.headers()["content-type"].to_str().unwrap();
    assert!(ct.starts_with("text/event-stream"), "{uri}: {ct}");
    Sse {
        body: res.into_body(),
        buf: String::new(),
    }
}

impl Sse {
    /// The next frame (comments/keep-alives skipped). Panics after 5 s or if the stream ends.
    pub async fn next(&mut self) -> Frame {
        tokio::time::timeout(std::time::Duration::from_secs(5), self.read())
            .await
            .expect("no SSE frame within 5 s")
            .expect("SSE stream ended")
    }

    /// The next frame, or `None` once the stream has ended.
    pub async fn read(&mut self) -> Option<Frame> {
        loop {
            while let Some(i) = self.buf.find("\n\n") {
                let raw: String = self.buf.drain(..i + 2).collect();
                let (mut event, mut id, mut data) = (String::from("message"), None, Vec::new());
                for line in raw.lines() {
                    if let Some(v) = line.strip_prefix("event:") {
                        event = v.trim_start().to_string();
                    } else if let Some(v) = line.strip_prefix("id:") {
                        id = Some(v.trim_start().to_string());
                    } else if let Some(v) = line.strip_prefix("data:") {
                        data.push(v.strip_prefix(' ').unwrap_or(v));
                    }
                }
                if !data.is_empty() {
                    let data = serde_json::from_str(&data.join("\n")).unwrap();
                    return Some(Frame { event, id, data });
                }
            }
            let frame = self.body.frame().await?.unwrap();
            if let Ok(bytes) = frame.into_data() {
                self.buf.push_str(&String::from_utf8_lossy(&bytes));
            }
        }
    }
}
