//! Tasks, Captain supervision, the Event store, GitHub calls, the per-repo lock and
//! startup recovery. No web framework here: `tidepoold` is a thin HTTP layer over [`Tidepool`].

use std::path::{Path, PathBuf};
use std::str::FromStr;

use rusqlite::types::{FromSql, FromSqlError, FromSqlResult, ToSql, ToSqlOutput, ValueRef};
use serde::{Deserialize, Serialize};

mod gh;
mod store;
mod tidepool;

pub use gh::{Ending, Gh, Issue};
pub use store::Store;
pub use tidepool::{Cancel, CreateError, LogItem, Tidepool};

/// What can go wrong in `tidepool-core`. Each message carries its cause's text.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("reading config {}: {err}", path.display())]
    ReadConfig { path: PathBuf, err: std::io::Error },
    #[error("parsing config {}: {err}", path.display())]
    ParseConfig { path: PathBuf, err: toml::de::Error },
    #[error("opening {}: {err}", path.display())]
    OpenStore { path: PathBuf, err: rusqlite::Error },
    #[error(transparent)]
    Sqlite(#[from] rusqlite::Error),
    #[error(transparent)]
    Json(#[from] serde_json::Error),
    #[error("event type {0} is not a string")]
    EventType(String),
}

pub type Result<T, E = Error> = std::result::Result<T, E>;

/// `tidepool.toml`. Read once at startup.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    /// Path to a sandcastle-factory checkout.
    pub factory: PathBuf,
    /// Target Repos, as `owner/repo`.
    pub repos: Vec<String>,
    /// Address to listen on, as `--listen` takes it. `--listen` overrides it.
    pub listen: Option<String>,
    /// Allow a non-loopback `listen`. `--allow-plaintext` turns it on regardless.
    #[serde(default)]
    pub allow_plaintext: bool,
    /// Base URL a browser reaches the daemon at, for the printed login link. `--url` overrides it.
    pub url: Option<String>,
}

impl Config {
    /// # Errors
    /// The file can't be read or isn't a valid config.
    pub fn load(path: &Path) -> Result<Config> {
        let path_buf = || path.to_path_buf();
        let text = std::fs::read_to_string(path).map_err(|err| Error::ReadConfig { path: path_buf(), err })?;
        toml::from_str(&text).map_err(|err| Error::ParseConfig { path: path_buf(), err })
    }
}

/// A Task's status: `starting` → `working` → one terminal status.
/// Serialized (JSON and DB) as its snake_case name.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Status {
    Starting,
    Working,
    PrOpened,
    Blocked,
    Failed,
    Canceled,
}

impl Status {
    pub fn as_str(self) -> &'static str {
        match self {
            Status::Starting => "starting",
            Status::Working => "working",
            Status::PrOpened => "pr_opened",
            Status::Blocked => "blocked",
            Status::Failed => "failed",
            Status::Canceled => "canceled",
        }
    }

    /// A terminal status.
    pub fn is_ended(self) -> bool {
        !matches!(self, Status::Starting | Status::Working)
    }

    /// A Task ending this way owes its issue a hand-back (see [`Store::set_status`]).
    fn needs_hand_back(self) -> bool {
        matches!(self, Status::Failed | Status::Canceled)
    }
}

impl FromStr for Status {
    type Err = String;
    fn from_str(s: &str) -> Result<Status, String> {
        Ok(match s {
            "starting" => Status::Starting,
            "working" => Status::Working,
            "pr_opened" => Status::PrOpened,
            "blocked" => Status::Blocked,
            "failed" => Status::Failed,
            "canceled" => Status::Canceled,
            _ => return Err(format!("unknown status {s:?}")),
        })
    }
}

impl ToSql for Status {
    fn to_sql(&self) -> rusqlite::Result<ToSqlOutput<'_>> {
        Ok(self.as_str().into())
    }
}

impl FromSql for Status {
    fn column_result(v: ValueRef<'_>) -> FromSqlResult<Status> {
        v.as_str()?.parse().map_err(|e: String| FromSqlError::Other(e.into()))
    }
}

/// A Task as the page sees it.
#[derive(Debug, Clone, Serialize)]
pub struct Task {
    pub id: i64,
    pub repo: String,
    pub issue: u64,
    pub issue_url: String,
    pub title: String,
    pub status: Status,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pr_url: Option<String>,
    pub created_at: String,
    pub updated_at: String,
}

/// Issue title for a message: its first non-blank line, cut to GitHub's 256-char limit.
fn issue_title(message: &str) -> String {
    let line = message.lines().map(str::trim).find(|l| !l.is_empty());
    line.unwrap_or_default().chars().take(256).collect()
}
