use std::path::PathBuf;

use anyhow::Result;
use clap::Parser;
use kanade_client::config::Config;
use tracing_subscriber::EnvFilter;

/// Minimal kanade client.
#[derive(Debug, Parser)]
#[command(version)]
struct Args {
    /// Configuration file.
    #[arg(short, long, default_value = "client.toml")]
    config: PathBuf,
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
    tokio::select! {
        r = kanade_client::run(config) => r,
        r = tokio::signal::ctrl_c() => Ok(r?),
    }
}
