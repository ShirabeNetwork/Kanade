# Kanade Server Deployment with Local Envoy

Production `kanade-server` deployments MUST pair **UDP 443** (`kanade-server`) with a **local Envoy** on the same host serving **TCP 443** (TLS + `Alt-Svc`) and a **loopback-only HTTP/1.1** upstream (`127.0.0.1:8080`) for `fallback.upstream`.

Never point `fallback.upstream` at an external third-party website.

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

# MUST point to a local loopback Envoy HTTP/1.1 listener (never an external host)
[fallback]
upstream = "127.0.0.1:8080"
```

Validate before starting:

```sh
kanade-server --config /etc/kanade/server.toml --check
```

## 2. Minimal Local Envoy Configuration (`/etc/envoy/envoy.yaml`)

This runs stock Envoy on:
- **TCP `0.0.0.0:443`** (HTTPS/H2, same TLS cert, advertises `Alt-Svc: h3=":443"; ma=86400`), and
- **TCP `127.0.0.1:8080`** (loopback plain HTTP/1.1 fallback for `kanade-server`).

Replace the `direct_response` block with a `route: { cluster: ... }` pointing to your own local site backend if you host a real static or dynamic site behind Envoy.

```yaml
static_resources:
  listeners:
    # Public TCP 443 (HTTPS + Alt-Svc advertising HTTP/3 on UDP 443)
    - name: https_tcp_443
      address:
        socket_address:
          address: 0.0.0.0
          port_value: 443
      filter_chains:
        - transport_socket:
            name: envoy.transport_sockets.tls
            typed_config:
              "@type": type.googleapis.com/envoy.extensions.transport_sockets.tls.v3.DownstreamTlsContext
              common_tls_context:
                alpn_protocols: ["h2", "http/1.1"]
                tls_certificates:
                  - certificate_chain:
                      filename: /etc/letsencrypt/live/proxy.example.org/fullchain.pem
                    private_key:
                      filename: /etc/letsencrypt/live/proxy.example.org/privkey.pem
          filters:
            - name: envoy.filters.network.http_connection_manager
              typed_config:
                "@type": type.googleapis.com/envoy.extensions.filters.network.http_connection_manager.v3.HttpConnectionManager
                stat_prefix: ingress_https
                route_config:
                  name: site_route
                  response_headers_to_add:
                    - header:
                        key: alt-svc
                        value: 'h3=":443"; ma=86400'
                  virtual_hosts:
                    - name: site
                      domains: ["proxy.example.org", "proxy.example.org:443"]
                      routes:
                        - match: { prefix: "/" }
                          direct_response:
                            status: 200
                            body:
                              inline_string: "<!doctype html><html><head><meta charset='utf-8'><title>Welcome</title></head><body><h1>OK</h1></body></html>\n"
                http_filters:
                  - name: envoy.filters.http.router
                    typed_config:
                      "@type": type.googleapis.com/envoy.extensions.filters.http.router.v3.Router

    # Loopback HTTP/1.1 fallback for kanade-server (NOT exposed externally)
    - name: fallback_loopback_8080
      address:
        socket_address:
          address: 127.0.0.1
          port_value: 8080
      filter_chains:
        - filters:
            - name: envoy.filters.network.http_connection_manager
              typed_config:
                "@type": type.googleapis.com/envoy.extensions.filters.network.http_connection_manager.v3.HttpConnectionManager
                stat_prefix: fallback_http1
                codec_type: HTTP1
                route_config:
                  name: fallback_route
                  virtual_hosts:
                    - name: fallback_site
                      domains: ["*"]
                      routes:
                        - match: { prefix: "/" }
                          direct_response:
                            status: 200
                            body:
                              inline_string: "<!doctype html><html><head><meta charset='utf-8'><title>Welcome</title></head><body><h1>OK</h1></body></html>\n"
                http_filters:
                  - name: envoy.filters.http.router
                    typed_config:
                      "@type": type.googleapis.com/envoy.extensions.filters.http.router.v3.Router
```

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

After ACME certificate renewal, reload both Envoy and `kanade-server` (`systemctl reload kanade-server` sends `SIGHUP`, keeping existing tunnels alive).
