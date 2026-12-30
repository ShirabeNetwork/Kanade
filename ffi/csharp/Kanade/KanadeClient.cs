using System.Runtime.InteropServices;

namespace ShirabeNetwork.Kanade;

/// <summary>What makes uploads survive packet loss.</summary>
public enum KanadeLoss
{
    /// <summary>The default.</summary>
    B2on = 0,
    /// <summary>With recovery packets.</summary>
    B2onRecovery = 1,
}

/// <summary>A server and a login.</summary>
public sealed record KanadeServer
{
    /// <summary>Its domain name, which is also the name in its certificate.</summary>
    public required string Name { get; init; }
    /// <summary>Its port.</summary>
    public ushort Port { get; init; } = 443;
    /// <summary>The user name.</summary>
    public required string Username { get; init; }
    /// <summary>The password.</summary>
    public required string Password { get; init; }
    /// <summary>Connect to this address instead of resolving the name.</summary>
    public string? Ip { get; init; }
    /// <summary>The name in the certificate, for a server that is reached at another one, such as a relay.</summary>
    public string? Sni { get; init; }
    /// <summary>A PEM file with the only root certificates to trust.</summary>
    public string? Ca { get; init; }

    /// <summary>Without the password.</summary>
    public override string ToString() => $"{Username}@{Name}:{Port}";
}

/// <summary>A SOCKS5 proxy for TCP and UDP.</summary>
public sealed record KanadeSocks5
{
    /// <summary>The IP address to listen on. Everybody who can reach it can use the server, also the
    /// other programs and users of the computer.</summary>
    public string Address { get; init; } = "127.0.0.1";
    /// <summary>0 lets the system choose, see <see cref="KanadeClient.Socks5Port"/>.</summary>
    public ushort Port { get; init; }
    /// <summary>With this and a password, applications have to log in.</summary>
    public string? Username { get; init; }
    /// <summary>The password for applications.</summary>
    public string? Password { get; init; }

    /// <summary>Without the password.</summary>
    public override string ToString() => $"{Address}:{Port}";
}

/// <summary>A port that leads to one target.</summary>
public sealed record KanadeForward
{
    /// <summary>The IP address to listen on.</summary>
    public string Address { get; init; } = "127.0.0.1";
    /// <summary>0 lets the system choose, see <see cref="KanadeClient.Socks5Port"/>.</summary>
    public ushort Port { get; init; }
    /// <summary>A name or an address with a port as the server sees it, such as "example.net:22".</summary>
    public required string Target { get; init; }
}

/// <summary>For a device with little memory. A client that comes to a limit closes connections and UDP
/// flows, those that have been quiet the longest first, and applications see that they have been cut.
/// 0 leaves what the file says, or else no limit, except that iOS sets one for the memory.</summary>
public sealed record KanadeLimits
{
    /// <summary>The most TCP connections and UDP flows at once. One more takes the place of a quiet
    /// one, or is refused if there is none.</summary>
    public uint Connections { get; init; }
    /// <summary>Closes those without a byte in either direction for this long.</summary>
    public TimeSpan IdleTimeout { get; init; }
    /// <summary>What the process may use, in bytes, at least 16 MiB. This is about everything in it,
    /// but only connections can be closed.</summary>
    public ulong Memory { get; init; }
}

/// <summary>What a client needs: a server, from any of <see cref="File"/>, <see cref="Link"/> and
/// <see cref="Server"/>, and something to listen on.</summary>
public sealed class KanadeConfig
{
    /// <summary>A configuration file of kanade-client. This is the only way to private networks for
    /// now. The other settings change it further.</summary>
    public string? File { get; init; }
    /// <summary>A kanade:// link with a server.</summary>
    public string? Link { get; init; }
    /// <summary>The server.</summary>
    public KanadeServer? Server { get; init; }
    /// <summary>What the file or the link says if it is not set.</summary>
    public KanadeLoss? Loss { get; init; }
    /// <summary>When to close connections.</summary>
    public KanadeLimits Limits { get; init; } = new();
    /// <summary>The libcronet shared library, by default the one that comes with this package. It
    /// becomes a part of the process, so never take the path from somebody you do not trust.</summary>
    public string? Libcronet { get; init; }
    /// <summary>SOCKS5 proxies.</summary>
    public IReadOnlyList<KanadeSocks5> Socks5 { get; init; } = [];
    /// <summary>TCP ports that lead to one target each.</summary>
    public IReadOnlyList<KanadeForward> Forward { get; init; } = [];
    /// <summary>The same for UDP.</summary>
    public IReadOnlyList<KanadeForward> ForwardUdp { get; init; } = [];

    internal unsafe ConfigHandle Build()
    {
        nint loaded;
        if (File is null)
        {
            loaded = Native.kanade_config_new();
        }
        else
        {
            KanadeException.ThrowIfFailed(Native.kanade_config_load(File, out loaded, out var error), error);
        }
        var config = new ConfigHandle(loaded);
        try
        {
            if (Link is not null)
            {
                KanadeException.ThrowIfFailed(Native.kanade_config_set_link(config, Link, out var error), error);
            }
            if (Server is { } server)
            {
                Set("the server", Native.kanade_config_set_server(config, server.Name, server.Port, server.Username, server.Password));
                Set("the server's IP address", Native.kanade_config_set_server_ip(config, server.Ip));
                Set("the server's SNI", Native.kanade_config_set_server_sni(config, server.Sni));
                Set("the server's CA", Native.kanade_config_set_server_ca(config, server.Ca));
            }
            if (Loss is { } loss)
            {
                Set("the loss strategy", Native.kanade_config_set_loss(config, (int)loss));
            }
            if (Limits.Connections != 0)
            {
                Set("the limit of connections", Native.kanade_config_set_max_connections(config, Limits.Connections));
            }
            if (Limits.IdleTimeout != TimeSpan.Zero)
            {
                Set("the idle timeout", Native.kanade_config_set_idle_timeout(config, KanadeClient.Milliseconds(Limits.IdleTimeout)));
            }
            if (Limits.Memory != 0)
            {
                Set("the memory limit", Native.kanade_config_set_memory_limit(config, Limits.Memory));
            }
            if (Libcronet is not null)
            {
                Set("the path of libcronet", Native.kanade_config_set_libcronet(config, Libcronet));
            }
            foreach (var s in Socks5)
            {
                Set("a SOCKS5 proxy", Native.kanade_config_add_socks5(config, s.Address, s.Port, s.Username, s.Password));
            }
            foreach (var f in Forward)
            {
                Set("a forward", Native.kanade_config_add_forward(config, f.Address, f.Port, f.Target));
            }
            foreach (var f in ForwardUdp)
            {
                Set("a UDP forward", Native.kanade_config_add_forward_udp(config, f.Address, f.Port, f.Target));
            }
            return config;
        }
        catch
        {
            config.Dispose();
            throw;
        }
    }

    private static void Set(string what, int status)
    {
        if (status != 0)
        {
            throw new KanadeException((KanadeError)status, $"{what} is not what it should be");
        }
    }
}

/// <summary>What went wrong.</summary>
public enum KanadeError
{
    /// <summary>A setting is not what it should be.</summary>
    Argument = 1,
    /// <summary>A setting is missing or wrong.</summary>
    Config = 2,
    /// <summary>It cannot listen, most likely because the port is taken.</summary>
    Listen = 3,
    /// <summary>libcronet is not there or does not start.</summary>
    Libcronet = 4,
    /// <summary>The server does not answer or has another certificate.</summary>
    Unreachable = 5,
    /// <summary>The server does not accept the login or is not a kanade server. Servers do not tell which.</summary>
    Refused = 6,
    /// <summary>A mistake in the library.</summary>
    Internal = 7,
}

/// <summary>A client could not do what it was asked to. The message is for people, never contains the
/// password, and may change.</summary>
public sealed class KanadeException : Exception
{
    /// <summary>What went wrong.</summary>
    public KanadeError Error { get; }

    internal KanadeException(KanadeError error, string message) : base(message) => Error = error;

    internal static unsafe void ThrowIfFailed(int status, byte* error)
    {
        if (status != 0)
        {
            var message = Marshal.PtrToStringUTF8((nint)error) ?? "a setting is not what it should be";
            Native.kanade_string_free(error);
            throw new KanadeException((KanadeError)status, message);
        }
    }
}

/// <summary>What a client does and holds at the moment.</summary>
public sealed record KanadeStats
{
    /// <summary>Open TCP connections of applications.</summary>
    public ulong Connections { get; internal init; }
    /// <summary>Open UDP flows.</summary>
    public ulong Flows { get; internal init; }
    /// <summary>The memory in the buffers of both. What Chromium has received and an application has
    /// not taken yet is not in here.</summary>
    public ulong Buffered { get; internal init; }
    /// <summary>Bytes that applications have sent since the start.</summary>
    public ulong Sent { get; internal init; }
    /// <summary>Bytes that they have got.</summary>
    public ulong Received { get; internal init; }
    /// <summary>Connections and flows that a limit or <see cref="KanadeClient.Release"/> has closed.</summary>
    public ulong Closed { get; internal init; }
    /// <summary>Those that a limit has kept from opening.</summary>
    public ulong Refused { get; internal init; }
    /// <summary>What the whole process uses, as the system counts it. 0 if it is not known.</summary>
    public ulong Memory { get; internal init; }
    /// <summary>How much that may become. 0 if there is no limit.</summary>
    public ulong MemoryLimit { get; internal init; }
}

/// <summary>How important a message is.</summary>
public enum KanadeLogLevel
{
    /// <summary>Something failed.</summary>
    Error = 1,
    /// <summary>Something is not as it should be.</summary>
    Warn = 2,
    /// <summary>What happens.</summary>
    Info = 3,
    /// <summary>Also the targets that applications connect to.</summary>
    Debug = 4,
}

/// <summary>A running client. All methods block and may be called on any thread.</summary>
/// <remarks>Experimental: this may still change in incompatible ways before 1.0.</remarks>
public sealed class KanadeClient : IDisposable
{
    private readonly ClientHandle _client;
    // A handle that others use all the time never gets free by itself: only
    // the last one to use it closes it, and until then more may come.
    private volatile bool _disposed;

    private KanadeClient(ClientHandle client) => _client = client;

    /// <summary>The version of the library.</summary>
    public static unsafe string Version => Marshal.PtrToStringUTF8((nint)Native.kanade_version())!;

    /// <summary>Starts a client and sees that the server answers and accepts the login.</summary>
    /// <param name="config">The settings.</param>
    /// <param name="timeout">How long that may take. With zero it does not ask the server; the client
    /// then connects when an application first needs it. A client connects again by itself whenever
    /// the network comes back.</param>
    /// <exception cref="KanadeException">Nothing is left running.</exception>
    public static unsafe KanadeClient Start(KanadeConfig config, TimeSpan timeout)
    {
        if (Native.kanade_api_version() is var version and not Native.ApiVersion)
        {
            throw new KanadeException(KanadeError.Internal, $"the library has version {version} of the interface instead of {Native.ApiVersion}");
        }
        using var settings = config.Build();
        KanadeException.ThrowIfFailed(Native.kanade_start(settings, Milliseconds(timeout), out var client, out var error), error);
        return new KanadeClient(new ClientHandle(client));
    }

    /// <summary>Sees whether the server answers and accepts the login now.</summary>
    /// <exception cref="KanadeException">It does not.</exception>
    /// <exception cref="ObjectDisposedException">The client has ended.</exception>
    public unsafe void Check(TimeSpan timeout)
    {
        ObjectDisposedException.ThrowIf(_disposed, this);
        KanadeException.ThrowIfFailed(Native.kanade_check(_client, Milliseconds(timeout), out var error), error);
    }

    /// <summary>The port of the SOCKS5 proxy with this index.</summary>
    public ushort Socks5Port(int index = 0) => Port(0, index);

    /// <summary>The port of the TCP forward with this index.</summary>
    public ushort ForwardPort(int index = 0) => Port(1, index);

    /// <summary>The port of the UDP forward with this index.</summary>
    public ushort ForwardUdpPort(int index = 0) => Port(2, index);

    private ushort Port(int kind, int index)
    {
        ObjectDisposedException.ThrowIf(_disposed, this);
        ArgumentOutOfRangeException.ThrowIfNegative(index);
        var port = Native.kanade_port(_client, kind, (nuint)index);
        return port != 0 ? port : throw new ArgumentOutOfRangeException(nameof(index));
    }

    /// <summary>What it does and holds at the moment. This is quick.</summary>
    /// <exception cref="ObjectDisposedException">The client has ended.</exception>
    public unsafe KanadeStats Stats()
    {
        ObjectDisposedException.ThrowIf(_disposed, this);
        var s = new NativeStats { Size = (nuint)sizeof(NativeStats) };
        KanadeException.ThrowIfFailed(Native.kanade_get_stats(_client, ref s), null);
        return new KanadeStats
        {
            Connections = s.Connections,
            Flows = s.Flows,
            Buffered = s.Buffered,
            Sent = s.Sent,
            Received = s.Received,
            Closed = s.Closed,
            Refused = s.Refused,
            Memory = s.Memory,
            MemoryLimit = s.MemoryLimit,
        };
    }

    /// <summary>Closes the TCP connections and UDP flows without a byte in either direction for a
    /// while, or all of them. It is for when the system says that memory is low; when it returns,
    /// theirs is free. Applications see connections that were cut and usually open new ones: the ports
    /// stay open, and so does the connection to the server.</summary>
    /// <param name="quiet">For how long. All of them with zero.</param>
    /// <returns>How many there were.</returns>
    /// <exception cref="ObjectDisposedException">The client has ended.</exception>
    public int Release(TimeSpan quiet = default)
    {
        ObjectDisposedException.ThrowIf(_disposed, this);
        return (int)Native.kanade_release(_client, Milliseconds(quiet));
    }

    /// <summary>Ends the client. When this returns, its ports are free and all its connections are
    /// closed.</summary>
    public void Dispose()
    {
        _disposed = true;
        _client.Dispose();
        // A check on another thread may still hold it, and then ends it.
        _client.Released.Wait();
    }

    internal static uint Milliseconds(TimeSpan timeout) =>
        (uint)Math.Clamp(Math.Ceiling(timeout.TotalMilliseconds), 0, uint.MaxValue);

    private static volatile Action<KanadeLogLevel, string>? s_log;

    /// <summary>Hands every message up to a level to a function, for all clients. Null, the default,
    /// logs nothing. The function is called on several threads at once, must return soon and must not
    /// call this class.</summary>
    public static unsafe void SetLog(KanadeLogLevel level, Action<KanadeLogLevel, string>? log)
    {
        s_log = log;
        Native.kanade_set_log((int)level, log is null ? null : &Log, null);
    }

    [UnmanagedCallersOnly]
    private static unsafe void Log(void* context, int level, byte* message)
    {
        try
        {
            s_log?.Invoke((KanadeLogLevel)level, Marshal.PtrToStringUTF8((nint)message) ?? "");
        }
        catch (Exception)
        {
            // It must not go through the library.
        }
    }
}
