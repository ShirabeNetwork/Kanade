---
name: kanade
description: Deploy and troubleshoot Kanade HTTP/3 CONNECT, kanade-client, kanade-server, libcronet, kanade:// links and Shirabe/Kirika nodes. Use for two Linux Envoy services sharing TCP and UDP 443, libcap and systemd, side-by-side Envoy fallback, TLS and website checks, or TCP and UDP relay tests.
metadata:
  compatibility: Front mode requires Linux and a front-capable kanade-server build. Verification uses Python 3.8+ and curl with HTTP/2 and HTTP/3 for complete coverage. Clients need libcronet.
  author: ShirabeNetwork
  repository: https://github.com/ShirabeNetwork/Kanade
  license: AGPL-3.0 + No Capture (source-available, not OSI-compatible)
---

# kanade — HTTP/3 Proxy (libcronet Client & Envoy-Paired Server)

`kanade` carries TCP streams and QUIC-datagram UDP flows over HTTP/3 CONNECT using Chromium's real network stack (`libcronet`) on the client and a Rust `kanade-server` backend. Envoy can own both public sockets or serve the TCP website next to Kanade.

> **License notice:** `ShirabeNetwork/Kanade` is **source-available (`AGPL-3.0 + No Capture`)**, NOT OSI-approved open source. Do not describe it as OSI open source in generated docs or copy.

## Non-Negotiable Safety & Deployment Rules

1. Choose a single owner for each public socket. In front mode, bind Kanade to loopback and omit `[fallback]`. In side-by-side mode, use a loopback `fallback.upstream`. A separate Envoy requires a private mesh/VPC, a permitted private IP literal and `fallback.allow_private = true`. Never use a public IP, hostname or external site for this plaintext hop.
2. **NEVER pass real passwords or `kanade://` URIs directly on the command line** in shared environments or committed logs (`ps` leaks argv). Pipe via stdin (`--from-uri < link.txt`) or use `KANADE_URI` / a `0600` config file.
3. **NEVER bind an unauthenticated `[[socks5]]` listener to `0.0.0.0` / `[::]`** without explicit user confirmation (exposes an open proxy to the LAN/internet). Default to `127.0.0.1:1080`.
4. **NEVER weaken TLS verification (`insecure`) in production.** Use a valid CA-signed certificate (e.g. Let's Encrypt / ACME) matching `server.name`.

## 1. Installation

### Option A — Homebrew (macOS 13+ arm64/x64 & Linux x64/arm64, Recommended)

```sh
brew install shirabenetwork/tap/kanade
# Inspect the installed libcronet library path (printed in caveats):
brew info kanade
```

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
- **Kanade owns UDP.** Follow [side-by-side Envoy](references/envoy-deployment.md). Use `envoy.yaml` for TCP 443 and the loopback HTTP/1.1 endpoint on 8080, remove `front`, and set `fallback.upstream` to that endpoint. Only this layout needs the fallback endpoint.

After deployment, run the verifier from this skill directory against a known page. Use Python 3.11+ for general TOML syntax. The earlier-Python reader supports the sample tables and inline `front`.

```sh
python3 scripts/verify-deployment.py --config /etc/kanade/server.toml \
  --domain proxy.example.org --path / --expect-status 200 --require-all
```

Set `--connect-ip` to an operator-provided address to preserve SNI before DNS cutover. For nonstandard ports, set `--tcp-port`. UDP follows `front.port` or `listen` unless explicitly overridden. Check the actual site status and content too. Equal 404s do not establish that a site works. A skipped protocol is unverified. Report failures and skips separately.

Exercise a real client against controlled targets. Check a bidirectional TCP transfer, small UDP echoes, then datagrams above the path MTU up to 4600 B over SOCKS5 with changing ports. Record rate, sends, arrivals, unique replies, corruption and port continuity. Repeat with `loss = "recovery"` if used and check the rebuild counters on both sides under controlled loss. An active channel alone does not establish that repair works. Keep `allow_private_targets = false` on public deployments. See the dual Envoy guide for isolation, renewal and rollback.

For share links, set `umask 077`, use a fresh private destination, and redirect `kanade-server --config /etc/kanade/server.toml --link proxy.example.org` there. Add `--loss recovery` only when explicitly selected.

## 3. Client Setup, `kanade://` Links & Shirabe / Kirika

Full config examples & URI rules in [references/client-and-uri.md](references/client-and-uri.md).

### Choosing `loss` Mode

| `loss` | Behavior | Recommendation |
|---|---|---|
| `"b2on"` (default) | Chromium BBRv2 with loss-tolerant `B2ON` connection option; zero extra traffic | **Default for almost all users** (best throughput & stability) |
| `"recovery"` | The 0.3.0 CLI keeps B2ON on the main connection and adds a repair channel | Experimental. Measure upload throughput and verify actual repairs. |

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
- **Payload size:** up to ~1210 B (IPv4) / ~1190 B (IPv6) fits in one datagram; with Envoy in front, budget 1160 B on the return path. Larger payloads use up to four parts (about 4600 B over SOCKS5). Losing any part can lose the whole datagram. TUN MTU can impose a smaller limit.
- **Full-cone NAT:** numeric IP targets share one server-side outbound UDP port per client source port (friendly to voice/games/WebRTC unless server sits behind external NAT/firewall).
- **Browsers:** block UDP 443 for proxied browser traffic so browsers use TCP inside the HTTP/3 tunnel instead of double-nested QUIC congestion control.

### Native Compatibility with Shirabe & Kirika Core

Shirabe (desktop app) and Kirika Core include a wire-compatible native Kanade client:

- Import the exact same `kanade://user:pass@proxy.example.org?loss=b2on#Name` share link in Shirabe (`Nodes › Add Node` / share-link import) or `rgst`, OR declare a `[Proxy.<name>]` entry with `type = "kanade"` in `kirika.toml` (see [references/client-and-uri.md](references/client-and-uri.md)).
- UDP relay enables automatically whenever the bundled `libcronet` exposes HTTP datagram support (no manual UDP toggle).

## 4. Quick Troubleshooting Checklist

- **Client fails to load `libcronet`:** verify `[cronet] library` points to the exact `libcronet.dylib` / `libcronet.so` / `libcronet.dll` matching CPU architecture; on macOS clear quarantine with `xattr -d com.apple.quarantine`.
- **Front mode.** Check the website on TCP 8081 and loopback HTTP/3 on UDP 8443. For HTTP/2 check `front.socket` and the HTTP/3 service’s group access. Only older configurations without `front.socket` need TCP 8443. Check both Envoy units, the CA and SNI, and file capabilities after upgrades.
- **Side-by-side mode, visitors get `503` or startup fails:** confirm local Envoy is listening on loopback HTTP/1.1 (`127.0.0.1:8080`) and `fallback.upstream` is a loopback `ip:port` (never a name, not even `localhost`, and never a public address).
- **TLS handshake fails:** confirm `server.name` matches the certificate SAN (never an IP literal with `--from-uri` or `loss=recovery`), and both UDP 443 and TCP 443 are open in host/cloud firewalls.
- **UDP stops or drops at >1500 B:** confirm `libcronet` is `v154.0.8037.49-2`+; check whether the client path traverses a 1500-MTU TUN vs SOCKS5; check server `LimitNOFILE` and `allow_private_targets = false` if testing against RFC1918/loopback targets.
- **High debug verbosity warning:** `RUST_LOG=debug` on `kanade-server` logs target destinations — disable debug logging after troubleshooting.
