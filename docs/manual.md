# kanade technical manual

> [!WARNING]
> **Upgrade every 0.1.0 server.** Its fallback architecture must be treated as unsafe against active probing. A normal page at one URL says little about how the rest of the server behaves. Version 0.2.0 rebuilds the fallback path and adds the recommended [Envoy front deployment](#envoy-in-front-of-the-server). Existing clients can keep their settings when the public endpoint stays the same.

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

The recommended Linux setup puts two stock Envoy processes in front of Kanade. Both serve ordinary requests from the same website. Only the HTTP/3 service routes authenticated tunnels to the loopback backend.

```text
web browser ── HTTP/1.1 or HTTP/2 ──► TCP Envoy ──────────► website
web browser ── HTTP/3 ──────────────► UDP Envoy ──────────► same website
kanade-client ── HTTP/3 CONNECT ────► UDP Envoy ─┬─ H2 ──► kanade-server ──► TCP target
                                                └─ H3 ──► kanade-server ──► UDP target
                                                  loopback
```

The HTTP/2 tunnel hop exists only between the HTTP/3 Envoy and the local backend. The client always uses HTTP/3, including for a TCP target. UDP payloads use HTTP/3 datagrams on both hops.

The client does not imitate a browser's HTTP/3. It loads libcronet, which is Chromium's network stack as a library, and asks it for one CONNECT tunnel per TCP connection. TLS, QUIC, congestion control and connection reuse are Chromium's.

In the [side-by-side layout](#envoy-next-to-the-server), Kanade terminates public HTTP/3 itself and forwards ordinary web requests to the configured fallback. An unauthorized CONNECT can receive an HTTP error in either layout.

The first bytes of a tunnel are padded, because the sizes of a TLS handshake inside another TLS connection are easy to recognize.

### Loss

A QUIC client in the style of a browser uploads slowly when packets get lost for reasons other than congestion. The 0.3.0 client offers two modes. Both request B2ON on the main connection.

- **`b2on`** (default). The client asks its own QUIC stack for the `B2ON` connection option: BBRv2, which does not take every loss for congestion. Nothing about it is visible to the server or needs its support, and it adds no traffic.
- **`recovery`**. Each side describes the packets it sends to the other over a second HTTP/3 connection. When packets are reported lost, the sender adds repairs, and the receiver rebuilds the missing packets and hands them to its QUIC stack as if they had arrived. The proxy connection is untouched: if the second connection fails, tunnels continue without it. The separate repair connection keeps Chromium’s default congestion control. Older clients through 0.2.0 did not request `B2ON` in this mode.

**Use `b2on` unless you want to experiment**, or mainly play or talk on a network that loses packets. [Section 7](#7-measurements) shows why.

Downloads depend on the server's congestion control, whatever the client chooses.

### UDP

UDP is carried by HTTP/3 requests too, but the packets travel in QUIC datagrams next to the streams. QUIC neither sends a lost datagram again nor puts datagrams in order, and neither does kanade: a packet is handed over the moment it arrives, and no packet waits for another. In a stream, every packet behind a lost one would.

- *Loss.* With `b2on`, UDP loses what the network loses; congestion control only decides when packets leave. With `recovery`, some lost packets can be rebuilt later at the cost of extra upstream and downstream traffic.
- *Size.* Chromium's QUIC packets have 1250 bytes and stay like that, so 1210 bytes of UDP payload fit into one, or 1190 if the server's address is IPv6. The server's packets have [1200 bytes](#what-strangers-see), enough for 1160, unless one of its users has connected from the same address within a day: then the server finds out what the network can carry, often enough for 1400. In [bound flows](#bound-flows) it is 7 bytes less, or 19 for targets with an IPv6 address. A larger packet is cut into parts, at most four, and put together at the other end. Up to 4600 bytes always work; a little more does as long as the server's own packets are not at QUIC's minimum of 1200 bytes. Still larger ones are dropped. Only that packet waits for its parts, half a second at most; if one of them is lost, the packet is. So cut packets get lost about twice as often.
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

`cargo build --release` builds both programs, for other systems too. It takes Rust 1.88, a C compiler and CMake.

## 2. Running the server

**Migrating from 0.1.0.** Upgrade the server first. Back up the configuration and select the public listener owner before starting the new binary. The two layouts use different configuration files.

- **Recommended on Linux:** [Envoy in front](#envoy-in-front-of-the-server). Move Kanade to loopback, set `front.port`, and remove `[fallback]`. Configure and validate both Envoy services. Installing a new binary alone leaves the old topology in place.
- **Kanade on UDP 443:** [Envoy next to the server](#envoy-next-to-the-server). Replace a fallback hostname with a loopback IP and port. A separate private host requires a private link and explicit opt-in. This mode has [observable differences](#what-strangers-see) from an Envoy front.

After the switch, check a known website response on HTTP/1.1, HTTP/2 and HTTP/3 and test a real authenticated tunnel. Keep the same public name and port to reuse existing client links.

```sh
kanade-server --config server.toml   # run
kanade-server --config server.toml --check   # only check the file and certificate, also while a server runs
kanade-server --config server.toml --link proxy.example.org   # print links for the users
```

| Key | Default | Meaning |
|---|---|---|
| `listen` | `"[::]:443"` | UDP address. `[::]` includes IPv4. With `front`, use loopback. TCP shares the port only when `front.socket` is absent. |
| `front.port` | none | UDP port of an [Envoy in front of the server](#envoy-in-front-of-the-server). Linux only. |
| `front.socket` | absent | Absolute Linux Unix socket path for HTTP/2. Replaces the loopback TCP listener. See the [service permissions](../skills/kanade/references/dual-envoy.md). |
| `front.recovery` | `true` for compatibility | Try IPv4 packet recovery when permitted. The new example explicitly disables it. |
| `max_tunnels`, `max_tunnels_per_user` | unset | Optional simultaneous authenticated CONNECT limits (1–65535), across HTTP/2 and HTTP/3. Each TCP tunnel, UDP flow and open repair request counts once. Excess requests receive 429. |
| `deny_targets` | `[]` | IPv4 or IPv6 addresses refused even with private access enabled, including resolved addresses and bound UDP destinations. IPv4-mapped addresses match their IPv4 equivalents. |
| `congestion` | `"bbr"` | Congestion control for what the server sends: `"bbr"` or `"cubic"`. |
| `allow_private_targets` | `false` | Let users reach loopback, private and reserved addresses, and every address of the server itself. The check applies to resolved addresses. |
| `tls.certificate`, `tls.key` | required | PEM files, relative to the configuration file. |
| `users[].name`, `users[].password` | required | At least one user. Names must not contain a colon. |
| `fallback.upstream` | none | Address and port of a plain HTTP/1.1 server, on a loopback address. It should be [Envoy](#envoy-next-to-the-server). Without it, visitors get an empty 404. |
| `fallback.allow_private` | `false` | Allow an address in a private network too, for an Envoy [on another machine](#envoy-next-to-the-server). |

Unknown keys are errors. `RUST_LOG=debug` shows why individual requests fail; it also shows the targets users connect to.

**Links.** `--link HOST[:PORT]` prints one [`kanade://` link](#56-links) per user, passwords included, and exits. It opens no socket and does not read the certificate. `HOST` is the name that clients connect to; the port is `front.port` or the one in `listen` unless given. `--loss recovery` makes links that ask for `recovery`; otherwise they say `b2on`.

**Certificate.** Any tool that writes PEM files will do. On Unix, send the server `SIGHUP` after a renewal. Existing connections stay, and if the new files are unusable the server keeps the old certificate.

**UDP.** Every flow has sockets of its own. A flow for one target receives nothing from anybody else. A [bound flow](#bound-flows) has a port for IPv4 and one for IPv6, through which the client reaches all targets and anybody reaches the client; `allow_private_targets` is checked for every packet it sends. A flow ends with its request or after three minutes without a packet. Raise the limit on open files (`LimitNOFILE` in systemd) for many users.

**The server's own addresses.** Connections from a machine to itself usually pass its firewall, so users could reach services that are closed to the internet. Without `allow_private_targets` the server refuses its machine's public addresses too, and with them a website on the same machine. Only [bound flows](#bound-flows) reach each other there. It cannot know addresses that only something in front of it has: a router that translates addresses, or the host of its container. Include these addresses in `deny_targets`, for example `deny_targets = ["192.0.2.9"]`, and keep the gateway firewall in place. Update the list and restart the backend whenever the mapping changes.

**Privileges.** Port 443 needs root or `CAP_NET_BIND_SERVICE`; prefer the capability. Nothing else does, except `recovery` behind an [Envoy in front](#envoy-in-front-of-the-server), which needs `CAP_NET_RAW`. In a systemd unit the first is `AmbientCapabilities=CAP_NET_BIND_SERVICE`, without systemd `setcap cap_net_bind_service=+ep kanade-server` after every update (`setcap` is in Debian's `libcap2-bin`).

**Socket buffers.** The server asks for 4 MiB each way. On Linux, `net.core.rmem_max` and `net.core.wmem_max` limit what it gets.

### Envoy next to the server

In this layout, Kanade owns public UDP 443. It serves HTTP/3 and [approximates Envoy's responses](#what-strangers-see). A site that answers on UDP 443 and not on TCP 443 is unusual, and so is one where another web server answers there.

```text
TCP 443 ─────────────────────────────► Envoy ──► website, 127.0.0.1:8081
UDP 443 ──► kanade-server ──► 127.0.0.1:8080 ─┘
```

[`examples/envoy.yaml`](../examples/envoy.yaml) is a complete configuration for this. Envoy has the certificate that the server has, sends `Alt-Svc: h3=":443"; ma=86400` over TCP, and offers the same website to the server at `127.0.0.1:8080`, which is `fallback.upstream`. There it has to let everything through that the server lets through, or some answers would not be Envoy's for HTTP/3; the example has the options for that. It must not listen on UDP 443 itself.

**Where the fallback may be.** Requests go to it in plain text, and a website that does not belong to the server would contradict what the server looks like. So the server only accepts a loopback address: `127.0.0.0/8` or `::1`. If Envoy runs on another machine, a private network has to connect the two, such as a VPC, WireGuard or Tailscale. Then set `fallback.allow_private = true`, which adds `10.0.0.0/8`, `172.16.0.0/12`, `192.168.0.0/16`, `100.64.0.0/10` and `fc00::/7`. The same goes for containers that have addresses of their own. If only the internet connects the two, build a tunnel first. Public addresses and names, `localhost` included, are always errors, and the server does not start:

```text
fallback.upstream 192.0.2.1:80 is neither on this machine nor in a private network. Run Envoy on this machine and use its loopback address, such as "127.0.0.1:8080"
fallback.upstream 10.0.0.2:8080 is not a loopback address. If Envoy runs on another machine and a private network connects the two, set fallback.allow_private = true
fallback.upstream "localhost:8080" is not an IP address with a port, such as "127.0.0.1:8080"
```

The server does not check that it is Envoy that answers there.

**What it gets.** Requests arrive with the original path, headers and body, plus `X-Forwarded-For` and `X-Forwarded-Proto: https`. Connection-specific headers are removed. A request with a body that does not say how long it is arrives with `Transfer-Encoding: chunked`.

### Envoy in front of the server

On Linux, Envoy can have UDP 443 as well and pass on only what users send. It is the released program, version 1.40.2 in the tests, without a change or an extension.

See the [Linux deployment guide](../skills/kanade/references/dual-envoy.md) for non-root services, libcap, changing the public port, verification and rollback. The server archive includes it as `dual-envoy.md` alongside both YAML files and `verify-deployment.py`.

```text
TCP 443 ──► Envoy (TCP) ──► website, 127.0.0.1:8081
UDP 443 ──► Envoy (H3) ─┬► website
                        ├► Kanade Unix socket (authenticated CONNECT)
                        └► Kanade UDP 127.0.0.1:8443 (authenticated CONNECT-UDP)
```

Run two independent services. [`envoy-front-tcp.yaml`](../examples/envoy-front-tcp.yaml) serves HTTP/1.1 and HTTP/2. [`envoy-front.yaml`](../examples/envoy-front.yaml) serves HTTP/3 and passes authenticated tunnels to kanade-server. The HTTP/3 process needs the process-wide `allow_multiplexed_upstream_half_close` setting so a target can finish sending while the client continues to upload. Separate processes keep the TCP website on the default settings and let either listener restart independently. Both serve the website directly.

Use the same certificate and website address in both services. The HTTP/3 listener uses Envoy’s default QPACK settings and rejects TLS early data. The TCP service only serves the website. Both configurations reject unmatched CONNECT requests before the website route. A protocol error can be rejected earlier by the codec.

Both website routes remove `Proxy-Authorization` and `X-Kanade-Peer` and preserve the site's `Authorization`. Both examples forward interim responses such as 103 Early Hints. With `proxy_100_continue` enabled, the website must handle `Expect: 100-continue` itself.

Generate and validate the private HTTP/3 configuration as described below before starting either service. Run each command in its own service. Use absolute certificate paths or resolve them relative to its working directory. For hot restart, use [distinct base IDs](https://www.envoyproxy.io/docs/envoy/latest/operations/cli#cmdoption-base-id) in place of `--disable-hot-restart`.

```sh
envoy --disable-hot-restart -c envoy-front-tcp.yaml
envoy --disable-hot-restart -c envoy-front.yaml
```

Use the Linux `server.toml` example and remove any old `[fallback]` section. For the private socket, create the runtime directory through systemd as in the deployment guide.

```toml
listen = "127.0.0.1:8443"
front = { port = 443, socket = "/run/kanade/backend.sock", recovery = false }
```

Generate the secret HTTP/3 file from the user list with `kanade-server --config server.toml --render-envoy proxy.example.org`. Redirect it to a new private file under `umask 077`. The renderer uses the configured backend addresses, credentials and certificate paths. Set the website and CA bundle before installation. It leaves the TCP website configuration alone. See the [deployment guide](../skills/kanade/references/dual-envoy.md) for the install procedure.

The server keeps its certificate, since Envoy passes UDP on over HTTP/3. After a renewal, send it `SIGHUP` and restart both Envoy services. If you change the public UDP port, update the UDP listener, `front.port` and the `Alt-Svc` header in the TCP configuration together.

Existing clients and links keep the public address and port.

**Which one?** Strangers talk to Envoy itself here, so how it retransmits, paces and closes is Envoy's too, and the server has [nothing to imitate](#what-strangers-see). In return,

- every user must appear in `server.toml` and `envoy-front.yaml`. The latter uses `Basic ` followed by the Base64 of `name:password`. A login missing there gets the answer that strangers get;
- Envoy's congestion control decides about downloads, not `congestion`;
- it takes [more work](#envoy-in-front) for the same traffic.

**How it works.** Envoy uses HTTP/2 over the private Unix socket for TCP tunnels and repair channels. Omitting `front.socket` retains the older cleartext loopback TCP listener and requires a host where all local processes are trusted. The separate loopback HTTP/3 endpoint accepts CONNECT-UDP only and still authenticates requests. The packets between Envoy and a client are 1200 bytes long, so UDP packets above 1160 bytes are [cut](#udp). Envoy only carries the parts; the server cuts and joins them, and none waits for another.

**`recovery`** needs to see and add packets of a connection that ends in Envoy. The server reads them with a packet socket and adds rebuilt ones with a raw socket. For this,

- set `front.recovery = true` in the existing front table and grant `CAP_NET_RAW` to the backend. With either missing the main tunnel continues without repair;
- both programs have to be in the same network namespace, so not in containers with addresses of their own;
- the client has to connect over IPv4. Over IPv6 it goes on without `recovery`;
- packets must not be handed over in batches. The example switches that off for packets that arrive. For those that leave, `ethtool -k <interface>` must not show `tx-udp-segmentation: on`; `ethtool -K <interface> tx-udp-segmentation off` changes it. The server's log has a warning when it sees a batch.

### What strangers see

This section is about a server that has UDP 443 itself. With [Envoy in front](#envoy-in-front-of-the-server), strangers never reach it.

Somebody who suspects a proxy can ask it questions that no browser asks, such as malformed requests and packets of connections that never existed. Every HTTP/3 implementation reacts in its own way, and one that no web server uses stands out.

This section describes the standalone listener only. It approximates Envoy 1.40.2 in front of the fallback website. Envoy is widely used, and it is one of few servers that can have extended CONNECT and HTTP datagrams switched on, which this server has to announce for UDP. The resemblance covers:

- the handshake: transport parameters, session tickets, address tokens and the errors of a failed one;
- connection IDs, stateless resets and version negotiation;
- the size of packets, and what is repeated for a client that falls silent during the handshake;
- which packets of ended and unknown connections get an answer, and what;
- the control stream, and how headers and packets are written;
- what happens to malformed frames, headers and requests, down to the error codes and texts.

| Request | Answer |
|---|---|
| anything but CONNECT | the fallback's, or an empty 404 without a fallback |
| the same if the fallback does not answer | 503 with Envoy's text |
| CONNECT without valid credentials | an empty 404 |
| extended CONNECT without valid credentials | an empty 403, or an empty 404 without a fallback |

`scripts/envoy.py` puts some 400 questions to this server and to a real Envoy, with a website, with one that is down, and with none, and also with [`examples/envoy.yaml`](../examples/envoy.yaml) between this server and the website. CI runs it for every change and fails if an answer differs that is not on this list:

- the first packets of the handshake have other sizes, because Envoy sends an acknowledgement on its own first;
- the connection ID that a client gets in reserve is random, not a hash of the first one;
- a client that offers no application protocol gets the same error with another line number in the text;
- trailers with a pseudo-header end the connection with the same number and text, but as an error of HTTP/3 and not of QUIC;
- packets for a connection that has ended because nobody used it get a stateless reset, not a packet that closes the connection.

It does not compare how fast answers come, or how the servers react to loss and congestion.

The Envoy it is compared with has this configuration, apart from certificate and route: `allow_extended_connect`, `disable_qpack`, `max_concurrent_streams: 512`, `server_header_transformation: PASS_THROUGH`, `suppress_envoy_headers`, `enable_early_data: false`, and a route `timeout` of `0s`. None of Envoy's code is in this server.

**Reset tokens.** The standalone backend and the [QUICHE version](https://github.com/google/quiche/blob/9e60ac2b905a435555e071f403e9418ce11c773f/quiche/quic/core/quic_utils.cc#L514) used by [Envoy 1.40.2](https://github.com/envoyproxy/envoy/blob/v1.40.2/MODULE.bazel) use public connection information to derive stateless reset tokens. This leaves an availability risk for observed connections. Stock 1.40.2 exposes no `stateless_reset_token_key` in its [QUIC listener configuration](https://github.com/envoyproxy/envoy/blob/v1.40.2/api/envoy/config/listener/v3/quic_config.proto). The backend cannot change public reset tokens when Envoy owns UDP. See [RFC 9000 section 10.3.2](https://www.rfc-editor.org/rfc/rfc9000#section-10.3.2).

Envoy also never sends packets of more than 1200 bytes, so more UDP packets have to be cut. This server therefore remembers for a day, in memory, from which addresses users have authenticated, and tries larger packets on later connections from there. A stranger at such an address could notice that.

## 3. libcronet

The client needs a shared library with Cronet's C API **and** two extensions of the naiveproxy forks: the request headers `-connect-authority` and `-force-quic`. A libcronet from the Chromium project itself does not have them. UDP needs a third, the datagram functions that Kanade-Cronet adds with [a patch](https://github.com/ShirabeNetwork/Kanade-Cronet/tree/main/patches) since release `v154.0.8037.49-2`; with other libraries the client works without UDP.

[ShirabeNetwork/Kanade-Cronet](https://github.com/ShirabeNetwork/Kanade-Cronet/releases) has builds for Linux and macOS (x64 and arm64) and Windows (x64), made from public source by that repository's workflow. Unpack the archive for your system and set `cronet.library` to the library in it, or put the library next to `client.toml`. `scripts/libcronet.py` does the download and compares the digest.

For another system, build it from a `cronet-go` branch of [SagerNet/naiveproxy](https://github.com/SagerNet/naiveproxy), as Kanade-Cronet does.

Tested: release `v154.0.8037.49-2`, in both modes, with TCP and UDP. On all five targets the two programs have exchanged data on one machine (`scripts/loopback.py`); on Linux also across a link that loses 3 % of the packets (`scripts/interop.sh`). Clients on Windows (x64) and macOS (arm64) have also carried UDP over a real network, with `b2on`.

**A limitation.** When a target ends its half of a TCP connection first and the application then sends its last data and closes, that data can be cut off, and the target sees a reset. Chromium's code resets a stream when both ends are done, even if data is still on its way. The other order, in which the application ends first, is not affected.

libcronet has its own licences, those of Chromium and its dependencies. Load only a file you trust: it runs inside the client.

## 4. Running the client

```sh
kanade-client --config client.toml
```

| Key | Default | Meaning |
|---|---|---|
| `server.name` | required | Domain name in the server's certificate. |
| `server.port` | `443` | |
| `server.ip` | resolve the name | Address to connect to. |
| `server.username`, `server.password` | required | |
| `server.ca` | the system's or Chromium's | PEM file with the only roots to trust. Needs a libcronet with `Cronet_CreateCertVerifierWithRootCerts`. |
| `transport.loss` | `"b2on"` | `"b2on"` or `"recovery"`; there is no third value. |
| `cronet.library` | required | Path of the shared library. |
| `socks5[].listen` | | Address for a SOCKS5 listener. |
| `socks5[].username`, `socks5[].password` | none | Demand this login. |
| `forward[].listen`, `forward[].target` | | Carry every connection to `listen` to the TCP address `target`. |
| `forward_udp[].listen`, `forward_udp[].target` | | The same for UDP packets. |

Relative paths are relative to the configuration file. Unknown keys are errors.

**Links.** With `--from-uri`, the server and the loss strategy come from a [`kanade://` link](#56-links). The file may omit `[server]` and `[transport]`. If `server.ca` or `server.ip` is set, the link must match the configured name (case-insensitive) and port. The client keeps those local settings and rejects any change of endpoint. Use a separate config for another server. `--print-config` only prints the link fragment and never reads a file.

```sh
kanade-client --config client.toml --from-uri < link.txt   # the first line of standard input
KANADE_URI='kanade://...' kanade-client --from-uri         # the variable, if it is set
kanade-client --from-uri 'kanade://...'                    # shows the password in the process list
kanade-client --from-uri --print-config < link.txt         # print the two sections and exit
```

`KANADE_URI` alone does nothing without `--from-uri`. This client always offers padding, sends no extra headers and has no use for the name: it warns about `padding=0`, `extra-headers` and unknown parameters, and goes on. It cannot use a link with an IP address, since `server.name` must be a domain name.

SOCKS5 supports CONNECT and UDP ASSOCIATE, not BIND. Applications should send names, not addresses (`socks5h` in curl), or their DNS requests leave the tunnel. The SOCKS5 reply is sent after the server has connected to the target, so failures are reported as such, at the cost of one round trip.

**UDP over SOCKS5.** An association has a port of its own on the address that the application connected to, and takes packets only from the application's address, and only from the port it announced if it did. It ends with its TCP connection. Fragments (`FRAG` other than 0) are dropped. An answer has the target as the application wrote it, also if that is a name.

Packets for addresses, IPv4 and IPv6, leave the server from the same port as long as the application sends them from the same port, and whatever arrives there goes back to the application, from whomever it is. To peers this is a full-cone NAT, so games, calls and other programs that connect to each other directly can do so, unless the server is behind a NAT or a firewall of its own. Each target that is given as a name has another port, on which only it can answer. A server that does not have [bound flows](#bound-flows) gets one flow per target for addresses as well.

At most 256 flows are open at once, of all applications together, because the server allows 512 requests per connection and TCP needs some of them. When there are more, the one that has been quiet for the longest makes room if that is at least two seconds. A flow without packets ends after two and a half minutes.

A listener without a login on an address other than loopback lets the whole network use your server. The client warns about it.

## 5. Protocol

Version 1. `kanade-proto` implements all of it without I/O. [UDP](#58-udp) is optional.

### 5.1 Tunnels

A tunnel is an HTTP/3 CONNECT request (RFC 9114, section 4.4):

| Request header | Value |
|---|---|
| `:method`, `:authority` | `CONNECT`, `host:port` |
| `proxy-authorization` | `Basic ` + base64(`name:password`) |
| `padding` | 16 to 32 characters that header compression cannot shorten |
| `padding-type-request` | `1, 0`: padding if possible, else none |

A 200 response opens the tunnel. `padding-type-reply: 1` (or, from older servers, the mere presence of `padding`) turns padding on for both directions. This is NaiveProxy's protocol; either end works with NaiveProxy software that speaks HTTP/3.

### 5.2 Padding

The first eight frames in each direction look like this. After them, the stream is raw.

```text
 payload length (u16) | padding length (u8) | payload | zeros
```

- A client frame with fewer than 100 payload bytes has 255 − *length* to 255 bytes of padding, chosen at random. All other frames have 0 to 255.
- A client frame with 201 to 1023 payload bytes, the size of a TLS ClientHello, is written in pieces of 100 to 200 bytes.

A stream that ends inside one of these frames was cut and is an error.

### 5.3 Pairing

Only in `recovery` mode. *A* is the proxy connection, *B* the second connection of the same user.

```text
 on A:  CONNECT pair.kanade.invalid:443      proxy-authorization, kanade-version: 1
        200                                  kanade-version: 1
                                             kanade-token:  64 hex digits, secret
                                             kanade-flow:   connection ID, hex
 on B:  CONNECT join.kanade.invalid:443      proxy-authorization, kanade-token
        200                                  the stream is now the channel
```

- The names cannot exist (RFC 6761), so a server without recovery fails the first request like any other unreachable target. The client then continues without recovery and asks again later.
- `kanade-flow` is the connection ID in the packets the client sends on A. The client uses it to find A among its own connections.
- A token is valid for ten seconds, once, and only for the user it was given to.
- The first eight bytes of the token are the channel's **epoch**.
- The channel is not padded.

### 5.4 Channel

The channel carries records in both directions. All integers are big-endian.

```text
 0        2      3      4           5       6             14             22
 +--------+------+------+-----------+-------+-------------+--------------+-- - -
 | length | ver  | type | direction | 0     | epoch (u64) | number (u64) | body
 | (u16)  | = 1  |      |           |       |             |              |
 +--------+------+------+-----------+-------+-------------+--------------+-- - -
```

`length` counts what follows it, 20 to 4094 bytes; any other value means that the position in the stream is lost, and the channel must be closed. `direction` says which way the described packets travel: 0 to the server, 1 to the client. Records with an unknown version, type or epoch are skipped.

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
  0038 01 01 00 00 0102030405060708 0000000000000009 02 00 0028
  aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb

repair, to the client, epoch 5, number 6, S = 34, coefficients 0 and 7,
34 × cc:
  003c 01 02 01 00 0000000000000005 0000000000000006 02 00 0022 00 07
  cccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccc

report, about packets to the server, epoch 5, number 7, window 200 ms,
delay 50 ms, 80 expected, 72 arrived, 8 missing, 1 late, 6 rebuilt:
  0030 01 03 00 00 0000000000000005 0000000000000007
  000000c8 00000032 00000050 00000048 00000008 00000001 00000006
```

The tests in `crates/kanade-proto` check the same bytes.

### 5.6 Links

A link holds what a client needs to know about a server:

```text
kanade://user:password@host[:port][/][?loss=b2on|recovery][&padding=1|0|true|false][&extra-headers=...][#name]
```

**Reading.** At most 64 KiB, without spaces and ASCII control characters. Percent-encoding must be valid and decode to UTF-8 everywhere.

- *Scheme:* `kanade`, in any case.
- *User name and password:* required, neither empty, at most 1024 bytes each, no ASCII control characters, no colon in the user name. The last `@` ends them and the first `:` separates them, both before decoding. `+` is a plus sign.
- *Host:* a domain name (labels of 1 to 63 letters, digits, `-` and `_`, at most 253 bytes, one dot at the end allowed), an IPv4 address, or an IPv6 address in brackets. Names are read in lower case, addresses in their usual short form. A name whose last label is a number (`127.1`, `0x7f.1`) is an error. With `loss=recovery`, the host must be a name.
- *Port:* 1 to 65535, at most five digits. A missing or empty port is 443.
- *Path:* nothing or `/`.
- *Parameters:* at most 32, form-encoded (`+` is a space). Names and values are case-sensitive. Those in the table may appear once; others are ignored, and the user is told.
- *Name:* what to call the server. `+` is a plus sign; white space around the name is dropped; at most 256 bytes are left. Without one, the server is called `host:port`.

| Parameter | Default | Values |
|---|---|---|
| `loss` | `b2on` | `b2on` or `recovery`; there is no third value |
| `padding` | `1` | `1` or `true`: offer padding; `0` or `false`: do not |
| `extra-headers` | none | Headers for every CONNECT request, as NaiveProxy's `--extra-headers`: `Name: value` lines separated by CRLF or LF. Blank lines and white space around values are dropped. Names are HTTP tokens and must not repeat in any case; values have no control characters but tabs. At most 32 headers, 8192 bytes of names and values, and 16384 bytes of text |

A client that cannot turn padding off or send extra headers still checks these parameters, then ignores them and tells the user. It must not refuse the link.

**Writing.** In this order: `kanade://`, user name, `:`, password, `@`, host, the port unless it is 443, `?loss=` with either value, `&padding=0` if padding is off, `&extra-headers=` if there are any (`Name: value`, joined by CRLF), and `#` with the name if there is one. Everything except letters, digits, `-`, `.`, `_` and `~` is percent-encoded with upper-case digits.

A link contains the password in the clear. Treat it like one.

### 5.7 Link test vectors

`uri` is the link as given and `canonical` as written again; `node` is the name or its replacement. Lines with `invalid` are links that must be refused.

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
| `proxy-authorization` | as for tunnels |
| `capsule-protocol` | `?1` |
| `kanade-udp-parts` | `1`: the client can put packets together |

A 200 response opens the flow. `kanade-udp-parts: 1` in it says that the server can put packets together too; only then may either end send parts. Without the header this is plain RFC 9298, and either end works with other software that uses this path. Both ends ignore the capsules in the body, except in [bound flows](#bound-flows). The end of the body is the end of the flow.

The server announces `SETTINGS_ENABLE_CONNECT_PROTOCOL` and `SETTINGS_H3_DATAGRAM`; a server that does not has no UDP. A request without valid credentials gets a 403, or a 404 if the server has no fallback. With valid ones, another protocol or path gets a 400, and a target that is not allowed or cannot be resolved a 502.

An HTTP datagram (RFC 9297) of a flow starts with a context ID:

```text
 whole packet:  00 | UDP payload
 part:          02 | packet number (u16) | position (u8) | bytes
```

- The low seven bits of the position count from 0. The highest bit marks the last part.
- Packet numbers go up by one per cut packet and wrap around. Each direction has its own.
- A packet is complete when all parts up to the last are there, in whatever order they came. This implementation cuts into at most 4 parts and remembers at most 64 incomplete packets for at most 500 ms. A new part of an old number does not extend that.
- Datagrams with another context ID are dropped.

*Example.* The packet number 5 with the payload `aa bb cc dd ee`, cut after three bytes:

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
 whole packet:  04 | address | UDP payload
 part:          02 | packet number (u16) | position (u8) | bytes
 address:       IP version (u8, 4 or 6) | IP address | port (u16)
```

The address is that of the target on the way to the server and that of the sender on the way back. Parts are put together to address and payload. The server drops packets for targets that are not allowed.

*Example.* The capsule, and a packet with the payload `aa bb` for 192.0.2.1, port 53:

```text
 11 02 04 00
 04 04 c0000201 0035 aa bb
```

## 6. What it protects against, and what not

**Trust boundary.** TLS 1.3 protects tunnel contents, targets and credentials up to the public HTTP/3 endpoint. In the recommended layout that endpoint is Envoy. It can read the credentials and tunnel data. The HTTP/2 hop to the backend is plaintext and must stay on trusted loopback. Keep the HTTP/3 YAML private.

**Active probing.** The 0.1.0 server could be identified even when its fallback returned the expected page. The redesigned website path in 0.2.0 reduces observable differences. With [Envoy in front](#envoy-in-front-of-the-server) the public HTTP stacks are Envoy's own. Site configuration, errors and traffic patterns can still reveal information. Neither layout guarantees indistinguishability.

**Not protected.**

- *The server's name.* It is in the TLS handshake in the clear unless the domain uses Encrypted Client Hello.
- *Traffic analysis.* Padding covers the first eight frames, not the volume or timing of a whole connection.
- *The port of a bound UDP flow.* Whoever finds it can send packets to the application behind it, as with any NAT that lets peers connect. The application has to know its peers itself.
- *The sizes of UDP packets.* They are not padded. A call looks like a call from outside.
- *The server's own fingerprint.* Without [Envoy in front](#envoy-in-front-of-the-server), the server [imitates Envoy](#what-strangers-see), but only what the comparison asks for. How it retransmits, paces and acknowledges packets is quinn's way, not Envoy's. Few websites run an Envoy with extended CONNECT and HTTP datagrams switched on. Somebody who looks for this server in particular can still find signs of it.
- *`recovery` mode.* Two connections can be correlated by timing. The client checks local first-flight format and expires unanswered relay slots after 15 seconds. This does not authenticate local processes. Run the client in a trusted network namespace.
- *Repairs as an attack.* A peer that lies on the channel can only make the other side's QUIC stack receive packets that fail authentication. It can waste traffic and time, but it is an authenticated user or your own server.
- *You against the server's operator.* They see every target and all traffic that is not encrypted by itself.

Users share a process. Tunnel limits bound concurrent requests. Bandwidth, total open files and unauthenticated traffic need separate controls. A bound UDP flow can reach multiple destinations.

## 7. Measurements

The tables below predate 0.3.0. In particular, results for `recovery` without B2ON do not measure the current client.

These numbers come from a **prototype** of the protocol, not from the programs in this repository. It had the same record format, another relay and another server. They are small samples on synthetic paths: 15 ms of delay each way and independent random loss in both directions. They say which way to lean, not what your network will do.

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
| `kanade-client` | Cronet binding, relay, supervisor, listeners | all |
| `kanade-server` | QUIC, HTTP/3, tunnels, fallback; in `envoy`, what the bytes on the wire look like; in `front` and `plain`, the work behind a real Envoy | all; `envoy` none |

An implementation of your own needs `kanade-proto` and, for recovery, a way to see the UDP datagrams of a QUIC connection and to add some. The server does it with a socket wrapper for quinn (`crates/kanade-server/src/tap.rs`), and behind an Envoy with a packet socket (`front.rs`). Chromium has no such hook, so the client puts a UDP relay on the loopback interface in between (`crates/kanade-client/src/relay.rs`) and points Chromium at it with a host resolver rule. TLS still runs from Chromium to the server; the relay handles only encrypted packets.

`cargo test --workspace` needs neither libcronet nor a network: the end-to-end tests replace Chromium with quinn and drop packets on purpose. `scripts/loopback.py` runs both programs with a real libcronet on any system, `scripts/interop.sh` on Linux across a link that loses packets. Both need a libcronet that carries UDP. `scripts/front.sh` checks the front services together and separately, including website content over all three HTTP versions, tunnel denials, socket permissions and half-close. Its fourth argument is the absolute path to Python with `aioquic` and `h2` installed as in CI. `scripts/envoy.py` compares the server with Envoy. `scripts/udp_limits.py` made [these measurements](#udp-limits-large-packets-and-changing-ports).

## 9. Inspiration and licences

**[NaiveProxy](https://github.com/klzgrad/naiveproxy)** by klzgrad showed that the best way to look like a browser is to be one, and that a few padded frames hide the most telling sizes. kanade takes over the design (Chromium's stack on the client, a real web server, CONNECT tunnels) and the padding protocol. The code here is new, except that `crates/kanade-client/src/cronet/ffi.rs` follows the declarations in Chromium's public C headers. NaiveProxy and Chromium are under a [BSD 3-Clause licence](../licenses/naiveproxy-BSD-3-Clause.txt).

**[tsubasa](https://github.com/AFK-in-RL/tsubasa)** by AFK-in-RL showed how much random linear codes at the packet level help on lossy paths. kanade takes over that idea and nothing else: tsubasa protects its own UDP protocol from within, kanade repairs an unmodified QUIC connection from outside. No tsubasa source code was used or read for this. tsubasa is under the [PolyForm Noncommercial License 1.0.0](../licenses/tsubasa-PolyForm-Noncommercial-1.0.0.txt); its text is kept here in acknowledgement, and it does not cover kanade's code.

kanade is under [AGPL-3.0 + No Capture](../LICENSE): the unmodified [GNU Affero General Public License, version 3](../COPYING), granted to everyone but the parties that section 1.2 of `LICENSE` excludes. That exclusion is legally binding and makes the project source-available, not OSI-compatible. The declaration in the same file is a moral demand without legal effect.
