use std::net::SocketAddr;
use std::path::PathBuf;

use anyhow::Result;
use clap::Parser;
use tidepoold::{Daemon, Options, parse_listen};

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
    })?;
    let listener = tokio::net::TcpListener::bind(cli.listen).await?;
    let addr = listener.local_addr()?;
    println!("tidepoold listening on http://{addr}/");
    println!("log in: http://{addr}/login?token={}", daemon.token);
    axum::serve(listener, daemon.router()).await?;
    Ok(())
}
