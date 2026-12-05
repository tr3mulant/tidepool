mod common;

use std::os::unix::fs::PermissionsExt;

use axum::http::StatusCode;
use common::{Harness, get};

fn stderr(out: &std::process::Output) -> String {
    String::from_utf8_lossy(&out.stderr).into_owned()
}

#[test]
fn missing_config_exits_non_zero() {
    let h = Harness::new();
    std::fs::remove_file(&h.config).unwrap();
    let out = h.run_bin(&["--listen", "127.0.0.1:0"]);
    assert!(!out.status.success());
    assert!(stderr(&out).contains("tidepool.toml"), "{}", stderr(&out));
}

#[test]
fn config_with_unknown_keys_is_refused() {
    let h = Harness::new();
    std::fs::write(&h.config, "factory = \"/x\"\nrepos = []\ntoken = \"no\"\n").unwrap();
    let out = h.run_bin(&["--listen", "127.0.0.1:0"]);
    assert!(!out.status.success());
    assert!(stderr(&out).contains("token"), "{}", stderr(&out));
}

#[test]
fn non_loopback_listen_is_refused() {
    let h = Harness::new();
    for addr in ["0.0.0.0:7323", "192.168.1.5", "[::]:7323"] {
        let out = h.run_bin(&["--listen", addr]);
        assert!(!out.status.success(), "{addr} accepted");
        assert!(stderr(&out).contains("loopback"), "{}", stderr(&out));
    }
}

#[test]
fn second_daemon_on_same_data_dir_is_refused() {
    let h = Harness::new();
    let _first = h.start();
    let out = h.run_bin(&["--listen", "127.0.0.1:0"]);
    assert!(!out.status.success());
    assert!(
        stderr(&out).contains("another tidepoold"),
        "{}",
        stderr(&out)
    );
}

#[test]
fn data_dir_is_created_private() {
    let h = Harness::new();
    let _d = h.start();
    let mode = std::fs::metadata(&h.data).unwrap().permissions().mode();
    assert_eq!(mode & 0o777, 0o700);
}

#[test]
fn restart_on_same_data_dir_reopens_the_store() {
    let h = Harness::new();
    drop(h.start());
    drop(h.start());
}

#[tokio::test]
async fn serves_the_embedded_page() {
    let h = Harness::new();
    let d = h.start();
    let (status, body) = get(&d.router(), "/").await;
    assert_eq!(status, StatusCode::OK);
    assert!(body.contains("<html"), "{body}");
}

#[test]
fn harness_fakes_record_and_replay() {
    let h = Harness::new();
    h.gh_script("echo https://github.com/acme/widgets/issues/7");
    let out = std::process::Command::new("gh")
        .args(["issue", "create", "--body", "two\nlines"])
        .env("PATH", h.path())
        .output()
        .unwrap();
    assert_eq!(
        String::from_utf8_lossy(&out.stdout),
        "https://github.com/acme/widgets/issues/7\n"
    );
    assert_eq!(
        h.gh_calls(),
        vec![vec!["issue", "create", "--body", "two\nlines"]]
    );

    h.factory_scenario("echo \"$@\"; exit 3");
    let out = std::process::Command::new(h.factory.join("node_modules/.bin/tsx"))
        .arg("x")
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(3));
    assert_eq!(String::from_utf8_lossy(&out.stdout), "x\n");
}
