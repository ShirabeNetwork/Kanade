// A SOCKS5 proxy on a free port until you press Enter. The settings come from
// the environment, see ffi/c/examples/example.c.
using System.Net.Sockets;
using System.Security.Cryptography;
using ShirabeNetwork.Kanade;

static string? Get(string name) => Environment.GetEnvironmentVariable(name);

KanadeClient.SetLog(KanadeLogLevel.Info, (level, message) => Console.Error.WriteLine($"[{level}] {message}"));

var server = new KanadeServer
{
    Name = Get("KANADE_SERVER") ?? "",
    Port = ushort.Parse(Get("KANADE_PORT") ?? "443"),
    Username = Get("KANADE_USERNAME") ?? "",
    Password = Get("KANADE_PASSWORD") ?? "",
    Ip = Get("KANADE_IP"),
    Ca = Get("KANADE_CA"),
};
KanadeClientBuilder Builder() => KanadeClient.Builder().Server(server).Libcronet(Get("KANADE_LIBCRONET"));
var proxy = new KanadeInbounds().Socks5();
var enough = TimeSpan.FromSeconds(10);

if (args is ["errors"])
{
    Errors();
    await Networks();
    return;
}

using (var client = Builder().Proxy(proxy).Start(enough))
{
    Console.WriteLine($"SOCKS5 on 127.0.0.1:{client.Socks5Port()}");
    Console.ReadLine();
}
Console.WriteLine("stopped");

// For scripts/ffi.py.
void Errors()
{
    void Expect(KanadeError error, KanadeClientBuilder builder)
    {
        try
        {
            builder.Start(enough).Dispose();
        }
        catch (KanadeException e) when (e.Error == error)
        {
            Console.WriteLine($"{error}: {e.Message}");
            return;
        }
        throw new InvalidOperationException($"no {error}");
    }

    Expect(KanadeError.Config, KanadeClient.Builder());
    Expect(KanadeError.Config, KanadeClient.Builder().File("nowhere.toml"));
    Expect(KanadeError.Config, KanadeClient.Builder().Link("kanade://nobody"));
    Expect(KanadeError.Config, Builder());
    Expect(KanadeError.Argument, Builder().Proxy(proxy).Server(server with { Ip = "a.example" }));
    Expect(KanadeError.Refused, Builder().Proxy(proxy).Server(server with { Password = "wrong" }));
    Expect(KanadeError.Argument, Builder().Proxy(proxy).Limits(new KanadeLimits { Memory = 1000 }));
    Expect(KanadeError.Argument, Builder().PrivateNet(new KanadePrivateNet("no key")));
    var home = new KanadeGateway("home").Visitor("laptop", KanadePrivateNet.PublicKey(KanadePrivateNet.NewDeviceKey()), "192.168.1.1");
    Expect(KanadeError.Config, Builder().PrivateNet(new KanadePrivateNet(KanadePrivateNet.NewDeviceKey()).Gateway(home)));

    var limits = new KanadeLimits { Connections = 100, IdleTimeout = TimeSpan.FromMinutes(5), Memory = 4UL << 30 };
    var client = Builder().Proxy(proxy).Limits(limits).Start(enough);
    using (var open = new TcpClient("127.0.0.1", client.Socks5Port()))
    {
        // It is there once it answers.
        open.GetStream().Write([5, 1, 0]);
        open.GetStream().ReadExactly(new byte[2]);
        var stats = client.Stats();
        Console.WriteLine(stats);
        if (stats is not { Connections: 1, Flows: 0, Closed: 0, Memory: > 0, MemoryLimit: 4UL << 30 }
            || client.Release(TimeSpan.FromHours(1)) != 0 || client.Release() != 1
            || client.Stats() is not { Connections: 0, Closed: 1 })
        {
            throw new InvalidOperationException("the statistics are wrong");
        }
    }

    // Checks run while it ends.
    var checks = Enumerable.Range(0, 8).Select(_ => Task.Factory.StartNew(() =>
    {
        try
        {
            while (true)
            {
                client.Check(TimeSpan.FromSeconds(5));
            }
        }
        catch (ObjectDisposedException)
        {
        }
    }, TaskCreationOptions.LongRunning)).ToArray();
    Thread.Sleep(100);
    client.Dispose();
    client.Dispose();
    Task.WaitAll(checks);
}

// A download out of a private network, whose gateway is another client.
async Task Networks()
{
    var website = new Uri(Get("KANADE_TEST_URL")!).Authority;
    var (home, laptop) = (KanadePrivateNet.NewDeviceKey(), KanadePrivateNet.NewDeviceKey());
    using var gateway = Builder()
        .PrivateNet(new KanadePrivateNet(home)
            .Gateway(new KanadeGateway("home").Visitor("laptop", KanadePrivateNet.PublicKey(laptop), $"tcp://{website}")))
        .Start(enough);
    using var visitor = Builder()
        .Proxy(proxy)
        .PrivateNet(new KanadePrivateNet(laptop)
            .Network("home", KanadePrivateNet.PublicKey(home), new KanadeInbounds().Forward(website)))
        .Start(enough);
    using var web = new HttpClient { Timeout = TimeSpan.FromSeconds(20) };
    // The gateway tells the server that it is there after it has started.
    for (var left = 100; ; left--)
    {
        try
        {
            var data = await web.GetByteArrayAsync($"http://127.0.0.1:{visitor.ForwardPort(network: "home")}/");
            var digest = Convert.ToHexString(SHA256.HashData(data));
            Console.WriteLine($"{data.Length} bytes from {website} behind the gateway");
            if (!digest.Equals(Get("KANADE_TEST_SHA256"), StringComparison.OrdinalIgnoreCase))
            {
                throw new InvalidOperationException("not what the website has");
            }
            break;
        }
        catch (HttpRequestException) when (left > 0)
        {
            await Task.Delay(100);
        }
    }
    try
    {
        visitor.ForwardPort();
        throw new InvalidOperationException("the proxy has no forward");
    }
    catch (ArgumentOutOfRangeException)
    {
    }
}
