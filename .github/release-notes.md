## Kanade 0.4.0-beta

**A beta, fully compatible with 0.3.0 and 0.3.1.** It adds two things, both **experimental**: a client can let others into its private network, and the client is now also a library for your own programs and apps, on Android and iOS too. Neither is active unless you use it. If you need neither, stay on 0.3.1.

> [!WARNING]
> **The two new parts are still very unstable.** If you put kanade into your own program or app and something does not work, please [open an issue](https://github.com/ShirabeNetwork/Kanade/issues), however small it is. We will answer as soon as we can. Thank you very much for trying it and for telling us!
>
> **这两项新功能目前还很不稳定。** 如果你在集成 kanade 时遇到任何问题，请尽量[反馈给我们](https://github.com/ShirabeNetwork/Kanade/issues)，再小的问题也可以。我们一定尽快回复，非常感谢！

### Private networks (experimental)

- A client at home, behind a NAT, can let other clients reach what is in its network, such as the web page of the router. It opens no port: both ends only connect to your server, which joins them. TCP and UDP.
- The server's configuration says per user which gateway its client may be and which it may enter (`gateways`, `networks`). Without an entry, nobody can do either.
- Between the two clients there is a second TLS connection with keys of their own, so the server sees neither the targets nor the content. The gateway says which targets each visitor may reach.
- [How to set it up](https://github.com/ShirabeNetwork/Kanade/blob/v0.4.0-beta/docs/manual.md#private-networks-experimental).

### kanade inside of your program (experimental)

- A C API in a shared library (`.so`, `.dylib`, `.dll`), and packages for Go, C# ([nuget.org](https://www.nuget.org/packages/ShirabeNetwork.Kanade)), Kotlin and Java on Android ([GitHub Packages](https://github.com/ShirabeNetwork/Kanade/packages)), Swift and Objective-C. Rust programs use the crate [`shirabe-kanade`](https://crates.io/crates/shirabe-kanade); `kanade` and `kanade-client` on crates.io belong to another project.
- Start a client with a server and a login, get the port of its SOCKS5 proxy, and stop it completely, as often as you like.
- Linux, macOS, Windows, Android 7.0 or newer and iOS 15 or newer. The versions for phones are tested in emulators, a simulator and a virtual iPhone; **nobody has run them on a real phone yet**.
- On iOS, a client can also run in a packet tunnel extension, which goes on while the phone is locked. There is an example, but it is no VPN: kanade does not turn packets into connections.
- [A guide for each language](https://github.com/ShirabeNetwork/Kanade/blob/main/docs/integration/README.md), from the installation to the handling of errors.

### Compatibility

- The wire format is still `kanade-version: 0.3.0`, and `min_version = "0.3.0"` stays valid in both configurations and in links. Existing clients, servers, configurations and links work together with this beta in every combination.
- Private networks need this beta at both clients and at the server.
- Both new parts may still change in incompatible ways before they lose the word *experimental*.

## Downloads

| | Linux x64, arm64 | macOS arm64, x64 | Windows x64 | Android arm64, arm, x64 | iOS |
|---|:---:|:---:|:---:|:---:|:---:|
| `kanade-client`, the program | ✓ | ✓ | ✓ | | |
| `kanade-server` | ✓ | | | | |
| `libkanade`, for C and Go | ✓ | ✓ | ✓ | ✓ | ✓ |
| `ShirabeNetwork.Kanade.*.nupkg`, for C# | ✓ | ✓ | ✓ | ✓ | |
| `kanade-maven-*.zip`, for Kotlin and Java | | | | ✓ | |
| `CKanade.xcframework.zip`, for the Swift package | | ✓ | | | ✓ |

On macOS and Linux, Homebrew has both programs of this beta together with libcronet: `brew install shirabenetwork/tap/kanade-beta`. `shirabenetwork/tap/kanade` stays at the stable version.

**`kanade-client` also needs libcronet**, which has archives of its own: [Kanade-Cronet v154.0.8037.49-3](https://github.com/ShirabeNetwork/Kanade-Cronet/releases/tag/v154.0.8037.49-3). Take `libcronet-154.0.8037.49-<system>-<processor>.tar.gz` for the same system and processor, and put `libcronet.so`, `libcronet.dylib` or `libcronet.dll` next to `client.toml`, which already names it. The one that 0.3.1 names works too. All packages of the library come with it.

- **Linux:** glibc 2.34 or newer, as in Debian 12, Ubuntu 22.04 and RHEL 9.
- **macOS:** 13 or newer. The files have only an ad hoc signature. If a browser downloaded them, allow them with `xattr -d com.apple.quarantine kanade-client libcronet.dylib`.
- **Windows:** 10 or newer.

Check a download with `sha256sum --check --ignore-missing SHA256SUMS`, or see that this repository's workflow built it: `gh attestation verify <file> --repo ShirabeNetwork/Kanade`.

kanade is source-available under [AGPL-3.0 + No Capture](https://github.com/ShirabeNetwork/Kanade/blob/v0.4.0-beta/LICENSE), not OSI-approved open source. This applies to programs that contain the library too. Every archive has its terms, and in `licenses/` those of everything that is linked into it.
