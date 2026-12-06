//! GitHub calls, through the developer's own `gh`.

use std::ffi::OsString;
use std::process::Command;

use serde_json::Value;

use crate::Status;

/// The Harbor Log header: every comment tidepool posts starts with it, so readers can tell
/// it from the developer's own words.
const HARBOR_LOG: &str = "> [!NOTE]\n> 🌊 **[tidepool](https://github.com/tr3mulant/tidepool) harbor log**";

/// The `gh` CLI, run with `path` as PATH (`None` inherits the daemon's).
/// Errors are gh's stderr (or what went wrong running it).
#[derive(Debug)]
pub struct Gh {
    pub path: Option<OsString>,
}

#[derive(Debug)]
pub struct Issue {
    pub number: u64,
    pub url: String,
}

/// How a claimed Task ended, for its hand-back comment.
#[derive(Debug)]
pub struct Ending {
    /// `failed` or `canceled`.
    pub outcome: Status,
    pub reason: String,
    /// Claude's usage-limit reset time, as the Captain reported it.
    pub resets: Option<String>,
    /// The Captain's one-liner about work left on disk.
    pub kept: Option<String>,
}

impl Gh {
    /// Runs `gh` and returns its stdout.
    fn run(&self, args: &[&str]) -> Result<String, String> {
        let mut cmd = Command::new("gh");
        cmd.args(args);
        if let Some(p) = &self.path {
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
    fn json(&self, args: &[&str]) -> Result<Value, String> {
        let out = self.run(args)?;
        serde_json::from_str(&out).map_err(|e| format!("gh printed no JSON ({e}): {out}"))
    }

    /// `gh issue create` labeled `ready-for-agent`, under the developer's account.
    ///
    /// # Errors
    /// gh fails or prints no issue URL.
    pub fn create_issue(&self, repo: &str, title: &str, body: &str) -> Result<Issue, String> {
        let stdout = self.run(&[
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
        ])?;
        // gh prints the new issue's URL as its last line.
        let url = stdout.lines().last().unwrap_or_default().trim().to_string();
        let number = url.rsplit('/').next().and_then(|n| n.parse().ok());
        let number = number.ok_or_else(|| format!("gh printed no issue URL: {stdout:?}"))?;
        Ok(Issue { number, url })
    }

    /// Hands a claimed issue back to the developer, checking the guards first: an open
    /// `agent/issue-<n>` PR → comment only, the issue stays claimed; no `agent:working` →
    /// untouched. Otherwise unassign whoever holds it (the factory claims under its own
    /// account, so not `@me`), swap `agent:working` for `ready-for-human` and comment how
    /// the Task ended. Returns a line for the Task log; `Err` names the failed step and
    /// the manual fix. Never retried.
    ///
    /// # Errors
    /// A gh step failed; the message names it and the manual fix.
    pub fn hand_back(&self, repo: &str, issue: u64, end: &Ending) -> Result<String, String> {
        let number = issue.to_string();
        let ended = match end.outcome {
            Status::Canceled => "was canceled",
            _ => "failed",
        };
        let resets = end.resets.as_ref().map(|r| format!("\nUsage limit resets {r}."));
        let kept = end.kept.as_ref().map(|k| format!("\nKept: {k}"));
        let details = format!(
            "Reason: {}{}{}",
            end.reason,
            resets.unwrap_or_default(),
            kept.unwrap_or_default()
        );
        let failed = |step: &str, fix: &str, e: String| {
            format!("handing #{issue} back failed at {step}: {e}\nFix by hand: {fix}")
        };
        let release =
            format!("unassign #{issue}, remove agent:working, add ready-for-human, and comment why the Task {ended}.");
        let comment = |body: String| {
            let body = format!("{HARBOR_LOG}\n\n{body}");
            self.run(&["issue", "comment", &number, "--repo", repo, "--body", &body])
                .map_err(|e| {
                    let fix = format!("comment on #{issue} why the Task {ended}: {}", end.reason);
                    failed("commenting", &fix, e)
                })
        };

        let branch = format!("agent/issue-{issue}");
        let prs = self
            .json(&[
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
            ])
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
            comment(format!(
                "Left claimed: PR {url} is open. The Task {ended}.\n\n{details}"
            ))?;
            return Ok(format!("left #{issue} claimed: PR {url} is open"));
        }

        let state = self
            .json(&["issue", "view", &number, "--repo", repo, "--json", "labels,assignees"])
            .map_err(|e| failed("reading its labels", &release, e))?;
        let names = |list: &str, key: &str| -> Vec<String> {
            let items = state[list].as_array().into_iter().flatten();
            items.filter_map(|i| i[key].as_str().map(String::from)).collect()
        };
        if !names("labels", "name").iter().any(|l| l == "agent:working") {
            return Ok(format!("left #{issue} untouched: it no longer has agent:working"));
        }

        let assignees = names("assignees", "login").join(",");
        let mut edit = vec!["issue", "edit", &number, "--repo", repo];
        if !assignees.is_empty() {
            edit.extend(["--remove-assignee", &assignees]);
        }
        edit.extend(["--remove-label", "agent:working", "--add-label", "ready-for-human"]);
        self.run(&edit)
            .map_err(|e| failed("unassigning and relabeling", &release, e))?;
        comment(format!("Handed back: the Task {ended}.\n\n{details}"))?;
        Ok(format!(
            "handed #{issue} back: unassigned, removed agent:working, added ready-for-human"
        ))
    }
}
