mod common;

use axum::Router;
use axum::body::Body;
use axum::http::{Request, StatusCode};
use common::{Harness, REPO, send};
use serde_json::{Value, json};

const ISSUE_URL: &str = "https://github.com/acme/widgets/issues/7";

async fn post_task(router: &Router, body: Value) -> (StatusCode, Value) {
    let req = Request::post("/api/tasks")
        .header("content-type", "application/json")
        .body(Body::from(body.to_string()))
        .unwrap();
    let (status, text) = send(router, req).await;
    (
        status,
        serde_json::from_str(&text).unwrap_or(Value::String(text)),
    )
}

fn gh_creates_issue_7(h: &Harness) {
    h.gh_script(&format!("echo {ISSUE_URL}"));
}

#[tokio::test]
async fn message_creates_ready_for_agent_issue_and_starting_task() {
    let h = Harness::new();
    let r = h.start().router();
    gh_creates_issue_7(&h);
    let message = "Fix the widget\n\nIt wobbles.\nA lot.";
    let (status, task) = post_task(&r, json!({"repo": REPO, "message": message})).await;

    assert_eq!(status, StatusCode::CREATED, "{task}");
    assert_eq!(
        h.gh_calls(),
        vec![vec![
            "issue",
            "create",
            "--repo",
            REPO,
            "--title",
            "Fix the widget",
            "--body",
            message,
            "--label",
            "ready-for-agent",
        ]]
    );
    assert_eq!(task["id"], 1);
    assert_eq!(task["repo"], REPO);
    assert_eq!(task["issue"], 7);
    assert_eq!(task["issue_url"], ISSUE_URL);
    assert_eq!(task["title"], "Fix the widget");
    assert_eq!(task["status"], "starting");
    assert!(
        task.get("reason").is_none() && task.get("pr_url").is_none(),
        "{task}"
    );
    let created = task["created_at"].as_str().unwrap();
    assert!(created.ends_with('Z') && created.contains('T'), "{created}");
    assert_eq!(task["updated_at"], created);
}

#[tokio::test]
async fn long_title_is_cut_to_256_chars() {
    let h = Harness::new();
    let r = h.start().router();
    gh_creates_issue_7(&h);
    let line = "é".repeat(300);
    let (status, task) = post_task(
        &r,
        json!({"repo": REPO, "message": format!("{line}\nbody")}),
    )
    .await;

    assert_eq!(status, StatusCode::CREATED, "{task}");
    let want = "é".repeat(256);
    assert_eq!(task["title"], want.as_str());
    assert_eq!(h.gh_calls()[0][5], want);
}

#[tokio::test]
async fn repo_not_in_config_is_400_and_calls_no_gh() {
    let h = Harness::new();
    let r = h.start().router();
    let (status, body) = post_task(&r, json!({"repo": "evil/repo", "message": "hi"})).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert!(
        body["error"].as_str().unwrap().contains("evil/repo"),
        "{body}"
    );
    assert!(h.gh_calls().is_empty());
}

#[tokio::test]
async fn blank_message_is_400_and_calls_no_gh() {
    let h = Harness::new();
    let r = h.start().router();
    for message in ["", "  \n\t\n "] {
        let (status, body) = post_task(&r, json!({"repo": REPO, "message": message})).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{message:?}");
        assert!(body["error"].is_string(), "{body}");
    }
    assert!(h.gh_calls().is_empty());
}

#[tokio::test]
async fn gh_failure_is_502_with_its_stderr_and_stores_no_task() {
    let h = Harness::new();
    let r = h.start().router();
    h.gh_script("echo \"could not add label: 'ready-for-agent' not found\" >&2; exit 1");
    let (status, body) = post_task(&r, json!({"repo": REPO, "message": "hi"})).await;
    assert_eq!(status, StatusCode::BAD_GATEWAY);
    assert_eq!(
        body["error"],
        "could not add label: 'ready-for-agent' not found"
    );

    // The next Task gets id 1: nothing was stored for the failed one.
    gh_creates_issue_7(&h);
    let (status, task) = post_task(&r, json!({"repo": REPO, "message": "hi"})).await;
    assert_eq!(status, StatusCode::CREATED, "{task}");
    assert_eq!(task["id"], 1);
}

#[tokio::test]
async fn repos_lists_the_configured_target_repos() {
    let h = Harness::new();
    let (status, body) = common::get(&h.start().router(), "/api/repos").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body, format!("[{REPO:?}]"));
}
