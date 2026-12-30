# kanade for Rust programs

A client for [kanade](https://github.com/ShirabeNetwork/Kanade) inside of your program: start it, use its SOCKS5 proxy, and stop it. **Experimental**; it may change in incompatible ways.

```toml
[dependencies]
shirabe-kanade = { version = "=0.4.2-beta", default-features = false }
```

In the code it is `kanade_client`:

```rust,no_run
use kanade_client::config::{Server, Socks5};
use kanade_client::{Builder, Inbounds};

# async fn example() -> anyhow::Result<()> {
let server = Server::new("proxy.example.org", "alice", "a long password");
let client = Builder::new(server, "/opt/example/libcronet.so")
    .proxy(Inbounds::new().socks5(Socks5::new("127.0.0.1:0".parse()?)))
    .start()
    .await?;
println!("SOCKS5 on {}", client.listening().socks5[0]);
client.stop().await;
# Ok(())
# }
```

It loads [libcronet](https://github.com/ShirabeNetwork/Kanade-Cronet/releases/tag/v154.0.8037.49-3) at run time. [The guide](https://github.com/ShirabeNetwork/Kanade/blob/main/docs/integration/rust.md) says how to get it, how to reach private networks behind a NAT, what the errors mean, and how to ship your program.

The crates `kanade` and `kanade-client` on crates.io belong to another project.

Source-available under AGPL-3.0 + No Capture (`LICENSE`), not OSI-approved open source. This applies to programs that contain it too.
