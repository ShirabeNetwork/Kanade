**New in 0.2.0:** whoever probes the server without being a user now finds [Envoy](https://github.com/ShirabeNetwork/Kanade/blob/main/docs/manual.md#what-strangers-see) in front of a website: the same handshake, headers, errors and resets as Envoy 1.40.2, compared with the real one for every change. Update the server for it; clients and servers of 0.1.0 and 0.2.0 work together.

**Also new, on Linux:** a released Envoy can stand [in front of the server](https://github.com/ShirabeNetwork/Kanade/blob/main/docs/manual.md#envoy-in-front-of-the-server), have UDP 443 itself and pass on only what users send, `recovery` included. Run two independent Envoy processes. The archive includes `envoy-front.yaml` for UDP and `envoy-front-tcp.yaml` for TCP. If you tried the earlier combined example, move the TCP listener to its own process when updating.

**Before you update a server:** `fallback.upstream` has to be an address on the same machine now, such as `127.0.0.1:8080`, and not a name: replace `localhost` with `127.0.0.1`. It should be [an Envoy](https://github.com/ShirabeNetwork/Kanade/blob/main/docs/manual.md#envoy-next-to-the-server) with the same website; `envoy.yaml` in the archive is a configuration for it. If Envoy runs on another machine in a private network, set `fallback.allow_private = true`. `kanade-server --check` tells whether the file is right.

`kanade-client` and `kanade-server`, ready to run. The [technical manual](https://github.com/ShirabeNetwork/Kanade/blob/main/docs/manual.md) explains how to set them up.

| | Linux x64, arm64 | macOS arm64, x64 | Windows x64 |
|---|:---:|:---:|:---:|
| `kanade-client` | ✓ | ✓ | ✓ |
| `kanade-server` | ✓ | | |

**The client also needs libcronet**, which has archives of its own: [Kanade-Cronet v154.0.8037.49-2](https://github.com/ShirabeNetwork/Kanade-Cronet/releases/tag/v154.0.8037.49-2). Take `libcronet-154.0.8037.49-<system>-<processor>.tar.gz` for the same system and processor, and put `libcronet.so`, `libcronet.dylib` or `libcronet.dll` next to `client.toml`, which already names it.

- **Linux:** glibc 2.34 or newer, as in Debian 12, Ubuntu 22.04 and RHEL 9.
- **macOS:** 13 or newer. The files have only an ad hoc signature. If a browser downloaded them, allow them with `xattr -d com.apple.quarantine kanade-client libcronet.dylib`.
- **Windows:** 10 or newer.

Check a download with `sha256sum --check --ignore-missing SHA256SUMS`, or see that this repository's workflow built it: `gh attestation verify <file> --repo ShirabeNetwork/Kanade`.

kanade is source-available under [AGPL-3.0 + No Capture](https://github.com/ShirabeNetwork/Kanade/blob/main/LICENSE), not OSI-approved open source. Every archive has its terms, and in `licenses/` those of everything that is linked into the program.
