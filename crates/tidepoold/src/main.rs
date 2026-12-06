use std::net::IpAddr;
use std::path::PathBuf;

use anyhow::Result;
use clap::Parser;
use nix::ifaddrs::getifaddrs;
use tidepool_core::Config;
use tidepoold::{Daemon, Options, listen_addr, startup_lines};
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
    /// Address to listen on: ip or ip:port, loopback unless plaintext is allowed
    /// [default: `listen` in tidepool.toml, else 127.0.0.1:7323]
    #[arg(long)]
    listen: Option<String>,
    /// Allow a non-loopback listen address: unencrypted HTTP reachable from the network
    #[arg(long)]
    allow_plaintext: bool,
}

#[tokio::main]
async fn main() -> Result<()> {
    let cli = Cli::parse();
    // Checked before Daemon::start so a refused address touches nothing; start() reads the file again.
    let listen = listen_addr(cli.listen.as_deref(), cli.allow_plaintext, &Config::load(&cli.config)?)?;
    let daemon = Daemon::start(Options {
        config: cli.config,
        data: cli.data,
        path: None,
        cancel_grace: std::time::Duration::from_secs(30),
    })?;
    let listener = tokio::net::TcpListener::bind(listen).await?;
    let interfaces: Vec<IpAddr> = getifaddrs()?
        .filter_map(|i| i.address)
        .filter_map(|a| {
            (a.as_sockaddr_in().map(|v4| IpAddr::V4(v4.ip())))
                .or_else(|| a.as_sockaddr_in6().map(|v6| IpAddr::V6(v6.ip())))
        })
        .collect();
    for line in startup_lines(listener.local_addr()?, &interfaces, &daemon.token) {
        println!("{line}");
    }
    let mut term = signal(SignalKind::terminate())?;
    tokio::select! {
        r = axum::serve(listener, daemon.router()) => r?,
        _ = term.recv() => {}
        _ = tokio::signal::ctrl_c() => {}
    }
    daemon.stop().await;
    Ok(())
}
