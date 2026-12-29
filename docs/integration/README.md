# Third-party integration

How to put a kanade client inside of your own program or app, one guide for each way to do it. Each goes from the installation over the first request to the handling of errors, and needs none of the others.

| Your program | Guide | Install it with | |
|---|---|---|---|
| C#, .NET 8 or later | [csharp.md](csharp.md) | [NuGet](https://www.nuget.org/packages/ShirabeNetwork.Kanade) | `dotnet add package ShirabeNetwork.Kanade --version 0.4.0-beta` |
| Android, in Kotlin or Java | [android.md](android.md) | Gradle, from [GitHub Packages](https://github.com/ShirabeNetwork/Kanade/packages) | `implementation("io.github.shirabenetwork:kanade-android:0.4.0-beta")` |
| iOS and macOS, in Swift | [swift.md](swift.md) | the Swift Package Manager | `.package(url: "https://github.com/ShirabeNetwork/Kanade", exact: "0.4.0-beta")` |
| iOS and macOS, in Objective-C | [objective-c.md](objective-c.md) | the same, in Xcode | |
| Rust | [rust.md](rust.md) | Cargo, from [crates.io](https://crates.io/crates/shirabe-kanade) | `cargo add shirabe-kanade@=0.4.0-beta --no-default-features` |
| Go | [go.md](go.md) | Go modules | `go get github.com/ShirabeNetwork/Kanade/ffi/go@v0.4.0-beta` |
| C, C++, and languages that can call C | [c.md](c.md) | an archive from the [releases](https://github.com/ShirabeNetwork/Kanade/releases) | |

The packages for C#, Android, iOS and macOS have everything in them. Go needs the archive for C too, and Rust needs libcronet; their guides say where to get it. For Android, GitHub wants an account. The guide has a way without one.

**All of this is experimental.** It may change in incompatible ways, so name the exact version, and read the [notes of the release](https://github.com/ShirabeNetwork/Kanade/releases) before you take a newer one: what you have to change is under *Breaking changes*. What goes over the network is that of 0.3.0, so every server from 0.3.0 on works with it.

## What you get

Your program gives the library a server and a login, and gets a SOCKS5 proxy for TCP and UDP on a port of its own, or ports that lead to one target each. You point your HTTP client, or whatever else you have, at that port. When you stop the client, the ports are free and all connections are closed.

There is no VPN, no routing and no DNS in it, and no [private networks](../manual.md#private-networks-experimental) yet. If your program needs a VPN, it has to turn packets into connections to the SOCKS5 proxy itself.

You also need a server. [The manual](../manual.md#2-running-the-server) says how to run one.

If you only want a SOCKS5 proxy next to your program, you need no library: start [`kanade-client`](../manual.md#4-running-the-client) and use its port.

## Errors

They are the same everywhere, only the names differ a little:

| Kind | Meaning | What to do |
|---|---|---|
| argument | A setting is not what it should be, such as a name instead of an IP address. | If the user typed it, ask again. Otherwise it is a mistake in your program. |
| config | A setting is missing or wrong, such as a broken `kanade://` link. | The same. |
| listen | It cannot listen on the port. Most likely the port is taken. | Use port 0, and ask which one it got. |
| libcronet | libcronet is not there or does not start. | Your program is not packaged as its guide says. |
| unreachable | The server does not answer, or has another certificate. | Try again later. |
| refused | The server does not accept the login, or is no kanade server. Servers do not tell which. | Ask for the login. Do not try again with the same one. |
| internal | A mistake in the library. | [Report it](https://github.com/ShirabeNetwork/Kanade/issues). |

Decide by the kind and never by the message, which is for people and may change. It never contains the password.

These are errors of starting and checking a client. Once it runs, it connects again by itself whenever the network comes back. If a single connection fails, your HTTP client gets an error from the SOCKS5 proxy as from any other. To find out whether that is because of the server, check the client.

## Before you ship

- **Give the SOCKS5 proxy a login.** Everybody who can reach the port can use your server. On `127.0.0.1` these are the other programs and users of the computer, or the other apps of the phone. The guides show how, with a new password at each start.
- **Never listen on an address other than `127.0.0.1`** unless others are supposed to use the proxy.
- **Never take the path of libcronet from somebody you do not trust.** It becomes a part of your process. All packages except the crate come with it and find it themselves.
- **Keep the user's password where the system keeps passwords.** A `kanade://` link contains it too.
- **Do not log at the level *debug* at your users'.** It names what they connect to.
- **Update.** libcronet is a part of Chromium and gets its security fixes only with a new release.
- **Pass the licences on.** kanade is under [AGPL-3.0 with a legally binding exclusion](../../LICENSE), and that applies to a program that contains the library. All packages come with the licences of what is inside of them, which your program has to pass on too. Whether this fits together with the terms of an app store is for you to find out.

## Testing without a server

This repository has a small server that runs on your computer, only for tests. `scripts/ffi.py` starts it and then your program, which finds it in the variables `KANADE_SERVER`, `KANADE_PORT`, `KANADE_USERNAME`, `KANADE_PASSWORD`, `KANADE_IP` and `KANADE_CA`:

```sh
git clone --branch v0.4.0-beta https://github.com/ShirabeNetwork/Kanade
cd Kanade
cargo test --locked -p kanade-server --lib --no-run --message-format json >peer.json
python3 scripts/ffi.py /path/to/your/program
```

It fails if your program does. To see the errors, give your program a wrong password, or a port where nothing is.
