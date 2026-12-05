//! Tasks, Captain supervision, the Event store, GitHub calls, the per-repo lock and
//! startup recovery. No web framework here: `tidepoold` is a thin HTTP layer over [`Tidepool`].

use std::path::{Path, PathBuf};
use std::str::FromStr;

use anyhow::{Context, Result};
use rusqlite::types::{FromSql, FromSqlError, FromSqlResult, ToSql, ToSqlOutput, ValueRef};
use serde::{Deserialize, Serialize};

mod gh;
mod store;
mod tidepool;

pub use gh::{Ending, Gh, Issue};
pub use store::Store;
pub use tidepool::{Cancel, CreateError, LogItem, Tidepool};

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

/// A Task's status: `starting` → `working` → one terminal status.
/// Serialised (JSON and DB) as its snake_case name.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Status {
    Starting,
    Working,
    PrOpened,
    Blocked,
    Failed,
    Cancelled,
}

impl Status {
    pub fn as_str(self) -> &'static str {
        match self {
            Status::Starting => "starting",
            Status::Working => "working",
            Status::PrOpened => "pr_opened",
            Status::Blocked => "blocked",
            Status::Failed => "failed",
            Status::Cancelled => "cancelled",
        }
    }

    /// A terminal status.
    pub fn is_ended(self) -> bool {
        !matches!(self, Status::Starting | Status::Working)
    }

    /// A claimed Task ending this way hands its issue back.
    fn needs_hand_back(self) -> bool {
        matches!(self, Status::Failed | Status::Cancelled)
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
            "cancelled" => Status::Cancelled,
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
        v.as_str()?
            .parse()
            .map_err(|e: String| FromSqlError::Other(e.into()))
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
