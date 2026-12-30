# Kanade Client Config, `kanade://` URI Spec, and Shirabe / Kirika Integration

## 1. Standalone `kanade-client` (`client.toml`)

```toml
min_version = "0.3.0"

[server]
# Host to connect to; must match the server's TLS certificate unless `sni` is set
name = "proxy.example.org"
port = 443
username = "alice"
password = "REPLACE_WITH_LONG_RANDOM_SECRET"
# Optional: connect to a specific IP instead of DNS resolution
# ip = "192.0.2.1"
# Optional: certificate name if `name` is a relay, forwarded port or IP address
# sni = "proxy.example.org"
# Reserved: accepted, no effect until Envoy supports Encrypted Client Hello
# ech = false
# Optional: custom trust root PEM (testing only; requires libcronet root-cert API)
# ca = "ca.pem"

[transport]
# "b2on" (default, recommended) or "b2on+recovery" (experimental)
loss = "b2on"

[cronet]
# Homebrew macOS Apple Silicon example:
#   /opt/homebrew/opt/kanade/libexec/libcronet/libcronet.dylib
# Homebrew macOS Intel example:
#   /usr/local/opt/kanade/libexec/libcronet/libcronet.dylib
# Homebrew Linux example:
#   /home/linuxbrew/.linuxbrew/opt/kanade/libexec/libcronet/libcronet.so
# For the formula kanade-beta, write kanade-beta in place of kanade.
library = "libcronet.so"

# Optional, for devices with little memory (0.4.1 or later). Closes the connections
# that have been quiet the longest; applications see a reset. Default: no limits.
# [limits]
# connections = 200     # TCP connections + UDP flows at once
# idle_seconds = 600    # also ends idle SSH, IMAP and similar
# memory_mib = 64       # of the whole process, at least 16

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

# With `via = "<ID>"`, a listener leads into a private network. See private-networks.md.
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

With the 0.3.0 CLI, `server.ca` and `server.ip` remain local to the configured endpoint. If either is set, a link with a different name, port or `sni` is rejected. Use a separate config to change hosts. Relative library and CA paths are resolved against the config directory.

When using `--from-uri`, `[server]` and `[transport]` may be omitted from `client.toml`, keeping `min_version = "0.3.0"`, `[cronet]` and listener sections (`[[socks5]]` / `[[forward]]` / `[[forward_udp]]`).

## 2. `kanade://` URI Specification

Canonical format:

```text
kanade://user:password@host[:port][/]?min_version=0.3.0[&loss=b2on|b2on%2Brecovery][&sni=name][&ech=1|0|true|false][&padding=1|0|true|false][&extra-headers=...][#name]
```

Rules for the 0.3.0 CLI
- **Credentials:** `user` and `password` are both required and non-empty (no `:` in `user`; percent-encode special characters).
- **Host:** where clients connect: a domain name, IPv4, or `[IPv6]`. `kanade-client` and `loss=b2on%2Brecovery` accept an address only together with `sni`.
- **Port:** defaults to `443`.
- **Query parameters:**
  - `min_version` is required. Regenerate all pre-0.3.0 links.
  - `loss` accepts `b2on` (default) or `b2on+recovery`. Write the plus as `%2B`. Reject `recovery`.
  - `sni`: the name in the server's certificate if it is not the host. Used for the TLS name, the certificate check and HTTP. Host names only: no address, port or trailing dot. There is no way to skip the certificate check.
  - `ech`: `1`/`true` or `0`/`false`. Reserved and ignored until Envoy supports Encrypted Client Hello. Never tell the user that ECH is active.
  - `padding` controls initial TCP framing only. UDP and recovery padding are mandatory.
  - `extra-headers`: optional NaiveProxy-compatible `Name: value` lines (CRLF/LF separated).
- **Fragment (`#name`):** display name (defaults to `host:port` if omitted).

Treat `kanade://` links like plaintext passwords.

## 3. Other clients

Before importing into Shirabe or Kirika Core, verify explicit support for the 0.3.0 wire revision, `min_version`, the new loss names, padded UDP format 2 and version 2 recovery records. Previous native clients require an upgrade. Never remove the version or rewrite the loss strategy to force an import.
