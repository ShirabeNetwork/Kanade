# kanade inside of your program

libkanade is the kanade client as a library: your program gives it a server and
a login, and gets a SOCKS5 proxy, or ports that lead to one target each, until
it stops them. It has a C API; Go, C#, Objective-C, Swift, and on Android Kotlin
and Java have packages around that, and Rust uses the crate directly.

**All of this is experimental** and may still change in incompatible ways.

It is the same client as `kanade-client`, so
[the manual](../docs/manual.md) applies: what the server has to be, what the
settings mean, and what kanade does not protect from. It has no routing, no DNS
and no VPN interface.

| For | Take from the [release](https://github.com/ShirabeNetwork/Kanade/releases) | Sources |
| --- | --- | --- |
| C, C++ and everything else | `libkanade-<version>-<system>-<processor>` | [`c`](c) |
| Go | the same, and the module `github.com/ShirabeNetwork/Kanade/ffi/go` | [`go`](go) |
| C# (.NET 8 or later) | `ShirabeNetwork.Kanade.<version>.nupkg` | [`csharp`](csharp) |
| Kotlin and Java on Android | `kanade-maven-<version>.zip`, `io.github.shirabenetwork:kanade-android` | [`kotlin`](kotlin) |
| Swift and Objective-C on iOS and macOS | nothing, this repository is a Swift package | [`objc`](objc) |
| Rust | nothing, the crate `kanade-client` in this repository | [`kanade-client`](../crates/kanade-client) |

Systems: Linux with glibc 2.34 or later (x64, arm64), macOS 13 or later, Windows
10 or later (x64), Android 7.0 or later (arm64, arm, x64), iOS 15 or later.

## What all of them have in common

- **Start** takes the settings and a time. It listens on the ports, asks the
  server whether it accepts the login, and returns a running client or says what
  is wrong. With a time of zero it does not ask, for a program that starts
  without a network.
- **Check** asks the server again, whenever you like.
- **Port** tells which port the system chose for a listener with port 0.
- **Stop** returns when the ports are free and all connections are closed.
- They block, so call them on a thread of their own and not on that of a user
  interface. All of them may be called on any thread. Any number of clients can
  run at once.
- A client connects again by itself whenever the network comes back.

What goes wrong has a kind that a program can act on:

| Kind | Meaning |
| --- | --- |
| argument | a setting is not what it should be, such as a name instead of an IP address |
| config | a setting is missing or wrong |
| listen | most likely, the port is taken |
| libcronet | it is not there or does not start |
| unreachable | the server does not answer or has another certificate |
| refused | the server does not accept the login, or is no kanade server |
| internal | a mistake in the library |

Settings are a server (from a `kanade://` link, or one by one), the ports, and
the loss strategy. Private networks are only possible with a configuration file
of `kanade-client` for now, which all of them can load.

Two things to know about security:

- **Everybody who can reach a port can use your server.** On `127.0.0.1` these
  are the other programs and users of the computer, or the other apps of the
  phone. Give a SOCKS5 proxy a user name and a password if that matters.
- **libcronet becomes a part of your process.** Never take its path from
  somebody you do not trust. You need not set it: all packages come with it.

## C

The archive has `include/kanade.h`, which documents every function, `lib/` with
libkanade and libcronet, and [an example](c/examples/example.c).

```sh
cc -Iinclude example/example.c -Llib -lkanade -Wl,-rpath,"$PWD/lib" -o proxy
KANADE_SERVER=proxy.example.org KANADE_USERNAME=alice KANADE_PASSWORD=... ./proxy
```

With Visual C++, link with `lib\kanade.lib`, and put both DLLs next to your
program. libcronet has to be in the same directory as libkanade everywhere.

## Go

```sh
go get github.com/ShirabeNetwork/Kanade/ffi/go@v0.4.0-beta
CGO_LDFLAGS="-L/path/to/lib -Wl,-rpath,/path/to/lib" go build
```

```go
client, err := kanade.Start(kanade.Config{
	Server: kanade.Server{Name: "proxy.example.org", Username: "alice", Password: password},
	Socks5: []kanade.Socks5{{Port: 1080}},
}, 10*time.Second)
if err != nil {
	return err
}
defer client.Stop()
```

It needs cgo and the archive for C.

## C#

Put the `.nupkg` into a directory and tell NuGet about it:

```sh
dotnet nuget add source /path/to/directory --name kanade
dotnet add package ShirabeNetwork.Kanade --version 0.4.0-beta
```

```csharp
using var client = KanadeClient.Start(new KanadeConfig
{
    Server = new() { Name = "proxy.example.org", Username = "alice", Password = password },
    Socks5 = [new() { Port = 1080 }],
}, TimeSpan.FromSeconds(10));
```

It has the libraries for Linux, macOS, Windows and Android, not for iOS.

## Kotlin and Java on Android

Unpack `kanade-maven-<version>.zip` and use it as a repository:

```kotlin
// settings.gradle.kts
dependencyResolutionManagement.repositories {
    maven { url = uri("/path/to/kanade-maven") }
}

// build.gradle.kts
dependencies {
    implementation("io.github.shirabenetwork:kanade-android:0.4.0-beta")
}
```

```kotlin
val client = KanadeClient.start(
    KanadeConfig(
        server = KanadeServer("proxy.example.org", username = "alice", password = password),
        socks5 = listOf(KanadeSocks5(port = 1080)),
    ),
    timeoutMillis = 10_000,
)
// ...
client.close()
```

It lives as long as the process of the app, so an app that needs it in the
background needs a foreground service.

## Swift and Objective-C

In Xcode, *Add Package Dependencies…* with the address of this repository, or in
`Package.swift`:

```swift
.package(url: "https://github.com/ShirabeNetwork/Kanade", exact: "0.4.0-beta")
```

```swift
import Kanade

let configuration = KanadeConfiguration()
configuration.server = KanadeServer(name: "proxy.example.org", username: "alice", password: password)
configuration.socks5 = [KanadeSocks5(port: 1080)]
let client = try KanadeClient(configuration: configuration, timeout: 10)
// ...
client.stop()
```

From iOS 17 and macOS 14 on, `URLSession` can use the SOCKS5 proxy, but never
does for `127.0.0.1` and `localhost`:

```swift
import Network

let port = NWEndpoint.Port(integerLiteral: client.socks5Port(at: 0))
let session = URLSessionConfiguration.ephemeral
session.proxyConfigurations = [ProxyConfiguration(socksv5Proxy: .hostPort(host: "127.0.0.1", port: port))]
```

An app for the App Store has to name in its privacy manifest why it uses the
time since the start of the system and the times of files. The two frameworks do
both and have no manifests of their own yet.

### In the background of iOS

iOS suspends an app soon after it goes to the background, and takes its ports
away. Stop the client when the app goes there, or at the latest when it comes
back, and start it again then.

A client that has to go on belongs into a Network Extension, a packet tunnel
provider, which iOS does not suspend. That needs a paid Apple developer account,
and the user has to allow a VPN. [An example](objc/app/Tunnel.m) starts a client
there and tells the app its ports. iOS ends a tunnel that uses more than 50 MB;
the example had 4 MB, and at most 12 MB with 32 downloads at once, and reached
its server all the time while the phone was locked.

The example routes nothing. For a VPN, something of yours has to turn the
packets of the tunnel into connections to the SOCKS5 proxy, and it has to fit
into the same memory.

All of this was tried on a virtual iPhone with iOS 27, not yet on a real one.

## Rust

```toml
kanade-client = { git = "https://github.com/ShirabeNetwork/Kanade", tag = "v0.4.0-beta", default-features = false }
```

```rust
let mut config = Config::new(Server::new("proxy.example.org", "alice", password), libcronet);
config.socks5.push(Socks5::new("127.0.0.1:1080".parse()?));
let client = kanade_client::start(config).await?;
client.check(Duration::from_secs(10)).await?;
// ...
client.stop().await;
```

It needs the path of a libcronet, which
[Kanade-Cronet](https://github.com/ShirabeNetwork/Kanade-Cronet/releases) has
for every system. [An example](../crates/kanade-client/examples/embed.rs).

## Licence

AGPL-3.0 with [an additional condition](../LICENSE), like the rest of kanade.
It applies to a program that contains the library. The packages come with the
licences of what is inside of them, which your program has to pass on: in
`licenses/` in the archive and the NuGet package, and in the assets below
`kanade/` on Android.

## Building it

`scripts/library.sh <system>-<processor>` builds the library, and
`scripts/kotlin.sh`, `scripts/nuget.py` and `scripts/xcframework.py` make the
packages. [The workflow](../.github/workflows/ffi.yml) shows how, and tests all
of them with `scripts/ffi.py`.
