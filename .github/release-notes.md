## Kanade 0.4.2-beta

> [!CAUTION]
> **If your app or program contains 0.4.0-beta of the kanade library, you must update.** It has no limits for memory or connections at all, so iOS and Android will kill your app or its tunnel when it runs out of memory. Do not ship it, and replace it where you have. **On Android, set the limits too.** See [Memory and connections](https://github.com/ShirabeNetwork/Kanade/blob/main/docs/integration/README.md#memory-and-connections).
>
> **如果你的 App 或程序集成了 0.4.0-beta 的 kanade 库，必须更新。** 0.4.0-beta 完全没有限制内存和连接数，在手机上内存耗尽后，iOS 和 Android 会直接杀掉你的 App 或隧道进程（OOM kill）。请不要再发布使用它的产品，已经发布的请尽快替换。**Android 还需要自己设置上限。** 见 [Memory and connections](https://github.com/ShirabeNetwork/Kanade/blob/main/docs/integration/README.md#memory-and-connections)（英文）。

> [!CAUTION]
> **If you run a server, you must update its Envoy configuration.** With the one from any earlier version, a single paused video or download stops all other connections of the same client. A new `kanade-server` alone does not fix this. See *Envoy in front* below.
>
> **所有已部署的服务端都必须更新 Envoy 配置。** 用之前任何版本的配置，只要有一个视频或下载暂停，同一客户端的其他连接就会全部卡住。仅升级 `kanade-server` 程序不够，见下文 *Envoy in front*（英文）。

If you use neither the library nor private networks, stay on 0.3.1, but change the configuration of Envoy as described below. If you only use the program `kanade-client`, you do not have to change anything for this version.

> [!WARNING]
> **The library and private networks are still very unstable.** If you put kanade into your own program or app and something does not work, please [open an issue](https://github.com/ShirabeNetwork/Kanade/issues), however small it is. We will answer as soon as we can. Feedback, bug reports and pull requests with fixes are all very welcome. Thank you very much for trying it and for helping!
>
> **客户端库和内网访问目前还很不稳定。** 如果你在集成 kanade 时遇到任何问题，请尽量[反馈给我们](https://github.com/ShirabeNetwork/Kanade/issues)，再小的问题也可以，我们一定尽快回复。欢迎任何反馈，提 bug report 和修复 PR 的更是大感谢！

### Breaking changes

Only for programs that contain the library, and not for those in C. The programs, their configurations and all links go on as they are. Only the one of Envoy needs the change below.

**A client is put together with a builder** and no longer with an object that has all settings. Each step is optional, except the server and something to do. `port` is that of the SOCKS5 proxy in these lines:

| | Before | Now |
|---|---|---|
| Go | `kanade.Start(kanade.Config{Server: server, Socks5: []kanade.Socks5{{Port: port}}}, timeout)` | `kanade.NewBuilder().Server(server).Proxy(kanade.NewInbounds().Socks5(kanade.Socks5{Port: port})).Start(timeout)` |
| C# | `KanadeClient.Start(new KanadeConfig { Server = server, Socks5 = [new() { Port = port }] }, timeout)` | `KanadeClient.Builder().Server(server).Proxy(new KanadeInbounds().Socks5(port)).Start(timeout)` |
| Swift | `configuration.server = server`, `configuration.socks5 = [KanadeSocks5(port: port)]`, `try KanadeClient(configuration: configuration, timeout: 10)` | `try KanadeClient.Builder().server(server).proxy(KanadeInbounds().socks5(port: port)).start(timeout: 10)` |
| Objective-C | `[[KNDClient alloc] initWithConfiguration:configuration timeout:10 error:&error]` | `[[[[KNDClientBuilder new] server:server] proxy:[[KNDInbounds new] socks5WithPort:port]] startWithTimeout:10 error:&error]` |
| Kotlin | `KanadeClient.start(KanadeConfig(server, socks5 = listOf(KanadeSocks5(port))), 10_000)` | `KanadeClient.Builder().server(server).proxy(KanadeInbounds().socks5(port)).start(10_000)` |
| Java | `KanadeClient.start(new KanadeConfig(server, …), 10_000)` | `new KanadeClient.Builder().server(server).proxy(new KanadeInbounds().socks5(port)).start(10_000)` |

- `forward` and `forwardUdp` are next to `socks5` in the same object, and `link`, `limits`, `loss`, `libcronet` and `file` are steps of the builder with the same names as before.
- A login for the SOCKS5 proxy is an argument of `socks5`, and in Go still a field of `kanade.Socks5`.
- What you do with a running client, and all errors, stay as they are.
- **Rust:** `config::Device` is now an enum, so `Device { key }` becomes `Device::File(key)`. `Config` and `start` stay, and the builder is an easier way to the same.

### Envoy in front

**With Envoy in front of `kanade-server`, one tunnel that nobody read from could stop all others of the same client.** A paused video or download was enough. New tunnels opened, but got no data. This comes from the configuration that every version until now has had, so a new program alone does not fix it:

- Generate the HTTP/3 configuration again with `kanade-server --config server.toml --render-envoy DOMAIN` of this version, review it as before, and restart Envoy. Or change these lines in the one that you have, which works with every version of `kanade-server`:

  ```yaml
  # In the listener for UDP 443.
  per_connection_buffer_limit_bytes: 8388608
  udp_listener_config:
    quic_options:
      quic_protocol_options:
        max_concurrent_streams: 512
        initial_stream_window_size: 1048576

  # In the cluster `kanade`, under `http2_protocol_options`.
  max_concurrent_streams: 512
  initial_stream_window_size: 262144
  initial_connection_window_size: 134217728
  ```

- The last three keep such tunnels of many clients, 16 together, from stopping everybody at the server. Envoy also needs much less memory for them: in a test with 96 uploads that no target took, 0.2 GiB instead of 2.9. For uploads, the new `kanade-server` does the same on its side.
- [What they mean, and what to use on a server with little memory](https://github.com/ShirabeNetwork/Kanade/blob/main/docs/manual.md#tunnels-that-nobody-reads-from).
- Without Envoy, nothing changes.

### Private networks in your own program

- **They no longer need a configuration file.** They are a step of the builder next to the proxy, in Go, C#, Swift, Objective-C, Kotlin, Java and Rust: `privateNet` takes the key of this device, the networks to visit, and who may come into the network of this device. C has functions for the same. A client can have a proxy, private networks, or both.
- **The ports decide where something goes.** Ports given to the proxy lead to the internet, and ports given to a network lead only into that.
- The library also makes the keys of devices and their public halves, so your program can keep them in the keychain or wherever the system keeps passwords.
- [What the server needs, and what to look out for](https://github.com/ShirabeNetwork/Kanade/blob/main/docs/integration/README.md#private-networks). Each guide has the code for both sides.

### Compatibility

- The wire format is still `kanade-version: 0.3.0`, and `min_version = "0.3.0"` stays valid. Clients, servers, configurations and links of 0.3.0, 0.3.1, 0.4.0-beta, 0.4.1-beta and this beta work together in every combination. Private networks need 0.4.0-beta or later at both clients and the server. The server only needs an upgrade if it is behind Envoy.
- `KANADE_API_VERSION` is still 1: a program made with the library of 0.4.0-beta or 0.4.1-beta runs with this one.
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

kanade is source-available under [AGPL-3.0 + No Capture](https://github.com/ShirabeNetwork/Kanade/blob/v0.4.2-beta/LICENSE), not OSI-approved open source. This applies to programs that contain the library too. Every archive has its terms, and in `licenses/` those of everything that is linked into it.
