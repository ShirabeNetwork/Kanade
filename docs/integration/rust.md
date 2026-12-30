# kanade in Rust

[All integrations](README.md) · **Experimental**

For Rust 1.88 or later on Linux, macOS, Windows, Android and iOS. The crate is the client itself, without the C API between it and your program. It is asynchronous and needs [Tokio](https://tokio.rs). Building it takes a C compiler and CMake.

## Install

It is [`shirabe-kanade`](https://crates.io/crates/shirabe-kanade) on crates.io, and `kanade_client` in the code. `kanade` and `kanade-client` there belong to another project.

```toml
[dependencies]
shirabe-kanade = { version = "=0.4.1-beta", default-features = false }
reqwest = { version = "0.12", features = ["socks"] }
tokio = { version = "1", features = ["macros", "rt-multi-thread"] }
```

Without the default features it leaves out what only the program `kanade-client` needs.

It also needs libcronet, which it loads at run time. [Kanade-Cronet](https://github.com/ShirabeNetwork/Kanade-Cronet/releases/tag/v154.0.8037.49-3) has it for every system:

```sh
target=linux-x64   # or linux-arm64, macos-arm64, macos-x64, windows-x64, …
url=https://github.com/ShirabeNetwork/Kanade-Cronet/releases/download/v154.0.8037.49-3
curl -L -O $url/libcronet-154.0.8037.49-$target.tar.gz -O $url/SHA256SUMS
shasum -a 256 --check --ignore-missing SHA256SUMS
tar xzf libcronet-154.0.8037.49-$target.tar.gz
```

Git Bash on Windows has `sha256sum` in place of `shasum -a 256`.

## Use it

This starts a client, loads a page through it, and stops it.

```rust
use std::time::Duration;

use kanade_client::config::{Config, Server, Socks5};
use kanade_client::{Error, ErrorKind, Running};

fn advice(error: &Error) -> &'static str {
    match error.kind() {
        ErrorKind::Config => "check the settings",
        ErrorKind::Listen => "the port is taken",
        ErrorKind::Libcronet => "install this program again",
        ErrorKind::Unreachable => "check the network and try again",
        ErrorKind::Refused => "check the user name and the password",
        _ => "please report this",
    }
}

async fn start(password: String, libcronet: String) -> Result<Running, Error> {
    let server = Server::new("proxy.example.org", "alice", password);
    let mut config = Config::new(server, libcronet);
    config.socks5.push(Socks5::new(([127, 0, 0, 1], 0).into()));

    let client = kanade_client::start(config).await?;
    // Starting it does not ask the server. This does.
    if let Err(error) = client.check(Duration::from_secs(10)).await {
        client.stop().await;
        return Err(error);
    }
    Ok(client)
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let password = std::env::var("KANADE_PASSWORD")?;
    let libcronet = std::env::var("KANADE_LIBCRONET")?;
    let client = match start(password, libcronet).await {
        Ok(client) => client,
        Err(error) => return Err(format!("{error}: {}", advice(&error)).into()),
    };

    let proxy = format!("socks5h://{}", client.listening().socks5[0]);
    let web = reqwest::Client::builder()
        .proxy(reqwest::Proxy::all(proxy)?)
        .build()?;
    let page = web.get("https://example.com/").send().await?.text().await;

    client.stop().await;
    println!("{}", page?);
    Ok(())
}
```

It is `socks5h` and not `socks5`: with the `h`, reqwest leaves the name to the proxy. Otherwise your computer looks it up itself, outside of the tunnel.

### More settings

- `Socks5` has a `username` and a `password`. Set both, the password anew at each start: without them, every program on the computer can use the server. Give them to reqwest with `Proxy::basic_auth`.
- `Config::set_link` takes the server from a `kanade://` link, which `link.parse()` reads.
- `config.forward` and `config.forward_udp` take a `Forward`, a port that leads to one target, for programs that know no SOCKS5.
- `config.limits` is for devices with little memory, [see below](#memory-and-connections).
- `Config::load` reads a configuration file of `kanade-client`.

Your program can also do without the ports: `kanade_client::tunnel` opens tunnels directly. That part changes the most.

## Errors

`start` and `check` return a `kanade_client::Error` with a `kind()`:

| Kind | Meaning | What to do |
|---|---|---|
| `Config` | A setting is missing or wrong. | If the user typed it, ask again. |
| `Listen` | The port is most likely taken. | Use port 0 and `client.listening()`. |
| `Libcronet` | libcronet cannot be loaded or does not start. | Look at the path. |
| `Unreachable` | The server does not answer, or has another certificate. | Try again later. |
| `Refused` | The server does not accept the login, or is no kanade server. | Ask for the login. Do not try again with the same one. |

There may be more later, so a `match` needs a `_`. The text of an error has all its causes on one line, and is for people.

For more detail, the crate writes to [`tracing`](https://docs.rs/tracing). At the level `DEBUG` that names what your users connect to.

## While it runs

- A client connects again by itself after the network was gone.
- `client.stop().await` returns when the ports are free and all connections are closed. Dropping a client ends it too, but does not wait for that.
- `client.wait().await` only returns if something in the client fails, which takes a mistake in it.
- The runtime has to live as long as the client.

### Memory and connections

[What takes memory, and what the limits do](README.md#memory-and-connections). In Rust they are in the configuration:

```rust
config.limits.connections = 200;
config.limits.idle_timeout = Some(Duration::from_secs(600));
config.limits.memory = 64 << 20;
```

`client.stats()` says how many connections and UDP flows are open and how much memory the process uses. `client.release(Duration::from_secs(60)).await` closes what has been quiet for a minute, and with `Duration::ZERO` everything. The client itself goes on.

## Ship it

Your program needs libcronet and has to know its path. Build that from the path of your program (`std::env::current_exe()`), and never take it from somebody you do not trust: libcronet becomes a part of your process.

For an app on a phone, the packages for [Android](android.md) and [Swift](swift.md) already have it in the right place.

Pass on the licences: that of kanade, those of its dependencies (`cargo about` or `cargo deny` can collect them), and those in the archive of libcronet.

## When it does not work

| What you see | Why |
|---|---|
| `ErrorKind::Libcronet` | The path is wrong, or the file is for another system or processor. On macOS, one that a browser downloaded needs `xattr -d com.apple.quarantine`. |
| `there is no reactor running` | `start` was not called inside of a Tokio runtime. |
| `Unreachable` though the server runs | It needs UDP, by default to port 443. Many company networks block that. |
