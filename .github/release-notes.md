## Required server upgrade

**Do not rely on the 0.1.0 server architecture for protection against active probing. Upgrade every server to 0.2.0 or later.** A working fallback page on the old server did not prevent its public HTTP/3 behavior from identifying it. Updating only the client leaves the old server exposed.

This release completely reworks website fallback and how the server handles unauthenticated traffic. Existing 0.1.0 clients and `kanade://` links continue to work at the same address and port. The client still uses HTTP/3.

### Recommended on Linux — put Envoy in front

Use [two independent stock Envoy services](https://github.com/ShirabeNetwork/Kanade/blob/v0.2.0/skills/kanade/references/dual-envoy.md). One handles TCP 443 (HTTP/1.1 and HTTP/2), the other UDP 443 (HTTP/3). Both serve the same website. Only authenticated tunnels reach the loopback Kanade backend. This limits what an unauthenticated visitor can observe about Kanade. No topology guarantees resistance to every probe or traffic analysis.

1. Back up your private configuration. Use the bundled `envoy-front-tcp.yaml` and `envoy-front.yaml` with the same site and certificate. Replace both login entries for each user in the HTTP/3 file.
2. Set `listen = "127.0.0.1:8443"` and `front = { port = 443 }` before any TOML table. Remove `[fallback]`. **Installing the binary alone does not switch the topology.**
3. Check the configuration with `kanade-server --config server.toml --check`. The archive includes `dual-envoy.md` and `verify-deployment.py` for the libcap setup, independent services, and checks across all three HTTP versions.

If Kanade keeps public UDP 443, follow the [side-by-side migration instructions](https://github.com/ShirabeNetwork/Kanade/blob/v0.2.0/docs/manual.md#envoy-next-to-the-server). Use a loopback IP and port such as `127.0.0.1:8080` for `fallback.upstream`. Hostnames and public IPs are rejected. A private mesh requires `fallback.allow_private = true`. This layout still exposes Kanade's QUIC implementation.

## Downloads

`kanade-client` and `kanade-server`, ready to run. The [technical manual](https://github.com/ShirabeNetwork/Kanade/blob/v0.2.0/docs/manual.md) explains how to set them up.

| | Linux x64, arm64 | macOS arm64, x64 | Windows x64 |
|---|:---:|:---:|:---:|
| `kanade-client` | ✓ | ✓ | ✓ |
| `kanade-server` | ✓ | | |

**The client also needs libcronet**, which has archives of its own: [Kanade-Cronet v154.0.8037.49-2](https://github.com/ShirabeNetwork/Kanade-Cronet/releases/tag/v154.0.8037.49-2). Take `libcronet-154.0.8037.49-<system>-<processor>.tar.gz` for the same system and processor, and put `libcronet.so`, `libcronet.dylib` or `libcronet.dll` next to `client.toml`, which already names it.

- **Linux:** glibc 2.34 or newer, as in Debian 12, Ubuntu 22.04 and RHEL 9.
- **macOS:** 13 or newer. The files have only an ad hoc signature. If a browser downloaded them, allow them with `xattr -d com.apple.quarantine kanade-client libcronet.dylib`.
- **Windows:** 10 or newer.

Check a download with `sha256sum --check --ignore-missing SHA256SUMS`, or see that this repository's workflow built it: `gh attestation verify <file> --repo ShirabeNetwork/Kanade`.

kanade is source-available under [AGPL-3.0 + No Capture](https://github.com/ShirabeNetwork/Kanade/blob/v0.2.0/LICENSE), not OSI-approved open source. Every archive has its terms, and in `licenses/` those of everything that is linked into the program.
