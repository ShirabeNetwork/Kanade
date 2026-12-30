## Kanade 0.4.1-beta

> [!CAUTION]
> **If your app or program contains the kanade library, you must update.** 0.4.0-beta has no limits for memory or connections at all, so iOS and Android will kill your app or its tunnel when it runs out of memory. Do not ship it, and replace it where you have. This version releases connections by itself, lets you do it at any time, and shows what the client holds. Only Rust programs may have to change their code. **On Android, set the limits too:** the system tells iOS apps how much memory they may use, but not Android apps. See [Memory and connections](https://github.com/ShirabeNetwork/Kanade/blob/main/docs/integration/README.md#memory-and-connections).
>
> **如果你的 App 或程序集成了 kanade 库，必须更新到本版本。** 0.4.0-beta 完全没有限制内存和连接数，在手机上内存耗尽后，iOS 和 Android 会直接杀掉你的 App 或隧道进程（OOM kill）。请不要再发布使用旧版的产品，已经发布的请尽快替换。本版本会自动释放连接，也可以随时手动释放，并能查看客户端占用的资源。只有 Rust 程序可能需要改代码。**Android 还需要自己设置上限：** iOS 会告诉 App 可用内存有多少，Android 不会。见 [Memory and connections](https://github.com/ShirabeNetwork/Kanade/blob/main/docs/integration/README.md#memory-and-connections)（英文）。

If you use neither the library nor private networks, stay on 0.3.1.

> [!WARNING]
> **The library and private networks are still very unstable.** If you put kanade into your own program or app and something does not work, please [open an issue](https://github.com/ShirabeNetwork/Kanade/issues), however small it is. We will answer as soon as we can. Thank you very much for trying it and for telling us!
>
> **客户端库和内网访问目前还很不稳定。** 如果你在集成 kanade 时遇到任何问题，请尽量[反馈给我们](https://github.com/ShirabeNetwork/Kanade/issues)，再小的问题也可以。我们一定尽快回复，非常感谢！

### Breaking changes

Only for programs in Rust that use the crate `shirabe-kanade`; every other language, all configurations and all links go on as they are.

- `Config` has the new field `limits`. Whoever writes all fields of a `Config` adds `limits: Default::default()`.
- `inbound_udp::associate` is no longer public. `inbound::serve` does the same for a SOCKS5 proxy.

### Memory and connections

- **Statistics:** how many connections and UDP flows are open, what is in buffers, how many bytes went either way, how many connections the client has closed or refused, and how much memory the process has and may have.
- **Release by hand:** close all connections, or those that have been quiet for some time, and give the memory back to the system, except on macOS, which keeps it for the process. The ports and the connection to the server stay. Call it when the system says that memory is low.
- **Release by itself:** limits for the number of connections, for how long one may be idle, and for the memory of the process. A client that comes to one closes the connections that have been quiet the longest. On iOS, it knows the limit of the system and needs no setting.
- In C, Go, C#, Swift, Objective-C, Kotlin, Java and Rust, and as `[limits]` in the configuration of `kanade-client`. [What to set and what applications see](https://github.com/ShirabeNetwork/Kanade/blob/main/docs/integration/README.md#memory-and-connections).
- An idle connection takes 20 to 40 kB instead of about 90 kB, because it has no buffers while it waits. On a virtual iPhone, 1,000 connections to a client in a Network Extension took at most 15 MB of the 52 MB that iOS allows, and iOS did not end it.

### Fixed

- When two or more applications did not read their answers, or only slowly, these could fill all the room that Chromium has, and then nothing arrived for any other connection. Now the client closes some of them after a few seconds, first those that have stopped reading.
- A connection that breaks in the middle is now reset instead of closed, so an application no longer takes a part of the data for all of it.
- When a process has most of the files open that the system allows, 256 on iOS and macOS, a new connection takes the place of a quiet one. `kanade-client` asks for more files at its start.

### Compatibility

- The wire format is still `kanade-version: 0.3.0`, and `min_version = "0.3.0"` stays valid. Clients, servers, configurations and links of 0.3.0, 0.3.1, 0.4.0-beta and this beta work together in every combination. The server has not changed; there is no need to upgrade it.
- `KANADE_API_VERSION` is still 1: a program made with the library of 0.4.0-beta runs with this one.
- The library and private networks may still change in incompatible ways before they lose the word *experimental*.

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

kanade is source-available under [AGPL-3.0 + No Capture](https://github.com/ShirabeNetwork/Kanade/blob/v0.4.1-beta/LICENSE), not OSI-approved open source. This applies to programs that contain the library too. Every archive has its terms, and in `licenses/` those of everything that is linked into it.
