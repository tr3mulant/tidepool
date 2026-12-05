//! The daemon: startup sequence and a thin axum layer over `tidepool-core`.

use std::collections::HashMap;
use std::ffi::OsString;
use std::fs::{DirBuilder, File, OpenOptions, TryLockError};
use std::io::{ErrorKind, Read, Write};
use std::net::{IpAddr, SocketAddr};
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
use std::os::unix::process::ExitStatusExt;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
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
use serde_json::{Map, Value, json};
use std::process::Stdio;
use tidepool_core::{Config, Store, Task};
use tokio::io::{AsyncBufReadExt, BufReader};
use tokio::process::Child;
use tokio::sync::{broadcast, mpsc};
use tokio_stream::StreamExt;
use tokio_stream::wrappers::{BroadcastStream, ReceiverStream};

mod auth;

/// Port used when `--listen` names no port.
pub const DEFAULT_PORT: u16 = 7323;

static WEB: Dir = include_dir!("$TIDEPOOL_WEB_DIST");

pub struct Options {
    pub config: PathBuf,
    pub data: PathBuf,
    /// PATH for child processes (`gh`, the Captain). `None` inherits the daemon's.
    pub path: Option<OsString>,
    /// How long a cancelled Captain gets between SIGTERM and SIGKILL (30 s in production).
    pub cancel_grace: Duration,
}

pub struct Daemon {
    /// Setup token from `<data>/token`; `GET /login?token=…` logs a device in.
    pub token: String,
    shared: Arc<Shared>,
    /// Held for the daemon's lifetime; the OS releases it on exit or crash.
    _lock: File,
}

impl Daemon {
    /// Startup sequence: config, data dir, lock, preflight, store, recovery, token.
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
        let store = Store::open(&opts.data.join("tidepool.db"))?;
        let shared = Shared {
            config,
            store: Mutex::new(store),
            path: opts.path,
            tasks: broadcast::channel(256).0,
            busy: Mutex::default(),
            events: broadcast::channel(1024).0,
            captains: Mutex::default(),
            cancel_grace: opts.cancel_grace,
        };
        shared.recover()?;
        let token = load_token(&opts.data.join("token"))?;
        Ok(Daemon {
            token,
            shared: Arc::new(shared),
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
            .with_state(self.shared.clone())
            .layer(from_fn_with_state(
                auth::Auth::new(&self.token),
                auth::require,
            ))
    }
}

/// Graceful stop: Captains die with the daemon.
impl Drop for Daemon {
    fn drop(&mut self) {
        for c in self.shared.captains.lock().unwrap().values() {
            signal_group(c.pgid, libc::SIGTERM);
        }
    }
}

/// Signals a Captain's whole process group: tsx and the node child it runs.
/// Never the tsx pid alone: a killed tsx leaves its child running.
fn signal_group(pgid: i32, sig: i32) {
    // SAFETY: kill(2) has no memory-safety preconditions.
    unsafe { libc::kill(-pgid, sig) };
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
    /// Every new Event, as `(task id, Some(Event as the page sees it))`. Send after the
    /// store write. `(task id, None)` = the Task has ended: its post-exit work is done.
    events: broadcast::Sender<(i64, Option<Value>)>,
    /// Running Captain processes by Task id. Removed once the process has exited.
    captains: Mutex<HashMap<i64, Captain>>,
    cancel_grace: Duration,
}

struct Captain {
    /// = the tsx pid (`process_group(0)`).
    pgid: i32,
    cancelled: bool,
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

    /// Fails every Task the last daemon left running (its Captain died with it) and hands
    /// back the issues they had claimed. Runs before anyone can watch, so nothing waits on it.
    fn recover(&self) -> Result<()> {
        let unended = self.store.lock().unwrap().unended()?;
        for (task, claimed) in unended {
            let reason = "interrupted by daemon restart";
            self.fail(task.id, reason);
            if claimed {
                let end = tidepool_core::Ending {
                    outcome: "failed",
                    reason,
                    resets: None,
                    kept: None,
                };
                let res =
                    tidepool_core::hand_back(self.path.as_ref(), &task.repo, task.issue, &end);
                let text = res.unwrap_or_else(|e| e);
                self.log(
                    task.id,
                    json!({"type": "log", "text": text}).as_object().unwrap(),
                );
            }
        }
        Ok(())
    }

    /// After a Task's last Event: frees its repo and ends its events streams.
    fn finish(&self, task: &Task) {
        self.release(&task.repo);
        let _ = self.events.send((task.id, None));
    }

    /// Appends an Event to a Task's log and broadcasts it.
    fn log(&self, id: i64, event: &Map<String, Value>) {
        let res = self.store.lock().unwrap().append_event(id, event);
        match res {
            Ok(e) => {
                let _ = self.events.send((id, Some(e)));
            }
            Err(e) => eprintln!("task {id}: storing event: {e:#}"),
        }
    }

    /// A daemon-made `result {outcome: failed, reason}` Event, then the `failed` status.
    fn fail(&self, id: i64, reason: &str) {
        let event = json!({"type": "result", "outcome": "failed", "reason": reason});
        self.log(id, event.as_object().unwrap());
        self.set_status(id, "failed", Some(reason), None);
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
        .stderr(Stdio::piped());
    if let Some(p) = &app.path {
        cmd.env("PATH", p);
    }
    // SAFETY: prctl is async-signal-safe. PDEATHSIG fires when the spawning *thread*
    // exits: this runs on a runtime worker, never on a short-lived `spawn_blocking` thread.
    unsafe {
        cmd.pre_exec(|| {
            if libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGTERM) == -1 {
                return Err(std::io::Error::last_os_error());
            }
            Ok(())
        });
    }
    match cmd.spawn() {
        Ok(child) => {
            let pgid = child.id().expect("not yet waited") as i32;
            let captain = Captain {
                pgid,
                cancelled: false,
            };
            app.captains.lock().unwrap().insert(task.id, captain);
            tokio::spawn(supervise(app, task.clone(), child));
        }
        Err(e) => {
            let reason = format!("could not start the Captain ({}): {e}", tsx.display());
            app.fail(task.id, &reason);
            app.finish(task);
        }
    }
}

/// Follows the Captain's JSONL stdout: logs every Event, first `text`/`toolCall` → `working`,
/// `result` → its outcome. Nothing after the `result` (including the exit code) counts.
/// Each stderr line is logged as a daemon `log {text}` Event.
async fn supervise(app: Arc<Shared>, task: Task, mut child: Child) {
    let id = task.id;
    // Byte segments, not `lines()`: a non-UTF-8 line must not stop the reading.
    let mut out = BufReader::new(child.stdout.take().unwrap()).split(b'\n');
    let mut err = BufReader::new(child.stderr.take().unwrap()).split(b'\n');
    let (mut out_open, mut err_open) = (true, true);
    let (mut working, mut done, mut claimed) = (false, false, false);
    // How the Task ended, when it needs a hand-back: (outcome, reason, resets, kept).
    let mut ending: Option<(String, String, Option<String>, Option<String>)> = None;
    while out_open || err_open {
        let (line, stdout) = tokio::select! {
            l = out.next_segment(), if out_open => (l, true),
            l = err.next_segment(), if err_open => (l, false),
        };
        let Ok(Some(line)) = line else {
            *(if stdout { &mut out_open } else { &mut err_open }) = false;
            continue;
        };
        if done {
            continue; // keep draining so the Captain never blocks on a full pipe
        }
        let line = String::from_utf8_lossy(&line);
        // An Event is a stdout JSON object with a string `type`; anything else is a `log` line.
        let event = match serde_json::from_str::<Value>(&line) {
            Ok(Value::Object(e)) if stdout && e.get("type").is_some_and(Value::is_string) => e,
            _ => {
                app.log(
                    id,
                    json!({"type": "log", "text": line}).as_object().unwrap(),
                );
                continue;
            }
        };
        app.log(id, &event);
        let event = Value::Object(event);
        match event["type"].as_str() {
            Some("text" | "toolCall") if !working => {
                working = true;
                app.set_status(id, "working", None, None);
            }
            Some("claim") if event["claimed"] == true && !claimed => {
                claimed = true;
                if let Err(e) = app.store.lock().unwrap().set_claimed(id) {
                    eprintln!("task {id}: storing the claim: {e:#}");
                }
            }
            Some("result") => {
                done = true;
                let reason = event["reason"].as_str();
                let failed = match event["outcome"].as_str() {
                    Some(s @ ("pr_opened" | "blocked")) => {
                        app.set_status(id, s, reason, event["pr"].as_str());
                        None
                    }
                    Some("failed") => Some(
                        reason
                            .unwrap_or("the Captain failed without a reason")
                            .to_string(),
                    ),
                    other => Some(format!("unknown result outcome {other:?}")),
                };
                if let Some(reason) = failed {
                    app.set_status(id, "failed", Some(&reason), None);
                    let field = |k: &str| event[k].as_str().map(String::from);
                    ending = Some(("failed".into(), reason, field("resets"), field("kept")));
                }
            }
            _ => {}
        }
    }
    let status = child.wait().await;
    // ponytail: the pgid stays in the map until here, so a cancel landing between the
    // reap and this removal signals a group that may be gone (ESRCH, harmless) — pid
    // reuse within that instant is the ceiling.
    let captain = app.captains.lock().unwrap().remove(&id);
    if done {
        // The Captain's own result stands, even if it arrived during a cancel's grace.
    } else if captain.is_some_and(|c| c.cancelled) {
        let reason = "cancelled by the developer";
        let event = json!({"type": "result", "outcome": "cancelled", "reason": reason});
        app.log(id, event.as_object().unwrap());
        app.set_status(id, "cancelled", Some(reason), None);
        ending = Some(("cancelled".into(), reason.into(), None, None));
    } else {
        let how = match status {
            Ok(s) => match (s.code(), s.signal()) {
                (Some(c), _) => c.to_string(),
                (_, Some(n)) => format!("by signal {n}"),
                _ => s.to_string(),
            },
            Err(e) => format!("(wait failed: {e})"),
        };
        let reason = format!("exited {how} without a result");
        app.fail(id, &reason);
        ending = Some(("failed".into(), reason, None, None));
    }
    if let Some((outcome, reason, resets, kept)) = ending.filter(|_| claimed) {
        let (shared, task) = (app.clone(), task.clone());
        let line = tokio::task::spawn_blocking(move || {
            let end = tidepool_core::Ending {
                outcome: &outcome,
                reason: &reason,
                resets: resets.as_deref(),
                kept: kept.as_deref(),
            };
            tidepool_core::hand_back(shared.path.as_ref(), &task.repo, task.issue, &end)
        })
        .await
        .expect("hand_back panicked");
        let text = line.unwrap_or_else(|e| e);
        app.log(
            id,
            json!({"type": "log", "text": text}).as_object().unwrap(),
        );
    }
    // After the hand-back, so the repo's next Task never races it.
    app.finish(&task);
}

/// `POST /api/tasks/{id}/cancel`: SIGTERM to the Captain's process group, SIGKILL after
/// the grace period. The Task turns `cancelled` once the process has exited.
async fn cancel_task(State(app): App, extract::Path(id): extract::Path<i64>) -> Response {
    let task = match app.store.lock().unwrap().task(id) {
        Ok(Some(t)) => t,
        Ok(None) => return error(StatusCode::NOT_FOUND, format!("no Task {id}")),
        Err(e) => return error(StatusCode::INTERNAL_SERVER_ERROR, format!("{e:#}")),
    };
    let ended = || error(StatusCode::CONFLICT, format!("Task {id} has ended"));
    if !matches!(task.status.as_str(), "starting" | "working") {
        return ended();
    }
    let pgid = {
        let mut captains = app.captains.lock().unwrap();
        let Some(c) = captains.get_mut(&id) else {
            return ended();
        };
        if c.cancelled {
            return StatusCode::ACCEPTED.into_response();
        }
        c.cancelled = true;
        c.pgid
    };
    signal_group(pgid, libc::SIGTERM);
    tokio::spawn(async move {
        tokio::time::sleep(app.cancel_grace).await;
        if app.captains.lock().unwrap().contains_key(&id) {
            signal_group(pgid, libc::SIGKILL);
        }
    });
    StatusCode::ACCEPTED.into_response()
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

/// `GET /api/tasks/{id}/events`: the Task's log as `event` frames (`id:` = `seq`) after
/// `Last-Event-ID`, then live ones, then `end` once the Task has ended (post-exit work
/// included) and its whole log has been sent.
async fn task_events(
    State(app): App,
    extract::Path(id): extract::Path<i64>,
    headers: HeaderMap,
) -> Response {
    let after = match headers
        .get("last-event-id")
        .map(|v| v.to_str().map(str::parse))
    {
        None => 0,
        Some(Ok(Ok(n))) => n,
        Some(_) => return error(StatusCode::BAD_REQUEST, "Last-Event-ID is not a seq"),
    };
    // Subscribe before reading, so no Event falls between the replay and the live feed.
    let mut live = app.events.subscribe();
    // Read before the log: once the repo is released, every Event is stored.
    let running = app.busy.lock().unwrap().values().any(|t| *t == Some(id));
    let stored = {
        let store = app.store.lock().unwrap();
        match store.task(id) {
            Ok(Some(_)) => store.events(id),
            Ok(None) => return error(StatusCode::NOT_FOUND, format!("no Task {id}")),
            Err(e) => Err(e),
        }
    };
    let stored = match stored {
        Ok(s) => s,
        Err(e) => return error(StatusCode::INTERNAL_SERVER_ERROR, format!("{e:#}")),
    };
    let (tx, rx) = mpsc::channel(64);
    tokio::spawn(async move {
        let mut last = after;
        // The whole log is read so a resume after the `result` still knows the Task ended.
        // No `result` yet ⇒ the Task's `finish` is still to come.
        let mut ended = !running && stored.iter().any(|e| e["type"] == "result");
        let mut pending = stored
            .into_iter()
            .filter(|e| e["seq"].as_i64() > Some(after));
        loop {
            let e = match pending.next() {
                Some(e) => e,
                None if ended => break,
                None => {
                    let e = tokio::select! {
                        _ = tx.closed() => return,
                        e = live.recv() => e,
                    };
                    match e {
                        Ok((task, None)) if task == id => {
                            ended = true;
                            continue;
                        }
                        Ok((task, Some(e))) if task == id && e["seq"].as_i64() > Some(last) => e,
                        Ok(_) => continue,
                        // Lagged: end without `end`; the client resumes with Last-Event-ID.
                        Err(_) => return,
                    }
                }
            };
            last = e["seq"].as_i64().unwrap_or(last);
            let frame = Event::default().event("event").id(last.to_string());
            if tx.send(frame.json_data(e)).await.is_err() {
                return;
            }
        }
        let _ = tx
            .send(Event::default().event("end").json_data(json!({})))
            .await;
    });
    Sse::new(ReceiverStream::new(rx))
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
