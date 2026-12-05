//! The daemon: startup sequence and a thin axum layer over `tidepool-core`.

use std::ffi::OsString;
use std::fs::{DirBuilder, File, TryLockError};
use std::net::{IpAddr, SocketAddr};
use std::os::unix::fs::DirBuilderExt;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use anyhow::{Context, Result, bail};
use axum::extract::State;
use axum::http::{StatusCode, Uri, header};
use axum::response::sse::{Event, KeepAlive, Sse};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use include_dir::{Dir, include_dir};
use serde::Deserialize;
use serde_json::json;
use tidepool_core::{Config, Store, Task};
use tokio::sync::broadcast;
use tokio_stream::StreamExt;
use tokio_stream::wrappers::BroadcastStream;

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
        let store = Store::open(&opts.data.join("tidepool.db"))?;
        Ok(Daemon {
            shared: Arc::new(Shared {
                config,
                store: Mutex::new(store),
                path: opts.path,
                tasks: broadcast::channel(256).0,
            }),
            _lock: lock,
        })
    }

    pub fn router(&self) -> Router {
        Router::new()
            .route("/api/tasks", post(create_task))
            .route("/api/tasks/stream", get(task_stream))
            .fallback(page)
            .with_state(self.shared.clone())
    }
}

/// What request handlers share.
struct Shared {
    config: Config,
    store: Mutex<Store>,
    path: Option<OsString>,
    /// Every Task change, as the whole Task. Send after the store write.
    tasks: broadcast::Sender<Task>,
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
    let shared = app.clone();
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
            let _ = app.tasks.send(task.clone()); // Err = no subscribers
            (StatusCode::CREATED, Json(task)).into_response()
        }
        Err(res) => res,
    }
}

/// `GET /api/tasks/stream`: `snapshot {repos, tasks}`, then `task {…}` on every change.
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
