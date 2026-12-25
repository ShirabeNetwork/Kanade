# Kanade Client Config, `kanade://` URI Spec, and Shirabe / Kirika Integration

## 1. Standalone `kanade-client` (`client.toml`)

```toml
[server]
# Domain name matching the server's TLS certificate
name = "proxy.example.org"
port = 443
username = "alice"
password = "REPLACE_WITH_LONG_RANDOM_SECRET"
# Optional: connect to a specific IP instead of DNS resolution
# ip = "192.0.2.1"
# Optional: custom trust root PEM (testing only; requires libcronet root-cert API)
# ca = "ca.pem"

[transport]
# "b2on" (default, recommended) or "recovery" (experimental)
loss = "b2on"

[cronet]
# Homebrew macOS Apple Silicon example:
#   /opt/homebrew/opt/kanade/libexec/libcronet.dylib
# Homebrew macOS Intel example:
#   /usr/local/opt/kanade/libexec/libcronet.dylib
# Homebrew Linux example:
#   /home/linuxbrew/.linuxbrew/opt/kanade/libexec/libcronet.so
library = "libcronet.so"

# Local SOCKS5 listener (TCP CONNECT + UDP ASSOCIATE)
[[socks5]]
listen = "127.0.0.1:1080"
# username = "local"
# password = "secret"

# Optional static TCP port forward
# [[forward]]
# listen = "127.0.0.1:2222"
# target = "ssh.example.net:22"

# Optional static UDP port forward
# [[forward_udp]]
# listen = "127.0.0.1:5353"
# target = "192.0.2.53:53"
```

Run with config file:

```sh
kanade-client --config client.toml
```

Run with a `kanade://` share link without exposing secrets in process argv:

```sh
# 1. From stdin (preferred)
kanade-client --config client.toml --from-uri < link.txt

# 2. From environment variable
export KANADE_URI="$(cat link.txt)"
kanade-client --config client.toml --from-uri

# 3. Print generated [server] + [transport] TOML and exit
kanade-client --from-uri --print-config < link.txt
```

With the 0.3.0 CLI, `server.ca` and `server.ip` remain local to the configured endpoint. If either is set, a link with a different name or port is rejected. Use a separate config to change hosts. Relative library and CA paths are resolved against the config directory.

When using `--from-uri`, `[server]` and `[transport]` may be omitted from `client.toml`, leaving only `[cronet]` and listener sections (`[[socks5]]` / `[[forward]]` / `[[forward_udp]]`).

## 2. `kanade://` URI Specification

Canonical format:

```text
kanade://user:password@host[:port][/][?loss=b2on|recovery][&padding=1|0|true|false][&extra-headers=...][#name]
```

Rules enforced by both `kanade-proto` and Kirika Core:
- **Credentials:** `user` and `password` are both required and non-empty (no `:` in `user`; percent-encode special characters).
- **Host:** domain name (required by `kanade-client` and when `loss=recovery`), IPv4, or `[IPv6]`.
- **Port:** defaults to `443`.
- **Query parameters:**
  - `loss`: `b2on` (default) or `recovery` (no other value is accepted).
  - `padding`: `1`/`true` (default) or `0`/`false`.
  - `extra-headers`: optional NaiveProxy-compatible `Name: value` lines (CRLF/LF separated).
- **Fragment (`#name`):** display name (defaults to `host:port` if omitted).

Treat `kanade://` links like plaintext passwords.

## 3. Native Shirabe & Kirika Core Configuration

Shirabe and Kirika Core support the exact same `kanade://` URI and wire protocol natively:

- **GUI / CLI import:** paste `kanade://...` into Shirabe (`Nodes › Add Node › Import Share Link`) or pipe to `rgst`.
- **Declarative `kirika.toml` node:**

```toml
[Proxy.My-Kanade]
type = "kanade"
server = "proxy.example.org"
port = 443
username = "alice"
password = "REPLACE_WITH_LONG_RANDOM_SECRET"
loss = "b2on" # or "recovery"
```

UDP relay activates automatically whenever the bundled `libcronet` supports HTTP datagrams; no extra UDP toggle is needed in Kirika or Shirabe.
