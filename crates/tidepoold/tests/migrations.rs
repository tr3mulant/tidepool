//! Store migrations: a data dir written by an older tidepoold still opens.

mod common;

use common::{Harness, authed, sse};
use tidepool_core::Store;

/// A data dir from before the canceled status took its American spelling
/// (schema version 2) shows its canceled Task, and that Task's `result`, as `canceled`.
#[tokio::test]
async fn a_task_canceled_under_the_british_spelling_opens_as_canceled() {
    let h = Harness::new();
    std::fs::create_dir_all(&h.data).unwrap();
    let db = h.data.join("tidepool.db");
    // Current schema, rewound to version 2 so the spelling migration reruns over the rows below.
    drop(Store::open(&db).unwrap());
    let conn = rusqlite::Connection::open(&db).unwrap();
    conn.execute_batch(
        r#"INSERT INTO tasks (repo, issue, issue_url, title, status, reason, created_at, updated_at)
           VALUES ('acme/widgets', 7, 'https://github.com/acme/widgets/issues/7', 'Fix it',
                   'cancelled', 'cancelled by the developer', 't', 't');
           INSERT INTO events (task_id, seq, ts, type, payload)
           VALUES (1, 1, 't', 'result', '{"outcome":"cancelled","reason":"cancelled by the developer"}');
           PRAGMA user_version = 2;"#,
    )
    .unwrap();
    drop(conn);

    let d = h.start();
    let r = authed(&d).await;
    let tasks = sse(&r, "/api/tasks/stream").await.next().await.data["tasks"].clone();
    assert_eq!(tasks[0]["status"], "canceled", "{tasks}");
    assert_eq!(
        tasks[0]["reason"], "cancelled by the developer",
        "old reason text stays as history"
    );

    let result = sse(&r, "/api/tasks/1/events").await.next().await.data;
    assert_eq!(result["type"], "result");
    assert_eq!(result["outcome"], "canceled", "{result}");
}
