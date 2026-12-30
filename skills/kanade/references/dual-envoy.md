# Two Envoy services on TCP and UDP 443

Use the 0.3.0 Linux server, verifier, clients and both YAML files from the same revision. The examples were tested with stock Envoy 1.40.2. Only the Envoy front layout is supported.

| Public socket | Process and configuration | Upstream |
| --- | --- | --- |
| TCP 443 | Envoy, `envoy-front-tcp.yaml` | HTTP/1.1 and HTTP/2 website via `127.0.0.1:8081` |
| UDP 443 | Envoy, `envoy-front.yaml` | HTTP/3 website via the same origin. Kanade takes TCP tunnels and recovery requests over HTTP/2 on `/run/kanade/backend.sock`, and UDP flows over HTTP/3 on `127.0.0.1:8443`. |

Linux gives TCP and UDP separate sockets. Each service binds its own socket directly. The HTTP/3 service enables the process-wide upstream half-close setting for tunnels. Keeping the TCP website in its own process isolates restarts and keeps the default behavior there. It does not fix a fault inside Envoy. Use [`--disable-hot-restart`](https://www.envoyproxy.io/docs/envoy/latest/operations/cli) for both services.

## 1. Prepare the host

Check existing listeners with `sudo ss -lntup`. Reserve 443 on both transports, UDP 8443 on loopback, and a working HTTP/1.1 website on loopback TCP 8081. Allow only the public listeners through the firewall. The examples listen on IPv4. Check DNS and firewall rules before publishing an IPv6 address.

If 443 is busy, test directly on an unused port such as 25443. Change the **listener** port in each YAML, the TCP response's `Alt-Svc` to `h3=":25443"; ma=86400`, TOML `front.port`, the client's server port, and the verification command's `--tcp-port`. Keep the private socket path and loopback UDP port unchanged. A directly bound high port avoids introducing a port forward into a measurement.

Use three non-login service accounts with matching primary groups, `kanade`, `envoy-tcp` and `envoy-h3`. Give the latter two membership in an `envoy-front` group for the Envoy executable. Give all three a separate `kanade-tls` group for certificate access. A Debian example for a fresh host follows. Reuse existing accounts only after checking their access.

```sh
sudo groupadd --system envoy-front
sudo groupadd --system kanade-tls
sudo groupadd --system kanade-h2
for user in kanade envoy-tcp envoy-h3; do
  sudo useradd --system --user-group --no-create-home --shell /usr/sbin/nologin "$user"
  sudo usermod -aG kanade-tls "$user"
done
for user in envoy-tcp envoy-h3; do sudo usermod -aG envoy-front "$user"; done
sudo usermod -aG kanade-h2 envoy-h3
sudo install -d -o root -g root -m 0755 /opt/kanade/bin /etc/kanade
sudo install -d -o root -g kanade-tls -m 0750 /etc/kanade/tls
sudo install -o root -g envoy-front -m 0750 ./envoy /opt/kanade/bin/envoy
sudo install -o root -g kanade -m 0750 ./kanade-server /opt/kanade/bin/kanade-server
```

Install trusted binaries only. Keep the executable directories root-owned and unwritable by the services. Install the certificate chain and key as `/etc/kanade/tls/fullchain.pem` and `privkey.pem`, root-owned with group `kanade-tls` and mode 0640.

## 2. Grant the bind privilege with libcap

On a host where 443 is privileged, give only the dedicated Envoy executable [CAP_NET_BIND_SERVICE](https://www.man7.org/linux/man-pages/man7/capabilities.7.html). The same executable starts both services.

```sh
sudo apt-get install libcap2-bin
sudo setcap cap_net_bind_service=ep /opt/kanade/bin/envoy
sudo getcap /opt/kanade/bin/envoy
```

Check `sysctl net.ipv4.ip_unprivileged_port_start` in the relevant network namespace. Port numbers at or above that value need no bind capability. Kanade binds only the high loopback port in this layout.

**Optional recovery.** Start with `loss = "b2on"` and no backend capability. For IPv4 `loss = "b2on+recovery"`, the backend needs raw socket access in the HTTP/3 Envoy's network namespace. It can observe packets there, so grant this only to a trusted, restricted backend on a suitable host.

```sh
sudo setcap cap_net_raw=ep /opt/kanade/bin/kanade-server
sudo getcap /opt/kanade/bin/kanade-server
```

Keep `prefer_gro: false`. Check `ethtool -k <interface>` and the backend log for batched UDP packets. Transmit segmentation offload can prevent recovery from observing individual packets. Test disabling `tx-udp-segmentation` only on a dedicated interface after considering other users of that interface. A live recovery channel alone does not prove that packets were rebuilt. Missing raw access or an IPv6 path leaves the tunnel working without this repair.

[File capabilities](https://manpages.debian.org/unstable/libcap2-bin/setcap.8.en.html) can disappear on binary replacement. Reapply and check them after each upgrade. A `nosuid` mount, a restrictive bounding set or `NoNewPrivileges=yes` can prevent gaining a file capability at exec time. Alternatively, remove file capabilities and grant the same capability through [systemd](https://www.freedesktop.org/software/systemd/man/latest/systemd.exec.html) using `AmbientCapabilities=` and `CapabilityBoundingSet=` in the corresponding service. Avoid combining both mechanisms.

## 3. Configure the services

Make a private working copy of the examples. Install each finished config as 0600, readable by its service account. Keep backups private. Use a unique random password and a username without a colon. An example `/etc/kanade/server.toml` follows. Keep all top-level settings above the first table and remove the entire `[fallback]` table.

```toml
min_version = "0.3.0"
listen = "127.0.0.1:8443"
front = { port = 443, socket = "/run/kanade/backend.sock", recovery = false }
max_tunnels = 8192
max_tunnels_per_user = 2048
deny_targets = []
allow_private_targets = false

[tls]
certificate = "/etc/kanade/tls/fullchain.pem"
key = "/etc/kanade/tls/privkey.pem"

[[users]]
name = "alice"
password = "REPLACE_WITH_A_RANDOM_PASSWORD"
```

- In both YAML files, set the absolute certificate and key paths above and the same website address. Install the TCP file as `/etc/kanade/envoy-front-tcp.yaml` for `envoy-tcp`.
- Render the HTTP/3 file from the same user list. Use the certificate DNS name as the argument. Each user gets both tunnel routes, and both credentials are reversible Base64. Use a private staging directory. Never commit or log the result.
- Keep the website [header removals](https://www.envoyproxy.io/docs/envoy/latest/api-v3/config/route/v3/route_components.proto) on the website route only. They strip `Proxy-Authorization` and `X-Kanade-Peer` while allowing the site's own `Authorization`. Both examples enable [`proxy_100_continue`](https://www.envoyproxy.io/docs/envoy/latest/api-v3/extensions/filters/network/http_connection_manager/v3/http_connection_manager.proto). The origin must handle `Expect: 100-continue`. Test uploads and 103 Early Hints with the actual origin.
- Keep the window sizes of the rendered file, which keep a tunnel that nobody reads from from [stopping all others](https://github.com/ShirabeNetwork/Kanade/blob/main/docs/manual.md#tunnels-that-nobody-reads-from). Adjust them to the memory of the server: they allow up to 8 MiB of downloads and 24 MiB of uploads for each client and 256 KiB more for each tunnel, only while data waits. On a small one, such as 512 MB, set the listener's `initial_stream_window_size` to 524288 and `per_connection_buffer_limit_bytes` to 4194304, lower `max_tunnels` and `max_tunnels_per_user`, and run both Envoy services with `--concurrency 1`. Always keep the limit at eight times the window.
- Match the tunnel limits to your file descriptor budget. Include public IPs translated back to this host by NAT in `deny_targets`. Cloud firewall rules remain necessary.

The generated configuration uses the shipped website address `127.0.0.1:8081` and the Debian CA bundle. Adjust these in the staged copy if needed. The upstream SNI must match a DNS SAN on the backend certificate. Run this in a private shell, replacing the DNS name. Keep the old file for rollback. The staging example assumes the default website and CA locations.

```sh
(
  set -eu
  umask 077
  staged=$(mktemp)
  trap 'rm -f "$staged"' EXIT
  sudo -u kanade /opt/kanade/bin/kanade-server --config /etc/kanade/server.toml \
    --render-envoy proxy.example.org >"$staged"
  # Review the website and CA paths privately before installing.
  sudo install -o envoy-h3 -g envoy-h3 -m 0600 "$staged" /etc/kanade/envoy-front.next.yaml
  sudo -u envoy-h3 /opt/kanade/bin/envoy --disable-hot-restart --mode validate -c /etc/kanade/envoy-front.next.yaml
  sudo mv /etc/kanade/envoy-front.next.yaml /etc/kanade/envoy-front.yaml
)
```

**Servers that were set up before 0.4.2-beta.** Their HTTP/3 file lacks these window sizes, so one paused video or download stops all other tunnels of its client. A new `kanade-server` alone does not change that. Upgrade it, render the file again and restart the HTTP/3 Envoy. To keep the old `kanade-server`, [change these lines by hand](https://github.com/ShirabeNetwork/Kanade/blob/main/docs/manual.md#tunnels-that-nobody-reads-from).

**Migration from older releases.** Provision a new private Unix socket and the service groups below. A private TCP port no longer works for HTTP/2. Remove `[fallback]` even if it is empty. Set the top-level `min_version = "0.3.0"` in both TOML files and regenerate the secret HTTP/3 YAML and every link. Never install sample credentials. The backend and clients require `kanade-version: 0.3.0` on CONNECT, CONNECT-UDP and both repair requests, including their successful responses.

Use `--loss b2on` or `--loss b2on+recovery` when issuing links. A link includes `min_version=0.3.0`, and a plus is encoded as `%2B`. Old links and `loss=recovery` fail. Require padded UDP format 2 and version 2 recovery records on native clients. Verify small and four-part UDP echoes before cutover. Roll back both endpoints, configuration and links together.

**Limitations.** The private Unix socket authorizes access to H2 through filesystem permissions. UDP still uses authenticated HTTP/3 over loopback. Keep the host and service accounts trusted. Stock [Envoy 1.40.2](https://github.com/envoyproxy/envoy/blob/v1.40.2/api/envoy/config/listener/v3/quic_config.proto) has no `stateless_reset_token_key` listener field. The public connection availability risk remains. An extra YAML field cannot fix it.

## 4. Validate and start

```sh
sudo -u kanade /opt/kanade/bin/kanade-server --config /etc/kanade/server.toml --check
sudo -u envoy-tcp /opt/kanade/bin/envoy --disable-hot-restart --mode validate -c /etc/kanade/envoy-front-tcp.yaml
sudo -u envoy-h3 /opt/kanade/bin/envoy --disable-hot-restart --mode validate -c /etc/kanade/envoy-front.yaml
```

Create `/etc/systemd/system/kanade.service` with the following content.

```ini
[Unit]
Description=Kanade loopback backend
After=network.target

[Service]
User=kanade
Group=kanade-h2
SupplementaryGroups=kanade kanade-tls
RuntimeDirectory=kanade
RuntimeDirectoryMode=0750
UMask=0077
WorkingDirectory=/etc/kanade
ExecStart=/opt/kanade/bin/kanade-server --config /etc/kanade/server.toml
ExecReload=/bin/kill -HUP $MAINPID
Restart=on-failure
RestartSec=3
LimitNOFILE=65536
CapabilityBoundingSet=

[Install]
WantedBy=multi-user.target
```

For IPv4 recovery, set `front.recovery = true` in the existing front table, set `CapabilityBoundingSet=CAP_NET_RAW` in this unit and grant the file capability described above. Otherwise leave the bounding set empty and keep the backend executable free of capabilities. Only the HTTP/3 service should share `kanade-h2` with this backend. Keep the TLS group separate. Systemd creates and removes the private runtime directory. The server refuses to overwrite an existing socket or file. If starting by hand, check for a live owner before removing any stale socket. Create `/etc/systemd/system/kanade-envoy@.service` as follows.

```ini
[Unit]
Description=Kanade Envoy %i
After=network.target

[Service]
User=envoy-%i
WorkingDirectory=/etc/kanade
ExecStart=/opt/kanade/bin/envoy --disable-hot-restart -c /etc/kanade/%i.yaml
Restart=on-failure
RestartSec=3
LimitNOFILE=65536
CapabilityBoundingSet=CAP_NET_BIND_SERVICE

[Install]
WantedBy=multi-user.target
```

Create the two local configuration links and start the backend, then both listeners. The website must already be running.

```sh
sudo ln -s envoy-front.yaml /etc/kanade/h3.yaml
sudo ln -s envoy-front-tcp.yaml /etc/kanade/tcp.yaml
sudo systemctl daemon-reload
sudo systemctl enable --now kanade.service
sudo systemctl enable --now kanade-envoy@tcp.service kanade-envoy@h3.service
sudo ss -lntup
sudo ss -lx | grep /run/kanade/backend.sock
```

## 5. Verify, renew and roll back

Run the following from the server package directory with read access to the config. In a checkout the verifier is under `skills/kanade/scripts/`. Use Python 3.11+ for arbitrary TOML and a curl build with both HTTP/2 and HTTP/3. Replace the domain and path with a known working page. Use `--connect-ip` to test an explicit address while retaining the certificate name.

```sh
sudo -u kanade python3 ./verify-deployment.py --config /etc/kanade/server.toml \
  --kanade-bin /opt/kanade/bin/kanade-server --domain proxy.example.org \
  --path / --expect-status 200 --require-all
```

Check the final status, expected content, TCP certificate and Alt-Svc. The verifier sends ordinary unauthenticated GETs. Repeat from a client network using curl with `--http1.1`, `--http2` and `--http3-only`, checking `%{http_version}` for downgrade. Keep private config and keys on the server. Test a real Kanade client separately against operator-controlled TCP and UDP targets. Include bidirectional TCP, small UDP and mixed 1512–4600 byte UDP payloads over SOCKS5 with varying source and destination ports. Record offered rate and count arrivals at both ends. A single missing fragment can lose a datagram. Do not enable private targets on a public service to test a loopback echo.

In staging, stop the TCP unit and verify HTTP/3 and existing tunnels, restart TCP, then stop HTTP/3 and verify HTTP/1.1 and HTTP/2. Restore both units. A restart of the HTTP/3 unit interrupts tunnels. Check each unit's journal and restart count separately.

After certificate renewal, validate, reload `kanade.service` for TLS, then restart both Envoy instances individually. For login changes edit `server.toml`, regenerate and validate the private HTTP/3 file, then restart the backend and HTTP/3 service in a maintenance window. The static route table does not support live credential changes. On failure, stop the affected units, restore the previous matching binaries, configs and certificates, reapply necessary capabilities, validate and retest. To revoke a file capability use `sudo setcap -r /opt/kanade/bin/envoy` or the corresponding backend path and restart the affected processes.
