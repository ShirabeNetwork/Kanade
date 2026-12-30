# Third-party integration

> [!CAUTION]
> **If your app or program contains the kanade library, you must update to [0.4.1-beta](https://github.com/ShirabeNetwork/Kanade/releases/tag/v0.4.1-beta).** 0.4.0-beta has no limits for memory or connections at all, so iOS and Android will kill your app or its tunnel when it runs out of memory. Do not ship it, and replace it where you have. On Android, set the limits too. See [Memory and connections](#memory-and-connections).

How to put a kanade client inside of your own program or app, one guide for each way to do it. Each goes from the installation over the first request to the handling of errors, and needs none of the others.

| Your program | Guide | Install it with | |
|---|---|---|---|
| C#, .NET 8 or later | [csharp.md](csharp.md) | [NuGet](https://www.nuget.org/packages/ShirabeNetwork.Kanade) | `dotnet add package ShirabeNetwork.Kanade --version 0.4.1-beta` |
| Android, in Kotlin or Java | [android.md](android.md) | Gradle, from [GitHub Packages](https://github.com/ShirabeNetwork/Kanade/packages) | `implementation("io.github.shirabenetwork:kanade-android:0.4.1-beta")` |
| iOS and macOS, in Swift | [swift.md](swift.md) | the Swift Package Manager | `.package(url: "https://github.com/ShirabeNetwork/Kanade", exact: "0.4.1-beta")` |
| iOS and macOS, in Objective-C | [objective-c.md](objective-c.md) | the same, in Xcode | |
| Rust | [rust.md](rust.md) | Cargo, from [crates.io](https://crates.io/crates/shirabe-kanade) | `cargo add shirabe-kanade@=0.4.1-beta --no-default-features` |
| Go | [go.md](go.md) | Go modules | `go get github.com/ShirabeNetwork/Kanade/ffi/go@v0.4.1-beta` |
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

## Memory and connections

A computer does not care, but a phone ends a process that takes too much memory. iOS allows a Network Extension about 50 MB, and Android ends whatever is large when it needs room.

**What takes memory.** A client without connections takes about 2 MB, and an idle connection 20 to 40 kB. On a virtual iPhone, an app opened 1,000 connections to a client in a Network Extension and left some of the answers unread. The extension never had more than 15 MB of the 52 MB that iOS allowed it, and 4 MB soon after a release.

A connection has buffers only while data is on its way. When an application does not read, its connection stops, and the server with it; what Chromium has received until then stays in memory, at most 15 MB for all connections together. The library never keeps data for an application that is gone.

**What the client does by itself.** There are three limits, all of them optional. When a client comes to one, it closes the connections that have been quiet for the longest:

| Limit | What happens there |
|---|---|
| connections | One more TCP connection or UDP flow takes the place of one that has been quiet for two seconds. If all are busy, the new one is refused. |
| idle timeout | Connections without a byte in either direction for this long are closed. This also ends those that only wait, such as a terminal or a push service, so take minutes and not seconds. |
| memory | From three quarters on, buffers get smaller and connections that have been quiet for a minute are closed. From nine tenths on, two seconds are enough, and new connections only take the place of others. **On iOS this is always on**, with the limit that iOS sets. |

Every TCP connection is also an open file, of which iOS and macOS allow a process 256 unless it asks for more. When three quarters of them are open, whatever they are, a new connection only takes the place of a quiet one, so that something is left for the rest of your program. This needs no setting.

Neither does this: when several applications do not read their answers, or only slowly, those fill the 15 MB, and nothing more arrives for anybody. If that goes on for three seconds, the client closes half of those that have stopped reading, the longest first, and after five seconds also slow ones. An application that pauses a download, or takes it slowly on purpose, should be able to continue it on a new connection.

The memory is that of your whole process, but only connections can be closed. If the rest of your program takes all of it, a client has none. On a Mac, do not set this limit: macOS keeps small blocks that were freed for the process, so its memory does not become less when connections close, and the client would close more and more. iOS, Android and Linux take the memory back.

A server allows 512 connections and flows for each client. More than that wait until others end, and fail after 20 seconds.

**What you can do.** Ask a client at any time how many connections and UDP flows it has, how many bytes went through, how many it has closed, and how much memory the process uses. And tell it to release its connections, all of them or those that have been quiet for some time, when the system says that memory is low.

**What applications see.** A connection that the client closes is reset. An application gets an error and not the end of the data, so it never takes a part of a file for the whole, and usually connects again. The ports of the client stay open, and so does its connection to the server.

**What to set.**

| Where | Limits |
|---|---|
| An app or a Network Extension on iOS | None are necessary. Release what is quiet when iOS reports memory pressure. |
| An app on Android | **At least a number of connections and an idle timeout**, such as 200 and ten minutes, because Android does not say how much is too much. Release what is quiet in `onTrimMemory`. |
| A small Linux device, such as a router | A memory limit that leaves room for the rest of the system |
| A computer | None |

### Update from 0.4.0-beta

0.4.0-beta has nothing of all this. Your code stays as it is, except in Rust; take the new version and build again:

| | |
|---|---|
| C#, Android, Swift, Objective-C | Change the version number. The library comes with the package. |
| Go | Change the version number, and take the archive with `libkanade` of the same version. The old one does not have the new functions. |
| C, C++ | Take the new archive, the header and the library together. A program that was built with the old header runs with the new library too. |
| Rust | Change the version number. If you write all fields of a `Config`, add `limits: Default::default()`. |

Then set the limits from the table above. The server and your `kanade://` links stay as they are.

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
git clone --branch v0.4.1-beta https://github.com/ShirabeNetwork/Kanade
cd Kanade
cargo test --locked -p kanade-server --lib --no-run --message-format json >peer.json
python3 scripts/ffi.py /path/to/your/program
```

It fails if your program does. To see the errors, give your program a wrong password, or a port where nothing is.
