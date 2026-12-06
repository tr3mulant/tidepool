//! The daemon: startup sequence and a thin axum layer over `tidepool-core`.

use std::ffi::OsString;
use std::fs::{DirBuilder, File, OpenOptions, TryLockError};
use std::io::{ErrorKind, Read, Write};
use std::net::{IpAddr, SocketAddr};
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context, Result, bail};
use axum::extract::{self, State};
use axum::http::{HeaderMap, StatusCode, Uri, header};
use axum::middleware::from_fn_with_state;
use axum::response::sse::{Event, KeepAlive, Sse};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use include_dir::{Dir, include_dir};
use serde::Deserialize;
use serde_json::json;
use tidepool_core::{Cancel, Config, CreateError, LogItem, Store, Tidepool};
use tokio_stream::StreamExt;
use tokio_stream::wrappers::{BroadcastStream, ReceiverStream};

mod auth;

/// Port used when `--listen` names no port.
pub const DEFAULT_PORT: u16 = 7323;

static WEB: Dir = include_dir!("$TIDEPOOL_WEB_DIST");

#[derive(Debug)]
pub struct Options {
    pub config: PathBuf,
    pub data: PathBuf,
    /// PATH for child processes (`gh`, the Captain). `None` inherits the daemon's.
    pub path: Option<OsString>,
    /// How long a Captain gets between SIGTERM and SIGKILL on cancel or stop (30 s in production).
    pub cancel_grace: Duration,
}

pub struct Daemon {
    /// Setup token from `<data>/token`; `GET /login?token=…` logs a device in.
    pub token: String,
    tidepool: Arc<Tidepool>,
    /// Held for the daemon's lifetime; the OS releases it on exit or crash.
    _lock: File,
}

/// Leaves the token out: Debug output ends up in logs.
impl std::fmt::Debug for Daemon {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        f.debug_struct("Daemon").finish_non_exhaustive()
    }
}

impl Daemon {
    /// Startup sequence: config, data dir, lock, preflight, store, recovery, token.
    ///
    /// # Errors
    /// Any startup step fails; the message says which.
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
            Err(TryLockError::WouldBlock) => bail!("another tidepoold is using data dir {}", opts.data.display()),
            Err(TryLockError::Error(e)) => return Err(e).context("locking data dir"),
        }
        preflight(&config.factory, opts.path.as_deref())?;
        let store = Store::open(&opts.data.join("tidepool.db"))?;
        let tidepool = Tidepool::open(config, store, opts.path, opts.cancel_grace)?;
        let token = load_token(&opts.data.join("token"))?;
        Ok(Daemon {
            token,
            tidepool,
            _lock: lock,
        })
    }

    /// Every route sits behind [`auth::require`]: add routes before the `.layer`.
    pub fn router(&self) -> Router {
        Router::new()
            .route("/api/tasks", post(create_task))
            .route("/api/tasks/stream", get(task_stream))
            .route("/api/tasks/{id}/events", get(task_events))
            .route("/api/tasks/{id}/cancel", post(cancel_task))
            .fallback(page)
            .with_state(self.tidepool.clone())
            .layer(from_fn_with_state(auth::Auth::new(&self.token), auth::require))
    }

    /// Graceful stop: SIGTERM to every Captain, SIGKILL to any still running after the
    /// grace period. Returns once they have exited.
    pub async fn stop(&self) {
        self.tidepool.stop().await;
    }
}

/// Captains die with the daemon, even without [`Daemon::stop`].
impl Drop for Daemon {
    fn drop(&mut self) {
        self.tidepool.terminate_all();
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
    match OpenOptions::new().write(true).create_new(true).mode(0o600).open(path) {
        Ok(mut f) => {
            let mut bytes = [0u8; 32];
            File::open("/dev/urandom")?.read_exact(&mut bytes)?;
            let token = auth::hex(&bytes);
            f.write_all(token.as_bytes())?;
            Ok(token)
        }
        Err(e) if e.kind() == ErrorKind::AlreadyExists => {
            let token = std::fs::read_to_string(path)?.trim().to_string();
            if token.is_empty() {
                bail!("{} is empty; delete it and restart to make a new one", path.display());
            }
            Ok(token)
        }
        Err(e) => Err(e).with_context(|| format!("creating {}", path.display())),
    }
}

type App = State<Arc<Tidepool>>;

fn error(status: StatusCode, msg: &str) -> Response {
    (status, Json(json!({ "error": msg }))).into_response()
}

#[derive(Deserialize)]
struct NewTask {
    repo: String,
    message: String,
}

/// `POST /api/tasks`: the message becomes a `ready-for-agent` issue and a `starting` Task.
async fn create_task(State(app): App, Json(req): Json<NewTask>) -> Response {
    match app.create_task(req.repo, req.message).await {
        Ok(task) => (StatusCode::CREATED, Json(task)).into_response(),
        Err(e @ CreateError::Busy { task, .. }) => {
            let body = json!({ "error": e.to_string(), "task": task });
            (StatusCode::CONFLICT, Json(body)).into_response()
        }
        Err(e) => {
            let status = match e {
                CreateError::NotARepo(_) | CreateError::EmptyMessage => StatusCode::BAD_REQUEST,
                CreateError::Gh(_) => StatusCode::BAD_GATEWAY,
                _ => StatusCode::INTERNAL_SERVER_ERROR,
            };
            error(status, &e.to_string())
        }
    }
}

/// `POST /api/tasks/{id}/cancel`: 202 while the Captain process runs, then 409.
async fn cancel_task(State(app): App, extract::Path(id): extract::Path<i64>) -> Response {
    match app.cancel(id) {
        Ok(Cancel::Accepted) => StatusCode::ACCEPTED.into_response(),
        Ok(Cancel::NotFound) => error(StatusCode::NOT_FOUND, &format!("no Task {id}")),
        Ok(Cancel::Ended) => error(StatusCode::CONFLICT, &format!("Task {id} has ended")),
        Err(e) => error(StatusCode::INTERNAL_SERVER_ERROR, &format!("{e:#}")),
    }
}

/// `GET /api/tasks/stream`: `snapshot {repos, tasks}`, then `task {…}` on every change.
async fn task_stream(State(app): App) -> Response {
    let (tasks, live) = match app.watch_tasks() {
        Ok(w) => w,
        Err(e) => return error(StatusCode::INTERNAL_SERVER_ERROR, &format!("{e:#}")),
    };
    let snapshot = Event::default()
        .event("snapshot")
        .json_data(json!({ "repos": app.repos(), "tasks": tasks }));
    // A lagging client would miss changes: end its stream instead; its reconnect
    // gets a fresh snapshot.
    let live = BroadcastStream::new(live)
        .map_while(Result::ok)
        .map(|t| Event::default().event("task").json_data(t));
    Sse::new(tokio_stream::once(snapshot).chain(live))
        .keep_alive(KeepAlive::default())
        .into_response()
}

/// `GET /api/tasks/{id}/events`: the Task's log as `event` frames (`id:` = `seq`) after
/// `Last-Event-ID`, then live ones, then `end`.
async fn task_events(State(app): App, extract::Path(id): extract::Path<i64>, headers: HeaderMap) -> Response {
    let after = match headers.get("last-event-id").map(|v| v.to_str().map(str::parse)) {
        None => 0,
        Some(Ok(Ok(n))) => n,
        Some(_) => return error(StatusCode::BAD_REQUEST, "Last-Event-ID is not a seq"),
    };
    let log = match app.follow(id, after) {
        Ok(Some(log)) => log,
        Ok(None) => return error(StatusCode::NOT_FOUND, &format!("no Task {id}")),
        Err(e) => return error(StatusCode::INTERNAL_SERVER_ERROR, &format!("{e:#}")),
    };
    let frames = ReceiverStream::new(log).map(|item| match item {
        LogItem::Event(e) => {
            let seq = e["seq"].to_string();
            Event::default().event("event").id(seq).json_data(e)
        }
        // EventSource ignores data-less events.
        LogItem::End => Event::default().event("end").json_data(json!({})),
    });
    Sse::new(frames).keep_alive(KeepAlive::default()).into_response()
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

/// The address to bind: `--listen` (`flag_listen`) over the config's `listen` over
/// `127.0.0.1:7323`; plaintext allowed if either `--allow-plaintext` or the config's
/// `allow_plaintext` says so. Takes `ip` or `ip:port` (a bare IP uses port 7323).
///
/// # Errors
/// The address doesn't parse, or isn't loopback and plaintext isn't allowed.
pub fn listen_addr(flag_listen: Option<&str>, flag_allow_plaintext: bool, config: &Config) -> Result<SocketAddr> {
    let s = flag_listen.or(config.listen.as_deref()).unwrap_or("127.0.0.1");
    let addr = match s.parse::<IpAddr>() {
        Ok(ip) => SocketAddr::new(ip, DEFAULT_PORT),
        Err(_) => s.parse().with_context(|| format!("invalid listen address {s:?}"))?,
    };
    if !(flag_allow_plaintext || config.allow_plaintext) && !addr.ip().is_loopback() {
        bail!(
            "{addr} is not a loopback address; pass --allow-plaintext (or set allow_plaintext = true in \
             tidepool.toml) to serve unencrypted HTTP to the network, or keep loopback and use an SSH tunnel \
             or tailscale serve"
        );
    }
    Ok(addr)
}

/// The base URL for the printed login link: `--url` (`flag_url`) over the config's `url`, without
/// a trailing `/`. `None` means print one link per bound address.
///
/// # Errors
/// The URL isn't `http://` or `https://`.
pub fn public_url(flag_url: Option<&str>, config: &Config) -> Result<Option<String>> {
    let Some(url) = flag_url.or(config.url.as_deref()) else {
        return Ok(None);
    };
    if !(url.starts_with("http://") || url.starts_with("https://")) {
        bail!("url {url:?} must start with http:// or https:// (--url, or url in tidepool.toml)");
    }
    Ok(Some(url.trim_end_matches('/').to_owned()))
}

/// Interfaces that only exist on this host (container and VM bridges); their addresses mean
/// something else on any other machine.
fn is_virtual_bridge(name: &str) -> bool {
    ["docker", "br-", "veth", "virbr"].iter().any(|p| name.starts_with(p))
}

/// What `tidepoold` prints once bound to `bound`: the listen line, the login link(s), and a
/// plaintext warning unless it's loopback-only. With `url`, one link from it; otherwise one per
/// address that reaches the daemon. `interfaces` are the host's `(name, address)` pairs; they only
/// matter for an unspecified bind (`0.0.0.0` / `::`).
#[must_use]
pub fn startup_lines(
    bound: SocketAddr,
    url: Option<&str>,
    interfaces: &[(String, IpAddr)],
    token: &str,
) -> Vec<String> {
    let routable = || {
        interfaces
            .iter()
            .filter(|(name, ip)| !is_virtual_bridge(name) && !ip.is_loopback())
            .map(|(_, ip)| *ip)
    };
    let ips: Vec<IpAddr> = match bound.ip() {
        IpAddr::V4(ip) if ip.is_unspecified() => routable()
            .filter(IpAddr::is_ipv4)
            .chain([IpAddr::from(std::net::Ipv4Addr::LOCALHOST)])
            .collect(),
        // Linux binds `::` dual-stack, so IPv4 addresses reach it too. Link-local IPv6 needs a
        // zone id a browser URL can't carry, so it's skipped.
        IpAddr::V6(ip) if ip.is_unspecified() => routable()
            .filter(|i| !matches!(i, IpAddr::V6(v6) if v6.is_unicast_link_local()))
            .chain([IpAddr::from(std::net::Ipv6Addr::LOCALHOST)])
            .collect(),
        ip => vec![ip],
    };
    let mut lines = vec![format!("tidepoold listening on http://{bound}/")];
    let bases: Vec<String> = match url {
        Some(url) => vec![url.to_owned()],
        None => ips
            .iter()
            .map(|ip| format!("http://{}", SocketAddr::new(*ip, bound.port())))
            .collect(),
    };
    for base in bases {
        lines.push(format!("log in: {base}/login?token={token}"));
    }
    if !bound.ip().is_loopback() {
        lines.push(
            "warning: plaintext HTTP reachable from the network; anyone who sniffs the login URL or cookie \
             can act as you"
                .to_owned(),
        );
    }
    lines
}
