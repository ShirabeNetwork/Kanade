use std::path::PathBuf;

use anyhow::Result;
use clap::Parser;
use kanade_server::{Server, config::Config};
use tracing_subscriber::EnvFilter;

/// Minimal kanade server.
#[derive(Debug, Parser)]
#[command(version)]
struct Args {
    /// Configuration file.
    #[arg(short, long, default_value = "server.toml")]
    config: PathBuf,
    /// Check the configuration, certificate and key, then exit. Binds the
    /// configured address for a moment.
    #[arg(long)]
    check: bool,
}

#[tokio::main]
async fn main() -> Result<()> {
    let args = Args::parse();
    let filter = EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info"));
    tracing_subscriber::fmt()
        .with_env_filter(filter)
        .with_writer(std::io::stderr)
        .init();
    let server = Server::bind(Config::load(&args.config)?)?;
    if args.check {
        return Ok(());
    }
    tracing::info!("listening on UDP {}", server.local_addr()?);
    tokio::select! {
        () = server.run() => {}
        () = reload_on_hangup(&server) => {}
        r = shutdown() => r?,
    }
    tracing::info!("shutting down");
    server.close().await;
    Ok(())
}

async fn shutdown() -> Result<()> {
    #[cfg(unix)]
    {
        use tokio::signal::unix::{SignalKind, signal};
        let mut terminate = signal(SignalKind::terminate())?;
        tokio::select! {
            r = tokio::signal::ctrl_c() => r?,
            _ = terminate.recv() => {}
        }
    }
    #[cfg(not(unix))]
    tokio::signal::ctrl_c().await?;
    Ok(())
}

/// Certificates are renewed by another program, which then sends SIGHUP.
async fn reload_on_hangup(server: &Server) {
    #[cfg(unix)]
    {
        use tokio::signal::unix::{SignalKind, signal};
        if let Ok(mut hangup) = signal(SignalKind::hangup()) {
            while hangup.recv().await.is_some() {
                match server.reload_certificate() {
                    Ok(()) => tracing::info!("certificate reloaded"),
                    Err(e) => tracing::error!("keeping the old certificate: {e:#}"),
                }
            }
        }
    }
    #[cfg(not(unix))]
    let _ = server;
    std::future::pending().await
}
