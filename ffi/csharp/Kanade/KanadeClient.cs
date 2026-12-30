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

/// <summary>Ports of this device for its applications. What they lead to depends on where these are
/// given: to <see cref="KanadeClientBuilder.Proxy"/> or to <see cref="KanadePrivateNet.Network"/>.</summary>
/// <remarks>Port 0 lets the system choose, see <see cref="KanadeClient.Socks5Port"/>. Everybody who can
/// reach the address can use the port, also the other programs and users of the computer.</remarks>
public sealed class KanadeInbounds
{
    private readonly List<Func<ConfigHandle, string?, (string What, int Status)>> _all = [];

    /// <summary>A SOCKS5 proxy for TCP and UDP. With a user name and a password, applications have to
    /// log in.</summary>
    public KanadeInbounds Socks5(ushort port = 0, string address = "127.0.0.1", string? username = null, string? password = null)
    {
        _all.Add((config, network) => ("a SOCKS5 proxy", Native.kanade_config_add_socks5_via(config, network, address, port, username, password)));
        return this;
    }

    /// <summary>A TCP port that leads to one target: a name or an address with a port as the server sees
    /// it, such as "example.net:22", or an IPv4 address in a private network.</summary>
    public KanadeInbounds Forward(string target, ushort port = 0, string address = "127.0.0.1")
    {
        _all.Add((config, network) => ("a forward", Native.kanade_config_add_forward_via(config, network, address, port, target)));
        return this;
    }

    /// <summary>The same for UDP.</summary>
    public KanadeInbounds ForwardUdp(string target, ushort port = 0, string address = "127.0.0.1")
    {
        _all.Add((config, network) => ("a UDP forward", Native.kanade_config_add_forward_udp_via(config, network, address, port, target)));
        return this;
    }

    internal void AddTo(ConfigHandle config, string? network)
    {
        foreach (var add in _all)
        {
            var (what, status) = add(config, network);
            KanadeException.ThrowIfFailed(what, status);
        }
    }
}

/// <summary>What a client has to do with private networks: visit them, or let others into the one that
/// this device is in. No port to the outside is open for that; both sides only connect to the server,
/// which has to allow it.</summary>
/// <param name="deviceKey">From <see cref="NewDeviceKey"/>. It is how others recognize this device.</param>
public sealed class KanadePrivateNet(string deviceKey)
{
    private readonly List<(string Id, string Key, KanadeInbounds Inbounds)> _networks = [];
    private KanadeGateway? _gateway;

    /// <summary>Visits a network. Everything that arrives at the inbounds goes into it, and nothing to
    /// the internet.</summary>
    /// <param name="id">The ID of its gateway.</param>
    /// <param name="key">The public key of its gateway.</param>
    /// <param name="inbounds">Ports for applications.</param>
    public KanadePrivateNet Network(string id, string key, KanadeInbounds inbounds)
    {
        _networks.Add((id, key, inbounds));
        return this;
    }

    /// <summary>Lets others into the network that this device is in.</summary>
    public KanadePrivateNet Gateway(KanadeGateway gateway)
    {
        _gateway = gateway;
        return this;
    }

    /// <summary>Makes a key. It is a secret: make it once for each device and keep it where the system
    /// keeps passwords.</summary>
    public static unsafe string NewDeviceKey() =>
        Take(Native.kanade_device_key_new()) ?? throw new KanadeException(KanadeError.Internal, "cannot make a key");

    /// <summary>The half of a device key that others need to know this device.</summary>
    /// <exception cref="KanadeException">This is not a device key.</exception>
    public static unsafe string PublicKey(string deviceKey) =>
        Take(Native.kanade_device_key_public(deviceKey)) ?? throw new KanadeException(KanadeError.Argument, "this is not a device key");

    private static unsafe string? Take(byte* text)
    {
        var taken = Marshal.PtrToStringUTF8((nint)text);
        Native.kanade_string_free(text);
        return taken;
    }

    internal void AddTo(ConfigHandle config)
    {
        KanadeException.ThrowIfFailed("the device key", Native.kanade_config_set_device_key(config, deviceKey));
        foreach (var (id, key, inbounds) in _networks)
        {
            KanadeException.ThrowIfFailed("a private network", Native.kanade_config_add_network(config, id, key));
            inbounds.AddTo(config, id);
        }
        _gateway?.AddTo(config);
    }
}

/// <summary>Who may come into the network that this device is in. Nobody at first.</summary>
/// <param name="id">What the server and visitors call it: up to 63 lowercase letters, digits and
/// hyphens.</param>
public sealed class KanadeGateway(string id)
{
    private readonly List<(string Name, string Key, string Allow)> _visitors = [];

    /// <summary>Lets a device reach what the rules allow, and nothing else.</summary>
    /// <param name="name">For the log.</param>
    /// <param name="key">Its public key.</param>
    /// <param name="allow">Rules: a protocol, an IPv4 address or network, and a port or *, such as
    /// "tcp://192.168.1.1:80" or "udp://192.168.1.16/28:*".</param>
    public KanadeGateway Visitor(string name, string key, params string[] allow)
    {
        _visitors.Add((name, key, string.Join(' ', allow)));
        return this;
    }

    internal void AddTo(ConfigHandle config)
    {
        KanadeException.ThrowIfFailed("the gateway", Native.kanade_config_set_gateway(config, id));
        foreach (var (name, key, allow) in _visitors)
        {
            KanadeException.ThrowIfFailed("a visitor", Native.kanade_config_add_visitor(config, name, key, allow));
        }
    }
}

/// <summary>For a device with little memory. A client that comes to a limit closes connections and UDP
/// flows, those that have been quiet the longest first, and applications see that they have been cut.
/// 0 leaves what a file says, or else no limit, except that iOS sets one for the memory.</summary>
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

/// <summary>Puts a client together. Every step is optional, but there must be a server, from
/// <see cref="Server"/> or <see cref="Link"/>, and something to do: a proxy or a private network. What is
/// wrong with the settings, <see cref="Start"/> says.</summary>
public sealed class KanadeClientBuilder
{
    private string? _file;
    private string? _link;
    private string? _libcronet;
    private KanadeServer? _server;
    private KanadeLoss? _loss;
    private KanadeLimits _limits = new();
    private KanadeInbounds? _proxy;
    private KanadePrivateNet? _privateNet;

    /// <summary>The server.</summary>
    public KanadeClientBuilder Server(KanadeServer server)
    {
        _server = server;
        return this;
    }

    /// <summary>Takes the server from a kanade:// link.</summary>
    public KanadeClientBuilder Link(string link)
    {
        _link = link;
        return this;
    }

    /// <summary>Leads applications through the server to the internet.</summary>
    public KanadeClientBuilder Proxy(KanadeInbounds inbounds)
    {
        _proxy = inbounds;
        return this;
    }

    /// <summary>Visits private networks, or lets others into this one.</summary>
    public KanadeClientBuilder PrivateNet(KanadePrivateNet net)
    {
        _privateNet = net;
        return this;
    }

    /// <summary>What makes uploads survive packet loss.</summary>
    public KanadeClientBuilder Loss(KanadeLoss loss)
    {
        _loss = loss;
        return this;
    }

    /// <summary>When to close connections.</summary>
    public KanadeClientBuilder Limits(KanadeLimits limits)
    {
        _limits = limits;
        return this;
    }

    /// <summary>The libcronet shared library, by default the one that comes with this package. It
    /// becomes a part of the process, so never take the path from somebody you do not trust.</summary>
    public KanadeClientBuilder Libcronet(string? path)
    {
        _libcronet = path;
        return this;
    }

    /// <summary>Reads a configuration file of the program kanade-client first. All other steps change it
    /// further.</summary>
    public KanadeClientBuilder File(string path)
    {
        _file = path;
        return this;
    }

    /// <summary>Starts a client and sees that the server answers and accepts the login.</summary>
    /// <param name="timeout">How long that may take. With zero it does not ask the server; the client
    /// then connects when an application first needs it. A client connects again by itself whenever
    /// the network comes back.</param>
    /// <exception cref="KanadeException">Nothing is left running.</exception>
    public unsafe KanadeClient Start(TimeSpan timeout)
    {
        if (Native.kanade_api_version() is var version and not Native.ApiVersion)
        {
            throw new KanadeException(KanadeError.Internal, $"the library has version {version} of the interface instead of {Native.ApiVersion}");
        }
        using var config = Build();
        KanadeException.ThrowIfFailed(Native.kanade_start(config, KanadeClient.Milliseconds(timeout), out var client, out var error), error);
        return new KanadeClient(new ClientHandle(client));
    }

    private unsafe ConfigHandle Build()
    {
        nint loaded;
        if (_file is null)
        {
            loaded = Native.kanade_config_new();
        }
        else
        {
            KanadeException.ThrowIfFailed(Native.kanade_config_load(_file, out loaded, out var error), error);
        }
        var config = new ConfigHandle(loaded);
        try
        {
            if (_link is not null)
            {
                KanadeException.ThrowIfFailed(Native.kanade_config_set_link(config, _link, out var error), error);
            }
            if (_server is { } server)
            {
                KanadeException.ThrowIfFailed("the server", Native.kanade_config_set_server(config, server.Name, server.Port, server.Username, server.Password));
                KanadeException.ThrowIfFailed("the server's IP address", Native.kanade_config_set_server_ip(config, server.Ip));
                KanadeException.ThrowIfFailed("the server's SNI", Native.kanade_config_set_server_sni(config, server.Sni));
                KanadeException.ThrowIfFailed("the server's CA", Native.kanade_config_set_server_ca(config, server.Ca));
            }
            if (_loss is { } loss)
            {
                KanadeException.ThrowIfFailed("the loss strategy", Native.kanade_config_set_loss(config, (int)loss));
            }
            if (_limits.Connections != 0)
            {
                KanadeException.ThrowIfFailed("the limit of connections", Native.kanade_config_set_max_connections(config, _limits.Connections));
            }
            if (_limits.IdleTimeout != TimeSpan.Zero)
            {
                KanadeException.ThrowIfFailed("the idle timeout", Native.kanade_config_set_idle_timeout(config, KanadeClient.Milliseconds(_limits.IdleTimeout)));
            }
            if (_limits.Memory != 0)
            {
                KanadeException.ThrowIfFailed("the memory limit", Native.kanade_config_set_memory_limit(config, _limits.Memory));
            }
            if (_libcronet is not null)
            {
                KanadeException.ThrowIfFailed("the path of libcronet", Native.kanade_config_set_libcronet(config, _libcronet));
            }
            _proxy?.AddTo(config, null);
            _privateNet?.AddTo(config);
            return config;
        }
        catch
        {
            config.Dispose();
            throw;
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

    internal static void ThrowIfFailed(string what, int status)
    {
        if (status != 0)
        {
            throw new KanadeException((KanadeError)status, $"{what} is not what it should be");
        }
    }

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

/// <summary>A running client, from <see cref="Builder"/>. All methods block and may be called on any
/// thread.</summary>
/// <remarks>Experimental: this may still change in incompatible ways before 1.0.</remarks>
public sealed class KanadeClient : IDisposable
{
    private readonly ClientHandle _client;
    // A handle that others use all the time never gets free by itself: only
    // the last one to use it closes it, and until then more may come.
    private volatile bool _disposed;

    internal KanadeClient(ClientHandle client) => _client = client;

    /// <summary>The way to a client.</summary>
    public static KanadeClientBuilder Builder() => new();

    /// <summary>The version of the library.</summary>
    public static unsafe string Version => Marshal.PtrToStringUTF8((nint)Native.kanade_version())!;

    /// <summary>Sees whether the server answers and accepts the login now.</summary>
    /// <exception cref="KanadeException">It does not.</exception>
    /// <exception cref="ObjectDisposedException">The client has ended.</exception>
    public unsafe void Check(TimeSpan timeout)
    {
        ObjectDisposedException.ThrowIf(_disposed, this);
        KanadeException.ThrowIfFailed(Native.kanade_check(_client, Milliseconds(timeout), out var error), error);
    }

    /// <summary>The port of a SOCKS5 inbound.</summary>
    /// <param name="index">Its index, in the order in which they were added.</param>
    /// <param name="network">The ID of the private network that it leads into. Null, the default, is for
    /// those of <see cref="KanadeClientBuilder.Proxy"/>.</param>
    /// <exception cref="ArgumentOutOfRangeException">There is none.</exception>
    public ushort Socks5Port(int index = 0, string? network = null) => Port(0, index, network);

    /// <summary>The port of a TCP forward, as for <see cref="Socks5Port"/>.</summary>
    public ushort ForwardPort(int index = 0, string? network = null) => Port(1, index, network);

    /// <summary>The port of a UDP forward, as for <see cref="Socks5Port"/>.</summary>
    public ushort ForwardUdpPort(int index = 0, string? network = null) => Port(2, index, network);

    private ushort Port(int kind, int index, string? network)
    {
        ObjectDisposedException.ThrowIf(_disposed, this);
        ArgumentOutOfRangeException.ThrowIfNegative(index);
        var port = Native.kanade_port_via(_client, network, kind, (nuint)index);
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
