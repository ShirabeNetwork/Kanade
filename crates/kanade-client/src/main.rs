use std::path::PathBuf;

use anyhow::Result;
use clap::Parser;
use kanade_client::{config::Config, link};
use tracing_subscriber::EnvFilter;

/// Minimal kanade client.
#[derive(Parser)]
#[command(version)]
struct Args {
    /// Configuration file.
    #[arg(short, long, default_value = "client.toml")]
    config: PathBuf,
    /// Take server credentials and loss strategy from a kanade:// link.
    /// A configured CA or IP requires the same host, port and sni. Without a
    /// value, or with "-", the link comes from the variable KANADE_URI or
    /// else from standard input, where other users cannot see the password.
    #[arg(long, value_name = "LINK", num_args = 0..=1, default_missing_value = "-")]
    from_uri: Option<String>,
    /// Print the link as [server] and [transport] sections, password
    /// included, and exit. Reads no configuration file.
    #[arg(long, requires = "from_uri")]
    print_config: bool,
}

#[tokio::main]
async fn main() -> Result<()> {
    let args = Args::parse();
    let filter = EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info"));
    tracing_subscriber::fmt()
        .with_env_filter(filter)
        .with_writer(std::io::stderr)
        .init();
    let link = match &args.from_uri {
        Some(argument) => {
            let variable = std::env::var(link::VARIABLE).ok();
            let link = link::read(argument, variable, std::io::stdin().lock())?;
            for note in link::unsupported(&link) {
                tracing::warn!("{note}");
            }
            Some(link)
        }
        None => None,
    };
    if let (true, Some(link)) = (args.print_config, &link) {
        print!("{}", link.to_client_toml_fragment());
        return Ok(());
    }
    let config = Config::load(&args.config, link.as_ref())?;
    tokio::select! {
        r = kanade_client::run(config) => r,
        r = tokio::signal::ctrl_c() => Ok(r?),
    }
}
