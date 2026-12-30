# Private networks: reach what is behind a NAT

**Experimental, from 0.4.0-beta on**, at both clients and at the server. A client inside of a private network, the *gateway*, lets chosen devices, the *visitors*, reach chosen addresses in it, for example the web page of a router.

```text
visitor ──► kanade-server ◄── gateway ──► 192.168.1.1:80
```

Neither the gateway nor its router opens a port. Everything goes through the server; the clients never connect to each other directly. This is a port forward or a SOCKS5 proxy for TCP and UDP to IPv4 addresses. It is no VPN: no virtual interface, no names, no IPv6. Install it with `brew install shirabenetwork/tap/kanade-beta` or from the [release](https://github.com/ShirabeNetwork/Kanade/releases/tag/v0.4.2-beta). A program that contains the library can be either side from 0.4.2-beta on; [the guides](https://github.com/ShirabeNetwork/Kanade/blob/main/docs/integration/README.md#private-networks) have the code, and need the same configuration of the server.

## Before you start

1. The proxy works already at both clients. If not, fix that first.
2. Ask the user which devices may enter, and which addresses and ports each needs. Allow only these. Never write `0.0.0.0/0` or a whole network with `*` because it is easier.
3. Let the user carry the public keys between the devices, or do it over a connection that is already trusted, such as SSH with a known host key. A key that somebody else could have replaced protects nothing.
4. The private half, `device.key`, never leaves its device. Do not print, copy, commit or back it up. Each device makes its own.

## 1. Keys

On each device, in the directory of `client.toml`:

```sh
kanade-client --device-key device.key
```

It makes the file unless it exists, and prints the public half: 64 digits. Only that goes to the other side.

## 2. Server

Give the gateway a user of its own, so that its password can be changed without the others:

```toml
[[users]]
name = "home-box"
password = "REPLACE_WITH_LONG_RANDOM_SECRET"
gateways = ["home"]     # its client may be this gateway

[[users]]
name = "alice"
password = "REPLACE_WITH_LONG_RANDOM_SECRET"
networks = ["home"]     # may enter
```

An ID has up to 63 characters from `a-z`, `0-9` and `-`, and belongs to one user. Run `kanade-server --config /etc/kanade/server.toml --check`. A new user or password also needs a new `--render-envoy`. Then restart the services. That ends all tunnels, so ask first.

## 3. Gateway

Added to its `client.toml`. It may do without `[[socks5]]` and `[[forward]]`:

```toml
[device]
key = "device.key"

[gateway]
id = "home"

[[gateway.visitor]]
name = "laptop"
key = "PUBLIC_KEY_OF_THE_LAPTOP"
allow = ["tcp://192.168.1.1:80", "udp://192.168.1.1:53"]
```

A rule is a protocol, an IPv4 address or network such as `192.168.1.16/28`, and a port or `*`. Let the system start this client again after a restart of the computer.

## 4. Visitor

```toml
[device]
key = "device.key"

[[network]]
id = "home"
key = "PUBLIC_KEY_OF_THE_GATEWAY"

[[forward]]
listen = "127.0.0.1:8080"
target = "192.168.1.1:80"
via = "home"
```

`via` also works in `[[forward_udp]]` and `[[socks5]]`. A SOCKS5 listener with `via` sends everything to that network and nothing to the internet, so it is an extra listener for single applications and not the proxy of the system.

## 5. Verify

- The gateway logs `gateway home is listening`.
- At the visitor, `curl -sS -o /dev/null -w '%{http_code}\n' http://127.0.0.1:8080/` answers as the device does.
- Something that `allow` does not list fails, and the gateway logs `laptop may not reach …`.
- A user without `networks` cannot enter.

## When it does not work

| What you see | Why |
|---|---|
| The gateway: `not open to this user, or the login is wrong` | The server's user has no `gateways` entry with this ID, or the server was not restarted. |
| The gateway: `another device is gateway home now` | Two clients use the same ID. The later one gets the visitors. |
| The visitor: `gateway home does not allow this` | No rule in `allow` fits the protocol, address and port. |
| The visitor: `gateway home cannot reach the target` | The target is off, or the gateway's own network does not reach it. |
| The visitor: `no session with the gateway` | One side has the wrong public key of the other. With `RUST_LOG=debug`, the gateway says `a visitor without a known key`. Do not leave that level on: it names targets. |
| The server: `no user has this gateway` | An ID in `networks` that no user has in `gateways`. |
| `behind a gateway it must be an IPv4 address` | The target of a `[[forward]]` with `via` is a name. |

To take a right away, remove the visitor from the gateway's `client.toml` and restart the gateway, or remove the ID from the user's `networks` and restart the server.

The server sees which gateway is called, when, and how much passes, but neither targets nor content: visitor and gateway have a TLS session of their own. Nobody outside the project has reviewed this. Say so when the user asks how safe it is. All settings and the protocol are in the [manual](https://github.com/ShirabeNetwork/Kanade/blob/main/docs/manual.md#private-networks-experimental).
