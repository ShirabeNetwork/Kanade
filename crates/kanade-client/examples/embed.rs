//! A SOCKS5 proxy on a free port until you press Enter. The settings come from
//! the environment, see `ffi/c/examples/example.c`.

use std::env::var;
use std::time::Duration;

use anyhow::Context;
use kanade_client::config::{Server, Socks5};
use kanade_client::{Builder, Inbounds};

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let mut server = Server::new(
        var("KANADE_SERVER")?,
        var("KANADE_USERNAME")?,
        var("KANADE_PASSWORD")?,
    );
    if let Ok(port) = var("KANADE_PORT") {
        server.port = port.parse()?;
    }
    server.ip = var("KANADE_IP").ok().map(|ip| ip.parse()).transpose()?;
    server.ca = var("KANADE_CA").ok().map(Into::into);
    let libcronet = var("KANADE_LIBCRONET").context("KANADE_LIBCRONET is the path of libcronet")?;
    let client = Builder::new(server, libcronet)
        .proxy(Inbounds::new().socks5(Socks5::new("127.0.0.1:0".parse()?)))
        .start()
        .await?;
    client.check(Duration::from_secs(10)).await?;
    println!("SOCKS5 on {}", client.listening().socks5[0]);
    tokio::task::spawn_blocking(|| std::io::stdin().read_line(&mut String::new())).await??;
    client.stop().await;
    println!("stopped");
    Ok(())
}
