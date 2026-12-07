//! Hand-back: a claimed Task that fails or is canceled gives its issue back to the developer.
//! An ending without the Captain's own `result` checks the live issue whatever the stored claim.

mod common;

use std::time::{Duration, Instant};

use axum::Router;
use axum::body::Body;
use axum::http::{Request, StatusCode};
use common::{HARBOR_LOG, Harness, REPO, UNTIL_TERM, authed, send, sse};
use serde_json::{Value, json};

const CLAIM: &str = r#"echo '{"type":"claim","ts":"t","issue":7,"claimed":true}'"#;
const FAILED: &str = r#"echo '{"type":"result","ts":"t","outcome":"failed","reason":"usage limit hit","resets":"3pm (UTC)","resetsAt":"2026-12-05T15:00:00Z","kept":"2 unpushed commits on agent/issue-7"}'"#;

/// `gh`: issue create → issue 7, `pr list` → `prs`, `issue view` → `issue` (JSON), anything
/// `auth status` (preflight) → ok, anything else → `rest` (a shell snippet; `exit 0` succeeds).
fn gh(h: &Harness, prs: &str, issue: &str, rest: &str) {
    h.gh_script(&format!(
        r#"case "$1 $2" in
  "issue create") echo https://github.com/acme/widgets/issues/7 ;;
  "pr list") echo '{prs}' ;;
  "issue view") echo '{issue}' ;;
  "auth status") ;;
  *) {rest} ;;
esac"#
    ));
}

/// Claimed by the factory's own account, not the developer's.
const WORKING_LABELS: &str = r#"{"labels":[{"name":"agent:working"}],"assignees":[{"login":"sandcastle-bot"}]}"#;

/// The factory runs `body` for the first Task only; later Tasks end `blocked` at once,
/// so [`settle`] adds no hand-back of its own.
fn captain(h: &Harness, body: &str) {
    let blocked = r#"echo '{"type":"result","ts":"t","outcome":"blocked"}'"#;
    h.factory_scenario(&format!("[ -e ran ] && {{ {blocked}; exit 0; }}\ntouch ran\n{body}"));
}

async fn create(r: &Router) -> (StatusCode, Value) {
    let req = Request::post("/api/tasks")
        .header("content-type", "application/json")
        .body(Body::from(json!({"repo": REPO, "message": "Fix it"}).to_string()))
        .unwrap();
    let (status, text) = send(r, req).await;
    (status, serde_json::from_str(&text).unwrap())
}

/// Waits until the first Task's post-exit work (hand-back included) is done: the repo is
/// released only after it, so a second Task gets in.
async fn settle(r: &Router) {
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        match create(r).await {
            (StatusCode::CREATED, _) => return,
            (StatusCode::CONFLICT, _) if Instant::now() < deadline => {
                tokio::time::sleep(Duration::from_millis(20)).await
            }
            other => panic!("{other:?}"),
        }
    }
}

/// Runs one Task to completion and settles; returns it as it ended and its whole log.
async fn one_task(h: &Harness) -> (Value, Vec<Value>) {
    let r = authed(&h.start()).await;
    let (status, task) = create(&r).await;
    assert_eq!(status, StatusCode::CREATED, "{task}");
    settle(&r).await;
    let mut s = sse(&r, "/api/tasks/stream").await;
    let snapshot = s.next().await.data;
    let ended = snapshot["tasks"][0].clone();
    assert_eq!(ended["id"], task["id"]);
    let mut s = sse(&r, &format!("/api/tasks/{}/events", task["id"])).await;
    let mut events = Vec::new();
    loop {
        let f = s.next().await;
        if f.event == "end" {
            return (ended, events);
        }
        events.push(f.data);
    }
}

/// `gh` calls other than `issue create`.
fn hand_back_calls(h: &Harness) -> Vec<Vec<String>> {
    let calls = h.gh_calls().into_iter();
    calls.filter(|c| c[..2] != ["issue", "create"]).collect()
}

fn args(s: &[&str]) -> Vec<String> {
    s.iter().map(|s| s.to_string()).collect()
}

const PR_LIST: &[&str] = &[
    "pr",
    "list",
    "--repo",
    REPO,
    "--head",
    "agent/issue-7",
    "--state",
    "open",
    "--json",
    "url,headRepositoryOwner",
];
const LABELS: &[&str] = &["issue", "view", "7", "--repo", REPO, "--json", "labels,assignees"];
const RELEASE: &[&str] = &[
    "issue",
    "edit",
    "7",
    "--repo",
    REPO,
    "--remove-assignee",
    "sandcastle-bot",
    "--remove-label",
    "agent:working",
    "--add-label",
    "ready-for-human",
];

fn comment(body: &str) -> Vec<String> {
    let body = format!("{HARBOR_LOG}\n\n{body}");
    args(&["issue", "comment", "7", "--repo", REPO, "--body", &body])
}

/// The daemon's `log` lines.
fn logs(events: &[Value]) -> Vec<&str> {
    let logs = events.iter().filter(|e| e["type"] == "log");
    logs.map(|e| e["text"].as_str().unwrap()).collect()
}

#[tokio::test]
async fn a_failed_claimed_task_hands_its_issue_back_with_resets_and_kept() {
    let h = Harness::new();
    gh(&h, "[]", WORKING_LABELS, "exit 0");
    captain(&h, &format!("{CLAIM}\n{FAILED}"));
    let (task, events) = one_task(&h).await;

    assert_eq!(task["status"], "failed");
    assert_eq!(
        hand_back_calls(&h),
        [
            args(PR_LIST),
            args(LABELS),
            args(RELEASE),
            comment(
                "Handed back: the Task failed.\n\n\
                 Reason: usage limit hit\n\
                 Usage limit resets 3pm (UTC).\n\
                 Kept: 2 unpushed commits on agent/issue-7"
            ),
        ]
    );
    assert_eq!(
        logs(&events),
        ["handed #7 back: unassigned, removed agent:working, added ready-for-human"]
    );
}

#[tokio::test]
async fn a_canceled_claimed_task_hands_its_issue_back() {
    let h = Harness::new();
    // Nobody assigned: the edit names no one to unassign.
    let issue = r#"{"labels":[{"name":"agent:working"}],"assignees":[]}"#;
    gh(&h, "[]", issue, "exit 0");
    captain(&h, &format!("{CLAIM}\ntrap 'exit 0' TERM\n{UNTIL_TERM}"));
    let r = authed(&h.start()).await;
    let mut s = sse(&r, "/api/tasks/stream").await;
    s.next().await;
    let (_, task) = create(&r).await;
    s.next().await;
    // The claim is in the log before canceling.
    let mut e = sse(&r, &format!("/api/tasks/{}/events", task["id"])).await;
    assert_eq!(e.next().await.data["type"], "version");
    assert_eq!(e.next().await.data["type"], "claim");
    let cancel = Request::post(format!("/api/tasks/{}/cancel", task["id"]))
        .body(Body::empty())
        .unwrap();
    assert_eq!(send(&r, cancel).await.0, StatusCode::ACCEPTED);
    settle(&r).await;

    assert_eq!(
        hand_back_calls(&h),
        [
            args(PR_LIST),
            args(LABELS),
            args(&[
                "issue",
                "edit",
                "7",
                "--repo",
                REPO,
                "--remove-label",
                "agent:working",
                "--add-label",
                "ready-for-human",
            ]),
            comment("Handed back: the Task was canceled.\n\nReason: canceled by the developer"),
        ]
    );
}

#[tokio::test]
async fn an_open_pr_leaves_the_issue_claimed_with_a_comment() {
    let h = Harness::new();
    let pr = r#"[{"url":"https://github.com/acme/widgets/pull/9","headRepositoryOwner":{"login":"acme"}}]"#;
    gh(&h, pr, WORKING_LABELS, "exit 0");
    captain(&h, &format!("{CLAIM}\n{FAILED}"));
    let (task, events) = one_task(&h).await;

    assert_eq!(task["status"], "failed");
    assert_eq!(
        hand_back_calls(&h),
        [
            args(PR_LIST),
            comment(
                "Left claimed: PR https://github.com/acme/widgets/pull/9 is open. The Task failed.\n\n\
                 Reason: usage limit hit\n\
                 Usage limit resets 3pm (UTC).\n\
                 Kept: 2 unpushed commits on agent/issue-7"
            ),
        ]
    );
    assert_eq!(
        logs(&events),
        ["left #7 claimed: PR https://github.com/acme/widgets/pull/9 is open"]
    );
}

#[tokio::test]
async fn an_open_pr_from_a_fork_does_not_count() {
    let h = Harness::new();
    let pr = r#"[{"url":"https://github.com/acme/widgets/pull/9","headRepositoryOwner":{"login":"someone"}}]"#;
    gh(&h, pr, WORKING_LABELS, "exit 0");
    captain(&h, &format!("{CLAIM}\n{FAILED}"));
    one_task(&h).await;

    assert_eq!(hand_back_calls(&h)[2], args(RELEASE));
}

#[tokio::test]
async fn an_issue_without_agent_working_is_left_untouched() {
    let h = Harness::new();
    gh(
        &h,
        "[]",
        r#"{"labels":[{"name":"ready-for-human"}],"assignees":[]}"#,
        "exit 0",
    );
    captain(&h, &format!("{CLAIM}\n{FAILED}"));
    let (_, events) = one_task(&h).await;

    assert_eq!(hand_back_calls(&h), [args(PR_LIST), args(LABELS)]);
    assert_eq!(logs(&events), ["left #7 untouched: it no longer has agent:working"]);
}

#[tokio::test]
async fn an_unclaimed_task_never_touches_the_issue() {
    let h = Harness::new();
    gh(&h, "[]", WORKING_LABELS, "exit 0");
    captain(
        &h,
        &format!(
            "echo '{{\"type\":\"claim\",\"ts\":\"t\",\"issue\":7,\"claimed\":false,\"reason\":\"assigned\"}}'\n{FAILED}"
        ),
    );
    let (task, events) = one_task(&h).await;

    assert_eq!(task["status"], "failed");
    assert_eq!(hand_back_calls(&h), Vec::<Vec<String>>::new());
    assert_eq!(logs(&events), Vec::<&str>::new());
}

#[tokio::test]
async fn a_blocked_task_is_not_handed_back() {
    let h = Harness::new();
    gh(&h, "[]", WORKING_LABELS, "exit 0");
    captain(
        &h,
        &format!("{CLAIM}\necho '{{\"type\":\"result\",\"ts\":\"t\",\"outcome\":\"blocked\"}}'"),
    );
    let (task, _) = one_task(&h).await;

    assert_eq!(task["status"], "blocked");
    assert_eq!(hand_back_calls(&h), Vec::<Vec<String>>::new());
}

#[tokio::test]
async fn a_failed_hand_back_is_logged_with_the_manual_fix_and_keeps_the_status() {
    let h = Harness::new();
    gh(&h, "[]", WORKING_LABELS, "echo 'HTTP 403: forbidden' >&2; exit 1");
    captain(&h, &format!("{CLAIM}\n{FAILED}"));
    let (task, events) = one_task(&h).await;

    // Not retried: one edit, no comment.
    assert_eq!(hand_back_calls(&h), [args(PR_LIST), args(LABELS), args(RELEASE)]);
    assert_eq!(task["status"], "failed");
    assert_eq!(task["reason"], "usage limit hit");
    assert_eq!(
        logs(&events),
        [
            "handing #7 back failed at unassigning and relabeling: HTTP 403: forbidden\n\
          Fix by hand: unassign #7, remove agent:working, add ready-for-human, and comment why the Task failed."
        ]
    );
}

#[tokio::test]
async fn a_live_viewer_sees_the_hand_back_line_before_end() {
    let h = Harness::new();
    gh(&h, "[]", WORKING_LABELS, "exit 0");
    // Fails only once the test is watching live.
    captain(
        &h,
        &format!("{CLAIM}\nwhile [ ! -e go ]; do sleep 0.01; done\n{FAILED}"),
    );
    let r = authed(&h.start()).await;
    let (_, task) = create(&r).await;
    let mut s = sse(&r, &format!("/api/tasks/{}/events", task["id"])).await;
    assert_eq!(s.next().await.data["type"], "version");
    assert_eq!(s.next().await.data["type"], "claim");
    std::fs::write(h.factory.join("go"), "").unwrap();

    let mut frames = Vec::new();
    while let Some(f) = s.read().await {
        let kind = f.data["type"].as_str().unwrap_or_default().to_string();
        frames.push(format!("{} {kind}", f.event));
    }
    assert_eq!(frames, ["event result", "event log", "end "]);
}

#[tokio::test]
async fn a_failed_comment_is_logged_with_the_manual_fix() {
    let h = Harness::new();
    gh(
        &h,
        "[]",
        WORKING_LABELS,
        r#"[ "$1 $2" = "issue comment" ] && { echo 'HTTP 502' >&2; exit 1; }; exit 0"#,
    );
    captain(&h, &format!("{CLAIM}\n{FAILED}"));
    let (_, events) = one_task(&h).await;

    assert_eq!(
        logs(&events),
        ["handing #7 back failed at commenting: HTTP 502\n\
          Fix by hand: comment on #7 why the Task failed: usage limit hit"]
    );
}

/// Never claimed as far as the store knows: a Captain that hangs unless killed, after `sh`.
fn unreported(sh: &str) -> String {
    format!("{sh}\ntrap 'exit 0' TERM\n{UNTIL_TERM}")
}

/// Runs one Task whose Captain plays `body` (canceled once its version line is in, if
/// `cancel`) against an issue whose open PRs are `prs` and whose state is `issue`;
/// returns the hand-back's `gh` calls as `<cmd> <sub>`.
async fn hand_back_of(body: &str, cancel: bool, prs: &str, issue: &str) -> Vec<String> {
    let h = Harness::new();
    gh(&h, prs, issue, "exit 0");
    captain(&h, body);
    let r = authed(&h.start()).await;
    let (_, task) = create(&r).await;
    if cancel {
        let mut e = sse(&r, &format!("/api/tasks/{}/events", task["id"])).await;
        assert_eq!(e.next().await.data["type"], "version");
        let req = Request::post(format!("/api/tasks/{}/cancel", task["id"]));
        assert_eq!(send(&r, req.body(Body::empty()).unwrap()).await.0, StatusCode::ACCEPTED);
    }
    settle(&r).await;
    hand_back_calls(&h).into_iter().map(|c| c[..2].join(" ")).collect()
}

#[tokio::test]
async fn an_ending_without_a_result_checks_the_live_issue_whatever_the_stored_claim() {
    let own_pr = r#"[{"url":"https://github.com/acme/widgets/pull/9","headRepositoryOwner":{"login":"acme"}}]"#;
    let not_working = r#"{"labels":[{"name":"ready-for-agent"}],"assignees":[]}"#;
    let endings = [
        ("malformed line", unreported("echo 'npm warn deprecated'"), false),
        ("stdout closed", unreported("exec >&-"), false),
        ("canceled", unreported(":"), true),
    ];
    for (ending, body, cancel) in &endings {
        let calls = hand_back_of(body, *cancel, "[]", WORKING_LABELS).await;
        assert_eq!(
            calls,
            ["pr list", "issue view", "issue edit", "issue comment"],
            "{ending}: handed back"
        );
        let calls = hand_back_of(body, *cancel, own_pr, WORKING_LABELS).await;
        assert_eq!(calls, ["pr list", "issue comment"], "{ending}: left claimed");
        let calls = hand_back_of(body, *cancel, "[]", not_working).await;
        assert_eq!(calls, ["pr list", "issue view"], "{ending}: untouched");
    }
}
