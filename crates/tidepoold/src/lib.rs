//! The daemon: startup sequence and a thin axum layer over `tidepool-core`.

use std::ffi::OsString;
use std::fs::{DirBuilder, File, TryLockError};
use std::net::{IpAddr, SocketAddr};
use std::os::unix::fs::DirBuilderExt;
use std::path::PathBuf;

use anyhow::{Context, Result, bail};
use axum::Router;
use axum::http::{StatusCode, Uri, header};
use axum::response::{IntoResponse, Response};
use include_dir::{Dir, include_dir};
use tidepool_core::{Config, Store};

/// Port used when `--listen` names no port.
pub const DEFAULT_PORT: u16 = 7323;

static WEB: Dir = include_dir!("$TIDEPOOL_WEB_DIST");

pub struct Options {
    pub config: PathBuf,
    pub data: PathBuf,
    /// PATH for child processes (`gh`, the Captain). `None` inherits the daemon's.
    pub path: Option<OsString>,
}

pub struct Daemon {
    pub config: Config,
    pub store: Store,
    pub path: Option<OsString>,
    /// Held for the daemon's lifetime; the OS releases it on exit or crash.
    _lock: File,
}

impl Daemon {
    /// Startup sequence: config, data dir, lock, store.
    pub fn start(opts: Options) -> Result<Daemon> {
        let config = Config::load(&opts.config)?;
        DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(&opts.data)
            .with_context(|| format!("creating data dir {}", opts.data.display()))?;
        let lock = File::create(opts.data.join("lock"))?;
        match lock.try_lock() {
            Ok(()) => {}
            Err(TryLockError::WouldBlock) => bail!(
                "another tidepoold is using data dir {}",
                opts.data.display()
            ),
            Err(TryLockError::Error(e)) => return Err(e).context("locking data dir"),
        }
        let store = Store::open(&opts.data.join("tidepool.db"))?;
        Ok(Daemon {
            config,
            store,
            path: opts.path,
            _lock: lock,
        })
    }

    pub fn router(&self) -> Router {
        Router::new().fallback(page)
    }
}

/// Serves the embedded page; unknown paths get `index.html`.
async fn page(uri: Uri) -> Response {
    let path = uri.path().trim_start_matches('/');
    let file = WEB.get_file(path).or_else(|| WEB.get_file("index.html"));
    let Some(file) = file else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let mime = match file.path().extension().and_then(|e| e.to_str()) {
        Some("html") => "text/html; charset=utf-8",
        Some("js") => "text/javascript",
        Some("css") => "text/css",
        Some("svg") => "image/svg+xml",
        Some("json") => "application/json",
        _ => "application/octet-stream",
    };
    ([(header::CONTENT_TYPE, mime)], file.contents()).into_response()
}

/// Parses `--listen`: `ip` or `ip:port`, loopback only.
pub fn parse_listen(s: &str) -> Result<SocketAddr> {
    let addr = match s.parse::<IpAddr>() {
        Ok(ip) => SocketAddr::new(ip, DEFAULT_PORT),
        Err(_) => s
            .parse()
            .with_context(|| format!("invalid address {s:?}"))?,
    };
    if !addr.ip().is_loopback() {
        bail!(
            "{addr} is not a loopback address; use tailscale serve or a reverse proxy for remote access"
        );
    }
    Ok(addr)
}
