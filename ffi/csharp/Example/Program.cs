// A SOCKS5 proxy on a free port until you press Enter. The settings come from
// the environment, see ffi/c/examples/example.c.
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
KanadeConfig Config(KanadeServer server) => new()
{
    Server = server,
    Libcronet = Get("KANADE_LIBCRONET"),
    Socks5 = [new KanadeSocks5()],
};

if (args is ["errors"])
{
    Errors();
    return;
}

using (var client = KanadeClient.Start(Config(server), TimeSpan.FromSeconds(10)))
{
    Console.WriteLine($"SOCKS5 on 127.0.0.1:{client.Socks5Port()}");
    Console.ReadLine();
}
Console.WriteLine("stopped");

// For scripts/ffi.py.
void Errors()
{
    static void Expect(KanadeError error, KanadeConfig config)
    {
        try
        {
            KanadeClient.Start(config, TimeSpan.FromSeconds(10)).Dispose();
        }
        catch (KanadeException e) when (e.Error == error)
        {
            Console.WriteLine($"{error}: {e.Message}");
            return;
        }
        throw new InvalidOperationException($"no {error}");
    }

    Expect(KanadeError.Config, new KanadeConfig());
    Expect(KanadeError.Config, new KanadeConfig { File = "nowhere.toml" });
    Expect(KanadeError.Config, new KanadeConfig { Link = "kanade://nobody" });
    Expect(KanadeError.Argument, Config(server with { Ip = "a.example" }));
    Expect(KanadeError.Refused, Config(server with { Password = "wrong" }));

    // Checks run while it ends.
    var client = KanadeClient.Start(Config(server), TimeSpan.FromSeconds(10));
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
