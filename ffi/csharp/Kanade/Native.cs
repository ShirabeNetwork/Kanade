using System.Runtime.InteropServices;

namespace ShirabeNetwork.Kanade;

/// <summary>kanade.h, which documents it.</summary>
internal static unsafe partial class Native
{
    private const string Library = "kanade";
    public const uint ApiVersion = 1;

    [LibraryImport(Library)]
    public static partial uint kanade_api_version();

    [LibraryImport(Library)]
    public static partial byte* kanade_version();

    [LibraryImport(Library)]
    public static partial void kanade_string_free(byte* text);

    [LibraryImport(Library)]
    public static partial nint kanade_config_new();

    [LibraryImport(Library, StringMarshalling = StringMarshalling.Utf8)]
    public static partial int kanade_config_load(string path, out nint config, out byte* error);

    [LibraryImport(Library)]
    public static partial void kanade_config_free(nint config);

    [LibraryImport(Library, StringMarshalling = StringMarshalling.Utf8)]
    public static partial int kanade_config_set_server(ConfigHandle config, string? name, ushort port, string? username, string? password);

    [LibraryImport(Library, StringMarshalling = StringMarshalling.Utf8)]
    public static partial int kanade_config_set_link(ConfigHandle config, string? link, out byte* error);

    [LibraryImport(Library, StringMarshalling = StringMarshalling.Utf8)]
    public static partial int kanade_config_set_server_ip(ConfigHandle config, string? ip);

    [LibraryImport(Library, StringMarshalling = StringMarshalling.Utf8)]
    public static partial int kanade_config_set_server_sni(ConfigHandle config, string? sni);

    [LibraryImport(Library, StringMarshalling = StringMarshalling.Utf8)]
    public static partial int kanade_config_set_server_ca(ConfigHandle config, string? path);

    [LibraryImport(Library)]
    public static partial int kanade_config_set_loss(ConfigHandle config, int loss);

    [LibraryImport(Library)]
    public static partial int kanade_config_set_max_connections(ConfigHandle config, uint count);

    [LibraryImport(Library)]
    public static partial int kanade_config_set_idle_timeout(ConfigHandle config, uint timeout);

    [LibraryImport(Library)]
    public static partial int kanade_config_set_memory_limit(ConfigHandle config, ulong bytes);

    [LibraryImport(Library, StringMarshalling = StringMarshalling.Utf8)]
    public static partial int kanade_config_set_libcronet(ConfigHandle config, string? path);

    [LibraryImport(Library, StringMarshalling = StringMarshalling.Utf8)]
    public static partial int kanade_config_add_socks5_via(ConfigHandle config, string? network, string? address, ushort port, string? username, string? password);

    [LibraryImport(Library, StringMarshalling = StringMarshalling.Utf8)]
    public static partial int kanade_config_add_forward_via(ConfigHandle config, string? network, string? address, ushort port, string? target);

    [LibraryImport(Library, StringMarshalling = StringMarshalling.Utf8)]
    public static partial int kanade_config_add_forward_udp_via(ConfigHandle config, string? network, string? address, ushort port, string? target);

    [LibraryImport(Library)]
    public static partial byte* kanade_device_key_new();

    [LibraryImport(Library, StringMarshalling = StringMarshalling.Utf8)]
    public static partial byte* kanade_device_key_public(string? key);

    [LibraryImport(Library, StringMarshalling = StringMarshalling.Utf8)]
    public static partial int kanade_config_set_device_key(ConfigHandle config, string? key);

    [LibraryImport(Library, StringMarshalling = StringMarshalling.Utf8)]
    public static partial int kanade_config_add_network(ConfigHandle config, string? id, string? key);

    [LibraryImport(Library, StringMarshalling = StringMarshalling.Utf8)]
    public static partial int kanade_config_set_gateway(ConfigHandle config, string? id);

    [LibraryImport(Library, StringMarshalling = StringMarshalling.Utf8)]
    public static partial int kanade_config_add_visitor(ConfigHandle config, string? name, string? key, string? allow);

    [LibraryImport(Library)]
    public static partial int kanade_start(ConfigHandle config, uint timeout, out nint client, out byte* error);

    [LibraryImport(Library)]
    public static partial int kanade_check(ClientHandle client, uint timeout, out byte* error);

    [LibraryImport(Library, StringMarshalling = StringMarshalling.Utf8)]
    public static partial ushort kanade_port_via(ClientHandle client, string? network, int kind, nuint index);

    [LibraryImport(Library)]
    public static partial int kanade_get_stats(ClientHandle client, ref NativeStats stats);

    [LibraryImport(Library)]
    public static partial uint kanade_release(ClientHandle client, uint quiet);

    [LibraryImport(Library)]
    public static partial void kanade_stop(nint client);

    [LibraryImport(Library)]
    public static partial void kanade_set_log(int level, delegate* unmanaged<void*, int, byte*, void> function, void* context);
}

/// <summary><c>kanade_stats</c>.</summary>
[StructLayout(LayoutKind.Sequential)]
internal struct NativeStats
{
    public nuint Size;
    public ulong Connections;
    public ulong Flows;
    public ulong Buffered;
    public ulong Sent;
    public ulong Received;
    public ulong Closed;
    public ulong Refused;
    public ulong Memory;
    public ulong MemoryLimit;
}

internal sealed class ConfigHandle : SafeHandle
{
    public ConfigHandle(nint config) : base(0, true) => SetHandle(config);

    public override bool IsInvalid => handle == 0;

    protected override bool ReleaseHandle()
    {
        Native.kanade_config_free(handle);
        return true;
    }
}

/// <summary>Stays alive during a call, even if another thread disposes of it.</summary>
internal sealed class ClientHandle : SafeHandle
{
    public ClientHandle(nint client) : base(0, true) => SetHandle(client);

    public override bool IsInvalid => handle == 0;

    /// <summary>Set when the client has ended.</summary>
    public ManualResetEventSlim Released { get; } = new();

    protected override bool ReleaseHandle()
    {
        Native.kanade_stop(handle);
        Released.Set();
        return true;
    }
}
