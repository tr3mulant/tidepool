mod common;

use axum::Router;
use axum::body::Body;
use axum::http::{Request, StatusCode};
use common::{Harness, REPO, authed, send, sse};
use serde_json::{Value, json};

async fn create(router: &Router, message: &str) -> Value {
    let req = Request::post("/api/tasks")
        .header("content-type", "application/json")
        .body(Body::from(
            json!({"repo": REPO, "message": message}).to_string(),
        ))
        .unwrap();
    let (status, text) = send(router, req).await;
    assert_eq!(status, StatusCode::CREATED, "{text}");
    serde_json::from_str(&text).unwrap()
}

#[tokio::test]
async fn snapshot_with_no_tasks_lists_the_target_repos() {
    let h = Harness::new();
    let r = authed(&h.start()).await;
    let f = sse(&r, "/api/tasks/stream").await.next().await;
    assert_eq!(f.event, "snapshot");
    assert_eq!(f.data, json!({"repos": [REPO], "tasks": []}));
}

#[tokio::test]
async fn snapshot_holds_existing_tasks() {
    let h = Harness::new();
    let r = authed(&h.start()).await;
    h.gh_script("echo https://github.com/acme/widgets/issues/7");
    let first = create(&r, "Fix the widget").await;
    h.gh_script("echo https://github.com/acme/widgets/issues/8");
    let second = create(&r, "Paint the widget").await;

    let f = sse(&r, "/api/tasks/stream").await.next().await;
    assert_eq!(f.event, "snapshot");
    assert_eq!(f.data, json!({"repos": [REPO], "tasks": [first, second]}));
}

#[tokio::test]
async fn created_task_arrives_as_a_task_frame() {
    let h = Harness::new();
    let r = authed(&h.start()).await;
    let mut s = sse(&r, "/api/tasks/stream").await;
    assert_eq!(s.next().await.event, "snapshot");

    h.gh_script("echo https://github.com/acme/widgets/issues/7");
    let task = create(&r, "Fix the widget").await;
    let f = s.next().await;
    assert_eq!(f.event, "task");
    assert_eq!(f.data, task);
}

#[tokio::test]
async fn reconnect_gets_a_fresh_snapshot() {
    let h = Harness::new();
    let r = authed(&h.start()).await;
    let mut s = sse(&r, "/api/tasks/stream").await;
    s.next().await;
    drop(s);

    h.gh_script("echo https://github.com/acme/widgets/issues/7");
    let task = create(&r, "Fix the widget").await;
    let f = sse(&r, "/api/tasks/stream").await.next().await;
    assert_eq!(f.event, "snapshot");
    assert_eq!(f.data["tasks"], json!([task]));
}
