mod common;

use axum::Router;
use axum::body::Body;
use axum::http::{Request, StatusCode};
use common::{Harness, REPO, Sse, authed, send, sse};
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
    h.factory_scenario(&format!(
        r#"echo "$PWD|$*|$$|$(ps -o pgid= -p $$ | tr -d ' ')" > {out:?}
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
    assert_eq!(f[1], "--env-file=.env src/main.ts acme/widgets 7 --events");
    assert_eq!(f[2], f[3], "Captain is not its own process group leader");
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
    assert_eq!(
        status_names(&statuses(&mut s).await),
        ["working", "blocked"]
    );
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
    std::fs::remove_file(h.factory.join("node_modules/.bin/tsx")).unwrap();
    let r = authed(&h.start()).await;
    let (mut s, _) = send_message(&r).await;
    s.next().await;
    let seen = statuses(&mut s).await;
    assert_eq!(status_names(&seen), ["failed"]);
    let reason = seen[0]["reason"].as_str().unwrap();
    assert!(reason.contains("tsx"), "{reason}");
}
