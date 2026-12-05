//! Tasks, Captain supervision, the Event store and GitHub calls. No web framework here.

use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use serde::Deserialize;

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
}
