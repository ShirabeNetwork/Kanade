---
name: kanade
description: Install, deploy, configure, and troubleshoot kanade — an HTTP/3 CONNECT proxy backed by Chromium's libcronet on the client and a pure-Rust Envoy-aligned HTTP/3 server with local Envoy fallback. Use when setting up kanade-server with a local Envoy website, installing kanade-client via Homebrew or prebuilt releases, generating or importing kanade:// share links, configuring TCP/UDP forwarding or Shirabe/Kirika native Kanade nodes, or debugging TLS, UDP, and fallback issues.
compatibility: Requires kanade-client / kanade-server (Homebrew or GitHub Releases) and libcronet for the client; server production deployments pair kanade-server (UDP 443) with a local Envoy instance (TCP 443 + loopback HTTP/1.1).
metadata:
  author: ShirabeNetwork
  repository: https://github.com/ShirabeNetwork/Kanade
  license: AGPL-3.0 + No Capture (source-available, not OSI-compatible)
---

# kanade — HTTP/3 Proxy (libcronet Client & Envoy-Paired Server)

`kanade` carries TCP streams and QUIC-datagram UDP flows over HTTP/3 CONNECT using Chromium's real network stack (`libcronet`) on the client and a single pure-Rust `kanade-server` binary on the server.

> **License notice:** `ShirabeNetwork/Kanade` is **source-available (`AGPL-3.0 + No Capture`)**, NOT OSI-approved open source. Do not describe it as OSI open source in generated docs or copy.

## Non-Negotiable Safety & Deployment Rules

1. **NEVER point `fallback.upstream` at an external / third-party website or public IP.**
   - `kanade-server` (`v0.2.0` design) aligns its QUIC/HTTP/3 profile with **Envoy** and forwards plain HTTP/1.1 fallback traffic over TCP.
   - An external non-Envoy site causes HTTP/3 vs HTTP fingerprint contradictions, plaintext WAN exposure / unexpected resets, and SSRF risk.
   - By default, bind `fallback.upstream` strictly to **loopback** (`127.0.0.1:<port>` or `[::1]:<port>`).
   - If your fallback Envoy runs on **another machine or cluster**, the machines **MUST be connected over a private mesh / VPC network** (WireGuard, Tailscale, VPC/K8s private network) and you must explicitly set `fallback.allow_private = true` (allows RFC1918 `10/8`, `172.16/12`, `192.168/16`, ULA `fc00::/7`, and CGNAT `100.64/10` only — public IPs and hostnames remain permanently forbidden). Never probe third-party public servers to guess whether they run Envoy.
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

## 2. Server Deployment (UDP 443 + Mandatory Local Envoy on TCP 443)

Production topology on a single server:

```text
Internet TCP :443 ──► Local Envoy (TLS + Alt-Svc: h3=":443"; ma=86400 + real site)
Internet UDP :443 ──► kanade-server (HTTP/3, Envoy-aligned profile)
                        ├── Authenticated CONNECT / UDP ──► Internet targets
                        └── Unauthenticated / normal H3 ──► 127.0.0.1:8080 (Local Envoy HTTP/1.1)
```

Key steps (full templates in [references/envoy-deployment.md](references/envoy-deployment.md)):

1. Obtain a real TLS certificate (`fullchain.pem` + `privkey.pem`) for your domain (e.g. `proxy.example.org`).
2. Configure **local Envoy** to:
   - Listen on **TCP `:443`** with the same TLS cert, serving your website and sending `Alt-Svc: h3=":443"; ma=86400`.
   - Listen on **loopback plain HTTP/1.1** (`127.0.0.1:8080`, NOT exposed publicly) serving the exact same site content.
   - Have **no QUIC / UDP 443 listener**: UDP 443 belongs to `kanade-server`.
   - Start from [`examples/envoy.yaml`](https://github.com/ShirabeNetwork/Kanade/blob/main/examples/envoy.yaml), also in the server archive as `envoy.yaml`. CI compares exactly this file with a real Envoy that speaks HTTP/3; do not write one from memory.
3. Configure `server.toml` (`chmod 600`) with:
   - `listen = "[::]:443"` (covers IPv4 + IPv6 UDP)
   - `congestion = "bbr"` (`"bbr"` or `"cubic"`)
   - `allow_private_targets = false` (blocks loopback, RFC1918, reserved, and the server's own addresses)
   - `[tls]` pointing to `fullchain.pem` and `privkey.pem`
   - `[[users]]` with strong random passwords (names must not contain `:`)
   - `[fallback] upstream = "127.0.0.1:8080"` (**loopback by default; for a separate Envoy cluster over a private mesh/VPC, set `allow_private = true` — public IPs and external sites are always forbidden**)
4. Validate config & cert before starting:
   ```sh
   kanade-server --config /etc/kanade/server.toml --check
   ```
5. Run under systemd with non-root user + `CAP_NET_BIND_SERVICE`, raised `LimitNOFILE=65536`, and Linux UDP buffer sysctls (`net.core.rmem_max` / `wmem_max >= 8388608`).
6. **Mandatory post-deployment verification (Envoy reachability, SSL/TLS validity, cert parity, `Alt-Svc`, and optional HTTP/3):**
   Run the bundled verification script after starting Envoy and `kanade-server`, and resolve every `FAIL` before finishing:
   ```sh
   python3 scripts/verify-deployment.py \
     --config /etc/kanade/server.toml \
     --domain proxy.example.org
   ```
   (Supports `--json`, `--connect-ip <IP>`, `--tcp-port 443`, `--udp-port 443`, and `--kanade-bin /path/to/kanade-server`; stdlib-only Python 3.8+, never prints passwords or private keys.)
7. Reload renewed TLS certificates without dropping active tunnels:
   ```sh
   kill -HUP "$(pidof kanade-server)"
   ```
8. Print `kanade://` share links for users (pipe directly to a `0600` file, not shared logs):
   ```sh
   kanade-server --config /etc/kanade/server.toml --link proxy.example.org > link.txt
   # Experimental recovery mode link:
   kanade-server --config /etc/kanade/server.toml --link proxy.example.org --loss recovery > link.txt
   ```

## 3. Client Setup, `kanade://` Links & Shirabe / Kirika

Full config examples & URI rules in [references/client-and-uri.md](references/client-and-uri.md).

### Choosing `loss` Mode

| `loss` | Behavior | Recommendation |
|---|---|---|
| `"b2on"` (default) | Chromium BBRv2 with loss-tolerant `B2ON` connection option; zero extra traffic | **Default for almost all users** (best throughput & stability) |
| `"recovery"` | Second HTTP/3 channel rebuilds lost packets with random linear codes | **Experimental** — useful for lossy voice/gaming; slows bulk uploads |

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
- **Payload size:** up to ~1210 B (IPv4) / ~1190 B (IPv6) fits in one datagram; larger datagrams fragment up to 4 parts (~4600 B reliable ceiling over SOCKS5; TUN-based apps are additionally bounded by the TUN MTU). Payloads exceeding 4 parts are dropped.
- **Full-cone NAT:** numeric IP targets share one server-side outbound UDP port per client source port (friendly to voice/games/WebRTC unless server sits behind external NAT/firewall).
- **Browsers:** block UDP 443 for proxied browser traffic so browsers use TCP inside the HTTP/3 tunnel instead of double-nested QUIC congestion control.

### Native Compatibility with Shirabe & Kirika Core

Shirabe (desktop app) and Kirika Core include a wire-compatible native Kanade client:

- Import the exact same `kanade://user:pass@proxy.example.org?loss=b2on#Name` share link in Shirabe (`Nodes › Add Node` / share-link import) or `rgst`, OR declare a `[Proxy.<name>]` entry with `type = "kanade"` in `kirika.toml` (see [references/client-and-uri.md](references/client-and-uri.md)).
- UDP relay enables automatically whenever the bundled `libcronet` exposes HTTP datagram support (no manual UDP toggle).

## 4. Quick Troubleshooting Checklist

- **Client fails to load `libcronet`:** verify `[cronet] library` points to the exact `libcronet.dylib` / `libcronet.so` / `libcronet.dll` matching CPU architecture; on macOS clear quarantine with `xattr -d com.apple.quarantine`.
- **Visitors get `503`, or the server refuses to start:** confirm local Envoy is listening on loopback HTTP/1.1 (`127.0.0.1:8080`) and `fallback.upstream` is a loopback `ip:port` (never a name, not even `localhost`, and never a public address).
- **TLS handshake fails:** confirm `server.name` matches the certificate SAN (never an IP literal with `--from-uri` or `loss=recovery`), and both UDP 443 and TCP 443 are open in host/cloud firewalls.
- **UDP stops or drops at >1500 B:** confirm `libcronet` is `v154.0.8037.49-2`+; check whether the client path traverses a 1500-MTU TUN vs SOCKS5; check server `LimitNOFILE` and `allow_private_targets = false` if testing against RFC1918/loopback targets.
- **High debug verbosity warning:** `RUST_LOG=debug` on `kanade-server` logs target destinations — disable debug logging after troubleshooting.
