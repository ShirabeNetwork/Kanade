## Kanade 0.3.1

**Feature release, fully compatible with 0.3.0.** Kanade 0.3.1 adds custom SNI support for CDN, reverse-proxy, relay and bare-IP deployments, and reserves the ECH configuration and URI surface ahead of upstream Envoy support.

### Custom SNI

- Set `server.sni` in `client.toml`, `sni=<hostname>` in `kanade://` share links, or `--sni <hostname>` with `kanade-server --link` to separate the TLS SNI, certificate hostname and HTTP `:authority` from the connection host (`server.name`).
- This allows routing Kanade traffic through a CDN, SNI-based reverse proxy, relay, forwarded port, or bare IP endpoint. When `sni` is set, `server.name` (and the URI host) may be an IPv4 or IPv6 literal, including under `b2on+recovery`.
- Both connections in `b2on+recovery` connect to the same destination and verify the certificate against the same SNI hostname. Certificate verification is always enforced and cannot be disabled.

### Reserved ECH surface (currently disabled)

- `server.ech` in `client.toml` and `ech` in `kanade://` links are accepted and preserved on import/export, with no effect yet.
- Encrypted Client Hello (ECH) remains disabled until stock upstream Envoy officially supports it.

### Compatibility with 0.3.0

- **Wire and config compatibility:** The wire protocol header remains `kanade-version: 0.3.0`, and `min_version = "0.3.0"` remains valid in both TOML configurations and `kanade://` links. Existing 0.3.0 configurations, links and peers continue to work without modification; setting `min_version = "0.3.1"` requires a 0.3.1+ binary.
- **Default SNI behavior:** When `sni` is omitted or left empty, behavior is identical to 0.3.0 — TLS SNI, certificate verification and HTTP authority default to the connection host (`server.name`).
- **Breaking cutover note for pre-0.3.0 users:** Deployments upgrading from 0.2.0 or earlier must still follow the [Linux migration guide](https://github.com/ShirabeNetwork/Kanade/blob/v0.3.1/skills/kanade/references/dual-envoy.md), migrate to the two-service Envoy front and regenerate share links.

## Downloads

`kanade-client` and `kanade-server`, ready to run. The [technical manual](https://github.com/ShirabeNetwork/Kanade/blob/v0.3.1/docs/manual.md) explains how to set them up.

| | Linux x64, arm64 | macOS arm64, x64 | Windows x64 |
|---|:---:|:---:|:---:|
| `kanade-client` | ✓ | ✓ | ✓ |
| `kanade-server` | ✓ | | |

**The client also needs libcronet**, which has archives of its own: [Kanade-Cronet v154.0.8037.49-2](https://github.com/ShirabeNetwork/Kanade-Cronet/releases/tag/v154.0.8037.49-2). Take `libcronet-154.0.8037.49-<system>-<processor>.tar.gz` for the same system and processor, and put `libcronet.so`, `libcronet.dylib` or `libcronet.dll` next to `client.toml`, which already names it.

- **Linux:** glibc 2.34 or newer, as in Debian 12, Ubuntu 22.04 and RHEL 9.
- **macOS:** 13 or newer. The files have only an ad hoc signature. If a browser downloaded them, allow them with `xattr -d com.apple.quarantine kanade-client libcronet.dylib`.
- **Windows:** 10 or newer.

Check a download with `sha256sum --check --ignore-missing SHA256SUMS`, or see that this repository's workflow built it: `gh attestation verify <file> --repo ShirabeNetwork/Kanade`.

kanade is source-available under [AGPL-3.0 + No Capture](https://github.com/ShirabeNetwork/Kanade/blob/v0.3.1/LICENSE), not OSI-approved open source. Every archive has its terms, and in `licenses/` those of everything that is linked into the program.
