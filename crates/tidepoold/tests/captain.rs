mod common;

use axum::Router;
use axum::body::Body;
use axum::http::{Request, StatusCode};
use common::{Harness, REPO, Sse, authed, log, send, sse};
use serde_json::{Value, json};

/// A Harness whose `gh issue create` returns issue 7.
fn harness() -> Harness {
    let h = Harness::new();
    h.gh_script("echo https://github.com/acme/widgets/issues/7");
    h
}

/// Opens the Task stream, then sends a message; returns the stream and the new Task.
async fn send_message(r: &Router) -> (Sse, Value) {
    let mut s = sse(r, "/api/tasks/stream").await;
    assert_eq!(s.next().await.event, "snapshot");
    let req = Request::post("/api/tasks")
        .header("content-type", "application/json")
        .body(Body::from(
            json!({"repo": REPO, "message": "Fix the widget"}).to_string(),
        ))
        .unwrap();
    let (status, text) = send(r, req).await;
    assert_eq!(status, StatusCode::CREATED, "{text}");
    (s, serde_json::from_str(&text).unwrap())
}

/// The statuses the stream reports for the Task, through the first terminal one.
async fn statuses(s: &mut Sse) -> Vec<Value> {
    let mut seen = Vec::new();
    loop {
        let f = s.next().await;
        assert_eq!(f.event, "task");
        let status = f.data["status"].as_str().unwrap().to_string();
        seen.push(f.data);
        if !["starting", "working"].contains(&status.as_str()) {
            return seen;
        }
    }
}

fn status_names(seen: &[Value]) -> Vec<&str> {
    seen.iter().map(|t| t["status"].as_str().unwrap()).collect()
}

#[tokio::test]
async fn captain_runs_tsx_in_the_factory_in_its_own_process_group() {
    let h = harness();
    let out = h.dir.path().join("captain");
    let argv = h.dir.path().join("argv");
    h.factory_scenario(&format!(
        r#"echo "$PWD|$$|$(ps -o pgid= -p $$ | tr -d ' ')" > {out:?}
           printf '%s\0' "$@" > {argv:?}
           echo '{{"type":"result","outcome":"blocked"}}'"#
    ));
    let r = authed(&h.start()).await;
    let (mut s, _) = send_message(&r).await;
    statuses(&mut s).await;

    let line = std::fs::read_to_string(&out).unwrap();
    let f: Vec<&str> = line.trim().split('|').collect();
    assert_eq!(
        std::path::Path::new(f[0]).canonicalize().unwrap(),
        h.factory.canonicalize().unwrap()
    );
    assert_eq!(f[1], f[2], "Captain is not its own process group leader");
    let argv = std::fs::read_to_string(&argv).unwrap();
    assert_eq!(
        argv.split_terminator('\0').collect::<Vec<_>>(),
        [
            "--env-file=.env",
            "src/main.ts",
            "acme/widgets",
            "7",
            "--events",
            "--signature",
            "> [!NOTE]\n> ⚓ **[Tidepool Captain](https://github.com/tr3mulant/tidepool) at the helm**",
        ]
    );
}

#[tokio::test]
async fn pr_opened_with_its_pr_link() {
    let h = harness();
    h.factory_scenario(
        r#"echo '{"type":"claim","ts":"t","issue":7,"claimed":true}'
           echo '{"type":"text","ts":"t","text":"Looking"}'
           echo '{"type":"toolCall","ts":"t","name":"Bash","args":"ls"}'
           echo '{"type":"result","ts":"t","outcome":"pr_opened","branch":"agent/issue-7","commits":1,"pr":"https://github.com/acme/widgets/pull/8"}'"#,
    );
    let r = authed(&h.start()).await;
    let (mut s, task) = send_message(&r).await;
    assert_eq!(task["status"], "starting");
    assert_eq!(s.next().await.data, task);

    let seen = statuses(&mut s).await;
    assert_eq!(status_names(&seen), ["working", "pr_opened"]);
    let done = &seen[1];
    assert_eq!(done["pr_url"], "https://github.com/acme/widgets/pull/8");
    assert_eq!(done.get("reason"), None);
    assert_eq!(done["id"], task["id"]);
}

#[tokio::test]
async fn first_tool_call_also_means_working() {
    let h = harness();
    h.factory_scenario(
        r#"echo '{"type":"toolCall","ts":"t","name":"Bash","args":"ls"}'
           echo '{"type":"text","ts":"t","text":"Done"}'
           echo '{"type":"result","ts":"t","outcome":"blocked","branch":"b","commits":0}'"#,
    );
    let r = authed(&h.start()).await;
    let (mut s, _) = send_message(&r).await;
    s.next().await;
    assert_eq!(status_names(&statuses(&mut s).await), ["working", "blocked"]);
}

#[tokio::test]
async fn blocked_without_ever_working() {
    let h = harness();
    h.factory_scenario(r#"echo '{"type":"result","ts":"t","outcome":"blocked"}'"#);
    let r = authed(&h.start()).await;
    let (mut s, _) = send_message(&r).await;
    s.next().await;
    let seen = statuses(&mut s).await;
    assert_eq!(status_names(&seen), ["blocked"]);
    assert_eq!(seen[0].get("pr_url"), None);
}

#[tokio::test]
async fn failed_carries_the_captains_reason_and_ignores_the_exit_code() {
    let h = harness();
    h.factory_scenario(
        r#"echo '{"type":"text","ts":"t","text":"Hm"}'
           echo '{"type":"result","ts":"t","outcome":"failed","reason":"usage limit","resets":"5pm"}'
           exit 75"#,
    );
    let r = authed(&h.start()).await;
    let (mut s, _) = send_message(&r).await;
    s.next().await;
    let seen = statuses(&mut s).await;
    assert_eq!(status_names(&seen), ["working", "failed"]);
    assert_eq!(seen[1]["reason"], "usage limit");
}

#[tokio::test]
async fn exit_code_is_ignored_once_a_result_has_arrived() {
    let h = harness();
    h.factory_scenario(
        r#"echo '{"type":"result","ts":"t","outcome":"pr_opened","pr":"https://github.com/acme/widgets/pull/8"}'
           echo '{"type":"result","ts":"t","outcome":"failed","reason":"late"}'
           exit 1"#,
    );
    let r = authed(&h.start()).await;
    let (mut s, task) = send_message(&r).await;
    s.next().await;
    assert_eq!(status_names(&statuses(&mut s).await), ["pr_opened"]);

    // Nothing after the result changes the Task.
    tokio::time::sleep(std::time::Duration::from_millis(300)).await;
    let snap = sse(&r, "/api/tasks/stream").await.next().await;
    let stored = &snap.data["tasks"][0];
    assert_eq!(stored["id"], task["id"]);
    assert_eq!(stored["status"], "pr_opened");
}

#[tokio::test]
async fn a_captain_that_cannot_be_spawned_fails_the_task_with_a_reason() {
    let h = harness();
    let r = authed(&h.start()).await;
    std::fs::remove_file(h.factory.join("node_modules/.bin/tsx")).unwrap();
    let (mut s, _) = send_message(&r).await;
    s.next().await;
    let seen = statuses(&mut s).await;
    assert_eq!(status_names(&seen), ["failed"]);
    let reason = seen[0]["reason"].as_str().unwrap();
    assert!(reason.contains("tsx"), "{reason}");
}

/// Waits for SIGTERM, then touches `got-term`. Short sleeps, not `sleep 60 &`: a SIGTERM
/// that lands in a forked child before it execs is swallowed by the inherited trap, and
/// that `sleep` would then hold the pipes open for its whole duration.
const UNTIL_TERM: &str = "while :; do sleep 0.01; done";

/// A factory that prints `first`, then a claim that must go unread, then waits for SIGTERM.
fn killable(first: &str) -> String {
    format!(
        r#"trap 'touch got-term; exit 0' TERM
{first}
echo '{{"type":"claim","ts":"t","issue":7,"claimed":true}}'
{UNTIL_TERM}"#
    )
}

/// Runs one Task on factory script `sh` (no `version` line added) and expects the version
/// check to reject it: failed with a reason containing `reason`, the Captain killed, and
/// no stdout Event stored besides that `result` (stderr `log` lines still are).
async fn rejected(sh: &str, reason: &str) {
    let h = harness();
    h.factory_scenario_raw(sh);
    let r = authed(&h.start()).await;
    let (mut s, task) = send_message(&r).await;
    s.next().await;
    let seen = statuses(&mut s).await;
    assert_eq!(status_names(&seen), ["failed"]);
    let got = seen[0]["reason"].as_str().unwrap();
    assert!(got.contains(reason), "{got}");
    assert!(got.contains("check #7"), "names the issue to check: {got}");

    let events = log(&r, &task["id"]).await;
    let types = events.iter().map(|e| e["type"].as_str().unwrap());
    let types: Vec<_> = types.filter(|t| *t != "log").collect();
    assert_eq!(types, ["result"], "{events:?}");
    assert!(h.factory.join("got-term").exists(), "Captain not killed");
    assert_eq!(h.gh_calls().len(), 1, "only the issue create: no hand-back");
}

#[tokio::test]
async fn a_matching_version_line_is_stored_first() {
    let h = harness();
    h.factory_scenario(r#"echo '{"type":"result","ts":"t","outcome":"blocked"}'"#);
    let r = authed(&h.start()).await;
    let (mut s, task) = send_message(&r).await;
    s.next().await;
    statuses(&mut s).await;
    let events = log(&r, &task["id"]).await;
    assert_eq!(events[0]["type"], "version");
    assert_eq!(events[0]["protocol"], 1);
}

#[tokio::test]
async fn another_protocol_major_is_rejected_naming_both() {
    let v2 = r#"echo '{"type":"version","ts":"t","protocol":2}'"#;
    rejected(&killable(v2), "factory speaks Frontend Protocol v2; tidepool speaks v1").await;
}

#[tokio::test]
async fn a_protocol_that_is_not_a_major_is_rejected_as_unreadable() {
    let v1_0 = r#"echo '{"type":"version","ts":"t","protocol":1.0}'"#;
    rejected(
        &killable(v1_0),
        "version line's protocol 1.0 is not a major; tidepool speaks v1",
    )
    .await;
}

#[tokio::test]
async fn a_first_line_that_is_not_version_is_rejected() {
    rejected(&killable(""), "no version line: factory older than protocol v1").await;
}

/// Runs one Task on factory script `sh` that writes no stdout and expects the Frontend
/// Protocol's "factory never started": failed with `reason`, stderr logged, no hand-back.
async fn never_started(sh: &str, reason: &str) -> Harness {
    let h = harness();
    h.factory_scenario_raw(sh);
    let r = authed(&h.start()).await;
    let (mut s, task) = send_message(&r).await;
    s.next().await;
    let seen = statuses(&mut s).await;
    assert_eq!(status_names(&seen), ["failed"]);
    assert_eq!(seen[0]["reason"], reason);

    let events = log(&r, &task["id"]).await;
    assert_eq!(events[0]["type"], "log");
    assert_eq!(events[0]["text"], "Cannot find module");
    assert_eq!(h.gh_calls().len(), 1, "only the issue create: no hand-back");
    h
}

#[tokio::test]
async fn a_factory_that_exits_with_no_stdout_never_started() {
    never_started(
        "echo 'Cannot find module' >&2\nexit 1",
        "factory didn't start: exited 1 with no stdout; its stderr is in the log",
    )
    .await;
}

#[tokio::test]
async fn a_factory_that_closes_stdout_and_keeps_running_is_killed() {
    let sh =
        format!("trap 'touch got-term; exit 0' TERM\necho 'Cannot find module' >&2\nexec >/dev/null\n{UNTIL_TERM}");
    let h = never_started(
        &sh,
        "factory didn't start: exited 0 with no stdout; its stderr is in the log",
    )
    .await;
    assert!(h.factory.join("got-term").exists(), "Captain not killed");
}
