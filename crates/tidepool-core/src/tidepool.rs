//! Tasks end to end: creating them, supervising their Captains, cancel and stop, the
//! per-repo lock, hand-back and startup recovery.

use std::collections::HashMap;
use std::ffi::OsString;
use std::fmt;
use std::os::unix::process::ExitStatusExt;
use std::process::Stdio;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use nix::sys::signal::{Signal, killpg};
use nix::unistd::Pid;
use serde_json::{Map, Value, json};
use tokio::io::{AsyncBufReadExt, BufReader};
use tokio::process::Child;
use tokio::sync::{broadcast, mpsc};
use tokio::time::Instant;

use crate::gh::Gh;
use crate::{Config, Error, Result, Status, Store, Task, issue_title};

/// Everything the daemon serves: the store, the running Captains and the live feeds.
#[derive(Debug)]
pub struct Tidepool {
    config: Config,
    store: Mutex<Store>,
    gh: Gh,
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
    /// Between SIGTERM and SIGKILL, on cancel and on stop (30 s in production).
    grace: Duration,
    /// Set by [`Tidepool::stop`]: Captains exiting now leave their Task to the next
    /// start's recovery ("interrupted by daemon restart").
    stopping: AtomicBool,
}

#[derive(Debug)]
struct Captain {
    /// = the tsx pid (`process_group(0)`).
    pgid: i32,
    canceled: bool,
}

/// Why `POST /api/tasks` made no Task.
#[derive(Debug)]
pub enum CreateError {
    NotARepo(String),
    EmptyMessage,
    /// The repo's running Task (`None` while it is being created).
    Busy {
        repo: String,
        task: Option<i64>,
    },
    /// gh's stderr.
    Gh(String),
    Store(Error),
}

impl fmt::Display for CreateError {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        match self {
            CreateError::NotARepo(r) => write!(f, "{r} is not a Target Repo in the config"),
            CreateError::EmptyMessage => write!(f, "message is empty"),
            CreateError::Busy { repo, task: Some(id) } => write!(f, "{repo} is busy: Task {id}"),
            CreateError::Busy { repo, task: None } => {
                write!(f, "{repo} is busy: a Task is being created")
            }
            CreateError::Gh(e) => f.write_str(e),
            CreateError::Store(e) => write!(f, "{e}"),
        }
    }
}

#[derive(Debug)]
pub enum Cancel {
    /// SIGTERM sent (or already sent).
    Accepted,
    NotFound,
    /// Its Captain process has exited.
    Ended,
}

/// What a Task's log stream carries; the channel closes without `End` if a reader lagged.
#[derive(Debug)]
pub enum LogItem {
    /// An Event as the page sees it.
    Event(Value),
    /// The Task has ended and its whole log has been sent.
    End,
}

impl Tidepool {
    /// Opens the daemon's state and runs startup recovery.
    ///
    /// # Errors
    /// Recovery can't read the store.
    /// # Panics
    /// If a lock is poisoned (a thread panicked holding it).
    pub fn open(config: Config, store: Store, path: Option<OsString>, grace: Duration) -> Result<Arc<Tidepool>> {
        let tidepool = Tidepool {
            config,
            store: Mutex::new(store),
            gh: Gh { path },
            tasks: broadcast::channel(256).0,
            busy: Mutex::default(),
            events: broadcast::channel(1024).0,
            captains: Mutex::default(),
            grace,
            stopping: AtomicBool::new(false),
        };
        tidepool.recover()?;
        Ok(Arc::new(tidepool))
    }

    pub fn repos(&self) -> &[String] {
        &self.config.repos
    }

    /// Fails every Task the last daemon left running (its Captain died with it; it may have
    /// claimed unreported, so each owes a check of its issue), then hands back every issue
    /// still owed one, including Tasks that had already failed.
    /// Runs before anyone can watch, so nothing waits on it.
    fn recover(&self) -> Result<()> {
        let tasks = self.store.lock().unwrap().tasks()?;
        for task in tasks.iter().filter(|t| !t.status.is_ended()) {
            self.end(task.id, Status::Failed, "interrupted by daemon restart", true);
        }
        let pending = self.store.lock().unwrap().pending_hand_backs()?;
        for id in pending {
            self.hand_back(id);
        }
        Ok(())
    }

    /// The message becomes a `ready-for-agent` issue and a `starting` Task whose Captain
    /// is started. The repo stays reserved until that Captain exits.
    ///
    /// # Errors
    /// See [`CreateError`].
    ///
    /// # Panics
    /// If creating the Task panicked, or a lock is poisoned.
    pub async fn create_task(self: &Arc<Self>, repo: String, message: String) -> Result<Task, CreateError> {
        if !self.config.repos.contains(&repo) {
            return Err(CreateError::NotARepo(repo));
        }
        let title = issue_title(&message);
        if title.is_empty() {
            return Err(CreateError::EmptyMessage);
        }
        {
            let mut busy = self.busy.lock().unwrap();
            if let Some(&task) = busy.get(&repo) {
                return Err(CreateError::Busy { repo, task });
            }
            busy.insert(repo.clone(), None);
        }
        // Spawned, not awaited in place: a client that hangs up must not leave the repo
        // reserved or a Task without its Captain.
        let me = self.clone();
        tokio::spawn(async move {
            let shared = me.clone();
            let reserved = repo.clone();
            let created = tokio::task::spawn_blocking(move || {
                let issue = shared
                    .gh
                    .create_issue(&repo, &title, &message)
                    .map_err(CreateError::Gh)?;
                let store = shared.store.lock().unwrap();
                let task = store.insert_task(&repo, &issue, &title);
                task.map_err(CreateError::Store)
            })
            .await
            .expect("create_task panicked");
            match created {
                Ok(task) => {
                    me.busy.lock().unwrap().insert(reserved, Some(task.id));
                    let _ = me.tasks.send(task.clone()); // Err = no subscribers
                    me.start_captain(&task);
                    Ok(task)
                }
                Err(e) => {
                    me.release(&reserved);
                    Err(e)
                }
            }
        })
        .await
        .expect("create_task panicked")
    }

    /// Every Task (oldest first) and a feed of every later change, with nothing between.
    ///
    /// # Errors
    /// The store fails.
    /// # Panics
    /// If a lock is poisoned (a thread panicked holding it).
    pub fn watch_tasks(&self) -> Result<(Vec<Task>, broadcast::Receiver<Task>)> {
        // Subscribe before reading, so no change falls between the snapshot and the feed.
        let live = self.tasks.subscribe();
        let tasks = self.store.lock().unwrap().tasks()?;
        Ok((tasks, live))
    }

    /// A Task's log after `seq` `after`: stored Events, then live ones, then
    /// [`LogItem::End`] once the Task has ended (post-exit work included).
    /// `None` = no such Task. Call inside a tokio runtime.
    ///
    /// # Errors
    /// The store fails.
    /// # Panics
    /// If a lock is poisoned (a thread panicked holding it).
    pub fn follow(&self, id: i64, after: i64) -> Result<Option<mpsc::Receiver<LogItem>>> {
        // Subscribe before reading, so no Event falls between the replay and the live feed.
        let mut live = self.events.subscribe();
        // Read before the log: once the repo is released, every Event is stored.
        let running = self.busy.lock().unwrap().values().any(|t| *t == Some(id));
        let stored = {
            let store = self.store.lock().unwrap();
            if store.task(id)?.is_none() {
                return Ok(None);
            }
            store.events(id)?
        };
        let (tx, rx) = mpsc::channel(64);
        tokio::spawn(async move {
            let mut last = after;
            // The whole log is read so a resume after the `result` still knows the Task ended.
            // No `result` yet ⇒ the Task's `finish` is still to come.
            let mut ended = !running && stored.iter().any(|e| e["type"] == "result");
            let mut pending = stored.into_iter().filter(|e| e["seq"].as_i64() > Some(after));
            loop {
                let event = match pending.next() {
                    Some(e) => e,
                    None if ended => break,
                    None => {
                        let next = tokio::select! {
                            _ = tx.closed() => return,
                            e = live.recv() => e,
                        };
                        match next {
                            Ok((task, None)) if task == id => {
                                ended = true;
                                continue;
                            }
                            Ok((task, Some(e))) if task == id && e["seq"].as_i64() > Some(last) => e,
                            Ok(_) => continue,
                            // Lagged: close without End; the reader resumes from its last seq.
                            Err(_) => return,
                        }
                    }
                };
                last = event["seq"].as_i64().unwrap_or(last);
                if tx.send(LogItem::Event(event)).await.is_err() {
                    return;
                }
            }
            let _ = tx.send(LogItem::End).await;
        });
        Ok(Some(rx))
    }

    /// SIGTERM to the Task's Captain process group, SIGKILL after the grace period.
    /// The Task turns `canceled` once the process has exited, unless its Captain
    /// already sent a `result`.
    ///
    /// # Errors
    /// The store fails.
    /// # Panics
    /// If a lock is poisoned (a thread panicked holding it).
    pub fn cancel(self: &Arc<Self>, id: i64) -> Result<Cancel> {
        if self.store.lock().unwrap().task(id)?.is_none() {
            return Ok(Cancel::NotFound);
        }
        let pgid = {
            let mut captains = self.captains.lock().unwrap();
            let Some(c) = captains.get_mut(&id) else {
                return Ok(Cancel::Ended);
            };
            if c.canceled {
                return Ok(Cancel::Accepted);
            }
            c.canceled = true;
            c.pgid
        };
        self.kill(id, pgid);
        Ok(Cancel::Accepted)
    }

    /// SIGTERM to a Captain's process group, SIGKILL if it's still running after the grace period.
    fn kill(self: &Arc<Self>, id: i64, pgid: i32) {
        signal_group(pgid, Signal::SIGTERM);
        let me = self.clone();
        tokio::spawn(async move {
            tokio::time::sleep(me.grace).await;
            if me.captains.lock().unwrap().contains_key(&id) {
                signal_group(pgid, Signal::SIGKILL);
            }
        });
    }

    /// Graceful stop: SIGTERM to every Captain, SIGKILL to those still running after the
    /// grace period. Their Tasks are left for the next start's recovery.
    pub async fn stop(&self) {
        self.stopping.store(true, Ordering::SeqCst);
        self.signal_all(Signal::SIGTERM);
        if !self.wait_for_captains(self.grace).await {
            self.signal_all(Signal::SIGKILL);
            // Long enough to reap them: SIGKILL can't be ignored.
            self.wait_for_captains(Duration::from_secs(1)).await;
        }
    }

    /// SIGTERM to every Captain without waiting (the daemon is going away).
    pub fn terminate_all(&self) {
        self.signal_all(Signal::SIGTERM);
    }

    fn signal_all(&self, sig: Signal) {
        for c in self.captains.lock().unwrap().values() {
            signal_group(c.pgid, sig);
        }
    }

    /// Whether every Captain process exited within `timeout`.
    async fn wait_for_captains(&self, timeout: Duration) -> bool {
        let deadline = Instant::now() + timeout;
        // ponytail: 10 ms polling, a Notify if stop latency ever matters.
        while !self.captains.lock().unwrap().is_empty() {
            if Instant::now() >= deadline {
                return false;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        true
    }

    /// Frees a Target Repo for its next Task.
    fn release(&self, repo: &str) {
        self.busy.lock().unwrap().remove(repo);
    }

    /// After a Task's last Event: frees its repo and ends its log streams.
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

    /// A daemon `log {text}` Event.
    fn log_text(&self, id: i64, text: &str) {
        self.log(id, &event(json!({"type": "log", "text": text})));
    }

    /// A daemon-made `result {outcome, reason}` Event, then that status. `check_issue`:
    /// the Captain's stream can't be trusted, so the hand-back checks the live issue
    /// whatever the stored claim (Frontend Protocol Failures).
    fn end(&self, id: i64, status: Status, reason: &str, check_issue: bool) {
        let result = json!({"type": "result", "outcome": status.as_str(), "reason": reason});
        self.log(id, &event(result));
        self.set_status(id, status, Some(reason), None, check_issue);
    }

    /// Fails a Task whose stored claim is trusted.
    fn fail(&self, id: i64, reason: &str) {
        self.end(id, Status::Failed, reason, false);
    }

    /// Stores a Task's new status and broadcasts the whole Task.
    fn set_status(&self, id: i64, status: Status, reason: Option<&str>, pr_url: Option<&str>, check_issue: bool) {
        let res = self
            .store
            .lock()
            .unwrap()
            .set_status(id, status, reason, pr_url, check_issue);
        match res {
            Ok(task) => {
                let _ = self.tasks.send(task);
            }
            Err(e) => eprintln!("task {id}: storing status {}: {e:#}", status.as_str()),
        }
    }

    fn set_claimed(&self, id: i64) {
        if let Err(e) = self.store.lock().unwrap().set_claimed(id) {
            eprintln!("task {id}: storing the claim: {e:#}");
        }
    }

    /// Ends a Task as its Captain's `result` Event says.
    fn record_result(&self, id: i64, result: &Value) {
        let reason = result["reason"].as_str();
        let outcome = result["outcome"].as_str();
        match outcome.map(str::parse) {
            Some(Ok(s @ (Status::PrOpened | Status::Blocked))) => {
                self.set_status(id, s, reason, result["pr"].as_str(), false)
            }
            Some(Ok(Status::Failed)) => {
                let reason = reason.unwrap_or("the Captain failed without a reason");
                self.set_status(id, Status::Failed, Some(reason), None, false)
            }
            _ => {
                let reason = format!("unknown result outcome {outcome:?}");
                self.set_status(id, Status::Failed, Some(&reason), None, false)
            }
        }
    }

    /// Runs the hand-back a Task still owes, if any, and logs what it did. Blocking (`gh`).
    fn hand_back(&self, id: i64) {
        let pending = self.store.lock().unwrap().pending_hand_back(id);
        let (task, ending) = match pending {
            Ok(Some(p)) => p,
            Ok(None) => return,
            Err(e) => return eprintln!("task {id}: reading its hand-back: {e:#}"),
        };
        let line = self.gh.hand_back(&task.repo, task.issue, &ending);
        self.log_text(id, &line.unwrap_or_else(|e| e));
        if let Err(e) = self.store.lock().unwrap().hand_back_done(id) {
            eprintln!("task {id}: storing its hand-back: {e:#}");
        }
    }

    /// Spawns the Captain process for a `starting` Task and supervises it in the
    /// background. A spawn failure fails the Task.
    fn start_captain(self: &Arc<Self>, task: &Task) {
        let factory = &self.config.factory;
        let tsx = factory.join("node_modules/.bin/tsx");
        let mut cmd = tokio::process::Command::new(&tsx);
        cmd.args(["--env-file=.env", "src/main.ts", &task.repo])
            .arg(task.issue.to_string())
            .args(["--events", "--signature", SIGNATURE])
            .current_dir(factory)
            .process_group(0)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        if let Some(p) = &self.gh.path {
            cmd.env("PATH", p);
        }
        // SAFETY: the closure runs in the forked child before exec; prctl is async-signal-safe
        // and allocates nothing. PDEATHSIG fires when the spawning *thread* exits: this runs on
        // a runtime worker, never on a short-lived `spawn_blocking` thread.
        #[allow(unsafe_code)] // `pre_exec` has no safe alternative; the workspace's one unsafe block
        unsafe {
            cmd.pre_exec(|| Ok(nix::sys::prctl::set_pdeathsig(Signal::SIGTERM)?));
        }
        match cmd.spawn() {
            Ok(child) => {
                let pgid = child.id().expect("not yet waited") as i32;
                let captain = Captain { pgid, canceled: false };
                self.captains.lock().unwrap().insert(task.id, captain);
                tokio::spawn(self.clone().supervise(task.clone(), child));
            }
            Err(e) => {
                self.fail(
                    task.id,
                    &format!("could not start the Captain ({}): {e}", tsx.display()),
                );
                self.finish(task);
            }
        }
    }

    /// Follows the Captain: the first stdout line must be a v1 `version` line, else the
    /// Captain is killed and the Task fails. A stdout that ends with no line at all means
    /// the factory never started: the Captain is killed if still running and the Task
    /// fails on exit, with no hand-back. Then every stdout Event is logged, the first
    /// `text`/`toolCall` → `working`, `result` → its outcome. A malformed stdout line is
    /// logged, the Captain killed and the Task failed; a stdout that ends without a
    /// `result` gets the Captain killed and the Task failed on exit. Both check the live
    /// issue for a hand-back, as a cancel does. After the `result` (or a failure),
    /// stdout is drained unread and the exit code doesn't count; stderr lines are logged
    /// as `log {text}` until the process exits. Then: the daemon's own `result` if the
    /// Captain sent none, the hand-back if one is owed, and the repo is released.
    async fn supervise(self: Arc<Self>, task: Task, mut child: Child) {
        let id = task.id;
        let pgid = child.id().expect("not yet waited") as i32;
        // Rejects the Captain: the version check failed.
        let reject = |why: &str| {
            self.kill(id, pgid);
            let check = format!("check #{}: a slow kill can land after the claim", task.issue);
            self.fail(id, &format!("{why}; {check}"));
        };
        // Kills the Captain and fails the Task: the stream broke after the version line
        // (Frontend Protocol Failures).
        let fail_untrusted = |why: &str| {
            self.kill(id, pgid);
            self.end(id, Status::Failed, why, true);
        };
        // A cancel or stop is killing the Captain: its stream ending is not the factory's fault.
        let being_killed = || {
            let canceled = self.captains.lock().unwrap().get(&id).is_some_and(|c| c.canceled);
            canceled || self.stopping.load(Ordering::SeqCst)
        };
        let mut versioned = false;
        // Byte segments, not `lines()`: a non-UTF-8 line must not stop the reading.
        let mut stdout = BufReader::new(child.stdout.take().unwrap()).split(b'\n');
        let mut stderr = BufReader::new(child.stderr.take().unwrap()).split(b'\n');
        let (mut stdout_open, mut stderr_open) = (true, true);
        let (mut working, mut claimed, mut has_result) = (false, false, false);
        // stdout ended after the version line with no `result`, not by a cancel or stop.
        let mut cut_short = false;
        while stdout_open || stderr_open {
            let (line, from_stdout) = tokio::select! {
                l = stdout.next_segment(), if stdout_open => (l, true),
                l = stderr.next_segment(), if stderr_open => (l, false),
            };
            let line = match line {
                Ok(Some(line)) => line,
                end => {
                    if !from_stdout {
                        stderr_open = false;
                        continue;
                    }
                    stdout_open = false;
                    if has_result || being_killed() {
                        continue;
                    }
                    match end {
                        Err(e) if versioned => {
                            has_result = true;
                            fail_untrusted(&format!("reading the Captain's stdout failed: {e}"));
                        }
                        Err(e) => {
                            has_result = true;
                            reject(&format!("reading the Captain's stdout failed: {e}"));
                        }
                        // No stdout at all: the factory never started (Frontend Protocol
                        // Failures). After the version line: stdout ended without a result.
                        // Either way kill it in case it's still running; the exit says how.
                        Ok(_) => {
                            cut_short = versioned;
                            self.kill(id, pgid);
                        }
                    }
                    continue;
                }
            };
            if has_result && from_stdout {
                continue; // keep draining so the Captain never blocks on a full pipe
            }
            let line = String::from_utf8_lossy(&line);
            if from_stdout && !versioned {
                versioned = true;
                if let Err(why) = check_version(&line) {
                    has_result = true;
                    reject(&why);
                    continue;
                }
            }
            // An Event is a stdout JSON object with a string `type`; stderr lines are `log` lines.
            let parsed = match serde_json::from_str::<Value>(&line) {
                Ok(Value::Object(e)) if from_stdout && e.get("type").is_some_and(Value::is_string) => e,
                _ => {
                    self.log_text(id, &line);
                    // A malformed stdout line: stop interpreting stdout, unless a cancel or
                    // stop's kill just cut the line short.
                    if from_stdout && !being_killed() {
                        has_result = true;
                        let cut: String = line.chars().take(REASON_LINE_CHARS).collect();
                        let more = if cut.len() < line.len() { "…" } else { "" };
                        fail_untrusted(&format!("malformed stdout line: {cut}{more}"));
                    }
                    continue;
                }
            };
            self.log(id, &parsed);
            let parsed = Value::Object(parsed);
            match parsed["type"].as_str() {
                Some("text" | "toolCall") if !working => {
                    working = true;
                    self.set_status(id, Status::Working, None, None, false);
                }
                Some("claim") if parsed["claimed"] == true && !claimed => {
                    claimed = true;
                    self.set_claimed(id);
                }
                Some("result") => {
                    has_result = true;
                    self.record_result(id, &parsed);
                }
                _ => {}
            }
        }
        let exit = child.wait().await;
        // ponytail: the pgid stays in the map until here, so a cancel landing between the
        // reap and this removal signals a group that may be gone (ESRCH, harmless) — pid
        // reuse within that instant is the ceiling.
        let captain = self.captains.lock().unwrap().remove(&id);
        if self.stopping.load(Ordering::SeqCst) {
            return; // the next start's recovery ends the Task and hands it back
        }
        let how = match exit {
            Ok(s) => match (s.code(), s.signal()) {
                (Some(c), _) => c.to_string(),
                (_, Some(n)) => format!("by signal {n}"),
                _ => s.to_string(),
            },
            Err(e) => format!("(wait failed: {e})"),
        };
        if has_result {
            // The Captain's own result stands, even if it arrived during a cancel's grace.
        } else if cut_short {
            // Before any cancel: the stream had already failed.
            let reason = format!("stdout ended without a result; exited {how}");
            self.end(id, Status::Failed, &reason, true);
        } else if captain.is_some_and(|c| c.canceled) {
            self.end(id, Status::Canceled, "canceled by the developer", true);
        } else {
            self.fail(
                id,
                &format!("factory didn't start: exited {how} with no stdout; its stderr is in the log"),
            );
        }
        let me = self.clone();
        tokio::task::spawn_blocking(move || me.hand_back(id))
            .await
            .expect("hand_back panicked");
        // After the hand-back, so the repo's next Task never races it.
        self.finish(&task);
    }
}

/// The Signature the Captain starts its comments and PR bodies with.
const SIGNATURE: &str = "> [!NOTE]\n> ⚓ **[Tidepool Captain](https://github.com/tr3mulant/tidepool) at the helm**";

/// How much of a malformed stdout line its Task's reason quotes.
const REASON_LINE_CHARS: usize = 200;

/// Why a Captain whose first stdout line is no `version` line is rejected.
const NO_VERSION: &str = "no version line: factory older than protocol v1";

/// The Frontend Protocol check on a Captain's first stdout line: `Err` says why it's rejected.
fn check_version(line: &str) -> Result<(), String> {
    let v: Value = serde_json::from_str(line).unwrap_or_default();
    if v["type"] != "version" {
        return Err(NO_VERSION.into());
    }
    match v["protocol"].as_u64() {
        Some(1) => Ok(()),
        Some(major) => Err(format!("factory speaks Frontend Protocol v{major}; tidepool speaks v1")),
        None => Err(format!(
            "version line's protocol {} is not a major; tidepool speaks v1",
            v["protocol"]
        )),
    }
}

/// Signals a Captain's whole process group: tsx and the node child it runs.
/// Never the tsx pid alone: a killed tsx leaves its child running.
fn signal_group(pgid: i32, sig: Signal) {
    let _ = killpg(Pid::from_raw(pgid), sig); // ESRCH = the group is already gone
}

fn event(v: Value) -> Map<String, Value> {
    match v {
        Value::Object(m) => m,
        _ => unreachable!("an Event is a JSON object"),
    }
}
