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

/// Reads the Task stream until Task `id` leaves `starting`/`working`, then its log to `end`;
/// returns that Task.
async fn ended(r: &Router, id: i64, s: &mut Sse) -> Value {
    let task = loop {
        let t = s.next().await.data;
        if !["starting", "working"].contains(&t["status"].as_str().unwrap()) {
            break t;
        }
    };
    // Its post-exit work (the hand-back's `gh` calls) runs after the status; `end` follows
    // it. Returning sooner drops the Harness under it and the runtime waits on it forever.
    read_log(&mut sse(r, &format!("/api/tasks/{id}/events")).await).await;
    task
}

/// Sends a message and waits until its Task has ended; returns the Task's id.
async fn finished_task(r: &Router) -> i64 {
    let (id, mut s) = send_message(r).await;
    ended(r, id, &mut s).await;
    id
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
            json!({"seq": 1, "ts": "t", "type": "version", "protocol": 1}),
            json!({"seq": 2, "ts": "2026-01-01T00:00:01Z", "type": "claim", "issue": 7, "claimed": true}),
            json!({"seq": 3, "ts": "2026-01-01T00:00:02Z", "type": "text", "text": "Looking"}),
            json!({"seq": 4, "ts": "2026-01-01T00:00:03Z", "type": "toolCall", "name": "Bash", "args": "ls"}),
            json!({"seq": 5, "ts": "2026-01-01T00:00:04Z", "type": "result", "outcome": "pr_opened",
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
    assert_eq!(seqs(&read_log(&mut sse_after(&r, &uri, "3").await).await), [4, 5]);
    assert!(read_log(&mut sse_after(&r, &uri, "5").await).await.is_empty());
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
    assert_eq!(get(&r, "/api/tasks/99/events").await.0, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn a_task_without_a_ts_gets_the_daemons_time() {
    let h = harness(r#"echo '{"type":"result","outcome":"blocked"}'"#);
    let r = authed(&h.start()).await;
    let id = finished_task(&r).await;
    let log = read_log(&mut sse(&r, &format!("/api/tasks/{id}/events")).await).await;
    let ts = log[1]["ts"].as_str().unwrap();
    assert!(ts.starts_with("20") && ts.ends_with('Z'), "{ts}");
}

#[tokio::test]
async fn after_the_result_only_stderr_is_logged() {
    let h = harness(
        r#"echo '{"type":"result","ts":"t","outcome":"blocked"}'
           sleep 0.2
           echo '{"type":"text","ts":"t","text":"late"}'
           echo 'removing container' >&2"#,
    );
    let r = authed(&h.start()).await;
    let id = finished_task(&r).await;
    // `end` waits for the process to exit, so this is the whole log.
    let log = read_log(&mut sse(&r, &format!("/api/tasks/{id}/events")).await).await;
    assert_eq!(
        lines(&log),
        [
            line("version", ""),
            line("result", ""),
            line("log", "removing container")
        ]
    );
}

#[tokio::test]
async fn a_captain_that_cannot_be_spawned_logs_a_failed_result() {
    let h = harness("");
    let r = authed(&h.start()).await;
    std::fs::remove_file(h.factory.join("node_modules/.bin/tsx")).unwrap();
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
    const N: i64 = 400; // the version line, N - 2 text lines and the result
    let h = harness(&format!(
        r#"i=2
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

/// `type` and `text` of each Event, for asserting daemon-made `log` lines (their `ts` is "now").
fn lines(log: &[Value]) -> Vec<(String, String)> {
    let s = |v: &Value| v.as_str().unwrap_or_default().to_string();
    log.iter().map(|e| (s(&e["type"]), s(&e["text"]))).collect()
}

fn line(t: &str, text: &str) -> (String, String) {
    (t.into(), text.into())
}

#[tokio::test]
async fn stderr_lines_are_logged_while_starting() {
    let h = harness(
        r#"echo 'Step 1/2 : FROM node' >&2
           echo 'Step 2/2 : RUN npm ci' >&2
           sleep 0.3
           echo '{"type":"result","ts":"t","outcome":"blocked"}'"#,
    );
    let r = authed(&h.start()).await;
    let id = finished_task(&r).await;
    let log = read_log(&mut sse(&r, &format!("/api/tasks/{id}/events")).await).await;
    // stdout and stderr are separate pipes: the version line may land anywhere before the result.
    let log: Vec<_> = log.into_iter().filter(|e| e["type"] != "version").collect();
    assert_eq!(
        lines(&log),
        [
            line("log", "Step 1/2 : FROM node"),
            line("log", "Step 2/2 : RUN npm ci"),
            line("result", ""),
        ]
    );
}

#[tokio::test]
async fn unknown_types_and_fields_are_kept() {
    let h = harness(
        r#"echo '{"type":"weather","ts":"t","sky":"gray"}'
           echo '{"type":"result","ts":"t","v":9,"outcome":"blocked","mood":"meh"}'"#,
    );
    let r = authed(&h.start()).await;
    let (id, mut tasks) = send_message(&r).await;
    assert_eq!(ended(&r, id, &mut tasks).await["status"], "blocked");
    let log = read_log(&mut sse(&r, &format!("/api/tasks/{id}/events")).await).await;
    assert_eq!(
        log[1..],
        [
            json!({"seq": 2, "ts": "t", "type": "weather", "sky": "gray"}),
            json!({"seq": 3, "ts": "t", "type": "result", "v": 9, "outcome": "blocked", "mood": "meh"}),
        ]
    );
}

/// A Captain that hangs after `sh` unless killed (the test would time out).
fn hanging(sh: &str) -> Harness {
    harness(&format!("{sh}\nsleep 60 & wait"))
}

#[tokio::test]
async fn a_malformed_stdout_line_is_logged_kills_the_captain_and_fails_the_task() {
    for (bad, reason) in [
        ("npm warn deprecated", "malformed stdout line: npm warn deprecated"),
        (r#"{"no":"type"}"#, r#"malformed stdout line: {"no":"type"}"#),
    ] {
        let h = hanging(&format!(
            "echo '{bad}'\necho '{{\"type\":\"result\",\"ts\":\"t\",\"outcome\":\"blocked\"}}'"
        ));
        let r = authed(&h.start()).await;
        let (id, mut tasks) = send_message(&r).await;
        let task = ended(&r, id, &mut tasks).await;
        assert_eq!(
            (task["status"].as_str(), task["reason"].as_str()),
            (Some("failed"), Some(reason))
        );
        let log = read_log(&mut sse(&r, &format!("/api/tasks/{id}/events")).await).await;
        // Then the hand-back check's line; the later `result` is never read.
        assert_eq!(lines(&log)[1..3], [line("log", bad), line("result", "")]);
        assert_eq!(log[2]["reason"], reason);
        assert_eq!(log[3]["type"], "log");
        assert_eq!(log.len(), 4);
    }
}

#[tokio::test]
async fn a_long_malformed_line_is_cut_in_the_reason() {
    let long = "x".repeat(300);
    let h = hanging(&format!("echo '{long}'"));
    let r = authed(&h.start()).await;
    let (id, mut tasks) = send_message(&r).await;
    let reason = ended(&r, id, &mut tasks).await["reason"].as_str().unwrap().to_string();
    assert_eq!(reason, format!("malformed stdout line: {}…", "x".repeat(200)));
}

#[tokio::test]
async fn a_captain_that_closes_stdout_without_a_result_is_killed_and_fails() {
    let h = hanging("exec >&-");
    let r = authed(&h.start()).await;
    let (id, mut tasks) = send_message(&r).await;
    let task = ended(&r, id, &mut tasks).await;
    assert_eq!(task["status"], "failed");
    assert_eq!(task["reason"], "stdout ended without a result; exited by signal 15");
}

#[tokio::test]
async fn a_captain_that_exits_without_a_result_fails_and_its_log_says_so() {
    let h = harness(
        r#"echo '{"type":"text","ts":"t","text":"Looking"}'
           exit 3"#,
    );
    let r = authed(&h.start()).await;
    let (id, mut tasks) = send_message(&r).await;
    let task = ended(&r, id, &mut tasks).await;
    assert_eq!(task["status"], "failed");
    assert_eq!(task["reason"], "stdout ended without a result; exited 3");
    let log = read_log(&mut sse(&r, &format!("/api/tasks/{id}/events")).await).await;
    assert_eq!(log.len(), 4); // then the hand-back check's line
    assert_eq!(log[2]["type"], "result");
    assert_eq!(log[2]["outcome"], "failed");
    assert_eq!(log[2]["reason"], "stdout ended without a result; exited 3");
}

#[tokio::test]
async fn a_captain_killed_by_a_signal_fails_without_a_result() {
    let h = harness("kill -9 $$");
    let r = authed(&h.start()).await;
    let (id, mut tasks) = send_message(&r).await;
    let task = ended(&r, id, &mut tasks).await;
    assert_eq!(task["status"], "failed");
    assert_eq!(task["reason"], "stdout ended without a result; exited by signal 9");
}
