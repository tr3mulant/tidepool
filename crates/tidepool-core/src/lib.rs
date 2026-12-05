//! Tasks, Captain supervision, the Event store and GitHub calls. No web framework here.

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::Command;

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

/// `tidepool.toml`. Read once at startup.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    /// Path to a sandcastle-factory checkout.
    pub factory: PathBuf,
    /// Target Repos, as `owner/repo`.
    pub repos: Vec<String>,
}

impl Config {
    pub fn load(path: &Path) -> Result<Config> {
        let text = std::fs::read_to_string(path)
            .with_context(|| format!("reading config {}", path.display()))?;
        toml::from_str(&text).with_context(|| format!("parsing config {}", path.display()))
    }
}

/// The SQLite store at `<data>/tidepool.db`.
pub struct Store {
    pub conn: rusqlite::Connection,
}

/// Schema migrations, applied in order; `PRAGMA user_version` counts how many ran.
const MIGRATIONS: &[&str] = &["
    CREATE TABLE tasks (
        id         INTEGER PRIMARY KEY AUTOINCREMENT,
        repo       TEXT NOT NULL,
        issue      INTEGER NOT NULL,
        issue_url  TEXT NOT NULL,
        title      TEXT NOT NULL,
        status     TEXT NOT NULL,
        reason     TEXT,
        pr_url     TEXT,
        claimed    INTEGER NOT NULL DEFAULT 0,
        created_at TEXT NOT NULL,
        updated_at TEXT NOT NULL
    );
    CREATE TABLE events (
        task_id INTEGER NOT NULL REFERENCES tasks(id),
        seq     INTEGER NOT NULL,
        ts      TEXT NOT NULL,
        type    TEXT NOT NULL,
        payload TEXT NOT NULL,
        PRIMARY KEY (task_id, seq)
    );
"];

impl Store {
    pub fn open(path: &Path) -> Result<Store> {
        let mut conn = rusqlite::Connection::open(path)
            .with_context(|| format!("opening {}", path.display()))?;
        let done: usize = conn.pragma_query_value(None, "user_version", |r| r.get(0))?;
        for (i, sql) in MIGRATIONS.iter().enumerate().skip(done) {
            let tx = conn.transaction()?;
            tx.execute_batch(sql)?;
            tx.pragma_update(None, "user_version", i + 1)?;
            tx.commit()?;
        }
        Ok(Store { conn })
    }

    /// Stores a new Task in `starting` for a freshly created issue.
    pub fn insert_task(&self, repo: &str, issue: &Issue, title: &str) -> Result<Task> {
        Ok(self.conn.query_row(
            "INSERT INTO tasks (repo, issue, issue_url, title, status, created_at, updated_at)
             VALUES (?1, ?2, ?3, ?4, 'starting',
                     strftime('%Y-%m-%dT%H:%M:%fZ'), strftime('%Y-%m-%dT%H:%M:%fZ'))
             RETURNING id, repo, issue, issue_url, title, status, reason, pr_url, created_at, updated_at",
            (repo, issue.number, &issue.url, title),
            task_row,
        )?)
    }

    /// Sets a Task's status, `reason` and `pr_url`; returns the updated Task.
    pub fn set_status(
        &self,
        id: i64,
        status: &str,
        reason: Option<&str>,
        pr_url: Option<&str>,
    ) -> Result<Task> {
        Ok(self.conn.query_row(
            "UPDATE tasks SET status = ?2, reason = ?3, pr_url = ?4,
                              updated_at = strftime('%Y-%m-%dT%H:%M:%fZ')
             WHERE id = ?1
             RETURNING id, repo, issue, issue_url, title, status, reason, pr_url, created_at, updated_at",
            (id, status, reason, pr_url),
            task_row,
        )?)
    }

    /// Records that a Task's Captain claimed its issue, so it is handed back if the Task fails.
    pub fn set_claimed(&self, id: i64) -> Result<()> {
        self.conn
            .execute("UPDATE tasks SET claimed = 1 WHERE id = ?1", [id])?;
        Ok(())
    }

    /// Tasks not yet ended (`starting`/`working`), each with whether its issue was claimed.
    pub fn unended(&self) -> Result<Vec<(Task, bool)>> {
        let mut stmt = self.conn.prepare(
            "SELECT id, repo, issue, issue_url, title, status, reason, pr_url, created_at, updated_at, claimed
             FROM tasks WHERE status IN ('starting', 'working') ORDER BY id",
        )?;
        let tasks = stmt
            .query_map((), |r| Ok((task_row(r)?, r.get(10)?)))?
            .collect::<rusqlite::Result<_>>()?;
        Ok(tasks)
    }

    /// One Task, if it exists.
    pub fn task(&self, id: i64) -> Result<Option<Task>> {
        use rusqlite::OptionalExtension;
        Ok(self
            .conn
            .query_row(
                "SELECT id, repo, issue, issue_url, title, status, reason, pr_url, created_at, updated_at
                 FROM tasks WHERE id = ?1",
                [id],
                task_row,
            )
            .optional()?)
    }

    /// Appends an Event (`{type, ts?, …payload}`) to a Task's log with the next `seq`;
    /// a missing `ts` becomes now. Returns the Event as the page sees it.
    pub fn append_event(&self, task_id: i64, event: &Map<String, Value>) -> Result<Value> {
        let mut payload = event.clone();
        let kind = match payload.remove("type") {
            Some(Value::String(t)) => t,
            other => anyhow::bail!("event type {other:?} is not a string"),
        };
        let ts = match payload.remove("ts") {
            Some(Value::String(ts)) => Some(ts),
            _ => None,
        };
        Ok(self.conn.query_row(
            "INSERT INTO events (task_id, seq, ts, type, payload)
             VALUES (?1, (SELECT COALESCE(MAX(seq), 0) + 1 FROM events WHERE task_id = ?1),
                     COALESCE(?2, strftime('%Y-%m-%dT%H:%M:%fZ')), ?3, ?4)
             RETURNING seq, ts, type, payload",
            (task_id, ts, kind, Value::Object(payload).to_string()),
            event_row,
        )?)
    }

    /// A Task's whole log, in `seq` order, as the page sees it.
    pub fn events(&self, task_id: i64) -> Result<Vec<Value>> {
        let mut stmt = self
            .conn
            .prepare("SELECT seq, ts, type, payload FROM events WHERE task_id = ?1 ORDER BY seq")?;
        let events = stmt
            .query_map([task_id], event_row)?
            .collect::<rusqlite::Result<_>>()?;
        Ok(events)
    }

    /// Every Task, oldest first.
    pub fn tasks(&self) -> Result<Vec<Task>> {
        let mut stmt = self.conn.prepare(
            "SELECT id, repo, issue, issue_url, title, status, reason, pr_url, created_at, updated_at
             FROM tasks ORDER BY id",
        )?;
        let tasks = stmt
            .query_map((), task_row)?
            .collect::<rusqlite::Result<_>>()?;
        Ok(tasks)
    }
}

/// A Task from a row of `id, repo, issue, issue_url, title, status, reason, pr_url, created_at, updated_at`.
fn task_row(r: &rusqlite::Row) -> rusqlite::Result<Task> {
    Ok(Task {
        id: r.get(0)?,
        repo: r.get(1)?,
        issue: r.get(2)?,
        issue_url: r.get(3)?,
        title: r.get(4)?,
        status: r.get(5)?,
        reason: r.get(6)?,
        pr_url: r.get(7)?,
        created_at: r.get(8)?,
        updated_at: r.get(9)?,
    })
}

/// An Event as the page sees it, `{seq, ts, type, …payload}`, from a row of `seq, ts, type, payload`.
fn event_row(r: &rusqlite::Row) -> rusqlite::Result<Value> {
    let payload: String = r.get(3)?;
    let mut event: Map<String, Value> = serde_json::from_str(&payload).map_err(|e| {
        rusqlite::Error::FromSqlConversionFailure(3, rusqlite::types::Type::Text, e.into())
    })?;
    event.insert("seq".into(), r.get::<_, i64>(0)?.into());
    event.insert("ts".into(), r.get::<_, String>(1)?.into());
    event.insert("type".into(), r.get::<_, String>(2)?.into());
    Ok(Value::Object(event))
}

/// A Task as the page sees it.
#[derive(Debug, Clone, Serialize)]
pub struct Task {
    pub id: i64,
    pub repo: String,
    pub issue: u64,
    pub issue_url: String,
    pub title: String,
    pub status: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pr_url: Option<String>,
    pub created_at: String,
    pub updated_at: String,
}

/// Issue title for a message: its first non-blank line, cut to GitHub's 256-char limit.
pub fn issue_title(message: &str) -> String {
    let line = message.lines().map(str::trim).find(|l| !l.is_empty());
    line.unwrap_or_default().chars().take(256).collect()
}

pub struct Issue {
    pub number: u64,
    pub url: String,
}

/// `gh issue create` labelled `ready-for-agent`. `path` is PATH for `gh` (`None` inherits).
/// On failure the error is gh's stderr (or what went wrong running it).
pub fn create_issue(
    path: Option<&OsString>,
    repo: &str,
    title: &str,
    body: &str,
) -> std::result::Result<Issue, String> {
    let stdout = gh(
        path,
        &[
            "issue",
            "create",
            "--repo",
            repo,
            "--title",
            title,
            "--body",
            body,
            "--label",
            "ready-for-agent",
        ],
    )?;
    // gh prints the new issue's URL as its last line.
    let url = stdout.lines().last().unwrap_or_default().trim().to_string();
    let number = url.rsplit('/').next().and_then(|n| n.parse().ok());
    let number = number.ok_or_else(|| format!("gh printed no issue URL: {stdout:?}"))?;
    Ok(Issue { number, url })
}

/// Runs `gh` and returns its stdout; the error is gh's stderr (or what went wrong running it).
fn gh(path: Option<&OsString>, args: &[&str]) -> std::result::Result<String, String> {
    let mut cmd = Command::new("gh");
    cmd.args(args);
    if let Some(p) = path {
        cmd.env("PATH", p);
    }
    let out = cmd.output().map_err(|e| format!("running gh: {e}"))?;
    if !out.status.success() {
        let err = String::from_utf8_lossy(&out.stderr).trim().to_string();
        return Err(if err.is_empty() {
            format!("gh {}", out.status)
        } else {
            err
        });
    }
    Ok(String::from_utf8_lossy(&out.stdout).into_owned())
}

/// `gh` whose stdout is JSON.
fn gh_json(path: Option<&OsString>, args: &[&str]) -> std::result::Result<Value, String> {
    let out = gh(path, args)?;
    serde_json::from_str(&out).map_err(|e| format!("gh printed no JSON ({e}): {out}"))
}

/// How a claimed Task ended, for its hand-back comment.
pub struct Ending<'a> {
    /// `failed` or `cancelled`.
    pub outcome: &'a str,
    pub reason: &'a str,
    /// Claude's usage-limit reset time, as the Captain reported it.
    pub resets: Option<&'a str>,
    /// The Captain's one-liner about work left on disk.
    pub kept: Option<&'a str>,
}

/// Hands a claimed issue back to the developer, checking the guards first: an open
/// `agent/issue-<n>` PR → comment only, the issue stays claimed; no `agent:working` →
/// untouched. Otherwise unassign, swap `agent:working` for `ready-for-human` and comment
/// how the run ended. Returns a line for the Task log; `Err` names the failed step and
/// the manual fix. Never retried.
pub fn hand_back(
    path: Option<&OsString>,
    repo: &str,
    issue: u64,
    end: &Ending,
) -> std::result::Result<String, String> {
    let n = issue.to_string();
    let o = end.outcome;
    let mut why = format!("The run {o}.\n\nReason: {}", end.reason);
    if let Some(r) = end.resets {
        why += &format!("\nUsage limit resets {r}.");
    }
    if let Some(k) = end.kept {
        why += &format!("\nKept: {k}");
    }
    let failed = |step: &str, fix: &str, e: String| {
        format!("handing #{issue} back failed at {step}: {e}\nFix by hand: {fix}")
    };
    let release = format!(
        "unassign #{issue}, remove agent:working, add ready-for-human, and comment why the run {o}."
    );
    let comment = |body: String| {
        gh(
            path,
            &["issue", "comment", &n, "--repo", repo, "--body", &body],
        )
        .map_err(|e| {
            let fix = format!("comment on #{issue} why the run {o}: {}", end.reason);
            failed("commenting", &fix, e)
        })
    };

    let branch = format!("agent/issue-{issue}");
    let prs = gh_json(
        path,
        &[
            "pr",
            "list",
            "--repo",
            repo,
            "--head",
            &branch,
            "--state",
            "open",
            "--json",
            "url,headRepositoryOwner",
        ],
    )
    .map_err(|e| failed("checking for an open PR", &release, e))?;
    // --head also matches forks' branches of that name; only the Target Repo's own counts.
    let owner = repo.split('/').next().unwrap_or_default();
    let open = prs.as_array().into_iter().flatten().find(|pr| {
        pr["headRepositoryOwner"]["login"]
            .as_str()
            .is_some_and(|l| l.eq_ignore_ascii_case(owner))
    });
    if let Some(pr) = open {
        let url = pr["url"].as_str().unwrap_or_default();
        comment(format!("Left claimed: PR {url} is open. {why}"))?;
        return Ok(format!("left #{issue} claimed: PR {url} is open"));
    }

    let issue_json = gh_json(
        path,
        &["issue", "view", &n, "--repo", repo, "--json", "labels"],
    )
    .map_err(|e| failed("reading its labels", &release, e))?;
    let labels = issue_json["labels"].as_array().into_iter().flatten();
    if !labels.into_iter().any(|l| l["name"] == "agent:working") {
        return Ok(format!(
            "left #{issue} untouched: it no longer has agent:working"
        ));
    }

    gh(
        path,
        &[
            "issue",
            "edit",
            &n,
            "--repo",
            repo,
            "--remove-assignee",
            "@me",
            "--remove-label",
            "agent:working",
            "--add-label",
            "ready-for-human",
        ],
    )
    .map_err(|e| failed("unassigning and relabelling", &release, e))?;
    let why = why.replacen("The run", "the run", 1);
    comment(format!("Handed back: {why}"))?;
    Ok(format!(
        "handed #{issue} back: unassigned, removed agent:working, added ready-for-human"
    ))
}
