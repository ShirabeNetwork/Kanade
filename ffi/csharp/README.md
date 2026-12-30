# ShirabeNetwork.Kanade

A [kanade](https://github.com/ShirabeNetwork/Kanade) client inside of your
.NET program. **Experimental**: it may still change in incompatible ways.

```csharp
using ShirabeNetwork.Kanade;

using var client = KanadeClient.Builder()
    .Server(new() { Name = "proxy.example.org", Username = "alice", Password = password })
    .Proxy(new KanadeInbounds().Socks5(port: 1080))
    .Start(TimeSpan.FromSeconds(10));

// SOCKS5 on 127.0.0.1:1080 until the client is disposed of.
```

The package contains the libraries for Linux (x64, arm64; glibc 2.34 or
later), macOS 13 or later, Windows (x64) and Android. Everything else is in
[the guide](https://github.com/ShirabeNetwork/Kanade/blob/main/docs/integration/csharp.md),
also private networks behind a NAT, limits for memory, and errors.

The licence is AGPL-3.0 with an additional condition. It applies to programs
that use this package.
