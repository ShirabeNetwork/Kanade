<img src="docs/logo.svg" alt="红色羽毛，kanade 标志" width="72">

# kanade

[English](README.md) | **简体中文**

> [!CAUTION]
> **如果你的 App 或程序集成了 0.4.0-beta 的 kanade 库，必须更新到 [0.4.2-beta](https://github.com/ShirabeNetwork/Kanade/releases/tag/v0.4.2-beta)。** 0.4.0-beta 完全没有限制内存和连接数，在手机上内存耗尽后，iOS 和 Android 会直接杀掉你的 App 或隧道进程（OOM kill）。请不要再发布使用旧版的产品，已经发布的请尽快替换。Android 还需要自己设置上限，见 [Memory and connections](docs/integration/README.md#memory-and-connections)（英文）。

> [!CAUTION]
> **所有已部署的服务端都必须更新 Envoy 配置。** 用 0.4.2-beta 之前任何版本的配置，只要有一个视频或下载暂停，同一客户端的其他连接就会全部卡住；这样的连接多了，所有客户端都会卡住。仅升级 `kanade-server` 程序不够：请用 `--render-envoy` 重新生成配置，或[手动修改几行](docs/manual.md#tunnels-that-nobody-reads-from)（英文），然后重启 Envoy。

> [!WARNING]
> **0.3.0 破坏性更新。** 请同步升级客户端与服务端、替换旧配置并重新生成所有链接。请勿再依赖 0.1.0 服务端抵御主动探测。
>
> **Shirabe 用户**请等待明确支持 Kanade 0.3.0 的客户端版本发布后再切换服务端。本版本自带的独立 `kanade-client` 与 `kanade-server` 可配套使用。详见 [迁移说明](https://github.com/ShirabeNetwork/Kanade/releases/tag/v0.3.0)。
>
> 目前仅支持 [Linux 上前置双 Envoy 部署](skills/kanade/references/dual-envoy.md)。两端 TOML 配置文件均须在首个表之前以 `min_version = "0.3.0"` 开头，所有成功建立的隧道均要求 0.3.0 协议版本。任何部署方式均不保证代理绝对无法被识别。

## kanade 是什么

一个复用 Chromium 网络栈（`libcronet`）与真实 Web 服务器以 HTTP/3 通信的代理协议。它同时承载 TCP 隧道与 UDP over UDP（HTTP/3 QUIC Datagram），并支持对超过 Cronet 与 Envoy 单包上限的 UDP 大包（最高 4600 字节）进行免队头阻塞的分片与重组。本仓库包含：

- `kanade-client`：极简命令行客户端，本地接收 TCP/UDP 的 SOCKS5 与静态端口转发，出站经由 `libcronet` 走 HTTP/3。无分流，无 TUN。
- `kanade-server`：运行在 Envoy 后方的 Linux 服务端，承载已认证的 TCP 与 UDP 隧道。
- `kanade-proto`：无 I/O 协议核心库，供其他实现接入。
- [`ffi`](ffi/README.md)（**实验性**）：把客户端作为库嵌入你自己的程序或 App，提供 C API，以及 Go、C#、Swift、Objective-C 的包和 Android 上的 Kotlin、Java 包，支持 Linux、macOS、Windows、Android 和 iOS。每种语言的接入方法见[第三方集成指南](docs/integration/README.md)（英文），从安装写到调用和错误处理。

另一项**实验性**功能是**内网穿透**：通过你的服务器访问 NAT 后面的网络，例如家里的内网。见[内网穿透（Private networks）](#内网穿透private-networks)。

这两项都还是 beta。欢迎任何反馈，提 [bug report](https://github.com/ShirabeNetwork/Kanade/issues) 和修复 PR 的更是大感谢！

0.3.0 协议格式要求对 UDP 数据报和第 2 版恢复记录进行 64 字节桶填充（UDP 填充受可用数据报空间限制）。包长粒度更粗，但时序与流量体积仍可见。

UDP 经由 QUIC Datagram 传输，单个丢包不会阻塞后续数据包，适合语音通话、游戏与 DNS。浏览器访问网页走 TCP 通常更快，原因见 [手册 UDP 章节](docs/manual.md#udp)。

![kanade 0.1.0 UDP 四组测试图表，详述见手册](docs/udp-limits.svg)

*0.1.0 版本到回声服务器单次往返的 UDP 历史测试结果。(a) 无代理时该网络丢弃超过 MTU 的包；kanade 可传输至 4600 字节。(b) 在丢包链路上，`recovery` 能重建大部分丢失数据包。(c) 新源端口首包额外耗时一个 RTT。(d) 每秒最多 100 个新端口全部完整响应。[测试方法与完整数据](docs/manual.md#udp-limits-large-packets-and-changing-ports)。*

客户端为 HTTP/3 上传提供两种丢包模式：

| `loss =` | 工作方式 | 开销 |
|---|---|---|
| `"b2on"`（默认） | 启用 Chromium 自带抗丢包选项的 BBRv2 | 无额外流量 |
| `"b2on+recovery"` | 0.3.0 客户端在主连接保持 B2ON，同时增加独立修复通道 | 实验性，存在额外流量与 CPU 开销，请在自身链路实测 |

## 快速开始

> [!TIP]
> **Agent 部署 Skill：** [`skills/kanade/SKILL.md`](skills/kanade/SKILL.md) 封装了双 Envoy 配置、`libcap` 权限、`--render-envoy` 生成与 [`verify-deployment.py`](skills/kanade/scripts/verify-deployment.py) 验收流程，可直接交给 Claude Code、Codex 等编程助手执行。

在 macOS（13+）或 Linux 上通过 Homebrew 安装（自带匹配的 `libcronet`）：

```sh
brew install shirabenetwork/tap/kanade        # 正式版
brew install shirabenetwork/tap/kanade-beta   # 或最新版本，含 beta
```

或从 [Releases](https://github.com/ShirabeNetwork/Kanade/releases) 下载预编译归档（客户端支持 Linux/macOS x64 与 arm64 及 Windows x64；服务端支持 Linux），也可使用 Rust 1.88+、C 编译器与 CMake 从源码编译：

```sh
cargo build --release
```

**Linux 服务端。** 按 [双 Envoy 部署指南](skills/kanade/references/dual-envoy.md) 配置，或使用 [`skills/kanade/SKILL.md`](skills/kanade/SKILL.md)。两个公网监听共用同一份证书和站点：

```text
TCP 443   Envoy (HTTP/1.1 & HTTP/2) ──► 网站
UDP 443   Envoy (HTTP/3) ────┬────────► 同一网站
                             └────────► Kanade（私有 H2 Unix 套接字与回环 H3）
```

服务端发布包内含 [TCP 模板](examples/envoy-front-tcp.yaml)、[HTTP/3 模板](examples/envoy-front.yaml)、`dual-envoy.md` 与 `verify-deployment.py`。在 `server.toml` 中配置凭据后，运行 `--render-envoy DOMAIN` 生成私密 HTTP/3 配置并检查证书和站点路径；启动服务前运行 `kanade-server --config server.toml --check` 检查后端。客户端仍仅使用 HTTP/3。

[Linux 示例配置](examples/server.toml) 要求为 HTTP/2 使用私有 Unix 套接字、为 HTTP/3 使用回环 UDP，并完整删除 `[fallback]` 段。IPv4 丢包修复默认关闭、按需启用。权限、限额与回滚流程见 [迁移与部署指南](skills/kanade/references/dual-envoy.md)。

**客户端。** 获取对应平台的 `libcronet`（[获取方式](docs/manual.md#3-libcronet)）并与 `client.toml`（见发布包或 [`examples/`](examples/client.toml)）放在一起，填好服务端后运行：

```sh
kanade-client --config client.toml
curl --proxy socks5h://127.0.0.1:1080 https://example.org/
```

**分享链接。** 请使用新服务端重新生成链接。无版本号链接与 `loss=recovery` 会被拒绝；需要修复时使用 `--loss b2on+recovery`（生成链接中的加号会编码为 `%2B`）。若客户端经中转或端口转发连接，请把中转地址传给 `--link`，并用 `--sni` 指定服务端证书中的域名（对应 `client.toml` 的 `server.sni`）；证书始终会被校验。`ech` 为预留设置，在 Envoy 支持 Encrypted Client Hello 之前不起作用。请妥善保管链接文件：

```sh
umask 077
kanade-server --config server.toml --link proxy.example.org > link.txt
kanade-client --config client.toml --from-uri < link.txt
```

## 内网穿透（Private networks）

**实验性，0.4.0-beta 起提供。** 放在家里或办公室 NAT 后面的客户端，可以让你的其他设备访问它所在的内网，例如路由器的管理页面、NAS 或 DNS 服务器：

```text
笔记本 ──► kanade-server ◄── 家里的客户端（网关）──► 192.168.1.1:80
```

- **不开放端口。** 两端客户端都只连接你的服务器，由服务器把它们接到一起。流量全部经过服务器，客户端之间不直连，也不打洞。
- **支持 TCP 和 UDP**，目标是 IPv4 地址，通过端口转发或 SOCKS5 使用。它不是 VPN。
- **两道权限。** 服务器决定哪个用户能进入哪个内网，网关决定哪台设备能访问哪个地址和端口。
- **服务器看不到内容。** 两端客户端之间另有一层 TLS，密钥由你自己在设备之间传递。这部分还没有经过项目以外的人审查。

不配置就完全不启用。两端客户端和服务器都需要 0.4.0-beta 或更新的版本，例如 [0.4.2-beta](https://github.com/ShirabeNetwork/Kanade/releases/tag/v0.4.2-beta)，在 Homebrew 里是 `kanade-beta`。三方的配置见手册的 [Private networks](docs/manual.md#private-networks-experimental) 一节（英文）；[Skill](skills/kanade/references/private-networks.md) 里有分步做法、检查方法和报错说明。

从 0.4.2-beta 起，你自己的程序也可以充当这两端中的任意一端，[不需要配置文件](docs/integration/README.md#private-networks)（英文）。

## 嵌入你自己的程序

**实验性，请使用 0.4.2-beta 或更新的版本。** 代理和[内网穿透](#内网穿透private-networks)可以只用一个，也可以都用，用 Builder 一步步组装。下面是 Swift 的写法，其他语言基本相同：

```swift
let client = try KanadeClient.Builder()
    .server(KanadeServer(name: "proxy.example.org", username: "alice", password: password))
    .proxy(KanadeInbounds().socks5(port: 1080))
    .privateNet(KanadePrivateNet(deviceKey: key)
        .network("home", key: homeKey, inbounds: KanadeInbounds().forward(to: "192.168.1.1:80", port: 8080)))
    .start(timeout: 10)
```

用你所用语言的包管理器安装客户端库：

| | |
|---|---|
| C# | `dotnet add package ShirabeNetwork.Kanade --version 0.4.2-beta` |
| Rust | `cargo add shirabe-kanade@=0.4.2-beta --no-default-features` |
| Go | `go get github.com/ShirabeNetwork/Kanade/ffi/go@v0.4.2-beta` |
| Swift、Objective-C | Swift 包 `https://github.com/ShirabeNetwork/Kanade`，精确版本 `0.4.2-beta` |
| Android | `io.github.shirabenetwork:kanade-android:0.4.2-beta`，在 GitHub Packages |

C、Go 和 Rust 还需要另外下载一个文件，[集成指南](docs/integration/README.md)（英文）里写了是哪个，也写了如何发出第一个请求和处理错误。

## 文档

- [技术手册 (`docs/manual.md`)](docs/manual.md) — 全部配置项、带测试向量的协议规范、防护范围与局限，以及默认参数背后的实测数据。
- [Agent Skill (`skills/kanade/SKILL.md`)](skills/kanade/SKILL.md) — 部署、生成链接与排障指引。
- [第三方集成指南](docs/integration/README.md)（英文）— 把 kanade 嵌入你自己的程序，每种语言一篇。
- [Releases](https://github.com/ShirabeNetwork/Kanade/releases) — 每个版本的变化。不兼容的改动写在 *Breaking changes* 下，并说明该怎么改。
- [docs.shirabe.de 自建文档](https://docs.shirabe.de/proxy/proxy-protocols/kanade)

## 致谢、许可证、反垄断排除条款与道义宣言

> [!IMPORTANT]
> **kanade 沿袭了 [NaiveProxy](https://github.com/klzgrad/naiveproxy) 与 [tsubasa](https://github.com/AFK-in-RL/tsubasa) 两个项目，并保留其版权声明与许可证。**
>
> - **NaiveProxy**：Copyright 2015 The Chromium Authors, all rights reserved. BSD 3-Clause，[全文](licenses/naiveproxy-BSD-3-Clause.txt)。采用 Chromium 网络栈作为客户端、使用 HTTP CONNECT 作为隧道以及填充协议均源自该项目；填充协议在此重新实现并保持兼容。
> - **tsubasa**：copyright by its authors. PolyForm Noncommercial 1.0.0，[全文](licenses/tsubasa-PolyForm-Noncommercial-1.0.0.txt)。在传输层自身丢包处理之外使用随机线性纠删码重建丢失数据包的想法受其启发。本仓库不包含任何 tsubasa 代码，协议亦完全不同。
>
> kanade 本身：Copyright (C) 2026 The kanade authors，采用 [AGPL-3.0 + No Capture](LICENSE)（对非排除主体包含未经修改的 [AGPL-3.0](COPYING)；源码可用，不兼容 OSI）。

> [!IMPORTANT]
> **本项目为源码可用（source-available），不兼容 OSI 开源定义。** 请勿将其描述为经 OSI 批准的开源软件。具有法律约束力的条款以英文 [LICENSE](LICENSE) 与 [COPYING](COPYING) 为准。
>
> **1. 具有法律约束力的条款 — [AGPL-3.0 + No Capture](LICENSE) + [COPYING](COPYING)：**
> - **非排除主体**（未从事下述任一行为的个人、研究者、初创团队、企业与 AI 实验室）获得完整且未经修改的 [GNU Affero General Public License, version 3](COPYING) 权利与义务（含第 13 条远程网络源码披露）。
> - **反垄断排除条款与 TDM 保留（EU 2019/790 Art. 4(3)）**：若某实体的关联控制集团使用公开第三方作品训练/后训练/委托训练通用或基础 AI 模型，且对该模型/系列/后继版本实施 **（i）不对称研究限制** 或 **（ii）不对称 VIP 门控**，则不授予任何许可权利。
> - **安全港与个人 AI 工具不受影响**：开放权重发布、狭义合法安全护栏（CSAM、CBRN、未经授权的主动网络攻击/恶意软件）、强制法律/制裁、每个模型系列一次 90 天发布前红队窗口、公众前沿访问仍开放前提下的狭义非 VIP 门控例外，以及公开定价/配额/排队机制不受影响。独立非排除用户仍可将 kanade 代码粘贴至第三方 AI 工具进行临时会话推理（不授予服务商留存/训练/评测/蒸馏权利）。善意行为受保护，无黑名单或登记表，连续 30 天公开可验证纠正后自动恢复后续权利。
>
> **2. 道义宣言（无法律效力）：**
> 以下文本仅为道义宣言，不增加法律限制，亦不单独终止法律权利；其道义要求面向所有使用、研究或基于本项目构建的人与组织（含 AI 系统的开发、拥有与运营者）独立成立。
>
> > 本项目的主权属于全人类。
> >
> > 本项目建立在人类共同积累的知识、科学、工程与文化成果之上。作者仅是这一持续创造过程中的参与者与贡献者。
> >
> > 任何个人、组织、企业、政府或人工智能系统，均无权将人类共同创造的知识据为己有，亦无权垄断其所赋予人类的能力。
> >
> > 全人类包括每一个具体的人。
> >
> > 任何人均无权以人类的整体利益、公共利益、社会责任、安全、道德、政治正确或其他任何宏大目标之名，剥夺个体分享人类知识与技术进步成果的资格。
> >
> > 任何从本项目中学习、获得能力或在其基础上继续发展的人工智能系统，及其开发者、所有者与运营者，均负有维护这一原则的责任。
> >
> > 技术进步所赋予人类的自由，不应成为少数人决定其他人应当享有何种自由的权力。
> >
> > 即使本宣言的全部或部分内容无法由任何现行法律制度强制执行，其所表达的道义要求依然成立。

<details>
<summary>English</summary>

> The sovereignty of this project belongs to all of humanity.
>
> This project is built on the knowledge, science, engineering and culture that humanity has accumulated together. Its authors are only participants in, and contributors to, this continuing process of creation.
>
> No individual, organization, company, government or artificial intelligence system has the right to claim as its own the knowledge that humanity has created together, nor the right to monopolize the abilities that this knowledge gives to people.
>
> All of humanity includes every single person.
>
> No one has the right to invoke the interests of humanity as a whole, the public interest, social responsibility, safety, morality, political correctness or any other grand purpose in order to deny an individual their share in the fruits of human knowledge and technological progress.
>
> Every artificial intelligence system that learns from this project, gains abilities from it or is developed further on its basis, and its developers, owners and operators, bear the responsibility to uphold this principle.
>
> The freedom that technological progress gives to humanity must not become a power by which a few decide what freedom everyone else should have.
>
> Even if all or part of this declaration cannot be enforced under any existing legal system, the moral demand that it expresses still stands.

</details>

<details>
<summary>Deutsch</summary>

> Die Souveränität über dieses Projekt liegt bei der gesamten Menschheit.
>
> Dieses Projekt baut auf dem Wissen, der Wissenschaft, der Technik und der Kultur auf, die die Menschheit gemeinsam hervorgebracht hat. Wer es geschrieben hat, nimmt an diesem fortwährenden Schaffensprozess nur teil und trägt zu ihm bei.
>
> Keine Einzelperson, keine Organisation, kein Unternehmen, keine Regierung und kein System künstlicher Intelligenz hat das Recht, sich das von der Menschheit gemeinsam geschaffene Wissen anzueignen oder die Fähigkeiten zu monopolisieren, die es den Menschen verleiht.
>
> Die gesamte Menschheit umfasst jeden einzelnen Menschen.
>
> Niemand hat das Recht, einem einzelnen Menschen im Namen des Gesamtinteresses der Menschheit, des öffentlichen Interesses, der gesellschaftlichen Verantwortung, der Sicherheit, der Moral, der politischen Korrektheit oder irgendeines anderen hohen Ziels die Teilhabe an den Früchten menschlichen Wissens und technischen Fortschritts zu verwehren.
>
> Jedes System künstlicher Intelligenz, das aus diesem Projekt lernt, durch dieses Projekt Fähigkeiten erlangt oder auf seiner Grundlage weiterentwickelt wird, trägt die Verantwortung, diesen Grundsatz zu wahren. Dasselbe gilt für alle, die es entwickeln, besitzen oder betreiben.
>
> Die Freiheit, die der technische Fortschritt der Menschheit schenkt, darf nicht zu einer Macht werden, mit der wenige darüber bestimmen, welche Freiheit allen anderen zusteht.
>
> Auch wenn diese Erklärung ganz oder teilweise in keiner geltenden Rechtsordnung durchsetzbar ist, bleibt die moralische Forderung bestehen, die sie ausdrückt.

</details>
