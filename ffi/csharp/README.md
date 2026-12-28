# ShirabeNetwork.Kanade

A [kanade](https://github.com/ShirabeNetwork/Kanade) client inside of your
.NET program. **Experimental**: it may still change in incompatible ways.

```csharp
using ShirabeNetwork.Kanade;

using var client = KanadeClient.Start(new KanadeConfig
{
    Server = new() { Name = "proxy.example.org", Username = "alice", Password = password },
    Socks5 = [new() { Port = 1080 }],
}, TimeSpan.FromSeconds(10));

// SOCKS5 on 127.0.0.1:1080 until the client is disposed of.
```

The package contains the libraries for Linux (x64, arm64; glibc 2.34 or
later), macOS 13 or later, Windows (x64) and Android. Everything else is in
[the documentation](https://github.com/ShirabeNetwork/Kanade/tree/main/ffi).

The licence is AGPL-3.0 with an additional condition. It applies to programs
that use this package.
