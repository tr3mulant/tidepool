mod common;

use std::time::{Duration, Instant};

use axum::Router;
use axum::body::Body;
use axum::http::{Request, StatusCode};
use common::{Harness, REPO, authed, send, sse};
use serde_json::{Value, json};

const OTHER: &str = "acme/gadgets";

/// A Harness listing [`REPO`] and [`OTHER`], whose `gh issue create` returns issue 7.
fn harness() -> Harness {
    let h = Harness::new();
    std::fs::write(
        &h.config,
        format!("factory = {:?}\nrepos = [{REPO:?}, {OTHER:?}]\n", h.factory),
    )
    .unwrap();
    h.gh_script("echo https://github.com/acme/widgets/issues/7");
    h
}

async fn post(r: &Router, repo: &str) -> (StatusCode, Value) {
    let req = Request::post("/api/tasks")
        .header("content-type", "application/json")
        .body(Body::from(
            json!({"repo": repo, "message": "Fix the widget"}).to_string(),
        ))
        .unwrap();
    let (status, text) = send(r, req).await;
    (status, serde_json::from_str(&text).unwrap())
}

fn issue_creates(h: &Harness) -> usize {
    h.gh_calls()
        .iter()
        .filter(|a| a[..2] == ["issue", "create"])
        .count()
}

#[tokio::test]
async fn concurrent_creates_on_one_repo_make_one_task() {
    let h = harness();
    h.gh_script("sleep 0.3; echo https://github.com/acme/widgets/issues/7");
    h.factory_scenario("sleep 5");
    let r = authed(&h.start()).await;
    let (a, b) = tokio::join!(post(&r, REPO), post(&r, REPO));
    let mut statuses = [a.0, b.0];
    statuses.sort();
    assert_eq!(
        statuses,
        [StatusCode::CREATED, StatusCode::CONFLICT],
        "{a:?} {b:?}"
    );
    assert_eq!(issue_creates(&h), 1);
}

#[tokio::test]
async fn busy_repo_is_refused_with_the_running_tasks_id_and_no_gh_call() {
    let h = harness();
    h.factory_scenario("sleep 5");
    let r = authed(&h.start()).await;
    let (status, task) = post(&r, REPO).await;
    assert_eq!(status, StatusCode::CREATED);

    let (status, body) = post(&r, REPO).await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert_eq!(body["task"], task["id"]);
    assert_eq!(
        body["error"],
        format!("{REPO} is busy: Task {}", task["id"])
    );
    assert_eq!(issue_creates(&h), 1);
}

#[tokio::test]
async fn other_repos_run_in_parallel() {
    let h = harness();
    h.factory_scenario("sleep 5");
    let r = authed(&h.start()).await;
    assert_eq!(post(&r, REPO).await.0, StatusCode::CREATED);
    assert_eq!(post(&r, OTHER).await.0, StatusCode::CREATED);
}

#[tokio::test]
async fn a_failed_issue_create_releases_the_repo() {
    let h = harness();
    let r = authed(&h.start()).await;
    h.gh_script("echo 'label not found' >&2; exit 1");
    assert_eq!(post(&r, REPO).await.0, StatusCode::BAD_GATEWAY);

    h.gh_script("echo https://github.com/acme/widgets/issues/7");
    assert_eq!(post(&r, REPO).await.0, StatusCode::CREATED);
}

#[tokio::test]
async fn a_captain_that_cannot_be_spawned_releases_the_repo() {
    let h = harness();
    let r = authed(&h.start()).await;
    std::fs::remove_file(h.factory.join("node_modules/.bin/tsx")).unwrap();
    assert_eq!(post(&r, REPO).await.0, StatusCode::CREATED);
    assert_eq!(post(&r, REPO).await.0, StatusCode::CREATED);
}

#[tokio::test]
async fn the_repo_stays_busy_until_the_captain_exits() {
    let h = harness();
    let gate = h.dir.path().join("gate");
    // Reports its result, then keeps running until the gate file appears (or 5 s).
    h.factory_scenario(&format!(
        r#"echo '{{"type":"result","outcome":"blocked"}}'
           n=0; while [ ! -e {gate:?} ] && [ $n -lt 250 ]; do sleep 0.02; n=$((n+1)); done"#
    ));
    let r = authed(&h.start()).await;
    let mut s = sse(&r, "/api/tasks/stream").await;
    s.next().await;
    assert_eq!(post(&r, REPO).await.0, StatusCode::CREATED);
    s.next().await; // starting
    assert_eq!(s.next().await.data["status"], "blocked");
    assert_eq!(post(&r, REPO).await.0, StatusCode::CONFLICT);

    std::fs::write(&gate, "").unwrap();
    // The release follows the exit asynchronously; nothing on the stream marks it.
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        match post(&r, REPO).await {
            (StatusCode::CREATED, _) => break,
            (StatusCode::CONFLICT, _) if Instant::now() < deadline => {
                tokio::time::sleep(Duration::from_millis(20)).await
            }
            other => panic!("{other:?}"),
        }
    }
}
