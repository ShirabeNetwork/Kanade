use std::io::{IsTerminal, Write};
use std::path::PathBuf;

use anyhow::Result;
use clap::Parser;
use kanade_proto::uri::Loss;
use kanade_server::{Server, config::Config, link};
use tracing_subscriber::EnvFilter;

/// Minimal kanade server.
#[derive(Debug, Parser)]
#[command(version)]
struct Args {
    /// Configuration file.
    #[arg(short, long, default_value = "server.toml")]
    config: PathBuf,
    /// Check the configuration, certificate and key, then exit. A running
    /// server does not mind.
    #[arg(long)]
    check: bool,
    /// Write the HTTP/3 Envoy configuration, including credentials, to
    /// redirected stdout. DOMAIN is the certificate DNS name.
    #[arg(long, value_name = "DOMAIN", conflicts_with_all = ["check", "link"])]
    render_envoy: Option<String>,
    /// Print a kanade:// link for every user, password included, and exit.
    /// ADDRESS is the public HOST[:PORT]. The default is `front.port`.
    #[arg(long, value_name = "ADDRESS", conflicts_with = "check")]
    link: Option<String>,
    /// Loss strategy for new links, b2on (default) or b2on+recovery.
    #[arg(long, requires = "link")]
    loss: Option<Loss>,
    /// Name in the server's certificate for new links, if ADDRESS is another
    /// host, such as a relay, or an IP address.
    #[arg(long, value_name = "NAME", requires = "link")]
    sni: Option<String>,
}

#[tokio::main]
async fn main() -> Result<()> {
    let args = Args::parse();
    let filter = EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info"));
    tracing_subscriber::fmt()
        .with_env_filter(filter)
        .with_writer(std::io::stderr)
        .init();
    let config = Config::load(&args.config)?;
    if let Some(domain) = &args.render_envoy {
        anyhow::ensure!(
            !std::io::stdout().is_terminal(),
            "redirect the secret YAML to a private file"
        );
        std::io::stdout()
            .lock()
            .write_all(config.render_envoy(domain)?.as_bytes())?;
        return Ok(());
    }
    if let Some(address) = &args.link {
        let loss = args.loss.unwrap_or_default();
        for link in link::links(&config, address, loss, args.sni.as_deref())? {
            println!("{link}");
        }
        return Ok(());
    }
    if args.check {
        return Server::check(&config);
    }
    let server = Server::bind(config)?;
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
