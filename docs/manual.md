# kanade technical manual

> [!WARNING]
> **0.3.0 is a breaking upgrade.** Use the [Linux Envoy deployment](../skills/kanade/references/dual-envoy.md), upgrade clients and replace old links. The 0.1.0 fallback must be considered unsafe against active probing.

1. [Overview](#1-overview)
2. [Running the server](#2-running-the-server)
3. [libcronet](#3-libcronet)
4. [Running the client](#4-running-the-client)
5. [Protocol](#5-protocol)
6. [What it protects against, and what not](#6-what-it-protects-against-and-what-not)
7. [Measurements](#7-measurements)
8. [Source code](#8-source-code)
9. [Inspiration and licences](#9-inspiration-and-licences)

## 1. Overview

The required Linux setup puts two stock Envoy processes in front of Kanade. Both serve ordinary requests from the same website. Only the HTTP/3 service routes authenticated tunnels to the loopback backend.

```text
web browser ── HTTP/1.1 or HTTP/2 ──► TCP Envoy ──────────► website
web browser ── HTTP/3 ──────────────► UDP Envoy ──────────► same website
kanade-client ── HTTP/3 CONNECT ────► UDP Envoy ─┬─ H2 ──► kanade-server ──► TCP target
                                                └─ H3 ──► kanade-server ──► UDP target
                                                  loopback
```

The HTTP/2 tunnel hop exists only between the HTTP/3 Envoy and the local backend. The client always uses HTTP/3, including for a TCP target. UDP payloads use HTTP/3 datagrams on both hops.

The client loads libcronet, which is Chromium's network stack as a library, and asks it for one CONNECT tunnel per TCP connection. TLS, QUIC, congestion control and connection reuse are Chromium's.

The first bytes of a tunnel are padded, because the sizes of a TLS handshake inside another TLS connection are easy to recognize.

### Loss

A QUIC client in the style of a browser uploads slowly when packets get lost for reasons other than congestion. The 0.3.0 client offers two modes. All connections request B2ON, including the optional repair connection.

- **`b2on`** (default). The client asks its own QUIC stack for the `B2ON` connection option: BBRv2, which does not take every loss for congestion. This mode needs no separate repair connection. The server cannot verify which congestion controller a peer actually uses.
- **`b2on+recovery`**. Each side describes the packets it sends to the other over a second HTTP/3 connection. When packets are reported lost, the sender adds repairs, and the receiver rebuilds the missing packets and hands them to its QUIC stack as if they had arrived. The proxy connection is untouched: if the second connection fails, tunnels continue without it. Both connections request `B2ON`. Clients through 0.2.0 omitted `B2ON` in the old `recovery` mode.

**Use `b2on` unless you want to experiment**, or mainly play or talk on a network that loses packets. [Section 7](#7-measurements) shows why.

Downloads depend on the server's congestion control, whatever the client chooses.

### UDP

UDP is carried by HTTP/3 requests too, but the packets travel in QUIC datagrams next to the streams. QUIC neither sends a lost datagram again nor puts datagrams in order, and neither does kanade: a packet is handed over the moment it arrives, and no packet waits for another. In a stream, every packet behind a lost one would.

- *Loss.* With `b2on`, UDP loses what the network loses; congestion control only decides when packets leave. With `b2on+recovery`, some lost packets can be rebuilt later at the cost of extra upstream and downstream traffic.
- *Size.* Each datagram carries a two-byte padding envelope and up to 63 zero bytes. Padding stops at the smaller of the next 64-byte boundary and the transport budget. A bound address takes 7 bytes for IPv4 or 19 for IPv6. Larger packets use up to four parts, each with its own envelope. A missing part loses just that packet after at most half a second. The practical limit depends on the path and the HTTP/3 stream ID. CI exercises 4600-byte echoes in both directions.
- *Congestion.* When the connection cannot keep up, packets are dropped after about one round trip, not queued. A new connection sends slowly at first, so a sudden burst of some 40 kB right at the start loses packets.

**Browsers.** The HTTP/3 of a website fits through, but every full packet a browser sends is cut in two, and a second congestion control runs inside the first. In [the measurements](#udp-1) TCP through the same tunnel was faster in every case. Whatever sends a browser's traffic here should therefore block UDP port 443, so that the browser uses TCP. Browsers that use this client as their SOCKS5 proxy do that by themselves: none of them sends UDP over SOCKS5 today.

### Getting the programs

The [releases](https://github.com/ShirabeNetwork/Kanade/releases) have archives for these systems. Each has the program, an example of its configuration and the licences.

| | Linux x64, arm64 | macOS arm64, x64 | Windows x64 |
|---|:---:|:---:|:---:|
| `kanade-client` | ✓ | ✓ | ✓ |
| `kanade-server` | ✓ | | |
| needs | glibc 2.34 | macOS 13 | Windows 10 |

The client needs [libcronet](#3-libcronet) in addition. On macOS the files have only an ad hoc signature, so the system refuses them if a browser downloaded them. This allows them: `xattr -d com.apple.quarantine kanade-client libcronet.dylib`.

The client is also a library for programs and apps, on Android and iOS too. That is experimental. [Third-party integration](integration/README.md) has a guide for each of C, Go, C#, Android, Swift, Objective-C and Rust, from the installation to the handling of errors.

`cargo build --release` builds both programs, for other systems too. It takes Rust 1.88, a C compiler and CMake.

## 2. Running the server

**Breaking upgrade.** Check all clients before changing a server. The standalone 0.3.0 programs work together. For Shirabe, wait for a build that explicitly supports the 0.3.0 wire format. Upgrade both endpoints and regenerate share links. Only the [Linux Envoy deployment](#envoy-in-front-of-the-server) is supported. Remove `[fallback]` entirely, including any empty table. Stage both Envoy configurations, the private HTTP/2 socket and the loopback HTTP/3 endpoint together. Use a separate public port for staging if clients cannot move at once.

Both TOML files require the top-level string `min_version = "0.3.0"` before the first table. Specify a stable SemVer triple without leading zeroes, prerelease suffix or build metadata. The minimum cannot predate the compatibility floor (0.3.0) or exceed the installed version; a beta counts as the version that it is a beta of. A version declaration alone cannot enable an obsolete topology.

```sh
kanade-server --config server.toml   # run
kanade-server --config server.toml --check   # only check the file and certificate, also while a server runs
kanade-server --config server.toml --link proxy.example.org   # print links for the users
```

| Key | Default | Meaning |
|---|---|---|
| `min_version` | required | `"0.3.0"` (compatibility floor), `"0.3.1"`, `"0.4.0"`, `"0.4.1"`, or `"0.4.2"` for this release. |
| `listen` | required | Loopback UDP address with a fixed, nonzero port distinct from `front.port`. |
| `front.port` | required | Public UDP port of the HTTP/3 Envoy service. |
| `front.socket` | required | Absolute path for the private HTTP/2 Unix socket. See [service permissions](../skills/kanade/references/dual-envoy.md). |
| `front.recovery` | `false` | Enable IPv4 packet repair when permitted. |
| `max_tunnels`, `max_tunnels_per_user` | unset | Optional simultaneous authenticated CONNECT limits (1–65535), across HTTP/2 and HTTP/3. Each TCP tunnel, UDP flow and open repair request counts once. Excess requests receive 429. |
| `deny_targets` | `[]` | IPv4 or IPv6 addresses refused even with private access enabled, including resolved addresses and bound UDP destinations. IPv4-mapped addresses match their IPv4 equivalents. |
| `congestion` | `"bbr"` | Congestion control for what the server sends: `"bbr"` or `"cubic"`. |
| `allow_private_targets` | `false` | Let users reach loopback, private and reserved addresses, and every address of the server itself. The check applies to resolved addresses. |
| `tls.certificate`, `tls.key` | required | PEM files, relative to the configuration file. |
| `users[].name`, `users[].password` | required | At least one user. Names must not contain a colon. |
| `users[].gateways` | `[]` | IDs of the [gateways into private networks](#private-networks-experimental) that this user's clients may be. Each ID belongs to one user. |
| `users[].networks` | `[]` | IDs of the gateways whose networks this user may enter. |

Unknown keys are errors. `RUST_LOG=debug` shows why individual requests fail; it also shows the targets users connect to.

**Links.** `--link HOST[:PORT]` prints one secret link per user. The port defaults to `front.port`. Use `--loss b2on` (default) or `--loss b2on+recovery`. If clients reach the server through a relay or a forwarded port, give the relay's address to `--link` and the name in the certificate to `--sni`. Regenerate every old link, including links for the same host and login.

**Certificate.** Any tool that writes PEM files will do. On Unix, send the server `SIGHUP` after a renewal. Existing connections stay, and if the new files are unusable the server keeps the old certificate.

**UDP.** Every flow has sockets of its own. A flow for one target receives nothing from anybody else. A [bound flow](#bound-flows) has a port for IPv4 and one for IPv6, through which the client reaches all targets and anybody reaches the client; `allow_private_targets` is checked for every packet it sends. A flow ends with its request or after three minutes without a packet. Raise the limit on open files (`LimitNOFILE` in systemd) for many users.

**The server's own addresses.** Connections from a machine to itself usually pass its firewall, so users could reach services that are closed to the internet. Without `allow_private_targets` the server refuses its machine's public addresses too, and with them a website on the same machine. Only [bound flows](#bound-flows) reach each other there. It cannot know addresses that only something in front of it has: a router that translates addresses, or the host of its container. Include these addresses in `deny_targets`, for example `deny_targets = ["192.0.2.9"]`, and keep the gateway firewall in place. Update the list and restart the backend whenever the mapping changes.

**Privileges.** Only Envoy needs permission to bind a privileged public port. The backend needs `CAP_NET_RAW` only for optional IPv4 packet repair. See [service accounts and libcap](../skills/kanade/references/dual-envoy.md).

**Socket buffers.** The server asks for 4 MiB each way. On Linux, `net.core.rmem_max` and `net.core.wmem_max` limit what it gets.

### Envoy in front of the server

The HTTP/3 Envoy process owns public UDP 443 and passes authenticated tunnels to Kanade. It is the released program, version 1.40.2 in the tests, without a change or an extension.

See the [Linux deployment guide](../skills/kanade/references/dual-envoy.md) for non-root services, libcap, changing the public port, verification and rollback. The server archive includes it as `dual-envoy.md` alongside both YAML files and `verify-deployment.py`.

```text
TCP 443 ──► Envoy (TCP) ──► website, 127.0.0.1:8081
UDP 443 ──► Envoy (H3) ─┬► website
                        ├► Kanade Unix socket (authenticated CONNECT)
                        └► Kanade UDP 127.0.0.1:8443 (authenticated CONNECT-UDP)
```

Run two independent services. [`envoy-front-tcp.yaml`](../examples/envoy-front-tcp.yaml) serves HTTP/1.1 and HTTP/2. [`envoy-front.yaml`](../examples/envoy-front.yaml) serves HTTP/3 and passes authenticated tunnels to kanade-server. The HTTP/3 process needs the process-wide `allow_multiplexed_upstream_half_close` setting so a target can finish sending while the client continues to upload. Separate processes keep the TCP website on the default settings and let either listener restart independently. Both serve the website directly.

Use the same certificate and website address in both services. The HTTP/3 listener uses Envoy’s default QPACK settings and rejects TLS early data. The TCP service only serves the website. Both configurations reject unmatched CONNECT requests before the website route. A protocol error can be rejected earlier by the codec.

Both website routes remove `Proxy-Authorization`, `X-Kanade-Peer` and `Kanade-Version` and preserve the site's `Authorization`. Both examples forward interim responses such as 103 Early Hints. With `proxy_100_continue` enabled, the website must handle `Expect: 100-continue` itself.

Generate and validate the private HTTP/3 configuration as described below before starting either service. Run each command in its own service. Use absolute certificate paths or resolve them relative to its working directory. For hot restart, use [distinct base IDs](https://www.envoyproxy.io/docs/envoy/latest/operations/cli#cmdoption-base-id) in place of `--disable-hot-restart`.

```sh
envoy --disable-hot-restart -c envoy-front-tcp.yaml
envoy --disable-hot-restart -c envoy-front.yaml
```

Use the Linux `server.toml` example and remove any old `[fallback]` section. For the private socket, create the runtime directory through systemd as in the deployment guide.

```toml
min_version = "0.3.0"
listen = "127.0.0.1:8443"
front = { port = 443, socket = "/run/kanade/backend.sock", recovery = false }
```

Generate the secret HTTP/3 file from the user list with `kanade-server --config server.toml --render-envoy proxy.example.org`. Redirect it to a new private file under `umask 077`. The renderer uses the configured backend addresses, credentials and certificate paths. Set the website and CA bundle before installation. It leaves the TCP website configuration alone. See the [deployment guide](../skills/kanade/references/dual-envoy.md) for the install procedure.

The server keeps its certificate, since Envoy passes UDP on over HTTP/3. After a renewal, send it `SIGHUP` and restart both Envoy services. If you change the public UDP port, update the UDP listener, `front.port` and the `Alt-Svc` header in the TCP configuration together.

Upgrade clients and regenerate links together with the server and its Envoy configuration.

**Operational considerations.**

- every user must appear in `server.toml` and `envoy-front.yaml`. The latter uses `Basic ` followed by the Base64 of `name:password`. A login missing there gets the answer that strangers get;
- Envoy's congestion control decides about downloads, not `congestion`;
- it takes [more work](#envoy-in-front) for the same traffic.

**How it works.** Envoy uses HTTP/2 over the private Unix socket for TCP tunnels and repair channels. A TCP backend listener is no longer available. The separate loopback HTTP/3 endpoint accepts CONNECT-UDP only and still authenticates requests. The packets between Envoy and a client are 1200 bytes long, so UDP packets above 1160 bytes are [cut](#udp). Envoy only carries the parts; the server cuts and joins them, and none waits for another.

#### Tunnels that nobody reads from

A paused video or download is a tunnel whose data nobody takes, so it waits in Envoy. When `per_connection_buffer_limit_bytes` wait for one client, Envoy stops all tunnels of that client until half of it is gone. By default that is 1 MiB, but a single tunnel may have 16 MiB waiting, so one that is paused stops all others for as long as it stays paused: new tunnels open, but get no data. Between Envoy and the server, the tunnels of all clients share a connection, and 16 that nobody reads from can fill that for everybody.

The example prevents both since 0.4.2-beta. **A server that was set up with an earlier version needs these values in its Envoy configuration**, whatever version of `kanade-server` it runs. A new program alone does not change them:

```yaml
# In the listener for UDP 443.
per_connection_buffer_limit_bytes: 8388608
udp_listener_config:
  quic_options:
    quic_protocol_options:
      max_concurrent_streams: 512
      initial_stream_window_size: 1048576

# In the cluster `kanade`, under `http2_protocol_options`.
max_concurrent_streams: 512
initial_stream_window_size: 262144
initial_connection_window_size: 134217728
```

Generate the file again as above, or change these lines. Then restart Envoy. For uploads to targets that take nothing, `kanade-server` 0.4.2-beta does the same on its side.

These are limits, not memory that is taken at once. What nobody reads takes up to 8 MiB for each client, what targets do not take up to 24 MiB, and both 256 KiB more for each tunnel. In a test with 24 clients and four uploads of each that no target took, Envoy needed 2.9 GiB with the earlier values and 0.2 GiB with these. If the server has little memory, use less, but leave `per_connection_buffer_limit_bytes` at eight times `initial_stream_window_size` of the listener. 512 KiB and 4 MiB still keep tunnels apart, and a lower `max_tunnels` and `envoy --concurrency 1` help too. The window is also how much a client may send ahead at first, so uploads are slower with a smaller one, above all short ones over long distances. A server with enough memory can use 2 MiB and 16 MiB.

**`b2on+recovery`** needs to see and add packets of a connection that ends in Envoy. The server reads them with a packet socket and adds rebuilt ones with a raw socket. For this,

- set `front.recovery = true` in the existing front table and grant `CAP_NET_RAW` to the backend. With either missing the main tunnel continues without repair;
- both programs have to be in the same network namespace, so not in containers with addresses of their own;
- the client must connect over IPv4 for packet repair. Over IPv6 the main tunnel keeps B2ON and runs without repair.
- packets must not be handed over in batches. The example switches that off for packets that arrive. For those that leave, `ethtool -k <interface>` must not show `tx-udp-segmentation: on`; `ethtool -K <interface> tx-udp-segmentation off` changes it. The server's log has a warning when it sees a batch.

### What strangers see

Envoy terminates public TLS and QUIC. The website is served through Envoy on all three HTTP versions. No Kanade listener accepts public traffic. The backend validates its configuration and private socket directory. It cannot verify the identity or configuration of the process that owns the public sockets. Validate both listeners and protect the service accounts.

**Reset tokens.** The [QUICHE version](https://github.com/google/quiche/blob/9e60ac2b905a435555e071f403e9418ce11c773f/quiche/quic/core/quic_utils.cc#L514) used by [Envoy 1.40.2](https://github.com/envoyproxy/envoy/blob/v1.40.2/MODULE.bazel) uses public connection information to derive stateless reset tokens. This leaves an availability risk for observed connections. Stock 1.40.2 exposes no `stateless_reset_token_key` in its [QUIC listener configuration](https://github.com/envoyproxy/envoy/blob/v1.40.2/api/envoy/config/listener/v3/quic_config.proto). The backend cannot change public reset tokens when Envoy owns UDP. See [RFC 9000 section 10.3.2](https://www.rfc-editor.org/rfc/rfc9000#section-10.3.2).

## 3. libcronet

The client needs a shared library with Cronet's C API **and** two extensions of the naiveproxy forks: the request headers `-connect-authority` and `-force-quic`. A libcronet from the Chromium project itself does not have them. UDP needs a third, the datagram functions that Kanade-Cronet adds with [a patch](https://github.com/ShirabeNetwork/Kanade-Cronet/tree/main/patches) since release `v154.0.8037.49-2`; with other libraries the client works without UDP.

[ShirabeNetwork/Kanade-Cronet](https://github.com/ShirabeNetwork/Kanade-Cronet/releases) has builds for Linux and macOS (x64 and arm64) and Windows (x64), and experimental ones for Android and iOS, made from public source by that repository's workflow. Unpack the archive for your system and set `cronet.library` to the library in it, or put the library next to `client.toml`. `scripts/libcronet.py` does the download and compares the digest.

For another system, build it from a `cronet-go` branch of [SagerNet/naiveproxy](https://github.com/SagerNet/naiveproxy), as Kanade-Cronet does.

The cross-platform client tests run libcronet `v154.0.8037.49-3` against a Rust test peer on loopback. The Linux front tests use the production backend and two Envoy services.

**A limitation.** When a target ends its half of a TCP connection first and the application then sends its last data and closes, that data can be cut off, and the target sees a reset. Chromium's code resets a stream when both ends are done, even if data is still on its way. The other order, in which the application ends first, is not affected.

libcronet has its own licences, those of Chromium and its dependencies. Load only a file you trust: it runs inside the client.

## 4. Running the client

```sh
kanade-client --config client.toml
```

| Key | Default | Meaning |
|---|---|---|
| `min_version` | required | `"0.3.0"` (compatibility floor), `"0.3.1"`, `"0.4.0"`, `"0.4.1"` or `"0.4.2"`, including when using `--from-uri`. |
| `server.name` | required | Domain name to connect to. It must be in the server's certificate unless `server.sni` is set. With `server.sni`, an IP address will do. |
| `server.port` | `443` | |
| `server.ip` | resolve the name | Address to connect to. |
| `server.sni` | `server.name` | Name in the server's certificate, if it differs from `server.name`. See **Relays** below. |
| `server.ech` | `false` | Reserved for Encrypted Client Hello. `true` is accepted and has no effect. |
| `server.username`, `server.password` | required | |
| `server.ca` | the system's or Chromium's | PEM file with the only roots to trust. Needs a libcronet with `Cronet_CreateCertVerifierWithRootCerts`. |
| `transport.loss` | `"b2on"` | `"b2on"` or `"b2on+recovery"`. The old `"recovery"` value is rejected. |
| `cronet.library` | required | Path of the shared library. |
| `limits.connections` | none | The most TCP connections and UDP flows of applications at once. See **Limits** below. |
| `limits.idle_seconds` | none | Close those without a byte in either direction for this long. |
| `limits.memory_mib` | none | How much memory the process may use, at least 16. |
| `socks5[].listen` | | Address for a SOCKS5 listener. |
| `socks5[].username`, `socks5[].password` | none | Demand this login. |
| `forward[].listen`, `forward[].target` | | Carry every connection to `listen` to the TCP address `target`. |
| `forward_udp[].listen`, `forward_udp[].target` | | The same for UDP packets. |
| `socks5[].via`, `forward[].via`, `forward_udp[].via` | none | The targets are in this private network. This and the keys below are [experimental](#private-networks-experimental). |
| `device.key` | | File with this device's key. |
| `network[].id`, `network[].key` | | A private network: the ID and the public key of its gateway. |
| `gateway.id` | | Be the gateway with this ID. |
| `gateway.visitor[].name`, `gateway.visitor[].key`, `gateway.visitor[].allow` | | Who may come in: a name for the log, a public key, and the targets. |

Relative paths are relative to the configuration file. Unknown keys are errors.

**Links.** With `--from-uri`, the server and the loss strategy come from a [`kanade://` link](#56-links). The file may omit `[server]` and `[transport]`. If `server.ca` or `server.ip` is set, the link must match the configured name, `sni` (both case-insensitive) and port. The client keeps those local settings and rejects any change of endpoint. Use a separate config for another server. `--print-config` only prints the link fragment and never reads a file.

```sh
kanade-client --config client.toml --from-uri < link.txt   # the first line of standard input
KANADE_URI='kanade://...' kanade-client --from-uri         # the variable, if it is set
kanade-client --from-uri 'kanade://...'                    # shows the password in the process list
kanade-client --from-uri --print-config < link.txt         # print the two sections and exit
```

`KANADE_URI` alone does nothing without `--from-uri`. This client always offers padding, sends no extra headers and has no use for the name: it warns about `padding=0`, `extra-headers` and unknown parameters, and goes on. A link with an IP address needs an `sni`.

**Relays.** Set `server.sni` if the client reaches the server at a host that is not in its certificate, such as a relay, a forwarded port or a bare address:

```toml
[server]
name = "192.0.2.1"          # connect to this host and port
port = 8443
sni = "proxy.example.org"   # expect this server
```

The client connects to `server.name` (or `server.ip`) and `server.port`. It uses `server.sni` for everything else: the name in the TLS handshake, the one it demands in the certificate, and the `:authority` of its requests to the server itself. Both connections of `b2on+recovery` do the same. The certificate is always checked, so a relay cannot read the traffic or pose as the server. `server.sni` must be a host name, without a port or a dot at the end, and not an address.

`server.ech = true` and `ech=1` in links are for later. Envoy, which [ends TLS in front of the server](#envoy-in-front-of-the-server), cannot do Encrypted Client Hello yet, so the client ignores the setting, and the server's name stays readable in the handshake.

SOCKS5 supports CONNECT and UDP ASSOCIATE, not BIND. Applications should send names, not addresses (`socks5h` in curl), or their DNS requests leave the tunnel. The SOCKS5 reply is sent after the server has connected to the target, so failures are reported as such, at the cost of one round trip.

**UDP over SOCKS5.** An association has a port of its own on the address that the application connected to, and takes packets only from the application's address, and only from the port it announced if it did. It ends with its TCP connection. Fragments (`FRAG` other than 0) are dropped. An answer has the target as the application wrote it, also if that is a name.

Packets for addresses, IPv4 and IPv6, leave the server from the same port as long as the application sends them from the same port, and whatever arrives there goes back to the application, from whomever it is. To peers this is a full-cone NAT, so games, calls and other programs that connect to each other directly can do so, unless the server is behind a NAT or a firewall of its own. Each target that is given as a name has another port, on which only it can answer. A server that does not have [bound flows](#bound-flows) gets one flow per target for addresses as well.

At most 256 flows are open at once, of all applications together, because the server allows 512 requests per connection and TCP needs some of them. When there are more, the one that has been quiet for the longest makes room if that is at least two seconds. A flow without packets ends after two and a half minutes.

**Limits.** They are for a small device, such as a router or a phone; a computer needs none. A client that comes to one closes connections, those that have been quiet for the longest first:

- One more than `connections` takes the place of one that has been quiet for at least two seconds. If all are busy, the new one is refused.
- `idle_seconds` also ends connections that are only waiting, such as a terminal or a mailbox that waits for mail. Five minutes or more is what these expect, because most NATs do the same.
- From three quarters of `memory_mib` on, buffers get smaller, and a quarter of the connections that have been quiet for a minute is closed at a time. From nine tenths on, two seconds are enough, and a new connection only takes the place of another.

Without any setting, new connections also take the place of quiet ones when three quarters of the files are open that the system allows. The program asks for 10,240 at its start, if it had fewer.

An application sees a connection that the client closes as reset, not as ended, so it never takes a part of a file for the whole. The connection to the server stays open.

A connection has buffers only while data is on its way. When an application does not read, its connection stops too, and the server with it. What Chromium has received until then stays in memory, at most 15 MB for all connections together. Several applications that do not read, or only slowly, can fill these, and then nothing arrives for anybody until they have read enough.

So when two or more leave something unread while others are active, the client asks the server for a sign of life, at most every two seconds. If none comes for three seconds, it closes half of the connections whose applications have not read anything for that long, those that have waited the longest first, and the same again every second until the server answers. After five seconds, this also closes connections whose applications read slowly. For ten seconds after that, it asks again after one second and waits only one second, because those that are left may take the room as well. One connection alone cannot take all of it, so the last one always stays.

A listener without a login on an address other than loopback lets the whole network use your server. The client warns about it.

### Private networks (experimental)

A client can let other clients into the network that it is in, for example at home behind a NAT. It is the *gateway* then, and the others are *visitors*. The gateway opens no port, here or on the router: both ends only connect to the server, which joins them. This may still change in incompatible ways.

Every gateway has an ID. The server's configuration says which user may be the gateway and who may enter. Without an entry, nobody can do either:

```toml
# On the server.
[[users]]
name = "home-box"
password = "..."
gateways = ["home"]             # its client may be this gateway

[[users]]
name = "alice"
password = "..."
networks = ["home", "office"]   # may enter both

[[users]]
name = "office-box"
password = "..."
gateways = ["office"]

[[users]]
name = "bob"
password = "..."
networks = ["office"]           # may enter only this one
```

Restart kanade-server after a change. If it is about names or passwords, render Envoy's configuration again too. All tunnels end with a restart, so a right that you take away is gone at once.

Every device needs a key. `kanade-client --device-key device.key` makes one, unless the file exists, and prints its public half. Carry the public halves from device to device yourself. A key that somebody else could have replaced on the way protects nothing.

```toml
# At home. This client may do without any listener.
[device]
key = "device.key"

[gateway]
id = "home"

[[gateway.visitor]]
name = "laptop"
key = "<public key of the laptop>"
allow = ["tcp://192.168.1.1:80", "udp://192.168.1.1:53", "tcp://192.168.1.16/28:*"]
```

```toml
# On the laptop.
[device]
key = "device.key"

[[network]]
id = "home"
key = "<public key of the gateway>"

[[forward]]
listen = "127.0.0.1:8080"
target = "192.168.1.1:80"
via = "home"
```

The gateway checks each visitor again, by the key of the device. A visitor reaches what `allow` lists and nothing else. A rule has a protocol, an IPv4 address or network, and a port or `*`. Targets are IPv4 addresses, not names. With `via`, a SOCKS5 listener sends everything to that network, so give it to the applications that need it and not to the whole system.

A gateway keeps one request open and hears from the server every 25 seconds, which also keeps a NAT from forgetting it. If the connection breaks, it tries again after one second, then after longer and longer pauses of up to a minute. When two devices are the gateway with one ID, the later one gets the calls.

A program that contains the client can be a visitor or a gateway without any file, see [Third-party integration](integration/README.md#private-networks).

## 5. Protocol

**Wire revision 0.3.0.** Every CONNECT, CONNECT-UDP, pair and join request and each successful response must contain exactly one `kanade-version: 0.3.0` header. Envoy matches this revision alongside the credentials. The backend checks the revision before target allocation. The client checks the response before passing application data. Missing, duplicate or different revisions fail closed. The revision is a compatibility check. It cannot attest to the congestion controller running on another machine.

### 5.1 Tunnels

A tunnel is an HTTP/3 CONNECT request (RFC 9114, section 4.4):

| Request header | Value |
|---|---|
| `:method`, `:authority` | `CONNECT`, `host:port` |
| `kanade-version` | `0.3.0` |
| `proxy-authorization` | `Basic ` + base64(`name:password`) |
| `padding` | 16 to 32 characters that header compression cannot shorten |
| `padding-type-request` | `1, 0`: padding if possible, else none |

A versioned 200 response opens the tunnel. `padding-type-reply: 1` selects the initial framing described below.

### 5.2 Padding

The first eight frames in each direction look like this. After them, the stream is raw.

```text
 payload length (u16) | padding length (u8) | payload | zeros
```

- A client frame with fewer than 100 payload bytes has 255 − *length* to 255 bytes of padding, chosen at random. All other frames have 0 to 255.
- A client frame with 201 to 1023 payload bytes, the size of a TLS ClientHello, is written in pieces of 100 to 200 bytes.

A stream that ends inside one of these frames was cut and is an error.

### 5.3 Pairing

Only in `b2on+recovery` mode. *A* is the proxy connection, *B* the second connection of the same user.

```text
 on A:  CONNECT pair.kanade.invalid:443      proxy-authorization, kanade-version: 0.3.0
        200                                  kanade-version: 0.3.0
                                             kanade-token:  64 hex digits, secret
                                             kanade-flow:   connection ID, hex
 on B:  CONNECT join.kanade.invalid:443      proxy-authorization, kanade-version: 0.3.0, kanade-token
        200                                  kanade-version: 0.3.0
```

- The reserved names are under `.invalid`. When packet repair is disabled or unsupported for the peer address, the backend refuses pairing. The client keeps B2ON on the main connection.
- `kanade-flow` is the connection ID in the packets the client sends on A. The client uses it to find A among its own connections.
- A token is valid for ten seconds, once, and only for the user it was given to.
- The first eight bytes of the token are the channel's **epoch**.
- Both endpoints use version 2 recovery records. There is no negotiation of version 1.

### 5.4 Channel

The channel carries version 2 records in both directions. Integers are big-endian.

```text
 length (u16) | 02 | type (u8) | direction (u8) | pad (u8)
 epoch (u64)  | number (u64) | zero bytes (pad) | body
```

`length` counts the bytes after the two-byte prefix. A value outside 20 to 4094 ends the channel. The encoder rounds the full record, including the prefix, up to a multiple of 64 bytes. It inserts `pad` zero bytes (0 to 63) **before** the body. Records with a bad alignment, invalid padding, or an unknown version, type or epoch are skipped. Direction 0 describes packets to the server and 1 describes packets to the client. Padding does not delay a record or change the reporting interval.

| Type | Body | Sent by |
|---|---|---|
| 1, generation | `k` (u8), 0 (u8), symbol length *S* (u16), `k` tags of 16 bytes | the packets' sender |
| 2, repair | `k` (u8), 0 (u8), *S* (u16), `k` coefficients, *S* bytes | the packets' sender |
| 3, report | seven u32: window ms, delay ms, expected, arrived, missing, late, rebuilt | the packets' receiver |

**Packets.** Only UDP datagrams of 32 to 1500 bytes that begin with a short header are protected. A datagram's **tag** is its last 16 bytes, which belong to an authentication tag and are therefore unique in practice.

**Generations.** The sender groups consecutive datagrams, at most 8 and at most 8 ms apart from the first, and sends one generation record per group. Numbers start at 1 and never repeat within an epoch.

**Symbols.** Each datagram becomes a symbol: its length (u16), its bytes, and zeros up to *S*, which is 2 + the longest datagram of the generation.

**Repairs.** A repair is Σ cᵢ · symbolᵢ in GF(256) with the polynomial x⁸ + x⁴ + x³ + x² + 1 (0x11D). The coefficients are random, not all zero, and travel in the record. Any *k* independent symbols and repairs give back all *k* datagrams. A receiver must check that a rebuilt datagram has the announced tag and a short header, and must not count it as arrived.

**Reports.** 50 ms after a generation was described, the receiver counts which of its datagrams arrived. It reports every 200 ms while there is something to report. Datagrams that arrive after having been counted as missing are `late`. `expected` = `arrived` + `missing`.

**Redundancy.** Repairs are only sent while the peer reports loss. With loss *p* over the last second, the sender adds 1.25 · *p* / (1 − *p*) repairs per datagram, at most 0.75. That average leaves most generations of slow traffic without a repair, so a generation gets at least one if the last one that had any is 4 ms old. When the last second had fewer than 200 datagrams, the sender looks back further, up to ten seconds. Three reports in a row without loss that cover 200 datagrams, or one second without reports, end it.

**Queues.** Reports go first, then generations, then repairs. A repair that could not be sent for 20 ms is dropped: by then QUIC has probably retransmitted. The values in the last three paragraphs are choices of this implementation; a peer must not rely on them.

### 5.5 Test vectors

Records, with the length prefix:

```text
generation, to the server, epoch 0x0102030405060708, number 9, S = 40,
tags 16 × aa and 16 × bb:
  003e 02 01 00 06 0102030405060708 0000000000000009 000000000000 02 00 0028
  aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb

repair, to the client, epoch 5, number 6, S = 34, coefficients 0 and 7,
34 × cc:
  003e 02 02 01 02 0000000000000005 0000000000000006 0000 02 00 0022 00 07
  cccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccc

report, about packets to the server, epoch 5, number 7, window 200 ms,
delay 50 ms, 80 expected, 72 arrived, 8 missing, 1 late, 6 rebuilt:
  003e 02 03 00 0e 0000000000000005 0000000000000007 0000000000000000000000000000
  000000c8 00000032 00000050 00000048 00000008 00000001 00000006
```

The tests in `crates/kanade-proto` check the same bytes.

### 5.6 Links

A link holds what a client needs to know about a server:

```text
kanade://user:password@host[:port][/]?min_version=0.3.0[&loss=b2on|b2on%2Brecovery][&sni=name][&ech=1|0|true|false][&padding=1|0|true|false][&extra-headers=...][#name]
```

**Reading.** At most 64 KiB, without spaces and ASCII control characters. Percent-encoding must be valid and decode to UTF-8 everywhere.

- *Scheme:* `kanade`, in any case.
- *User name and password:* required, neither empty, at most 1024 bytes each, no ASCII control characters, no colon in the user name. The last `@` ends them and the first `:` separates them, both before decoding. `+` is a plus sign.
- *Host:* a domain name (labels of 1 to 63 letters, digits, `-` and `_`, at most 253 bytes, one dot at the end allowed), an IPv4 address, or an IPv6 address in brackets. Names are read in lower case, addresses in their usual short form. A name whose last label is a number (`127.1`, `0x7f.1`) is an error. With `loss=b2on%2Brecovery`, an address needs an `sni`.
- *Port:* 1 to 65535, at most five digits. A missing or empty port is 443.
- *Path:* nothing or `/`.
- *Parameters:* at most 32, form-encoded (`+` is a space except in `loss`). Names and values are case-sensitive. Those in the table may appear once; others are ignored, and the user is told.
- *Name:* what to call the server. `+` is a plus sign; white space around the name is dropped; at most 256 bytes are left. Without one, the server is called `host:port`.

| Parameter | Default | Values |
|---|---|---|
| `min_version` | required | Stable version using the TOML compatibility rules. |
| `loss` | `b2on` | `b2on` or `b2on%2Brecovery`. A literal plus in this parameter is accepted. |
| `sni` | the host | The server's name in TLS, in its certificate and in HTTP, if clients connect to another host, such as a relay. A host name as above, but without a dot at the end. Never an address or a port. Read in lower case. |
| `ech` | `0` | `1` or `true` asks for Encrypted Client Hello. Reserved: no server can do it yet, so it has no effect. |
| `padding` | `1` | `1` or `true` offers initial TCP padding. This setting never disables UDP or recovery padding. |
| `extra-headers` | none | Headers for every CONNECT request, as NaiveProxy's `--extra-headers`: `Name: value` lines separated by CRLF or LF. Blank lines and white space around values are dropped. Names are HTTP tokens and must not repeat in any case; values have no control characters but tabs. At most 32 headers, 8192 bytes of names and values, and 16384 bytes of text |

A client that cannot turn padding off or send extra headers still checks these parameters, then ignores them and tells the user. It must not refuse the link.

With `sni`, a client still connects to `host:port`, with both connections of `b2on+recovery`. It checks the certificate against `sni` instead of the host, and there is no parameter that turns this check off. Clients from before this parameter call it unknown and check the certificate against the host. They fail to connect rather than accept a wrong name.

A client keeps `ech` when it writes the link again. It must neither refuse the link nor warn, and must not claim that the server's name is encrypted.

**Writing.** In this order: `kanade://`, user name, `:`, password, `@`, host, the port unless it is 443, `?min_version=0.3.0&loss=` with either encoded value, `&sni=` if there is one, `&ech=1` if it is on, `&padding=0` if padding is off, `&extra-headers=` if there are any (`Name: value`, joined by CRLF), and `#` with the name if there is one. Everything except letters, digits, `-`, `.`, `_` and `~` is percent-encoded with upper-case digits.

A link contains the password in the clear. Treat it like one.

### 5.7 Link test vectors

`uri` is the link as given and `canonical` as written again; `node` is the name or its replacement. `sni` and `ech` only appear where a link has them. Lines with `invalid` are links that must be refused.

```text
uri       kanade://alice:secret@proxy.example.org?min_version=0.3.0
host      proxy.example.org
port      443
username  alice
password  secret
loss      b2on
padding   true
node      proxy.example.org:443
canonical kanade://alice:secret@proxy.example.org?min_version=0.3.0&loss=b2on

uri       kanade://alice:secret@proxy.example.org?min_version=0.3.0&loss=b2on#Tokyo
host      proxy.example.org
port      443
username  alice
password  secret
loss      b2on
padding   true
node      Tokyo
canonical kanade://alice:secret@proxy.example.org?min_version=0.3.0&loss=b2on#Tokyo

uri       kanade://alice:secret@proxy.example.org:8443/?min_version=0.3.0&loss=b2on%2Brecovery#HK%2001
host      proxy.example.org
port      8443
username  alice
password  secret
loss      b2on+recovery
padding   true
node      HK 01
canonical kanade://alice:secret@proxy.example.org:8443?min_version=0.3.0&loss=b2on%2Brecovery#HK%2001

uri       KANADE://alice:secret@Proxy.Example.ORG:443/?min_version=0.3.0&padding=true
host      proxy.example.org
port      443
username  alice
password  secret
loss      b2on
padding   true
node      proxy.example.org:443
canonical kanade://alice:secret@proxy.example.org?min_version=0.3.0&loss=b2on

uri       kanade://us%40er:p%3Aa%2Fs%2Bs+%25:%22@proxy.example.org:?min_version=0.3.0&padding=0
host      proxy.example.org
port      443
username  us@er
password  p:a/s+s+%:"
loss      b2on
padding   false
node      proxy.example.org:443
canonical kanade://us%40er:p%3Aa%2Fs%2Bs%2B%25%3A%22@proxy.example.org?min_version=0.3.0&loss=b2on&padding=0

uri       kanade://alice:secret@proxy.example.org?min_version=0.3.0&padding=false&loss=b2on%2Brecovery#%E6%9D%B1%E4%BA%AC+1
host      proxy.example.org
port      443
username  alice
password  secret
loss      b2on+recovery
padding   false
node      東京+1
canonical kanade://alice:secret@proxy.example.org?min_version=0.3.0&loss=b2on%2Brecovery&padding=0#%E6%9D%B1%E4%BA%AC%2B1

uri       kanade://alice:secret@proxy.example.org?min_version=0.3.0&extra-headers=X-Foo%3A%20bar%0D%0AX-Baz%3A+q%2Bx&padding=1#n
host      proxy.example.org
port      443
username  alice
password  secret
loss      b2on
padding   true
header    X-Foo: bar
header    X-Baz: q+x
node      n
canonical kanade://alice:secret@proxy.example.org?min_version=0.3.0&loss=b2on&extra-headers=X-Foo%3A%20bar%0D%0AX-Baz%3A%20q%2Bx#n

uri       kanade://alice:secret@192.0.2.1:8443?min_version=0.3.0&loss=b2on
host      192.0.2.1
port      8443
username  alice
password  secret
loss      b2on
padding   true
node      192.0.2.1:8443
canonical kanade://alice:secret@192.0.2.1:8443?min_version=0.3.0&loss=b2on

uri       kanade://alice:secret@[2001:DB8:0::1]?min_version=0.3.0#%20
host      2001:db8::1
port      443
username  alice
password  secret
loss      b2on
padding   true
node      [2001:db8::1]:443
canonical kanade://alice:secret@[2001:db8::1]?min_version=0.3.0&loss=b2on

uri       kanade://alice:secret@proxy.example.org?min_version=0.3.0&future=1&loss=b2on%2Brecovery&Loss=b2on&#n
host      proxy.example.org
port      443
username  alice
password  secret
loss      b2on+recovery
padding   true
ignored   future
ignored   Loss
node      n
canonical kanade://alice:secret@proxy.example.org?min_version=0.3.0&loss=b2on%2Brecovery#n

uri       kanade://alice:secret@relay.example.net:8443?min_version=0.3.0&sni=Proxy.Example.ORG
host      relay.example.net
port      8443
username  alice
password  secret
sni       proxy.example.org
loss      b2on
padding   true
node      relay.example.net:8443
canonical kanade://alice:secret@relay.example.net:8443?min_version=0.3.0&loss=b2on&sni=proxy.example.org

uri       kanade://alice:secret@192.0.2.1?min_version=0.3.0&ech=true&sni=proxy%2Eexample.org&loss=b2on%2Brecovery#Relay
host      192.0.2.1
port      443
username  alice
password  secret
sni       proxy.example.org
ech       true
loss      b2on+recovery
padding   true
node      Relay
canonical kanade://alice:secret@192.0.2.1?min_version=0.3.0&loss=b2on%2Brecovery&sni=proxy.example.org&ech=1#Relay

uri       kanade://alice:secret@[2001:db8::1]:8443?min_version=0.3.0&extra-headers=A%3A1&padding=0&ech=1&sni=proxy.example.org&loss=b2on%2Brecovery
host      2001:db8::1
port      8443
username  alice
password  secret
sni       proxy.example.org
ech       true
loss      b2on+recovery
padding   false
header    A: 1
node      [2001:db8::1]:8443
canonical kanade://alice:secret@[2001:db8::1]:8443?min_version=0.3.0&loss=b2on%2Brecovery&sni=proxy.example.org&ech=1&padding=0&extra-headers=A%3A%201

uri       kanade://alice:secret@proxy.example.org?min_version=0.3.0&ech=0&SNI=other.example.org
host      proxy.example.org
port      443
username  alice
password  secret
loss      b2on
padding   true
ignored   SNI
node      proxy.example.org:443
canonical kanade://alice:secret@proxy.example.org?min_version=0.3.0&loss=b2on

invalid   https://alice:secret@proxy.example.org?min_version=0.3.0
invalid   kanade:alice:secret@proxy.example.org?min_version=0.3.0
invalid   kanade://proxy.example.org?min_version=0.3.0
invalid   kanade://alice@proxy.example.org?min_version=0.3.0
invalid   kanade://alice:@proxy.example.org?min_version=0.3.0
invalid   kanade://:secret@proxy.example.org?min_version=0.3.0
invalid   kanade://al%3Aice:secret@proxy.example.org?min_version=0.3.0
invalid   kanade://alice:sec%0Aret@proxy.example.org?min_version=0.3.0
invalid   kanade://alice:sec%zzret@proxy.example.org?min_version=0.3.0
invalid   kanade://alice:%FF@proxy.example.org?min_version=0.3.0
invalid   kanade://alice:secret@?min_version=0.3.0
invalid   kanade://alice:secret@proxy..example.org?min_version=0.3.0
invalid   kanade://alice:secret@proxy%2Eexample.org?min_version=0.3.0
invalid   kanade://alice:secret@127.1?min_version=0.3.0
invalid   kanade://alice:secret@2001:db8::1?min_version=0.3.0
invalid   kanade://alice:secret@[2001:db8::1?min_version=0.3.0
invalid   kanade://alice:secret@proxy.example.org:0?min_version=0.3.0
invalid   kanade://alice:secret@proxy.example.org:65536?min_version=0.3.0
invalid   kanade://alice:secret@proxy.example.org:+443?min_version=0.3.0
invalid   kanade://alice:secret@proxy.example.org/path?min_version=0.3.0
invalid   kanade://alice:secret@proxy.example.org?min_version=0.3.0&loss=off
invalid   kanade://alice:secret@proxy.example.org?min_version=0.3.0&loss=
invalid   kanade://alice:secret@proxy.example.org?min_version=0.3.0&loss=RECOVERY
invalid   kanade://alice:secret@proxy.example.org?min_version=0.3.0&loss=b2on&loss=b2on
invalid   kanade://alice:secret@proxy.example.org?min_version=0.3.0&padding=yes
invalid   kanade://alice:secret@proxy.example.org?min_version=0.3.0&padding=1&padding=0
invalid   kanade://alice:secret@192.0.2.1?min_version=0.3.0&loss=b2on%2Brecovery
invalid   kanade://alice:secret@[2001:db8::1]?min_version=0.3.0&loss=b2on%2Brecovery
invalid   kanade://alice:secret@proxy.example.org?min_version=0.3.0&extra-headers=X-Foo
invalid   kanade://alice:secret@proxy.example.org?min_version=0.3.0&extra-headers=X%20Foo%3A1
invalid   kanade://alice:secret@proxy.example.org?min_version=0.3.0&extra-headers=X-Foo%3A%00
invalid   kanade://alice:secret@proxy.example.org?min_version=0.3.0&extra-headers=X-Foo%3A1%0D%0Ax-foo%3A2
invalid   kanade://alice:secret@proxy.example.org?min_version=0.3.0&extra-headers=A%3A1&extra-headers=B%3A2
invalid   kanade://alice:secret@proxy.example.org?min_version=0.3.0&sni=
invalid   kanade://alice:secret@proxy.example.org?min_version=0.3.0&sni=%20
invalid   kanade://alice:secret@proxy.example.org?min_version=0.3.0&sni=192.0.2.1
invalid   kanade://alice:secret@proxy.example.org?min_version=0.3.0&sni=127.1
invalid   kanade://alice:secret@proxy.example.org?min_version=0.3.0&sni=2001:db8::1
invalid   kanade://alice:secret@proxy.example.org?min_version=0.3.0&sni=%5B2001:db8::1%5D
invalid   kanade://alice:secret@proxy.example.org?min_version=0.3.0&sni=proxy.example.org:443
invalid   kanade://alice:secret@proxy.example.org?min_version=0.3.0&sni=proxy.example.org.
invalid   kanade://alice:secret@proxy.example.org?min_version=0.3.0&sni=proxy..example.org
invalid   kanade://alice:secret@proxy.example.org?min_version=0.3.0&sni=*.example.org
invalid   kanade://alice:secret@proxy.example.org?min_version=0.3.0&sni=proxy.example.org%0A
invalid   kanade://alice:secret@proxy.example.org?min_version=0.3.0&sni=proxy%2Fexample.org
invalid   kanade://alice:secret@proxy.example.org?min_version=0.3.0&sni=%E6%9D%B1.example
invalid   kanade://alice:secret@proxy.example.org?min_version=0.3.0&sni=proxy.example.org&sni=proxy.example.org
invalid   kanade://alice:secret@proxy.example.org?min_version=0.3.0&ech=
invalid   kanade://alice:secret@proxy.example.org?min_version=0.3.0&ech=yes
invalid   kanade://alice:secret@proxy.example.org?min_version=0.3.0&ech=TRUE
invalid   kanade://alice:secret@proxy.example.org?min_version=0.3.0&ech=1&ech=1
invalid   kanade://alice:secret@proxy.example.org?min_version=0.3.0#%zz
```

The tests in `crates/kanade-proto` read this block.

### 5.8 UDP

A flow is an extended CONNECT request (RFC 9220) as in RFC 9298, "Proxying UDP in HTTP":

| Request header | Value |
|---|---|
| `:method`, `:protocol` | `CONNECT`, `connect-udp` |
| `:scheme`, `:authority` | `https`, the server |
| `:path` | `/.well-known/masque/udp/{host}/{port}/`, with `%3A` for the colons of an IPv6 address |
| `kanade-version` | `0.3.0` |
| `proxy-authorization` | as for tunnels |
| `capsule-protocol` | `?1` |
| `kanade-udp-parts` | `2`, mandatory in both directions |

A versioned 200 response with a single `kanade-udp-parts: 2` header opens the flow. Missing, duplicate or older formats fail. Only [bound flows](#bound-flows) process capsules in the body. The end of the body closes the flow.

The server announces `SETTINGS_ENABLE_CONNECT_PROTOCOL` and `SETTINGS_H3_DATAGRAM`; a server that does not has no UDP. The public Envoy routes reject CONNECT requests that lack valid credentials or the required revision with 403. The private backend independently verifies both before parsing the target and refuses a forbidden or unresolvable target with 502.

Both directions use a Kanade-specific HTTP datagram context. Every datagram, including every fragment, has this envelope after the quarter stream ID.

```text
 06 | pad (u8) | inner packet or part | zero bytes (pad)
```

`06` is a single byte. The encoder rounds the envelope including both header bytes up to the next multiple of 64 or the negotiated maximum payload size, whichever is smaller. It never pads past the datagram budget. The receiver discards an unknown outer context, padding longer than 63 bytes, nonzero padding or a missing inner context. For example, the payload `aa bb` with inner context 0 is encoded as `06 3b 00 aa bb` followed by 59 zero bytes when at least 64 bytes fit. The URI's `padding` preference applies only to initial TCP framing.

Inside that envelope a single-target flow uses these contexts.

```text
 whole packet:  00 | UDP payload
 part:          02 | packet number (u16) | position (u8) | bytes
```

- The low seven bits of the position count from 0. The highest bit marks the last part.
- Packet numbers go up by one per cut packet and wrap around. Each direction has its own.
- A packet is complete when all parts up to the last are there, in whatever order they came. This implementation cuts into at most 4 parts and remembers at most 64 incomplete packets for at most 500 ms. A new part of an old number does not extend that.
- Datagrams with another context ID are dropped.

*Example.* The inner parts, before padding, for packet number 5 with payload `aa bb cc dd ee`, cut after three bytes:

```text
 02 0005 00 aa bb cc
 02 0005 81 dd ee
```

#### Bound flows

One flow for many targets, all of which see the same address and port of the server's. This is the subset of [draft-ietf-masque-connect-udp-listen-16](https://datatracker.ietf.org/doc/html/draft-ietf-masque-connect-udp-listen-16) without compression.

The request is the one above with `:path` `/.well-known/masque/udp/%2A/%2A/` and `connect-udp-bind: ?1`. The 200 response has `connect-udp-bind: ?1` as well, and `proxy-public-address` with the addresses of the sockets as the server knows them, such as `"192.0.2.1:4433", "[2001:db8::1]:4434"`. The client takes a 400, 404 or 501, or a 200 without that header, to mean that the server has only flows with one target.

What a context ID means is agreed in capsules (RFC 9297) in the bodies of the request and the response:

```text
 COMPRESSION_ASSIGN:  11 | length | context ID | IP version | IP address | port (u16)
 COMPRESSION_ACK:     12 | length | context ID
 COMPRESSION_CLOSE:   13 | length | context ID
```

- The client sends an assignment for context ID 4 with IP version 0 and no address or port: datagrams with this context carry an address each. It does not wait for the answer. The server accepts any even number and keeps up to 32 datagrams that come before the capsule.
- Either end answers an assignment with an address, which is what the draft calls compression, with COMPRESSION_CLOSE.
- A second assignment without an address, an acknowledgement of nothing and a malformed capsule end the flow. Capsules of other types are skipped.

```text
 inner packet:  04 | address | UDP payload
 part:          02 | packet number (u16) | position (u8) | bytes
 address:       IP version (u8, 4 or 6) | IP address | port (u16)
```

The address is that of the target on the way to the server and that of the sender on the way back. Parts are put together to address and payload. The server drops packets for targets that are not allowed.

*Example.* The capsule, and an inner packet before padding with payload `aa bb` for 192.0.2.1, port 53:

```text
 11 02 04 00
 04 04 c0000201 0035 aa bb
```

### 5.9 Private networks

Experimental. A server that knows this accepts three more authorities. They end in `.invalid`, which never resolves, so other servers refuse them. All requests need the usual version and login.

| Request | Extra header | Answer |
|---|---|---|
| `CONNECT listen.kanade.invalid:443` | `kanade-gateway: <ID>` | 200, and a body of notices, or 403 if this user may not be this gateway |
| `CONNECT call.kanade.invalid:443` | `kanade-gateway: <ID>` | 200 when the gateway has answered, 403 if this user may not enter, 502 if there is no gateway, 503 if it is busy, 504 if it does not answer within 10 seconds |
| `CONNECT answer.kanade.invalid:443` | `kanade-call: <token>` | 200, or 502 if nobody waits with this token for a gateway of this user |

An ID has 1 to 63 characters from `a-z`, `0-9` and `-`. A token is 32 random bytes, in headers as lowercase hexadecimal. It works once. Notices follow each other without a separator:

| Notice | Meaning |
|---|---|
| `00` | Nothing has happened for 25 seconds. |
| `01`, token (32 bytes) | Somebody calls. |
| `02` | Another device is the gateway with this ID now. The body ends. |

A call and its answer are tunnels as in 5.1, each padded for itself as in 5.2. The server copies between them. Each connection that a visitor opens is a call of its own on the connection that both clients already have, so none waits for another.

**Inside.** The visitor is the client and the gateway the server of a TLS 1.3 session with the ALPN name `kanade-lan/0`. Both present Ed25519 raw public keys (RFC 7250), and each accepts only keys from its configuration. The only key exchange is X25519MLKEM768. There is no resumption. The visitor sends 39 bytes:

```text
kind (1 TCP, 2 UDP) | IPv4 address (4) | port (2) | token (32, zeros for TCP)
```

The gateway answers with one byte: 0 the target is open, 1 no rule allows it, 2 it cannot be reached. After 0, a TCP session carries the data of the connection. Its `close_notify` is the end of the data, and an end without one is an error.

**UDP.** The visitor first sends an extended CONNECT request as in 5.8 for the target `call.kanade.invalid`, port 443, with `kanade-gateway`. The answer has a token in `kanade-call`. Then the visitor makes a call as above and puts that token into its message. The gateway sends its own extended CONNECT request for `answer.kanade.invalid` with `kanade-call`, and the server passes packets between the two flows. The session stays open as long as the flow.

A packet is sealed as a whole, before 5.8 cuts it if necessary:

```text
number (u64) | AES-256-GCM ciphertext | tag (16)
```

The keys come from the session: 88 bytes of exported keying material (RFC 8446, section 7.5) with the label `EXPERIMENTAL kanade lan udp` and no context. They are key (32) and IV (12) of the visitor's packets, then of the gateway's. Each direction counts from 0. As in TLS 1.3, the nonce is the IV with the number XORed into its last eight bytes. The number is the additional data. The receiver drops what does not authenticate, what it has seen, and what is 2048 numbers or more behind.

## 6. What it protects against, and what not

**Trust boundary.** TLS 1.3 protects tunnel contents, targets and credentials up to the public HTTP/3 endpoint. That endpoint is Envoy. It can read the credentials and tunnel data. Envoy sends plaintext HTTP/2 over a private Unix socket for TCP tunnels and recovery requests. Restrict access to the backend and the HTTP/3 Envoy service. The loopback HTTP/3 hop carries CONNECT-UDP. Keep the HTTP/3 YAML private.

**Active probing.** The 0.1.0 server could be identified even when its fallback returned the expected page. The 0.3.0 deployment uses Envoy for both public listeners. Site configuration, errors and traffic patterns can still reveal information.

**Private networks.** The server decides who may call a gateway, and the gateway decides which devices get in and what they reach. Neither trusts the other's decision. The server cannot read or change what visitor and gateway say to each other, nor add a visitor. It does learn which gateway is called, when, and how much passes, and it can refuse service. The gateway's rules hold for each visitor's key, so a stolen server password alone opens nothing. A stolen device key and that password together open what the rules allow, until the key is out of the gateway's configuration and the gateway has restarted. Key files are not encrypted. On Unix only their owner may read them. On Windows they have the permissions of their folder. Nobody outside this project has reviewed this part.

**Not protected.**

- *The server's name.* It is in the TLS handshake in the clear unless the domain uses Encrypted Client Hello.
- *Traffic analysis.* TCP padding ends after eight frames in each direction. UDP and recovery padding leave activity, volume and timing observable.
- *The port of a bound UDP flow.* Whoever finds it can send packets to the application behind it, as with any NAT that lets peers connect. The application has to know its peers itself.
- *UDP sizes.* Observers can still distinguish size ranges and fragmentation. Padding ends at the proxy, so the destination sees the original datagrams.
- *Server configuration.* Extended CONNECT and HTTP datagrams remain visible to peers.
- *`b2on+recovery` mode.* Two connections can be correlated by timing. The client checks local first-flight format and expires unanswered relay slots after 15 seconds. This does not authenticate local processes. Run the client in a trusted network namespace.
- *Repairs as an attack.* A peer that lies on the channel can only make the other side's QUIC stack receive packets that fail authentication. It can waste traffic and time, but it is an authenticated user or your own server.
- *You against the server's operator.* They see every target and all traffic that is not encrypted by itself.

Users share a process. Tunnel limits bound concurrent requests. Bandwidth, total open files and unauthenticated traffic need separate controls. A bound UDP flow can reach multiple destinations.

## 7. Measurements

The tables below predate 0.3.0. In particular, results for `recovery` without B2ON do not measure the current client.

The following prototype used version 1 records, a different relay and a different server. These small samples used synthetic paths with 15 ms of delay each way and independent random loss in both directions.

*Upload goodput with 10 Mbit/s offered, median of three runs of 15 s:*

| Loss | Neither | `b2on` | Recovery **and** `B2ON` |
|---:|---:|---:|---:|
| 0 % | 9.998 | 9.998 | 9.998 |
| 10 % | 1.501 | 9.974 | 9.976 |
| 30 % | 0.304 | 9.941 | 9.960 |

Downloads were between 9.92 and 10.00 Mbit/s in every column, as the server's congestion control decides them.

*Round trips of 200-byte messages at 10 % loss:* the 99th percentile was 176.5 ms with `b2on` and 167.6 ms with both together.

*Cost of adding recovery to `B2ON`:* 21 % more bytes on the wire for uploads at 10 % loss, 96 % more at 30 %.

**`recovery` without B2ON**, the behavior through 0.2.0, was measured separately, on a real path with 10 % of the packets dropped on purpose: about 0.5 Mbit/s of 10 Mbit/s offered for uploads, no better than without recovery. Rebuilt packets arrive, but the default congestion control still sees too much loss and slows down.

So `b2on` is responsible for nearly all of the gain, and it is the default. Not measured: fairness of `B2ON` towards other traffic, higher rates, bursts of loss, and reordering.

### UDP

These numbers do come from the programs in this repository, on December 25, 2026, with a real libcronet on Linux. The path was simulated, with independent random loss in both directions, and each number is from one run.

*Voice-like traffic: 10 flows with 50 packets of 160 bytes per second each, uploads.* "Late" is more than 60 ms later than the path takes.

| Path | | Lost | Late | 99th percentile |
|---|---|---:|---:|---:|
| 40 ms round trip, 3 % loss | no proxy | 2.98 % | 0 | 20.5 ms |
| | `b2on` | 2.91 % | 0 | 21.3 ms |
| | `recovery` | 0.40 % | 0.05 % | 29.3 ms |
| 150 ms round trip, 3 % loss | no proxy | 3.09 % | 0 | 75.7 ms |
| | `b2on` | 2.81 % | 0 | 76.4 ms |
| | `recovery` | 0.38 % | 1.14 % | 141.2 ms |
| | in a TCP tunnel, `b2on` | 0 | 15.24 % | 243.7 ms |
| 40 ms round trip, 10 % loss | no proxy | 10.05 % | 0 | 20.4 ms |
| | `b2on` | 10.34 % | 0 | 21.8 ms |
| | `recovery` | 3.88 % | 0.87 % | 76.7 ms |

*A single flow* with 60 packets of 120 bytes per second at 40 ms and 3 % loss: 3.06 % lost with `b2on`, 0.11 % with `recovery`.

*What that costs:* the ten flows took 0.97 Mbit/s on the wire with `b2on` and 1.36 Mbit/s with `recovery`, each way; the single flow 100 and 251 kbit/s.

*Packets of 1350 bytes*, which are cut, 200 per second under the same conditions: 6.00 % lost with `b2on`, 0.95 % with `recovery`. At 400 per second, 4 Mbit/s, `recovery` lost a third of them, since its congestion control allows less than that.

*HTTP/3 like a browser's inside the tunnel, against TCP and TLS inside the tunnel*, with `b2on` at 100 Mbit/s. The first number is for QUIC packets of 1250 bytes, which are cut on the way up.

| Round trip, loss | 8 MB down | 8 MB up |
|---|---:|---:|
| 40 ms, 0 % | 59 against 80 Mbit/s | 48 against 79 Mbit/s |
| 40 ms, 1 % | 62 against 77 Mbit/s | 24 against 43 Mbit/s |
| 40 ms, 3 % | 63 against 70 Mbit/s | 11 against 30 Mbit/s |
| 150 ms, 0 % | 34 against 57 Mbit/s | 29 against 56 Mbit/s |
| 150 ms, 1 % | 30 against 47 Mbit/s | 7 against 33 Mbit/s |

Fetching 100 kB, handshakes included, was also faster over TCP every time. The QUIC stack at both ends was quinn, not a browser's.

### UDP limits: large packets and changing ports

Measured on December 25, 2026, with the programs of release 0.1.0 and `scripts/udp_limits.py`: packets to an echo server and back.

![Four charts of UDP through kanade 0.1.0. Packets above 1472 bytes are lost without a proxy and arrive with kanade up to 4600 bytes. On a lossy path, packets that are cut into more parts get lost more often. The first packet from a new port takes one round trip more. Up to 100 new ports per second are served in full.](udp-limits.svg)

*(a) 500 packets of each size in random order, 250 per second, from a Windows PC on Wi-Fi to a server 106 ms away, with `b2on`. (b) The same on a simulated path with a 40 ms round trip and 3 % independent loss each way. Bars are 95 % intervals; the dashed line is what remains if every one of k parts has to arrive both ways. (c) 24 senders at once, 12 times each: a new source port, one of 16 target ports, 100 to 4500 bytes, and two packets one after the other. (d) One packet of 100 bytes from each new port, 5 s per point. (c) and (d) are from the same path as (a). Vertical lines in (a) and (b) mark where another part is needed.*

| Payload in bytes | Parts | Real network: no proxy | `b2on` | 3 % loss: `b2on` | `recovery` |
|---:|---:|---:|---:|---:|---:|
| 1203 | 1 | 100 % | 100 % | 94.4 % | 98.6 % |
| 1472 | 2 | 99.8 % | 100 % | 89.2 % | 96.4 % |
| 1900 | 2 | 1.4 % | 99.6 % | 85.6 % | 98.4 % |
| 3000 | 3 | 0.6 % | 99.8 % | 82.8 % | 97.6 % |
| 4600 | 4 | 0.2 % | 99.8 % | 78.2 % | 91.8 % |
| 5200 | | 0.2 % | 0 | 0 | 0 |

- *Large packets.* Without a proxy, IP cuts whatever exceeds the network's MTU, and this network dropped nearly all of those fragments. Many do. kanade cuts packets itself, into QUIC packets of ordinary size, so they passed.
- *A new port* costs one round trip, since its flow has to be opened first: the median was 214 ms for the first packet and 107 ms for the second, against 106 ms without a proxy. All 576 packets came back.
- *Many new ports.* Up to 100 per second were served in full. Of 150 to 300 per second, 93 to 130 were: the client has at most 256 flows at once, and one makes room for another only after two seconds without a packet. Until then, packets from further new ports are dropped, while a port in use keeps its flow.

This is one run on one network, not a statement about networks in general.

### Envoy in front

These numbers are from December 25, 2026, with the programs in this repository, a real libcronet and Envoy 1.40.2. Everything ran on one Linux machine and shared 1.3 processor cores, which is what limits the fast rows. The path was simulated, with a 20 ms round trip and independent random loss. Downloads and the uploads without loss had 40 MB, the uploads with loss 4 MB, three to five of each.

| Loss each way | | Envoy in front | the server alone |
|---|---|---:|---:|
| none | `b2on`, down | 511 to 584 Mbit/s | 535 to 624 Mbit/s |
| | `b2on`, up | 144 to 159 Mbit/s | 145 to 192 Mbit/s |
| | `recovery`, down | 362 to 420 Mbit/s | 424 to 490 Mbit/s |
| | `recovery`, up | 49 to 101 Mbit/s | 58 to 124 Mbit/s |
| 3 % | `b2on`, down | 352 to 397 Mbit/s | 387 to 468 Mbit/s |
| | `b2on`, up | 26 to 28 Mbit/s | 10 to 16 Mbit/s |
| | `recovery`, down | 277 to 308 Mbit/s | 358 to 422 Mbit/s |
| | `recovery`, up | 5 to 8 Mbit/s | 6 to 8 Mbit/s |

Envoy and the server together took about twice the processor time of the server alone.

## 8. Source code

| Crate | Contents | I/O |
|---|---|---|
| `kanade-proto` | Padding, credentials, targets, links, SOCKS5, UDP datagrams, pairing, recovery | none: no sockets, clock, threads or random generator; time and randomness are arguments |
| `kanade-link` | A recovery engine behind a lock, with a clock and a wake-up | clock only |
| `kanade-client` | Cronet binding, relay, supervisor, listeners, private networks; the program, and `start` for other programs | all |
| `kanade-server` | Linux backend behind Envoy | Private HTTP/2 Unix socket, loopback HTTP/3 and target connections |

[`ffi/`](../ffi) has the C API (the crate `kanade-ffi`) and everything around it for other languages.

The production backend observes the public IPv4 packets for optional recovery in `crates/kanade-server/src/front.rs`. The client uses a loopback UDP relay (`crates/kanade-client/src/relay.rs`) for this job. TLS runs from Chromium to the HTTP/3 Envoy service. The relay handles only encrypted packets.

`cargo test --workspace` covers the protocol and local sockets. `scripts/loopback.py` uses the test binary built by CI and real libcronet. The direct test peer binds only loopback and is excluded from distribution. `scripts/ffi.py` does the same for programs that use the library. `scripts/policy.py` checks the actual CLI and rejects stale configurations. `scripts/front.sh` exercises both Envoy services, website content on HTTP/1.1, HTTP/2 and HTTP/3, TCP and UDP tunnels, packet repair and independent restarts. Its fourth argument is an absolute Python path with `aioquic` and `h2` installed as in CI.

## 9. Inspiration and licences

**[NaiveProxy](https://github.com/klzgrad/naiveproxy)** by klzgrad showed that the best way to look like a browser is to be one, and that a few padded frames hide the most telling sizes. kanade takes over the design (Chromium's stack on the client, a real web server, CONNECT tunnels) and the padding protocol. The code here is new, except that `crates/kanade-client/src/cronet/ffi.rs` follows the declarations in Chromium's public C headers. NaiveProxy and Chromium are under a [BSD 3-Clause licence](../licenses/naiveproxy-BSD-3-Clause.txt).

**[tsubasa](https://github.com/AFK-in-RL/tsubasa)** by AFK-in-RL showed how much random linear codes at the packet level help on lossy paths. kanade takes over that idea and nothing else: tsubasa protects its own UDP protocol from within, kanade repairs an unmodified QUIC connection from outside. No tsubasa source code was used or read for this. tsubasa is under the [PolyForm Noncommercial License 1.0.0](../licenses/tsubasa-PolyForm-Noncommercial-1.0.0.txt); its text is kept here in acknowledgement, and it does not cover kanade's code.

kanade is under [AGPL-3.0 + No Capture](../LICENSE): the unmodified [GNU Affero General Public License, version 3](../COPYING), granted to everyone but the parties that section 1.2 of `LICENSE` excludes. That exclusion is legally binding and makes the project source-available, not OSI-compatible. The declaration in the same file is a moral demand without legal effect.
