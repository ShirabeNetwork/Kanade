# Side-by-side deployment with local Envoy

Use this layout when `kanade-server` owns **UDP 443**. Envoy serves **TCP 443** (TLS + `Alt-Svc`) and a plain HTTP/1.1 upstream for `fallback.upstream`. If Envoy should own both public sockets, follow the [dual Envoy guide](dual-envoy.md) instead.

- **Default (single host):** `fallback.upstream` is restricted to **loopback** (`127.0.0.1:<port>` or `[::1]:<port>`).
- **Separate Envoy cluster:** If the fallback Envoy runs on another machine or cluster, the machines **MUST be connected over a private mesh / VPC network** (e.g. WireGuard, Tailscale, or internal VPC/K8s network) and you must explicitly set `fallback.allow_private = true`.
- **Never** point `fallback.upstream` at a public IP or external third-party website (permanently forbidden; plain HTTP/1.1 must never traverse the public internet).

## 1. `/etc/kanade/server.toml` (`chmod 600`)

```toml
# UDP address for HTTP/3 (covers both IPv4 and IPv6 on dual-stack Linux)
listen = "[::]:443"

# Server-side congestion control: "bbr" (recommended) or "cubic"
congestion = "bbr"

# Keep false in production to block SSRF to loopback, RFC1918, and host IPs
allow_private_targets = false

[tls]
certificate = "/etc/letsencrypt/live/proxy.example.org/fullchain.pem"
key = "/etc/letsencrypt/live/proxy.example.org/privkey.pem"

[[users]]
name = "alice"
password = "REPLACE_WITH_LONG_RANDOM_SECRET"

# Default allows loopback only (127.0.0.1 / [::1]).
# If fallback Envoy runs on another machine, the machines MUST be mesh/VPC-connected
# (WireGuard / Tailscale / private VPC) and you must set allow_private = true.
# Public IPs and external hostnames are always forbidden.
[fallback]
upstream = "127.0.0.1:8080"
# allow_private = false
```

Validate before starting:

```sh
kanade-server --config /etc/kanade/server.toml --check
```

## 2. Envoy Configuration (`/etc/envoy/envoy.yaml`)

Use [`examples/envoy.yaml`](https://github.com/ShirabeNetwork/Kanade/blob/main/examples/envoy.yaml). The server archive has it as `envoy.yaml`, or:

```sh
curl -fsSLo envoy.yaml https://raw.githubusercontent.com/ShirabeNetwork/Kanade/main/examples/envoy.yaml
```

It has:

- **TCP `[::]:443`** (IPv4 too): HTTPS with HTTP/1.1 and HTTP/2, `Alt-Svc: h3=":443"; ma=86400`.
- **TCP `127.0.0.1:8080`**: plain HTTP/1.1 for `fallback.upstream`.
- **Cluster `website`** at `127.0.0.1:8081`: the site itself, plain HTTP/1.1.

Change the paths of the certificate and key to those in `server.toml`, and the port of the cluster to the site's. For a page without a site of its own, replace `route: { cluster: website, timeout: 0s }` with a `direct_response` and remove the cluster.

Keep the rest. CI compares `kanade-server` behind exactly this file with a real Envoy that speaks HTTP/3, and these settings are there because the answers differed without them:

- the loopback listener's `allow_custom_methods`, `max_headers_count` and `max_request_headers_kb`;
- `alt-svc` on TCP 443 only, not on the loopback listener;
- `server_header_transformation: PASS_THROUGH` and `suppress_envoy_headers: true` on both. A `Server` header is therefore the site's own, or none.

Do **not** add a QUIC listener: UDP 443 belongs to `kanade-server`.

Verify Envoy serves identically on TCP 443 and loopback 8080:

```sh
curl -sS -I http://127.0.0.1:8080/
curl -sS -I https://proxy.example.org/
```

## 3. Linux Kernel UDP Buffers & Firewall

`kanade-server` requests 4 MiB send/receive socket buffers. Raise kernel maximums:

```sh
cat <<'EOF' | sudo tee /etc/sysctl.d/99-kanade.conf
net.core.rmem_max = 8388608
net.core.wmem_max = 8388608
EOF
sudo sysctl --system
```

Open **TCP 443** and **UDP 443** publicly; ensure **127.0.0.1:8080** is never exposed on public interfaces.

## 4. systemd Service (`/etc/systemd/system/kanade-server.service`)

```ini
[Unit]
Description=kanade HTTP/3 server
After=network-online.target envoy.service
Wants=network-online.target

[Service]
Type=simple
User=kanade
Group=kanade
ExecStart=/usr/local/bin/kanade-server --config /etc/kanade/server.toml
ExecReload=/bin/kill -HUP $MAINPID
Restart=on-failure
RestartSec=3
AmbientCapabilities=CAP_NET_BIND_SERVICE
CapabilityBoundingSet=CAP_NET_BIND_SERVICE
NoNewPrivileges=true
LimitNOFILE=65536

[Install]
WantedBy=multi-user.target
```

After ACME certificate renewal, restart Envoy, which reads the files only once, and reload `kanade-server` (`systemctl reload kanade-server` sends `SIGHUP`, keeping existing tunnels alive).

Without systemd, let the program bind port 443 as an ordinary user, again after every update (`setcap` is in `libcap2-bin` on Debian and Ubuntu, `libcap` elsewhere):

```sh
sudo setcap cap_net_bind_service=+ep /usr/local/bin/kanade-server
```

## 5. Mandatory Post-Deployment Verification

Run the bundled verifier after starting Envoy and `kanade-server` to verify fallback address policy, Envoy HTTP/1.1 reachability, public TCP 443 SSL/TLS chain & hostname validity, certificate parity with `server.toml`, `Alt-Svc: h3=":443"`, response consistency, and (when `curl` supports HTTP/3) UDP HTTP/3 reachability:

```sh
python3 scripts/verify-deployment.py \
  --config /etc/kanade/server.toml \
  --domain proxy.example.org
```
