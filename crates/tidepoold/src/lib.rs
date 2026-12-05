//! The daemon: startup sequence and a thin axum layer over `tidepool-core`.

use std::collections::HashMap;
use std::ffi::OsString;
use std::fs::{DirBuilder, File, OpenOptions, TryLockError};
use std::io::{ErrorKind, Read, Write};
use std::net::{IpAddr, SocketAddr};
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use anyhow::{Context, Result, bail};
use axum::extract::State;
use axum::http::{StatusCode, Uri, header};
use axum::middleware::from_fn_with_state;
use axum::response::sse::{Event, KeepAlive, Sse};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use include_dir::{Dir, include_dir};
use serde::Deserialize;
use serde_json::{Value, json};
use std::process::Stdio;
use tidepool_core::{Config, Store, Task};
use tokio::io::{AsyncBufReadExt, BufReader};
use tokio::process::Child;
use tokio::sync::broadcast;
use tokio_stream::StreamExt;
use tokio_stream::wrappers::BroadcastStream;

mod auth;

/// Port used when `--listen` names no port.
pub const DEFAULT_PORT: u16 = 7323;

static WEB: Dir = include_dir!("$TIDEPOOL_WEB_DIST");

pub struct Options {
    pub config: PathBuf,
    pub data: PathBuf,
    /// PATH for child processes (`gh`, the Captain). `None` inherits the daemon's.
    pub path: Option<OsString>,
}

pub struct Daemon {
    /// Setup token from `<data>/token`; `GET /login?token=…` logs a device in.
    pub token: String,
    shared: Arc<Shared>,
    /// Held for the daemon's lifetime; the OS releases it on exit or crash.
    _lock: File,
}

impl Daemon {
    /// Startup sequence: config, data dir, lock, store.
    pub fn start(opts: Options) -> Result<Daemon> {
        let config = Config::load(&opts.config)?;
        DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(&opts.data)
            .with_context(|| format!("creating data dir {}", opts.data.display()))?;
        let lock = File::create(opts.data.join("lock"))?;
        match lock.try_lock() {
            Ok(()) => {}
            Err(TryLockError::WouldBlock) => bail!(
                "another tidepoold is using data dir {}",
                opts.data.display()
            ),
            Err(TryLockError::Error(e)) => return Err(e).context("locking data dir"),
        }
        preflight(&config.factory, opts.path.as_deref())?;
        let token = load_token(&opts.data.join("token"))?;
        let store = Store::open(&opts.data.join("tidepool.db"))?;
        Ok(Daemon {
            token,
            shared: Arc::new(Shared {
                config,
                store: Mutex::new(store),
                path: opts.path,
                tasks: broadcast::channel(256).0,
                busy: Mutex::default(),
            }),
            _lock: lock,
        })
    }

    /// Every route sits behind [`auth::require`]: add routes before the `.layer`.
    pub fn router(&self) -> Router {
        Router::new()
            .route("/api/tasks", post(create_task))
            .route("/api/tasks/stream", get(task_stream))
            .fallback(page)
            .with_state(self.shared.clone())
            .layer(from_fn_with_state(
                auth::Auth::new(&self.token),
                auth::require,
            ))
    }
}

/// Fails, naming what's missing, unless a Captain could run: the factory checkout
/// with its `tsx` and `.env`, `node` on PATH, a logged-in `gh` and a reachable `docker`.
fn preflight(factory: &Path, path: Option<&std::ffi::OsStr>) -> Result<()> {
    if !factory.is_dir() {
        bail!("factory dir {} does not exist", factory.display());
    }
    for file in ["node_modules/.bin/tsx", ".env"] {
        let p = factory.join(file);
        if !p.is_file() {
            bail!("{} does not exist", p.display());
        }
    }
    for (prog, args) in [
        ("node", &["--version"][..]),
        ("gh", &["auth", "status"]),
        ("docker", &["info"]),
    ] {
        let mut cmd = std::process::Command::new(prog);
        cmd.args(args).stdin(Stdio::null());
        if let Some(p) = path {
            cmd.env("PATH", p);
        }
        let shown = format!("{prog} {}", args.join(" "));
        match cmd.output() {
            Ok(out) if out.status.success() => {}
            Ok(out) => bail!(
                "`{shown}` failed ({}): {}",
                out.status,
                String::from_utf8_lossy(&out.stderr).trim()
            ),
            Err(e) if e.kind() == ErrorKind::NotFound => bail!("`{prog}` is not on PATH"),
            Err(e) => return Err(e).with_context(|| format!("running `{shown}`")),
        }
    }
    Ok(())
}

/// Reads the setup token, creating a random one (0600) on first start.
fn load_token(path: &Path) -> Result<String> {
    match OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(path)
    {
        Ok(mut f) => {
            let mut bytes = [0u8; 32];
            File::open("/dev/urandom")?.read_exact(&mut bytes)?;
            let token: String = bytes.iter().map(|b| format!("{b:02x}")).collect();
            f.write_all(token.as_bytes())?;
            Ok(token)
        }
        Err(e) if e.kind() == ErrorKind::AlreadyExists => {
            let token = std::fs::read_to_string(path)?.trim().to_string();
            if token.is_empty() {
                bail!(
                    "{} is empty; delete it and restart to make a new one",
                    path.display()
                );
            }
            Ok(token)
        }
        Err(e) => Err(e).with_context(|| format!("creating {}", path.display())),
    }
}

/// What request handlers share.
struct Shared {
    config: Config,
    store: Mutex<Store>,
    path: Option<OsString>,
    /// Every Task change, as the whole Task. Send after the store write.
    tasks: broadcast::Sender<Task>,
    /// Reserved Target Repos → their running Task (`None` while it is being created).
    /// Not persisted: Captains die with the daemon.
    busy: Mutex<HashMap<String, Option<i64>>>,
}

type App = State<Arc<Shared>>;

fn error(status: StatusCode, msg: impl Into<String>) -> Response {
    (status, Json(json!({ "error": msg.into() }))).into_response()
}

#[derive(Deserialize)]
struct NewTask {
    repo: String,
    message: String,
}

/// `POST /api/tasks`: the message becomes a `ready-for-agent` issue and a `starting` Task.
async fn create_task(State(app): App, Json(req): Json<NewTask>) -> Response {
    if !app.config.repos.contains(&req.repo) {
        return error(
            StatusCode::BAD_REQUEST,
            format!("{} is not a Target Repo in the config", req.repo),
        );
    }
    let title = tidepool_core::issue_title(&req.message);
    if title.is_empty() {
        return error(StatusCode::BAD_REQUEST, "message is empty");
    }
    {
        let mut busy = app.busy.lock().unwrap();
        if let Some(running) = busy.get(&req.repo) {
            let msg = match running {
                Some(id) => format!("{} is busy: Task {id}", req.repo),
                None => format!("{} is busy: a Task is being created", req.repo),
            };
            let body = json!({ "error": msg, "task": running });
            return (StatusCode::CONFLICT, Json(body)).into_response();
        }
        busy.insert(req.repo.clone(), None);
    }
    // Spawned, not awaited in place: a client that hangs up must not leave the repo
    // reserved or a Task without its Captain.
    tokio::spawn(async move {
        let shared = app.clone();
        let repo = req.repo.clone();
        let result = tokio::task::spawn_blocking(move || {
            let issue =
                tidepool_core::create_issue(shared.path.as_ref(), &req.repo, &title, &req.message)
                    .map_err(|e| error(StatusCode::BAD_GATEWAY, e))?;
            let store = shared.store.lock().unwrap();
            store
                .insert_task(&req.repo, &issue, &title)
                .map_err(|e| error(StatusCode::INTERNAL_SERVER_ERROR, format!("{e:#}")))
        })
        .await
        .expect("create_task panicked");
        match result {
            Ok(task) => {
                app.busy.lock().unwrap().insert(repo, Some(task.id));
                let _ = app.tasks.send(task.clone()); // Err = no subscribers
                start_captain(app, &task);
                (StatusCode::CREATED, Json(task)).into_response()
            }
            Err(res) => {
                app.release(&repo);
                res
            }
        }
    })
    .await
    .expect("create_task panicked")
}

impl Shared {
    /// Frees a Target Repo for its next Task.
    fn release(&self, repo: &str) {
        self.busy.lock().unwrap().remove(repo);
    }

    /// Stores a Task's new status and broadcasts the whole Task.
    fn set_status(&self, id: i64, status: &str, reason: Option<&str>, pr_url: Option<&str>) {
        let res = self
            .store
            .lock()
            .unwrap()
            .set_status(id, status, reason, pr_url);
        match res {
            Ok(task) => {
                let _ = self.tasks.send(task);
            }
            Err(e) => eprintln!("task {id}: storing status {status}: {e:#}"),
        }
    }
}

/// Spawns the Captain process for a `starting` Task and supervises it in the background.
/// A spawn failure fails the Task.
fn start_captain(app: Arc<Shared>, task: &Task) {
    let factory = &app.config.factory;
    let tsx = factory.join("node_modules/.bin/tsx");
    let mut cmd = tokio::process::Command::new(&tsx);
    cmd.args(["--env-file=.env", "src/main.ts", &task.repo])
        .arg(task.issue.to_string())
        .arg("--events")
        .current_dir(factory)
        .process_group(0)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        // ponytail: stderr dropped until #38 stores it as `log` Events.
        .stderr(Stdio::null());
    if let Some(p) = &app.path {
        cmd.env("PATH", p);
    }
    match cmd.spawn() {
        Ok(child) => {
            tokio::spawn(supervise(app, task.clone(), child));
        }
        Err(e) => {
            let reason = format!("could not start the Captain ({}): {e}", tsx.display());
            app.set_status(task.id, "failed", Some(&reason), None);
            app.release(&task.repo);
        }
    }
}

/// Follows the Captain's JSONL stdout: first `text`/`toolCall` → `working`,
/// `result` → its outcome. Nothing after the `result` (including the exit code) counts.
async fn supervise(app: Arc<Shared>, task: Task, mut child: Child) {
    let id = task.id;
    let mut lines = BufReader::new(child.stdout.take().unwrap()).lines();
    let (mut working, mut done) = (false, false);
    while let Ok(Some(line)) = lines.next_line().await {
        if done {
            continue; // keep draining so the Captain never blocks on a full pipe
        }
        let Ok(event) = serde_json::from_str::<Value>(&line) else {
            continue;
        };
        match event["type"].as_str() {
            Some("text" | "toolCall") if !working => {
                working = true;
                app.set_status(id, "working", None, None);
            }
            Some("result") => {
                done = true;
                let reason = event["reason"].as_str();
                match event["outcome"].as_str() {
                    Some(s @ ("pr_opened" | "blocked")) => {
                        app.set_status(id, s, reason, event["pr"].as_str())
                    }
                    Some("failed") => app.set_status(
                        id,
                        "failed",
                        Some(reason.unwrap_or("the Captain failed without a reason")),
                        None,
                    ),
                    other => app.set_status(
                        id,
                        "failed",
                        Some(&format!("unknown result outcome {other:?}")),
                        None,
                    ),
                }
            }
            _ => {}
        }
    }
    let _ = child.wait().await;
    app.release(&task.repo);
}

/// `GET /api/tasks/stream`:`snapshot {repos, tasks}`, then `task {…}` on every change.
async fn task_stream(State(app): App) -> Response {
    // Subscribe before reading, so no change falls between the snapshot and the live feed.
    let live = BroadcastStream::new(app.tasks.subscribe());
    let tasks = match app.store.lock().unwrap().tasks() {
        Ok(t) => t,
        Err(e) => return error(StatusCode::INTERNAL_SERVER_ERROR, format!("{e:#}")),
    };
    let snapshot = Event::default()
        .event("snapshot")
        .json_data(json!({ "repos": app.config.repos, "tasks": tasks }));
    // A lagging client would miss changes: end its stream instead; its reconnect
    // gets a fresh snapshot.
    let live = live
        .map_while(Result::ok)
        .map(|t| Event::default().event("task").json_data(t));
    Sse::new(tokio_stream::once(snapshot).chain(live))
        .keep_alive(KeepAlive::default())
        .into_response()
}

/// Serves the embedded page; unknown paths get `index.html`.
async fn page(uri: Uri) -> Response {
    let path = uri.path().trim_start_matches('/');
    let file = WEB.get_file(path).or_else(|| WEB.get_file("index.html"));
    let Some(file) = file else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let mime = match file.path().extension().and_then(|e| e.to_str()) {
        Some("html") => "text/html; charset=utf-8",
        Some("js") => "text/javascript",
        Some("css") => "text/css",
        Some("svg") => "image/svg+xml",
        Some("json") => "application/json",
        _ => "application/octet-stream",
    };
    ([(header::CONTENT_TYPE, mime)], file.contents()).into_response()
}

/// Parses `--listen`: `ip` or `ip:port`, loopback only.
pub fn parse_listen(s: &str) -> Result<SocketAddr> {
    let addr = match s.parse::<IpAddr>() {
        Ok(ip) => SocketAddr::new(ip, DEFAULT_PORT),
        Err(_) => s
            .parse()
            .with_context(|| format!("invalid address {s:?}"))?,
    };
    if !addr.ip().is_loopback() {
        bail!(
            "{addr} is not a loopback address; use tailscale serve or a reverse proxy for remote access"
        );
    }
    Ok(addr)
}
