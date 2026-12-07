mod common;

use std::path::Path;
use std::time::{Duration, Instant};

use axum::Router;
use axum::body::Body;
use axum::http::{Request, StatusCode};
use common::{Harness, REPO, Sse, UNTIL_TERM, authed, log, send, sse};
use serde_json::{Value, json};

/// A Harness whose `gh issue create` returns issue 7.
fn harness() -> Harness {
    let h = Harness::new();
    h.gh_script("echo https://github.com/acme/widgets/issues/7");
    h
}

/// A Captain that says it is working, then idles for a minute.
const WORKING: &str = r#"echo '{"type":"text","ts":"t","text":"On it"}'"#;

fn post(uri: &str, body: &Value) -> Request<Body> {
    Request::post(uri)
        .header("content-type", "application/json")
        .body(Body::from(body.to_string()))
        .unwrap()
}

async fn create(r: &Router) -> (StatusCode, Value) {
    let (status, text) = send(r, post("/api/tasks", &json!({"repo": REPO, "message": "Fix it"}))).await;
    (status, serde_json::from_str(&text).unwrap())
}

async fn cancel(r: &Router, id: &Value) -> (StatusCode, String) {
    send(r, post(&format!("/api/tasks/{id}/cancel"), &json!({}))).await
}

/// Opens the Task stream, sends a message and waits until the Captain is `working`.
async fn working_task(r: &Router) -> (Sse, Value) {
    let mut s = sse(r, "/api/tasks/stream").await;
    assert_eq!(s.next().await.event, "snapshot");
    let (status, task) = create(r).await;
    assert_eq!(status, StatusCode::CREATED, "{task}");
    assert_eq!(s.next().await.data["status"], "starting");
    assert_eq!(s.next().await.data["status"], "working");
    (s, task)
}

/// The outcomes of the log's `result` Events: a Task ends exactly once.
fn results(events: &[Value]) -> Vec<&str> {
    events
        .iter()
        .filter(|e| e["type"] == "result")
        .map(|e| e["outcome"].as_str().unwrap())
        .collect()
}

/// The file's content once it has some (a shell `echo > f` creates it empty first).
async fn wait_for_file(path: &Path) -> String {
    let deadline = Instant::now() + Duration::from_secs(5);
    while Instant::now() < deadline {
        match std::fs::read_to_string(path) {
            Ok(s) if !s.is_empty() => return s,
            _ => {}
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    panic!("{} never appeared", path.display());
}

#[tokio::test]
async fn cancel_stops_a_captain_that_exits_on_sigterm() {
    let h = harness();
    h.factory_scenario(&format!("{WORKING}\nsleep 60"));
    // A grace this long means only SIGTERM can end the Captain within the test.
    let r = authed(&h.start_with(|o| o.cancel_grace = Duration::from_secs(60))).await;
    let (mut s, task) = working_task(&r).await;

    let (status, body) = cancel(&r, &task["id"]).await;
    assert_eq!(status, StatusCode::ACCEPTED, "{body}");

    let done = s.next().await.data;
    assert_eq!(done["id"], task["id"]);
    assert_eq!(done["status"], "canceled");
    let events = log(&r, &task["id"]).await;
    assert_eq!(results(&events), ["canceled"]);
}

#[tokio::test]
async fn cancel_before_the_version_line_is_a_cancel_not_a_failure() {
    let h = harness();
    // No `version` line: the Captain is canceled before it writes any stdout.
    h.factory_scenario_raw("trap 'exit 0' TERM\necho up > up\nwhile :; do sleep 0.01; done");
    let r = authed(&h.start()).await;
    let mut s = sse(&r, "/api/tasks/stream").await;
    assert_eq!(s.next().await.event, "snapshot");
    let (_, task) = create(&r).await;
    assert_eq!(s.next().await.data["status"], "starting");
    wait_for_file(&h.factory.join("up")).await;

    assert_eq!(cancel(&r, &task["id"]).await.0, StatusCode::ACCEPTED);
    let done = s.next().await.data;
    assert_eq!(done["status"], "canceled", "{done}");
    let events = log(&r, &task["id"]).await;
    assert_eq!(results(&events), ["canceled"]);
}

#[tokio::test]
async fn cancel_kills_a_captain_that_ignores_sigterm_after_the_grace_period() {
    let h = harness();
    h.factory_scenario(&format!("trap '' TERM\n{WORKING}\nsleep 60"));
    let r = authed(&h.start_with(|o| o.cancel_grace = Duration::from_millis(500))).await;
    let (mut s, task) = working_task(&r).await;

    assert_eq!(cancel(&r, &task["id"]).await.0, StatusCode::ACCEPTED);
    // Still running through the grace period: the repo stays busy.
    assert_eq!(create(&r).await.0, StatusCode::CONFLICT);

    let done = s.next().await.data;
    assert_eq!(done["status"], "canceled");
    let events = log(&r, &task["id"]).await;
    assert_eq!(results(&events), ["canceled"]);
}

#[tokio::test]
async fn an_ended_task_cannot_be_canceled() {
    let h = harness();
    h.factory_scenario(r#"echo '{"type":"result","ts":"t","outcome":"blocked"}'"#);
    let r = authed(&h.start()).await;
    let mut s = sse(&r, "/api/tasks/stream").await;
    s.next().await;
    let (_, task) = create(&r).await;
    s.next().await;
    assert_eq!(s.next().await.data["status"], "blocked");
    log(&r, &task["id"]).await; // ends once the Captain process has exited

    assert_eq!(cancel(&r, &task["id"]).await.0, StatusCode::CONFLICT);
    assert_eq!(cancel(&r, &json!(999)).await.0, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn a_task_with_a_result_can_be_canceled_while_its_captain_still_runs() {
    let h = harness();
    // Reports its result, then lingers (cleaning up) until SIGTERM.
    h.factory_scenario(&format!(
        r#"trap 'exit 0' TERM
echo '{{"type":"result","ts":"t","outcome":"blocked"}}'
{UNTIL_TERM}"#
    ));
    let r = authed(&h.start_with(|o| o.cancel_grace = Duration::from_secs(60))).await;
    let mut s = sse(&r, "/api/tasks/stream").await;
    s.next().await;
    let (_, task) = create(&r).await;
    s.next().await;
    assert_eq!(s.next().await.data["status"], "blocked");

    let (status, body) = cancel(&r, &task["id"]).await;
    assert_eq!(status, StatusCode::ACCEPTED, "{body}");
    // The Captain's result stands; the process is gone once the log ends.
    assert_eq!(results(&log(&r, &task["id"]).await), ["blocked"]);
    assert_eq!(cancel(&r, &task["id"]).await.0, StatusCode::CONFLICT);
}

#[tokio::test]
async fn stopping_the_daemon_kills_a_captain_that_ignores_sigterm_after_the_grace_period() {
    let h = harness();
    let pid = h.dir.path().join("pid");
    h.factory_scenario(&format!(
        "trap '' TERM\necho $$ > {pid:?}\n{WORKING}\nwhile :; do sleep 0.05; done"
    ));
    let grace = Duration::from_millis(300);
    let d = h.start_with(|o| o.cancel_grace = grace);
    let r = authed(&d).await;
    working_task(&r).await;
    let pid = wait_for_file(&pid).await;

    let started = Instant::now();
    d.stop().await;
    assert!(started.elapsed() >= grace, "{:?}", started.elapsed());
    let proc = format!("/proc/{}", pid.trim());
    assert!(!Path::new(&proc).exists(), "Captain {proc} outlived the stop");
}

/// A Captain that records the SIGTERM it gets in `<dir>/term`.
fn term_recorder(h: &Harness) -> std::path::PathBuf {
    let marker = h.dir.path().join("term");
    h.factory_scenario(&format!(
        "trap 'echo term > {marker:?}; exit 0' TERM\n{WORKING}\n{UNTIL_TERM}"
    ));
    marker
}

#[tokio::test]
async fn stopping_the_daemon_sends_sigterm_to_every_captain() {
    let h = harness();
    let marker = term_recorder(&h);
    let d = h.start();
    let r = authed(&d).await;
    working_task(&r).await;

    drop(r);
    drop(d);
    assert_eq!(wait_for_file(&marker).await, "term\n");
}

#[tokio::test]
async fn the_captain_gets_sigterm_when_the_thread_that_spawned_it_dies() {
    let h = harness();
    let marker = term_recorder(&h);
    let d = h.start(); // kept alive: only PDEATHSIG can deliver this SIGTERM
    let r = authed(&d).await;
    std::thread::spawn(move || {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        rt.block_on(working_task(&r));
    })
    .join()
    .unwrap();

    assert_eq!(wait_for_file(&marker).await, "term\n");
    drop(d);
}
