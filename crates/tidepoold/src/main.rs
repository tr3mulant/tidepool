use std::net::SocketAddr;
use std::path::PathBuf;

use anyhow::Result;
use clap::Parser;
use tidepoold::{Daemon, Options, parse_listen};
use tokio::signal::unix::{SignalKind, signal};

#[derive(Parser)]
#[command(version, about = "tidepool daemon")]
struct Cli {
    /// Path to tidepool.toml
    #[arg(long, default_value = "./tidepool.toml")]
    config: PathBuf,
    /// Data dir (created 0700)
    #[arg(long, default_value = "./.tidepool/")]
    data: PathBuf,
    /// Loopback address to listen on: ip or ip:port
    #[arg(long, default_value = "127.0.0.1", value_parser = parse_listen)]
    listen: SocketAddr,
}

#[tokio::main]
async fn main() -> Result<()> {
    let cli = Cli::parse();
    let daemon = Daemon::start(Options {
        config: cli.config,
        data: cli.data,
        path: None,
        cancel_grace: std::time::Duration::from_secs(30),
    })?;
    let listener = tokio::net::TcpListener::bind(cli.listen).await?;
    let addr = listener.local_addr()?;
    println!("tidepoold listening on http://{addr}/");
    println!("log in: http://{addr}/login?token={}", daemon.token);
    let mut term = signal(SignalKind::terminate())?;
    tokio::select! {
        r = axum::serve(listener, daemon.router()) => r?,
        _ = term.recv() => {}
        _ = tokio::signal::ctrl_c() => {}
    }
    // Dropping the daemon sends SIGTERM to every Captain process group.
    drop(daemon);
    Ok(())
}
