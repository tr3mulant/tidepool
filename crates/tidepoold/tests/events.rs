mod common;

use axum::Router;
use axum::body::Body;
use axum::http::{Request, StatusCode};
use common::{Harness, REPO, Sse, authed, get, send, sse, sse_after};
use serde_json::{Value, json};

/// A Harness whose `gh issue create` returns issue 7 and whose Captain plays `sh`.
fn harness(sh: &str) -> Harness {
    let h = Harness::new();
    h.gh_script("echo https://github.com/acme/widgets/issues/7");
    h.factory_scenario(sh);
    h
}

const SCENARIO: &str = r#"
    echo '{"type":"claim","ts":"2026-01-01T00:00:01Z","issue":7,"claimed":true}'
    echo '{"type":"text","ts":"2026-01-01T00:00:02Z","text":"Looking"}'
    echo '{"type":"toolCall","ts":"2026-01-01T00:00:03Z","name":"Bash","args":"ls"}'
    echo '{"type":"result","ts":"2026-01-01T00:00:04Z","outcome":"pr_opened","pr":"https://github.com/acme/widgets/pull/8"}'"#;

/// Sends a message; returns the Task's id and the Task stream (snapshot already read).
async fn send_message(r: &Router) -> (i64, Sse) {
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
    let task: Value = serde_json::from_str(&text).unwrap();
    (task["id"].as_i64().unwrap(), s)
}

/// Sends a message and waits until its Task has ended; returns the Task's id.
async fn finished_task(r: &Router) -> i64 {
    let (id, mut s) = send_message(r).await;
    loop {
        let t = s.next().await.data;
        if !["starting", "working"].contains(&t["status"].as_str().unwrap()) {
            return id;
        }
    }
}

/// Reads Events up to `end`; asserts each frame's `id:` is its `seq` and the stream then closes.
async fn read_log(s: &mut Sse) -> Vec<Value> {
    let mut log = Vec::new();
    loop {
        let f = s.next().await;
        if f.event == "end" {
            assert!(s.read().await.is_none(), "stream still open after end");
            return log;
        }
        assert_eq!(f.event, "event");
        assert_eq!(f.id, Some(f.data["seq"].to_string()));
        log.push(f.data);
    }
}

fn seqs(log: &[Value]) -> Vec<i64> {
    log.iter().map(|e| e["seq"].as_i64().unwrap()).collect()
}

#[tokio::test]
async fn an_ended_task_replays_its_whole_log_then_end() {
    let h = harness(SCENARIO);
    let r = authed(&h.start()).await;
    let id = finished_task(&r).await;

    let log = read_log(&mut sse(&r, &format!("/api/tasks/{id}/events")).await).await;
    assert_eq!(
        log,
        [
            json!({"seq": 1, "ts": "2026-01-01T00:00:01Z", "type": "claim", "issue": 7, "claimed": true}),
            json!({"seq": 2, "ts": "2026-01-01T00:00:02Z", "type": "text", "text": "Looking"}),
            json!({"seq": 3, "ts": "2026-01-01T00:00:03Z", "type": "toolCall", "name": "Bash", "args": "ls"}),
            json!({"seq": 4, "ts": "2026-01-01T00:00:04Z", "type": "result", "outcome": "pr_opened",
                   "pr": "https://github.com/acme/widgets/pull/8"}),
        ]
    );
}

#[tokio::test]
async fn replay_resumes_after_last_event_id() {
    let h = harness(SCENARIO);
    let r = authed(&h.start()).await;
    let id = finished_task(&r).await;

    let uri = format!("/api/tasks/{id}/events");
    assert_eq!(
        seqs(&read_log(&mut sse_after(&r, &uri, "2").await).await),
        [3, 4]
    );
    assert!(
        read_log(&mut sse_after(&r, &uri, "4").await)
            .await
            .is_empty()
    );
}

#[tokio::test]
async fn a_malformed_last_event_id_is_refused() {
    let h = harness(SCENARIO);
    let r = authed(&h.start()).await;
    let id = finished_task(&r).await;
    let req = Request::get(format!("/api/tasks/{id}/events"))
        .header("last-event-id", "two")
        .body(Body::empty())
        .unwrap();
    assert_eq!(send(&r, req).await.0, StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn an_unknown_task_has_no_events() {
    let h = Harness::new();
    let r = authed(&h.start()).await;
    assert_eq!(
        get(&r, "/api/tasks/99/events").await.0,
        StatusCode::NOT_FOUND
    );
}

#[tokio::test]
async fn a_task_without_a_ts_gets_the_daemons_time() {
    let h = harness(r#"echo '{"type":"result","outcome":"blocked"}'"#);
    let r = authed(&h.start()).await;
    let id = finished_task(&r).await;
    let log = read_log(&mut sse(&r, &format!("/api/tasks/{id}/events")).await).await;
    let ts = log[0]["ts"].as_str().unwrap();
    assert!(ts.starts_with("20") && ts.ends_with('Z'), "{ts}");
}

#[tokio::test]
async fn nothing_after_the_result_is_logged() {
    let h = harness(
        r#"echo '{"type":"result","ts":"t","outcome":"blocked"}'
           echo '{"type":"text","ts":"t","text":"late"}'"#,
    );
    let r = authed(&h.start()).await;
    let id = finished_task(&r).await;
    tokio::time::sleep(std::time::Duration::from_millis(300)).await;
    let log = read_log(&mut sse(&r, &format!("/api/tasks/{id}/events")).await).await;
    assert_eq!(seqs(&log), [1]);
}

#[tokio::test]
async fn a_captain_that_cannot_be_spawned_logs_a_failed_result() {
    let h = harness("");
    std::fs::remove_file(h.factory.join("node_modules/.bin/tsx")).unwrap();
    let r = authed(&h.start()).await;
    let id = finished_task(&r).await;
    let log = read_log(&mut sse(&r, &format!("/api/tasks/{id}/events")).await).await;
    assert_eq!(log.len(), 1);
    assert_eq!(log[0]["type"], "result");
    assert_eq!(log[0]["outcome"], "failed");
    assert!(log[0]["reason"].as_str().unwrap().contains("tsx"));
}

/// Readers that join (or resume) while the Captain is still writing see every Event
/// exactly once, in order: no gaps or duplicates between the replay and the live feed.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn replay_and_live_events_join_without_gaps_or_duplicates() {
    const N: i64 = 400;
    let h = harness(&format!(
        r#"i=1
           while [ $i -lt {N} ]; do
             echo "{{\"type\":\"text\",\"ts\":\"t\",\"text\":\"$i\"}}"
             [ $((i % 20)) -eq 0 ] && sleep 0.01
             i=$((i+1))
           done
           echo '{{"type":"result","ts":"t","outcome":"blocked"}}'"#
    ));
    let r = authed(&h.start()).await;
    let (id, _tasks) = send_message(&r).await;
    let uri = format!("/api/tasks/{id}/events");

    let mut readers = Vec::new();
    for k in 0..64u64 {
        let (r, uri) = (r.clone(), uri.clone());
        readers.push(tokio::spawn(async move {
            tokio::time::sleep(std::time::Duration::from_millis(k * 5)).await;
            let after = (k * 3) as i64;
            let mut s = if after == 0 {
                sse(&r, &uri).await
            } else {
                sse_after(&r, &uri, &after.to_string()).await
            };
            (after, seqs(&read_log(&mut s).await))
        }));
    }
    for reader in readers {
        let (after, got) = reader.await.unwrap();
        assert_eq!(got, ((after + 1)..=N).collect::<Vec<_>>(), "after {after}");
    }
}
