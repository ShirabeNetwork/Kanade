# kanade in C#

[All integrations](README.md) · **Experimental**

For .NET 8 or later on Linux with glibc 2.34 or later (x64, arm64), macOS 13 or later, and Windows 10 or later (x64). The package has the libraries for Android too, but nobody has tried them from .NET yet. It has none for iOS.

## Install

```sh
dotnet add package ShirabeNetwork.Kanade --version 0.4.1-beta
```

The [release](https://github.com/ShirabeNetwork/Kanade/releases/tag/v0.4.1-beta) has the same package as a file, for a source of your own.

## Use it

This starts a client, loads a page through it, and stops it.

```csharp
using System.Net;
using System.Security.Cryptography;
using ShirabeNetwork.Kanade;

static string Advice(KanadeError error) => error switch
{
    KanadeError.Argument or KanadeError.Config => "check the settings",
    KanadeError.Listen => "the port is taken",
    KanadeError.Libcronet => "install this program again",
    KanadeError.Unreachable => "check the network and try again",
    KanadeError.Refused => "check the user name and the password",
    _ => "please report this", // Internal, and what later versions add
};

// Without a login, every program on this computer could use the server.
var login = new NetworkCredential("app", Convert.ToHexString(RandomNumberGenerator.GetBytes(16)));

var config = new KanadeConfig
{
    Server = new()
    {
        Name = "proxy.example.org",
        Username = "alice",
        Password = Environment.GetEnvironmentVariable("KANADE_PASSWORD") ?? "",
    },
    Socks5 = [new() { Username = login.UserName, Password = login.Password }],
};

try
{
    // It blocks, so not on the thread of a user interface.
    using var client = await Task.Run(() => KanadeClient.Start(config, TimeSpan.FromSeconds(10)));

    using var web = new HttpClient(new SocketsHttpHandler
    {
        Proxy = new WebProxy($"socks5://127.0.0.1:{client.Socks5Port()}") { Credentials = login },
    });
    Console.WriteLine(await web.GetStringAsync("https://example.com/"));
    return 0;
}
catch (KanadeException e)
{
    Console.Error.WriteLine($"{e.Message}: {Advice(e.Error)}");
    return 1;
}
```

`HttpClient` leaves names to a `socks5://` proxy, so nothing is looked up outside of the tunnel.

### More settings

- `KanadeConfig.Link` takes the server from a `kanade://` link instead.
- `KanadeConfig.Forward` and `ForwardUdp` open ports that lead to one target each, for programs that know no SOCKS5. `client.ForwardPort()` is the first of them.
- `KanadeSocks5.Port` is 0 in the example, so the system chooses one that is free.
- `KanadeConfig.Limits` is for devices with little memory, [see below](#memory-and-connections).
- `KanadeConfig.File` reads a configuration file of `kanade-client`. Private networks need that.

## Errors

`Start` and `Check` throw a `KanadeException` with an `Error`:

| Error | Meaning | What to do |
|---|---|---|
| `Argument` | A setting is not what it should be, such as a name instead of an IP address. | If the user typed it, ask again. |
| `Config` | A setting is missing or wrong. | The same. |
| `Listen` | The port is most likely taken. | Use port 0 and `Socks5Port()`. |
| `Libcronet` | libcronet is not there or does not start. | It has to be in the same directory as libkanade. |
| `Unreachable` | The server does not answer, or has another certificate. | Try again later. |
| `Refused` | The server does not accept the login, or is no kanade server. | Ask for the login. Do not try again with the same one. |
| `Internal` | A mistake in the library. | Report it. |

After `Start` has thrown, nothing is left running. A client that has been disposed of throws an `ObjectDisposedException`. If the client runs but a page does not load, `HttpClient` throws its usual `HttpRequestException`.

A program that may start without a network passes `TimeSpan.Zero`. Then `Start` does not ask the server, and the client connects when it is first needed. `client.Check(...)` asks at any time.

For more detail, take the log. The function is called on several threads at once and must not call `KanadeClient`:

```csharp
KanadeClient.SetLog(KanadeLogLevel.Info, (level, message) => Console.Error.WriteLine($"kanade {level}: {message}"));
```

## While it runs

- A client connects again by itself after the network was gone.
- `Dispose` closes all connections and returns when that is done. All methods may be called on any thread, also while another one disposes of the client.
- A client that nobody disposes of runs on, so keep it in a field and dispose of it when your program ends.

### Memory and connections

[What takes memory, and what the limits do](README.md#memory-and-connections). In C# they are in the configuration:

```csharp
Limits = new() { Connections = 200, IdleTimeout = TimeSpan.FromMinutes(10), Memory = 256UL << 20 },
```

`client.Stats()` says how many connections and UDP flows are open and how much memory the process uses. `client.Release(TimeSpan.FromMinutes(1))` closes what has been quiet for a minute, and `client.Release()` everything. The client itself goes on. The memory of the process includes that of .NET, so leave room for it.

## Ship it

`dotnet publish` puts libkanade and libcronet where they belong, for all systems or with `-r linux-x64` for one. With `PublishSingleFile`, both stay next to your program, and you have to ship them with it.

On macOS, sign both with your own identity; they have only an ad hoc signature. Pass on what is in `licenses/` of the package.

## When it does not work

| What you see | Why |
|---|---|
| `There are no stable versions available` | Name the version, as above. |
| `DllNotFoundException` | There is no library for this system in the package, for example for Linux with musl (Alpine), or its glibc is older than 2.34. |
| `Unreachable` though the server runs | It needs UDP, by default to port 443. Many company networks block that. |
