//! A minimal kanade client.
//!
//! It accepts SOCKS5 and static forwards, TCP and UDP, and carries them to one
//! server in HTTP/3 CONNECT tunnels. There is no routing, no DNS and no
//! system integration.
//!
//! A program that wants to have one inside starts it and stops it:
//!
//! ```no_run
//! # async fn example() -> anyhow::Result<()> {
//! use kanade_client::config::{Config, Server, Socks5};
//!
//! let server = Server::new("proxy.example.org", "alice", "a long password");
//! let mut config = Config::new(server, "/opt/example/libcronet.so");
//! config.socks5.push(Socks5::new("127.0.0.1:0".parse()?));
//!
//! let client = kanade_client::start(config).await?;
//! client.check(std::time::Duration::from_secs(10)).await?;
//! println!("SOCKS5 on {}", client.listening().socks5[0]);
//! client.stop().await;
//! # Ok(())
//! # }
//! ```
//!
//! - [`config`]: the settings, also as a TOML file;
//! - [`link`]: `kanade://` links instead of its server;
//! - [`cronet`]: HTTP/3 as Chromium speaks it;
//! - [`tunnel`]: CONNECT with padding, over any [`transport`];
//! - [`relay`] and [`recovery`]: the `b2on+recovery` loss strategy;
//! - [`inbound`] and [`inbound_udp`]: what listens on this machine;
//! - [`lan`]: private networks behind other clients. Experimental.

pub mod config;
pub mod cronet;
mod error;
pub mod inbound;
pub mod inbound_udp;
pub mod lan;
pub mod link;
mod meter;
mod process;
pub mod recovery;
pub mod relay;
mod running;
pub mod transport;
pub mod tunnel;
mod udp;

pub use error::{Error, ErrorKind};
pub use meter::Stats;
pub use running::{Listening, Running, start};

/// Run a client until something fails.
pub async fn run(config: config::Config) -> anyhow::Result<()> {
    start(config).await?.wait().await
}
