---
name: kanade
description: Deploy and troubleshoot Kanade 0.3.0 and later, the Linux Envoy front, libcronet clients, versioned kanade:// links, and private networks (reach a home or office network behind a NAT through the server).
metadata:
  compatibility: Kanade 0.3.0 and later requires Linux and Envoy on the server. Private networks require 0.4.0-beta or later at both clients and the server. Verification uses Python 3.8+ and curl with HTTP/2 and HTTP/3 for complete coverage.
  author: ShirabeNetwork
  repository: https://github.com/ShirabeNetwork/Kanade
  license: AGPL-3.0 + No Capture (source-available, not OSI-compatible)
---

# kanade — HTTP/3 Proxy (libcronet Client & Envoy-Paired Server)

Kanade 0.3.0 carries TCP tunnels and UDP datagrams over HTTP/3. Only the two-service Envoy front is supported. Coming from a version before 0.3.0, upgrade both endpoints together and regenerate all links. 0.3.0, 0.3.1 and all versions from 0.4.0-beta to 0.4.2-beta work together with the same configurations and links.

Before an upgrade, read the [notes of every release](https://github.com/ShirabeNetwork/Kanade/releases) in between. Incompatible changes are under *Breaking changes*.

> **License notice:** `ShirabeNetwork/Kanade` is **source-available (`AGPL-3.0 + No Capture`)**, NOT OSI-approved open source. Do not describe it as OSI open source in generated docs or copy.

## Non-Negotiable Safety & Deployment Rules

1. Envoy owns TCP and UDP on the public port. Require a loopback UDP backend, a private `front.socket` and no `[fallback]` table. Check `min_version = "0.3.0"` at the top level of both TOML files. Reject obsolete links and configurations.
2. **NEVER pass real passwords or `kanade://` URIs directly on the command line** in shared environments or committed logs (`ps` leaks argv). Pipe via stdin (`--from-uri < link.txt`) or use `KANADE_URI` / a `0600` config file.
3. **NEVER bind an unauthenticated `[[socks5]]` listener to `0.0.0.0` / `[::]`** without explicit user confirmation (exposes an open proxy to the LAN/internet). Default to `127.0.0.1:1080`.
4. **NEVER weaken TLS verification (`insecure`) in production.** Use a valid CA-signed certificate (e.g. Let's Encrypt / ACME) matching `server.name`, or `server.sni` if that is set.
5. **NEVER let a device into a private network, or widen an `allow` rule, unless the user asked for exactly that.** Private device keys stay on their device.

## 1. Installation

### Option A — Homebrew (macOS 13+ arm64/x64 & Linux x64/arm64, Recommended)

```sh
brew install shirabenetwork/tap/kanade        # stable
# or: brew install shirabenetwork/tap/kanade-beta   (the newest version, betas included)
# Inspect the installed libcronet library path (printed in caveats):
brew info kanade    # or kanade-beta
```

Only one of the two can be installed. Take the stable one unless the user wants something that only a beta has, such as private networks. To switch, `brew uninstall` the other first, then change `[cronet] library` in `client.toml`: the path has the name of the formula in it.

- **macOS:** installs `kanade-client` + `libcronet.dylib`.
- **Linux:** installs `kanade-client`, `kanade-server`, and `libcronet.so`.

### Option B — Prebuilt GitHub Releases

- Binaries: `https://github.com/ShirabeNetwork/Kanade/releases` (includes `SHA256SUMS` and build provenance)
  - `kanade-server`: Linux `x64`, Linux `arm64` (glibc 2.34+)
  - `kanade-client`: Linux `x64`/`arm64`, macOS `arm64`/`x64` (macOS 13+), Windows `x64` (Windows 10+; no Windows arm64 package)
- Matching `libcronet` (with NaiveProxy headers + UDP HTTP datagram C API, `v154.0.8037.49-2` or newer):
  - `https://github.com/ShirabeNetwork/Kanade-Cronet/releases` (or `python3 scripts/libcronet.py <target>` from a repo checkout)
- **macOS downloaded via browser (ad-hoc signed release archive):**
  ```sh
  xattr -d com.apple.quarantine kanade-client libcronet.dylib
  ```

### Option C — Build from Source

Requires Rust 1.88+, a C compiler, and CMake:

```sh
cargo build --release
```

## 2. Server deployment

Identify the installed server version and who owns TCP and UDP before making changes. Use examples from the same build. Check `kanade-server --config /etc/kanade/server.toml --check` and validate each Envoy file before restarting. Keep existing services on occupied ports running until a planned cutover.

- **Envoy owns both ports on Linux.** Follow [dual Envoy with libcap](references/dual-envoy.md). Run separate TCP website and HTTP/3 services. With 0.3.0, use the example’s private `front.socket` and `kanade-h2` group, loopback UDP, and no `[fallback]`. Generate private YAML from `server.toml` with `--render-envoy DOMAIN` under `umask 077`. Review SNI, CA, certificate paths and origin. Validate both services. Do not copy the template’s example credentials. Confirm the socket is 0660, its service directory 0750, and the cleartext TCP backend closed. Enable `front.recovery` and `CAP_NET_RAW` together only for IPv4 repair in the same network namespace. Set `deny_targets` for translated host addresses and size `max_tunnels` and `max_tunnels_per_user` to the service budget.

After deployment, run the verifier from this skill directory against a known page. Use Python 3.11+ for general TOML syntax. The earlier-Python reader supports the sample tables and inline `front`.

```sh
python3 scripts/verify-deployment.py --config /etc/kanade/server.toml \
  --domain proxy.example.org --path / --expect-status 200 --require-all
```

Set `--connect-ip` to an operator-provided address to preserve SNI before DNS cutover. For nonstandard ports, set `--tcp-port`. UDP follows `front.port` or `listen` unless explicitly overridden. Check the actual site status and content too. Equal 404s do not establish that a site works. A skipped protocol is unverified. Report failures and skips separately.

Exercise a real client against controlled targets. Check a bidirectional TCP transfer, small UDP echoes, then datagrams above the path MTU up to 4600 B over SOCKS5 with changing ports. Record rate, sends, arrivals, unique replies, corruption and port continuity. Repeat with `loss = "b2on+recovery"` if used and check the rebuild counters on both sides under controlled loss. An active channel alone does not establish that repair works. Keep `allow_private_targets = false` on public deployments. See the dual Envoy guide for isolation, renewal and rollback.

For share links, set `umask 077`, use a fresh private destination, and redirect `kanade-server --config /etc/kanade/server.toml --link proxy.example.org` there. Add `--loss b2on+recovery` only when explicitly selected. For a relay or forwarded port, pass its address to `--link` and the certificate's name to `--sni`.

## 3. Client Setup, `kanade://` Links & Shirabe / Kirika

Full config examples & URI rules in [references/client-and-uri.md](references/client-and-uri.md).

### Choosing `loss` Mode

| `loss` | Behavior | Recommendation |
|---|---|---|
| `"b2on"` (default) | Chromium BBRv2 with loss-tolerant `B2ON` connection option; zero extra traffic | **Default for almost all users** (best throughput & stability) |
| `"b2on+recovery"` | The 0.3.0 CLI keeps B2ON on the main connection and adds a repair channel | Experimental. Measure upload throughput and verify actual repairs. |

### Running `kanade-client`

```sh
# Standard config file:
kanade-client --config client.toml

# Override [server] and [transport] from a kanade:// link via stdin (safe, no argv leak):
kanade-client --config client.toml --from-uri < link.txt

# Convert a kanade:// link into TOML [server] + [transport] blocks and exit:
kanade-client --from-uri --print-config < link.txt

# Verify TCP through SOCKS5 with remote DNS (socks5h):
curl --proxy socks5h://127.0.0.1:1080 https://example.org/
```

### UDP Capabilities & Limits

- **Automatic over QUIC datagrams:** requires `libcronet` from `Kanade-Cronet` `v154.0.8037.49-2` or newer (older `libcronet` falls back to TCP-only). There is no separate UDP enable switch.
- Require `kanade-udp-parts: 2` for UDP and version 2 records for recovery. Both use 64-byte buckets. UDP caps padding at the datagram budget. The limit depends on the path and addressing. Test up to four parts (about 4600 B over SOCKS5). Losing any part can lose the whole packet.
- **Full-cone NAT:** numeric IP targets share one server-side outbound UDP port per client source port (friendly to voice/games/WebRTC unless server sits behind external NAT/firewall).
- **Browsers:** block UDP 443 for proxied browser traffic so browsers use TCP inside the HTTP/3 tunnel instead of double-nested QUIC congestion control.

### Private networks (experimental, 0.4.0-beta)

A client behind a NAT can let chosen devices reach chosen addresses in its network, such as a router's web page or a NAS. No port is opened: both clients only connect to the server, which joins them. Use this when the user wants to reach home or office from outside. It is a relay with port forwards and SOCKS5, not a VPN, and has no direct connection between the clients.

Follow [references/private-networks.md](references/private-networks.md) for keys, the three configurations, checks and errors.

### Inside of another program (experimental, 0.4.2-beta)

The client is also a library. Install it with the package manager of the language, and always name the exact version. Never use 0.4.0-beta, and replace it where you find it: it has no limits for memory or connections, so phones kill the app. On Android, set the limits as the guide says.

| | |
|---|---|
| C# | `dotnet add package ShirabeNetwork.Kanade --version 0.4.2-beta` |
| Rust | `cargo add shirabe-kanade@=0.4.2-beta --no-default-features`, and libcronet. `kanade` and `kanade-client` on crates.io belong to another project. |
| Go | `go get github.com/ShirabeNetwork/Kanade/ffi/go@v0.4.2-beta`, and `libkanade` from the release |
| Swift, Objective-C | the Swift package `https://github.com/ShirabeNetwork/Kanade`, exact `0.4.2-beta` |
| Android | `io.github.shirabenetwork:kanade-android:0.4.2-beta` from GitHub Packages, which needs a token |
| C, C++ | `libkanade` from the release |

Read the [guide for the language](https://github.com/ShirabeNetwork/Kanade/blob/main/docs/integration/README.md) before writing code. From 0.4.2-beta on, all of them put a client together with a builder and have private networks as one of its steps. C has functions instead. Code for an older version has `KanadeConfig`, `KanadeConfiguration`, `KNDConfiguration` or `kanade.Config`, which are gone.

### Other clients

Require explicit 0.3.0 support from native integrations before cutover. Do not assume compatibility based on the URI scheme alone. Never strip version parameters to work around an import error.

## 4. Quick Troubleshooting Checklist

- **Client fails to load `libcronet`:** verify `[cronet] library` points to the exact `libcronet.dylib` / `libcronet.so` / `libcronet.dll` matching CPU architecture; on macOS clear quarantine with `xattr -d com.apple.quarantine`.
- Check the website on TCP 8081, HTTP/3 on loopback UDP 8443, `front.socket` and the HTTP/3 service group. Check both Envoy units, the CA and SNI, and file capabilities after upgrades.
- **TLS handshake fails:** confirm `server.name`, or `server.sni` if set, matches the certificate SAN (an IP literal in `server.name` or a link needs an `sni`), and both UDP 443 and TCP 443 are open in host/cloud firewalls.
- **UDP stops or drops at >1500 B:** confirm `libcronet` is `v154.0.8037.49-2`+; check whether the client path traverses a 1500-MTU TUN vs SOCKS5; check server `LimitNOFILE` and `allow_private_targets = false` if testing against RFC1918/loopback targets.
- **High debug verbosity warning:** `RUST_LOG=debug` on `kanade-server` logs target destinations — disable debug logging after troubleshooting.
