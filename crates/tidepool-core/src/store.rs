//! The SQLite store at `<data>/tidepool.db`: Tasks and their Event logs.

use std::path::Path;

use rusqlite::OptionalExtension;
use serde_json::{Map, Value};

use crate::gh::{Ending, Issue};
use crate::{Error, Result, Status, Task};

#[derive(Debug)]
pub struct Store {
    conn: rusqlite::Connection,
}

/// Schema migrations, applied in order; `PRAGMA user_version` counts how many ran.
/// Append new ones; never edit one that has shipped.
const MIGRATIONS: &[&str] = &[
    "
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
",
    // A claimed Task that failed or was canceled still owes its issue a hand-back.
    "ALTER TABLE tasks ADD COLUMN hand_back_pending INTEGER NOT NULL DEFAULT 0;",
    // The canceled status, from its British spelling to American. Old `reason` text stays as history.
    "
    UPDATE tasks SET status = 'canceled' WHERE status = 'cancelled';
    UPDATE events SET payload = json_set(payload, '$.outcome', 'canceled')
        WHERE type = 'result' AND json_extract(payload, '$.outcome') = 'cancelled';
",
];

/// The columns [`task_row`] reads, in its order.
const TASK_COLS: &str = "id, repo, issue, issue_url, title, status, reason, pr_url, created_at, updated_at";

const NOW: &str = "strftime('%Y-%m-%dT%H:%M:%fZ')";

impl Store {
    /// Opens (creating if needed) and migrates the store.
    ///
    /// # Errors
    /// The file can't be opened or a migration fails.
    pub fn open(path: &Path) -> Result<Store> {
        let mut conn = rusqlite::Connection::open(path).map_err(|err| Error::OpenStore {
            path: path.to_path_buf(),
            err,
        })?;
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
    ///
    /// # Errors
    /// The store fails.
    pub fn insert_task(&self, repo: &str, issue: &Issue, title: &str) -> Result<Task> {
        Ok(self.conn.query_row(
            &format!(
                "INSERT INTO tasks (repo, issue, issue_url, title, status, created_at, updated_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, {NOW}, {NOW})
                 RETURNING {TASK_COLS}"
            ),
            (repo, issue.number, &issue.url, title, Status::Starting),
            task_row,
        )?)
    }

    /// Sets a Task's status, `reason` and `pr_url`; returns the updated Task.
    /// A Task that turns `failed` or `canceled` now owes a hand-back if it is claimed, or
    /// whatever its stored claim with `check_issue` (the claim may have landed unreported).
    ///
    /// # Errors
    /// The store fails.
    pub fn set_status(
        &self,
        id: i64,
        status: Status,
        reason: Option<&str>,
        pr_url: Option<&str>,
        check_issue: bool,
    ) -> Result<Task> {
        Ok(self.conn.query_row(
            &format!(
                "UPDATE tasks SET status = ?2, reason = ?3, pr_url = ?4, updated_at = {NOW},
                                  hand_back_pending = (claimed OR ?6) AND ?5
                 WHERE id = ?1
                 RETURNING {TASK_COLS}"
            ),
            (id, status, reason, pr_url, status.needs_hand_back(), check_issue),
            task_row,
        )?)
    }

    /// Records that a Task's Captain claimed its issue, so it is handed back if the Task fails.
    ///
    /// # Errors
    /// The store fails.
    pub fn set_claimed(&self, id: i64) -> Result<()> {
        self.conn.execute("UPDATE tasks SET claimed = 1 WHERE id = ?1", [id])?;
        Ok(())
    }

    /// Ids of the Tasks that still owe their issue a hand-back.
    ///
    /// # Errors
    /// The store fails.
    pub fn pending_hand_backs(&self) -> Result<Vec<i64>> {
        let mut stmt = self
            .conn
            .prepare("SELECT id FROM tasks WHERE hand_back_pending ORDER BY id")?;
        let ids = stmt.query_map((), |r| r.get(0))?;
        Ok(ids.collect::<rusqlite::Result<_>>()?)
    }

    /// The hand-back a Task still owes, if any: the Task and how it ended (`resets` and
    /// `kept` from its log's last `result`).
    ///
    /// # Errors
    /// The store fails.
    pub fn pending_hand_back(&self, id: i64) -> Result<Option<(Task, Ending)>> {
        let task = self
            .conn
            .query_row(
                &format!("SELECT {TASK_COLS} FROM tasks WHERE id = ?1 AND hand_back_pending"),
                [id],
                task_row,
            )
            .optional()?;
        let Some(task) = task else { return Ok(None) };
        let result: Option<String> = self
            .conn
            .query_row(
                "SELECT payload FROM events WHERE task_id = ?1 AND type = 'result'
                 ORDER BY seq DESC LIMIT 1",
                [id],
                |r| r.get(0),
            )
            .optional()?;
        let result: Value = serde_json::from_str(result.as_deref().unwrap_or("{}"))?;
        let field = |k: &str| result[k].as_str().map(String::from);
        let ending = Ending {
            outcome: task.status,
            reason: task.reason.clone().unwrap_or_default(),
            resets: field("resets"),
            kept: field("kept"),
        };
        Ok(Some((task, ending)))
    }

    /// The hand-back step ran (whatever it found); the Task owes nothing more.
    ///
    /// # Errors
    /// The store fails.
    pub fn hand_back_done(&self, id: i64) -> Result<()> {
        self.conn
            .execute("UPDATE tasks SET hand_back_pending = 0 WHERE id = ?1", [id])?;
        Ok(())
    }

    /// One Task, if it exists.
    ///
    /// # Errors
    /// The store fails.
    pub fn task(&self, id: i64) -> Result<Option<Task>> {
        Ok(self
            .conn
            .query_row(&format!("SELECT {TASK_COLS} FROM tasks WHERE id = ?1"), [id], task_row)
            .optional()?)
    }

    /// Every Task, oldest first.
    ///
    /// # Errors
    /// The store fails.
    pub fn tasks(&self) -> Result<Vec<Task>> {
        let mut stmt = self
            .conn
            .prepare(&format!("SELECT {TASK_COLS} FROM tasks ORDER BY id"))?;
        let tasks = stmt.query_map((), task_row)?;
        Ok(tasks.collect::<rusqlite::Result<_>>()?)
    }

    /// Appends an Event (`{type, ts?, …payload}`) to a Task's log with the next `seq`;
    /// a missing `ts` becomes now. Returns the Event as the page sees it.
    ///
    /// # Errors
    /// `type` isn't a string, or the store fails.
    pub fn append_event(&self, task_id: i64, event: &Map<String, Value>) -> Result<Value> {
        let mut payload = event.clone();
        let kind = match payload.remove("type") {
            Some(Value::String(t)) => t,
            other => return Err(Error::EventType(format!("{other:?}"))),
        };
        let ts = match payload.remove("ts") {
            Some(Value::String(ts)) => Some(ts),
            _ => None,
        };
        Ok(self.conn.query_row(
            &format!(
                "INSERT INTO events (task_id, seq, ts, type, payload)
                 VALUES (?1, (SELECT COALESCE(MAX(seq), 0) + 1 FROM events WHERE task_id = ?1),
                         COALESCE(?2, {NOW}), ?3, ?4)
                 RETURNING seq, ts, type, payload"
            ),
            (task_id, ts, kind, Value::Object(payload).to_string()),
            event_row,
        )?)
    }

    /// A Task's whole log, in `seq` order, as the page sees it.
    ///
    /// # Errors
    /// The store fails.
    pub fn events(&self, task_id: i64) -> Result<Vec<Value>> {
        let mut stmt = self
            .conn
            .prepare("SELECT seq, ts, type, payload FROM events WHERE task_id = ?1 ORDER BY seq")?;
        let events = stmt.query_map([task_id], event_row)?;
        Ok(events.collect::<rusqlite::Result<_>>()?)
    }
}

/// A Task from a row of [`TASK_COLS`].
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
    let mut event: Map<String, Value> = serde_json::from_str(&payload)
        .map_err(|e| rusqlite::Error::FromSqlConversionFailure(3, rusqlite::types::Type::Text, e.into()))?;
    event.insert("seq".into(), r.get::<_, i64>(0)?.into());
    event.insert("ts".into(), r.get::<_, String>(1)?.into());
    event.insert("type".into(), r.get::<_, String>(2)?.into());
    Ok(Value::Object(event))
}
