## Kanade 0.3.0

**Breaking upgrade.** Upgrade the server and all clients together. Regenerate the private HTTP/3 YAML and all share links. Follow the [Linux migration guide](https://github.com/ShirabeNetwork/Kanade/blob/v0.3.0/skills/kanade/references/dual-envoy.md) before switching services. Do not rely on the 0.1.0 fallback for protection against active probing.

### Migration

- Add a top-level `min_version = "0.3.0"` to both TOML files. Use the examples shipped with these binaries. Missing, obsolete and unsupported future revisions are rejected.
- The new CLI generates links with `min_version=0.3.0`. Every tunnel request and successful response must contain `kanade-version: 0.3.0`. Older peers cannot complete the handshake. Roll back the complete deployment as a unit if necessary.

### Server

- Only the Linux Envoy front is supported. Use separate TCP and HTTP/3 services. The backend requires a private HTTP/2 Unix socket and loopback UDP for HTTP/3. Public binds, TCP backend listeners and all `[fallback]` settings are rejected.
- Create the runtime directory and shared group as documented. Run `kanade-server --config server.toml --render-envoy DOMAIN` with stdout redirected to a private file. The output contains credentials. Review the origin, CA and certificate paths, then validate both services before restarting.
- The example disables privileged recovery. To use IPv4 packet repair, enable `front.recovery` and grant the backend `CAP_NET_RAW`. The client continues to work without repair.
- Set global and per-user tunnel limits and deny specific target IPs, including addresses translated to the host by a gateway. The public listener uses Envoy’s default QPACK settings, rejects TLS early data and denies unmatched CONNECT requests.

### Client

- Use `b2on` (default) or `b2on+recovery`. Every Cronet engine requests B2ON. The old `recovery` value is rejected in TOML, CLI flags and links. Canonical links use `loss=b2on%2Brecovery`.
- Config-relative library loading uses absolute paths. A share link preserves local CA and IP settings for the same endpoint. Changing the host or port with either override configured requires a separate config.
- UDP requires `kanade-udp-parts: 2` and a padded envelope for every packet or part. Recovery uses version 2 records. Both directions use 64-byte buckets. Existing clients must implement both the version handshake and the new formats.
- Datagram completions release only the matching accepted buffer. The client checks batch lengths, limits relay allocation and removes sampling bias from initial TCP padding.

### Remaining limitations

Stock Envoy 1.40.2 still has a public stateless reset token limitation affecting availability. No new YAML option addresses it. Traffic timing, UDP size ranges and fragment counts remain observable. IPv6 clients can use tunnels without packet repair. See the [security notes](https://github.com/ShirabeNetwork/Kanade/blob/v0.3.0/docs/manual.md#what-strangers-see).

## Downloads

`kanade-client` and `kanade-server`, ready to run. The [technical manual](https://github.com/ShirabeNetwork/Kanade/blob/v0.3.0/docs/manual.md) explains how to set them up.

| | Linux x64, arm64 | macOS arm64, x64 | Windows x64 |
|---|:---:|:---:|:---:|
| `kanade-client` | ✓ | ✓ | ✓ |
| `kanade-server` | ✓ | | |

**The client also needs libcronet**, which has archives of its own: [Kanade-Cronet v154.0.8037.49-2](https://github.com/ShirabeNetwork/Kanade-Cronet/releases/tag/v154.0.8037.49-2). Take `libcronet-154.0.8037.49-<system>-<processor>.tar.gz` for the same system and processor, and put `libcronet.so`, `libcronet.dylib` or `libcronet.dll` next to `client.toml`, which already names it.

- **Linux:** glibc 2.34 or newer, as in Debian 12, Ubuntu 22.04 and RHEL 9.
- **macOS:** 13 or newer. The files have only an ad hoc signature. If a browser downloaded them, allow them with `xattr -d com.apple.quarantine kanade-client libcronet.dylib`.
- **Windows:** 10 or newer.

Check a download with `sha256sum --check --ignore-missing SHA256SUMS`, or see that this repository's workflow built it: `gh attestation verify <file> --repo ShirabeNetwork/Kanade`.

kanade is source-available under [AGPL-3.0 + No Capture](https://github.com/ShirabeNetwork/Kanade/blob/v0.3.0/LICENSE), not OSI-approved open source. Every archive has its terms, and in `licenses/` those of everything that is linked into the program.
