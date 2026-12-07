//! Restart recovery: a second daemon on the same data dir after the first was dropped mid-Task.

mod common;

use axum::body::Body;
use axum::http::{Request, StatusCode};
use common::{HARBOR_LOG, Harness, REPO, authed, send, sse};
use serde_json::{Value, json};

const CLAIM: &str = r#"echo '{"type":"claim","ts":"t","issue":7,"claimed":true}'"#;

/// `gh`: issue create → issue 7, `pr list` → `prs`, `issue view` → `issue` (JSON), the rest ok.
fn gh(h: &Harness, prs: &str, issue: &str) {
    h.gh_script(&format!(
        r#"case "$1 $2" in
  "issue create") echo https://github.com/acme/widgets/issues/7 ;;
  "pr list") echo '{prs}' ;;
  "issue view") echo '{issue}' ;;
esac"#
    ));
}

const WORKING: &str = r#"{"labels":[{"name":"agent:working"}],"assignees":[{"login":"sandcastle-bot"}]}"#;

async fn create(r: &axum::Router) -> Value {
    let req = Request::post("/api/tasks")
        .header("content-type", "application/json")
        .body(Body::from(json!({"repo": REPO, "message": "Fix it"}).to_string()))
        .unwrap();
    let (status, text) = send(r, req).await;
    assert_eq!(status, StatusCode::CREATED, "{text}");
    serde_json::from_str(&text).unwrap()
}

/// Runs a first daemon whose Captain prints `captain` then hangs, waits until the
/// Task's log has `wait_for` Events, then drops the daemon and its runtime, so no
/// supervision runs after it (as when the process dies). Returns the Task's id.
fn interrupted_task(h: &Harness, captain: &str, wait_for: usize) -> i64 {
    h.factory_scenario(&format!("[ -e ran ] && exit 0\ntouch ran\n{captain}\nsleep 60 & wait"));
    std::thread::scope(|s| {
        s.spawn(|| {
            let rt = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .unwrap();
            let d = h.start();
            let id = rt.block_on(async {
                let r = authed(&d).await;
                let id = create(&r).await["id"].as_i64().unwrap();
                let mut e = sse(&r, &format!("/api/tasks/{id}/events")).await;
                for _ in 0..wait_for {
                    e.next().await;
                }
                id
            });
            drop(rt);
            drop(d);
            id
        })
        .join()
        .unwrap()
    })
}

/// Once the Task has ended: the Task as the daemon shows it, and its whole log.
async fn after_restart(r: &axum::Router, id: i64) -> (Value, Vec<Value>) {
    let mut e = sse(r, &format!("/api/tasks/{id}/events")).await;
    let mut log = Vec::new();
    loop {
        let f = e.next().await;
        if f.event == "end" {
            break;
        }
        log.push(f.data);
    }
    let mut s = sse(r, "/api/tasks/stream").await;
    let tasks = s.next().await.data["tasks"].clone();
    let task = tasks.as_array().unwrap().iter().find(|t| t["id"] == id);
    (task.unwrap().clone(), log)
}

fn types(log: &[Value]) -> Vec<&str> {
    log.iter().map(|e| e["type"].as_str().unwrap()).collect()
}

fn hand_back_calls(h: &Harness) -> Vec<String> {
    let calls = h.gh_calls().into_iter().filter(|c| c[..2] != ["issue", "create"]);
    calls.map(|c| c[..2].join(" ")).collect()
}

#[tokio::test]
async fn a_claimed_task_fails_and_its_issue_is_handed_back() {
    let h = Harness::new();
    gh(&h, "[]", WORKING);
    let id = interrupted_task(&h, CLAIM, 2);
    assert_eq!(hand_back_calls(&h), Vec::<String>::new());

    let r = authed(&h.start()).await;
    let (task, log) = after_restart(&r, id).await;

    assert_eq!(task["status"], "failed");
    assert_eq!(task["reason"], "interrupted by daemon restart");
    assert_eq!(types(&log), ["version", "claim", "result", "log"]);
    assert_eq!(log[2]["outcome"], "failed");
    assert_eq!(log[2]["reason"], "interrupted by daemon restart");
    assert_eq!(
        log[3]["text"],
        "handed #7 back: unassigned, removed agent:working, added ready-for-human"
    );
    assert_eq!(
        hand_back_calls(&h),
        ["pr list", "issue view", "issue edit", "issue comment"]
    );
    let comment = h.gh_calls().pop().unwrap();
    assert_eq!(
        *comment.last().unwrap(),
        format!("{HARBOR_LOG}\n\nHanded back: the Task failed.\n\nReason: interrupted by daemon restart")
    );
}

#[tokio::test]
async fn a_claimed_task_that_failed_before_the_crash_is_handed_back_once() {
    let h = Harness::new();
    gh(&h, "[]", WORKING);
    // The Captain fails, then the daemon dies before the process exits (no hand-back yet).
    let failed =
        r#"echo '{"type":"result","ts":"t","outcome":"failed","reason":"usage limit hit","resets":"3pm (UTC)"}'"#;
    let id = interrupted_task(&h, &format!("{CLAIM}\n{failed}"), 3);
    assert_eq!(hand_back_calls(&h), Vec::<String>::new());

    let d = h.start();
    let r = authed(&d).await;
    let (task, log) = after_restart(&r, id).await;

    assert_eq!(task["status"], "failed");
    assert_eq!(task["reason"], "usage limit hit");
    assert_eq!(types(&log), ["version", "claim", "result", "log"]);
    assert_eq!(
        hand_back_calls(&h),
        ["pr list", "issue view", "issue edit", "issue comment"]
    );
    assert_eq!(
        *h.gh_calls().pop().unwrap().last().unwrap(),
        format!(
            "{HARBOR_LOG}\n\nHanded back: the Task failed.\n\nReason: usage limit hit\nUsage limit resets 3pm (UTC)."
        )
    );

    // Done once: a further restart hands nothing back.
    drop(r);
    drop(d);
    let r = authed(&h.start()).await;
    assert_eq!(
        types(&after_restart(&r, id).await.1),
        ["version", "claim", "result", "log"]
    );
    assert_eq!(hand_back_calls(&h).len(), 4);
}

#[tokio::test]
async fn an_unclaimed_task_fails_and_its_live_issue_decides_the_hand_back() {
    // The claim may have landed on GitHub unreported.
    for (issue, calls) in [
        (WORKING, &["pr list", "issue view", "issue edit", "issue comment"][..]),
        (r#"{"labels":[],"assignees":[]}"#, &["pr list", "issue view"][..]),
    ] {
        let h = Harness::new();
        gh(&h, "[]", issue);
        let id = interrupted_task(&h, r#"echo '{"type":"text","ts":"t","text":"hi"}'"#, 2);

        let r = authed(&h.start()).await;
        let (task, log) = after_restart(&r, id).await;

        assert_eq!(task["status"], "failed");
        assert_eq!(types(&log), ["version", "text", "result", "log"]);
        assert_eq!(hand_back_calls(&h), calls, "{issue}");
    }

    let h = Harness::new();
    let own_pr = r#"[{"url":"https://github.com/acme/widgets/pull/9","headRepositoryOwner":{"login":"acme"}}]"#;
    gh(&h, own_pr, "{}");
    let id = interrupted_task(&h, ":", 1);
    let r = authed(&h.start()).await;
    after_restart(&r, id).await;
    assert_eq!(hand_back_calls(&h), ["pr list", "issue comment"]);
}

#[tokio::test]
async fn ended_tasks_stay_as_they_were_and_ids_are_not_reused() {
    let h = Harness::new();
    gh(&h, "[]", WORKING);
    h.factory_scenario(r#"echo '{"type":"result","ts":"t","outcome":"blocked","reason":"no"}'"#);
    let d = h.start();
    let r = authed(&d).await;
    let first = create(&r).await["id"].as_i64().unwrap();
    let (ended, _) = after_restart(&r, first).await;
    drop(r);
    drop(d);

    let r = authed(&h.start()).await;
    let (task, log) = after_restart(&r, first).await;
    assert_eq!(task, ended);
    assert_eq!(types(&log), ["version", "result"]);
    let second = create(&r).await["id"].as_i64().unwrap();
    assert!(second > first, "{second} reused or went back from {first}");
}
