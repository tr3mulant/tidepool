mod common;

use axum::Router;
use axum::body::Body;
use axum::http::{Request, StatusCode};
use common::{Harness, REPO, authed, send, sse};
use serde_json::{Value, json};

/// Creates a Task, waiting (≤5 s) for the previous Captain to exit and free the repo.
async fn create(router: &Router, message: &str) -> Value {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    loop {
        let req = Request::post("/api/tasks")
            .header("content-type", "application/json")
            .body(Body::from(
                json!({"repo": REPO, "message": message}).to_string(),
            ))
            .unwrap();
        let (status, text) = send(router, req).await;
        if status == StatusCode::CONFLICT && std::time::Instant::now() < deadline {
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
            continue;
        }
        assert_eq!(status, StatusCode::CREATED, "{text}");
        return serde_json::from_str(&text).unwrap();
    }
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
    assert_eq!(f.data["repos"], json!([REPO]));
    // Status/updated_at move on as the fake Captains exit: compare what doesn't.
    let fixed = |t: &Value| (t["id"].clone(), t["issue"].clone(), t["title"].clone());
    let tasks = f.data["tasks"].as_array().unwrap();
    assert_eq!(
        tasks.iter().map(fixed).collect::<Vec<_>>(),
        [fixed(&first), fixed(&second)]
    );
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
