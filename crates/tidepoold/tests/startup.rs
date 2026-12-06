mod common;

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};
use std::os::unix::fs::PermissionsExt;

use axum::http::StatusCode;
use common::{Harness, VERSION_LINE, authed, get};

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
        assert!(stderr(&out).contains("--allow-plaintext"), "{}", stderr(&out));
    }
}

#[test]
fn allow_plaintext_binds_a_non_loopback_listen_and_serves() {
    use std::io::{BufRead, BufReader, Read, Write};
    use std::process::{Command, Stdio};
    let h = Harness::new();
    let mut child = Command::new(env!("CARGO_BIN_EXE_tidepoold"))
        .arg("--config")
        .arg(&h.config)
        .arg("--data")
        .arg(&h.data)
        .args(["--listen", "0.0.0.0:0", "--allow-plaintext"])
        .env("PATH", h.path())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let lines: Vec<String> = BufReader::new(child.stdout.take().unwrap())
        .lines()
        .map(Result::unwrap)
        .take_while(|l| !l.starts_with("warning:"))
        .collect();
    let url = lines
        .iter()
        .find(|l| l.contains("http://127.0.0.1:"))
        .expect("no loopback login URL");
    let host = url.split("http://").nth(1).unwrap().split('/').next().unwrap();
    let mut conn = std::net::TcpStream::connect(host).unwrap();
    write!(conn, "GET / HTTP/1.0\r\n\r\n").unwrap();
    let mut res = String::new();
    conn.read_to_string(&mut res).unwrap();
    child.kill().unwrap();
    child.wait().unwrap();
    assert!(res.starts_with("HTTP/1.0 "), "{res}");
}

/// The harness config plus `extra` TOML lines, loaded as the daemon would.
fn config_with(h: &Harness, extra: &str) -> tidepool_core::Config {
    let base = std::fs::read_to_string(&h.config).unwrap();
    std::fs::write(&h.config, format!("{base}{extra}\n")).unwrap();
    tidepool_core::Config::load(&h.config).unwrap()
}

#[test]
fn listen_defaults_to_loopback_7323() {
    let h = Harness::new();
    let addr = tidepoold::listen_addr(None, false, &config_with(&h, "")).unwrap();
    assert_eq!(addr.to_string(), "127.0.0.1:7323");
}

#[test]
fn file_listen_is_accepted_with_file_allow_plaintext() {
    let h = Harness::new();
    let cfg = config_with(&h, "listen = \"0.0.0.0:7400\"\nallow_plaintext = true");
    assert_eq!(
        tidepoold::listen_addr(None, false, &cfg).unwrap().to_string(),
        "0.0.0.0:7400"
    );
}

#[test]
fn file_listen_without_allow_plaintext_is_refused_naming_flag_and_key() {
    let h = Harness::new();
    config_with(&h, "listen = \"0.0.0.0:7400\"");
    let out = h.run_bin(&[]);
    assert!(!out.status.success());
    let err = stderr(&out);
    assert!(
        err.contains("--allow-plaintext") && err.contains("allow_plaintext = true"),
        "{err}"
    );
    assert!(!h.data.exists(), "refused before touching the data dir");
}

#[test]
fn flag_listen_overrides_file_listen() {
    let h = Harness::new();
    let cfg = config_with(&h, "listen = \"0.0.0.0:7400\"");
    let addr = tidepoold::listen_addr(Some("127.0.0.1:7401"), false, &cfg).unwrap();
    assert_eq!(addr.to_string(), "127.0.0.1:7401");

    let h = Harness::new();
    let cfg = config_with(&h, "listen = \"127.0.0.1:7400\"");
    let err = tidepoold::listen_addr(Some("0.0.0.0:7401"), false, &cfg).unwrap_err();
    assert!(err.to_string().contains("0.0.0.0:7401"), "{err}");
}

#[test]
fn allow_plaintext_flag_overrides_file_false() {
    let h = Harness::new();
    let cfg = config_with(&h, "listen = \"0.0.0.0:7400\"\nallow_plaintext = false");
    assert_eq!(
        tidepoold::listen_addr(None, true, &cfg).unwrap().to_string(),
        "0.0.0.0:7400"
    );
}

fn ifaces() -> Vec<(String, IpAddr)> {
    [
        ("lo", IpAddr::V4(Ipv4Addr::LOCALHOST)),
        ("eth0", IpAddr::V4(Ipv4Addr::new(192, 168, 1, 5))),
        ("docker0", IpAddr::V4(Ipv4Addr::new(172, 17, 0, 1))),
        ("br-1a2b", IpAddr::V4(Ipv4Addr::new(172, 18, 0, 1))),
        ("virbr0", IpAddr::V4(Ipv4Addr::new(192, 168, 122, 1))),
        ("lo", IpAddr::V6(Ipv6Addr::LOCALHOST)),
        ("eth0", IpAddr::V6(Ipv6Addr::new(0xfd00, 0, 0, 0, 0, 0, 0, 5))),
        ("eth0", IpAddr::V6(Ipv6Addr::new(0xfe80, 0, 0, 0, 0, 0, 0, 5))),
        ("veth9", IpAddr::V6(Ipv6Addr::new(0xfd00, 0, 0, 0, 0, 0, 0, 9))),
    ]
    .into_iter()
    .map(|(n, ip)| (n.to_owned(), ip))
    .collect()
}

#[test]
fn loopback_listen_prints_one_login_url_and_no_warning() {
    let lines = tidepoold::startup_lines("127.0.0.1:7323".parse().unwrap(), None, &ifaces(), "tok");
    assert_eq!(
        lines,
        [
            "tidepoold listening on http://127.0.0.1:7323/",
            "log in: http://127.0.0.1:7323/login?token=tok"
        ]
    );
}

#[test]
fn unspecified_ipv4_listen_prints_each_ipv4_interface_but_bridges_plus_loopback_and_warns() {
    let lines = tidepoold::startup_lines("0.0.0.0:7323".parse().unwrap(), None, &ifaces(), "tok");
    assert_eq!(lines[0], "tidepoold listening on http://0.0.0.0:7323/");
    assert_eq!(
        lines[1..3],
        [
            "log in: http://192.168.1.5:7323/login?token=tok",
            "log in: http://127.0.0.1:7323/login?token=tok"
        ]
    );
    assert_eq!(lines.len(), 4);
    assert!(lines[3].starts_with("warning: plaintext"), "{}", lines[3]);
}

#[test]
fn unspecified_ipv6_listen_prints_every_routable_interface_plus_loopback() {
    let lines = tidepoold::startup_lines("[::]:7323".parse().unwrap(), None, &ifaces(), "tok");
    assert_eq!(
        lines[1..4],
        [
            "log in: http://192.168.1.5:7323/login?token=tok",
            "log in: http://[fd00::5]:7323/login?token=tok",
            "log in: http://[::1]:7323/login?token=tok",
        ]
    );
    assert_eq!(
        lines.len(),
        5,
        "link-local fe80:: needs a zone id, and bridges mean nothing elsewhere: {lines:?}"
    );
}

#[test]
fn specific_non_loopback_listen_prints_that_address_and_warns() {
    let lines = tidepoold::startup_lines("192.168.1.5:80".parse().unwrap(), None, &ifaces(), "tok");
    assert_eq!(lines[1], "log in: http://192.168.1.5:80/login?token=tok");
    assert_eq!(lines.len(), 3);
    assert!(lines[2].starts_with("warning: plaintext"), "{}", lines[2]);
}

#[test]
fn url_prints_exactly_one_login_link_from_it() {
    let h = Harness::new();
    let cfg = config_with(&h, "url = \"https://agent.tail1234.ts.net/\"");
    let url = tidepoold::public_url(None, &cfg).unwrap();
    let lines = tidepoold::startup_lines("127.0.0.1:7323".parse().unwrap(), url.as_deref(), &ifaces(), "tok");
    assert_eq!(
        lines,
        [
            "tidepoold listening on http://127.0.0.1:7323/",
            "log in: https://agent.tail1234.ts.net/login?token=tok"
        ]
    );
}

#[test]
fn url_flag_overrides_the_file() {
    let h = Harness::new();
    let cfg = config_with(&h, "url = \"https://file.example\"");
    assert_eq!(
        tidepoold::public_url(Some("http://flag.example:8080"), &cfg)
            .unwrap()
            .as_deref(),
        Some("http://flag.example:8080")
    );
}

#[test]
fn non_http_url_is_refused_naming_the_key() {
    let h = Harness::new();
    config_with(&h, "url = \"agent.tail1234.ts.net\"");
    let out = h.run_bin(&[]);
    assert!(!out.status.success());
    let err = stderr(&out);
    assert!(err.contains("url") && err.contains("https://"), "{err}");
    assert!(!h.data.exists(), "refused before touching the data dir");
}

#[test]
fn second_daemon_on_same_data_dir_is_refused() {
    let h = Harness::new();
    let _first = h.start();
    let out = h.run_bin(&["--listen", "127.0.0.1:0"]);
    assert!(!out.status.success());
    assert!(stderr(&out).contains("another tidepoold"), "{}", stderr(&out));
}

/// `Daemon::start` with these options must fail; returns its error message.
fn start_err(opts: tidepoold::Options) -> String {
    match tidepoold::Daemon::start(opts) {
        Ok(_) => panic!("started despite a broken environment"),
        Err(e) => format!("{e:#}"),
    }
}

#[test]
fn preflight_refuses_a_missing_factory_dir() {
    let h = Harness::new();
    std::fs::remove_dir_all(&h.factory).unwrap();
    let err = start_err(h.options());
    assert!(
        err.contains("factory") && err.contains(h.factory.to_str().unwrap()),
        "{err}"
    );
}

#[test]
fn preflight_refuses_a_missing_tsx() {
    let h = Harness::new();
    std::fs::remove_file(h.factory.join("node_modules/.bin/tsx")).unwrap();
    let err = start_err(h.options());
    assert!(err.contains("node_modules/.bin/tsx"), "{err}");
}

#[test]
fn preflight_refuses_a_missing_factory_env_file() {
    let h = Harness::new();
    std::fs::remove_file(h.factory.join(".env")).unwrap();
    let err = start_err(h.options());
    assert!(err.contains(".env"), "{err}");
}

#[test]
fn preflight_refuses_node_missing_from_path() {
    let h = Harness::new();
    std::fs::remove_file(h.bin.join("node")).unwrap();
    // Only the fakes, so a real `node` on the test machine can't satisfy the check.
    let opts = tidepoold::Options {
        path: Some(h.bin.clone().into()),
        ..h.options()
    };
    let err = start_err(opts);
    assert!(err.contains("node") && err.contains("PATH"), "{err}");
}

#[test]
fn preflight_refuses_when_gh_is_not_logged_in() {
    let h = Harness::new();
    h.gh_script(
        r#"[ "$1 $2" = "auth status" ] && { echo 'You are not logged into any GitHub hosts' >&2; exit 1; }; exit 0"#,
    );
    let err = start_err(h.options());
    assert!(
        err.contains("gh auth status") && err.contains("not logged into"),
        "{err}"
    );
}

#[test]
fn preflight_refuses_when_docker_is_unreachable() {
    let h = Harness::new();
    h.fake_bin(
        "docker",
        "echo 'permission denied while trying to connect to the Docker daemon socket' >&2; exit 1",
    );
    let out = h.run_bin(&["--listen", "127.0.0.1:0"]);
    assert!(!out.status.success());
    let err = stderr(&out);
    assert!(
        err.contains("docker info") && err.contains("permission denied"),
        "{err}"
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
    let (status, body) = get(&authed(&h.start()).await, "/").await;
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
    assert_eq!(h.gh_calls(), vec![vec!["issue", "create", "--body", "two\nlines"]]);

    h.factory_scenario("echo \"$@\"; exit 3");
    let out = std::process::Command::new(h.factory.join("node_modules/.bin/tsx"))
        .arg("x")
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(3));
    assert_eq!(String::from_utf8_lossy(&out.stdout), format!("{VERSION_LINE}\nx\n"));
}
