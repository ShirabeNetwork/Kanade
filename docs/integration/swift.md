# kanade in Swift, on iOS and macOS

[All integrations](README.md) · **Experimental**

For iOS 15 or later and macOS 13 or later. Tested in a simulator and on a virtual iPhone with iOS 27, not yet on a real one.

## Install

In Xcode, *File › Add Package Dependencies…*, with the address `https://github.com/ShirabeNetwork/Kanade` and the exact version `0.4.2-beta`. Or in a `Package.swift`:

```swift
dependencies: [
    .package(url: "https://github.com/ShirabeNetwork/Kanade", exact: "0.4.2-beta"),
],
targets: [
    .target(name: "App", dependencies: [.product(name: "Kanade", package: "Kanade")]),
]
```

It brings two frameworks, `CKanade` and `Cronet`, which Xcode puts into your app and signs.

## Use it

One client for the whole app, and a `URLSession` that uses it. That needs iOS 17 or macOS 14, [see below](#before-ios-17-and-macos-14) for older ones.

```swift
import Foundation
import Kanade
import Network

@available(iOS 17, macOS 14, *)
final class Tunnel: @unchecked Sendable {
    // It blocks, so it has a queue of its own. Only that uses `client`.
    private let queue = DispatchQueue(label: "tunnel")
    private var client: KanadeClient?

    /// Throws a KanadeError if it does not start within 10 seconds.
    func start(password: String) async throws -> URLSession {
        try await withCheckedThrowingContinuation { done in
            queue.async {
                done.resume(with: Result { try self.restart(password: password) })
            }
        }
    }

    func stop() async {
        await withCheckedContinuation { done in
            queue.async {
                self.client?.stop()
                self.client = nil
                done.resume()
            }
        }
    }

    private func restart(password: String) throws -> URLSession {
        client?.stop()
        client = nil

        // Without a login, others on the same device could use the server.
        let login = UUID().uuidString
        let server = KanadeServer(name: "proxy.example.org", username: "alice", password: password)
        let client = try KanadeClient.Builder()
            .server(server)
            .proxy(KanadeInbounds().socks5(port: 0, username: "app", password: login))
            .start(timeout: 10)
        self.client = client

        let port = NWEndpoint.Port(integerLiteral: client.socks5Port(at: 0))
        let proxy = ProxyConfiguration(socksv5Proxy: .hostPort(host: "127.0.0.1", port: port))
        proxy.applyCredential(username: "app", password: login)
        let session = URLSessionConfiguration.ephemeral
        session.proxyConfigurations = [proxy]
        return URLSession(configuration: session)
    }
}
```

And a page through it:

```swift
func advice(_ error: KanadeError) -> String {
    switch error.code {
    case .argument, .configuration: "check the settings"
    case .listen: "the port is taken"
    case .libcronet: "install this app again"
    case .unreachable: "check the network and try again"
    case .refused: "check the user name and the password"
    default: "please report this" // .internal, and what later versions add
    }
}

@available(iOS 17, macOS 14, *)
func load(_ tunnel: Tunnel, password: String) async -> String {
    do {
        let session = try await tunnel.start(password: password)
        let (data, _) = try await session.data(from: URL(string: "https://example.com/")!)
        return String(decoding: data, as: UTF8.self)
    } catch let error as KanadeError {
        return "\(error.localizedDescription): \(advice(error))"
    } catch {
        return "The page did not load: \(error.localizedDescription)"
    }
}
```

`URLSession` never uses a proxy for `localhost` and `127.0.0.1`, so do not test with a website on the same computer.

### Before iOS 17 and macOS 14

`URLSession` has no setting for a SOCKS5 proxy there. If your app talks to one server, open a port that leads to it, and connect to `127.0.0.1` with `client.forwardPort(at: 0)`:

```swift
builder.proxy(KanadeInbounds().forward(to: "irc.example.net:6667", port: 0))
```

With HTTPS that does not work as it is, because the certificate is for another name than `127.0.0.1`. A library with SOCKS5 of its own, such as libcurl, does not have that problem.

### More settings

All of them are steps of the builder:

- `link("kanade://…")` takes the server from a link instead.
- `KanadeInbounds().forwardUDP(to:port:)` opens a port for UDP that leads to one target.
- `limits` says when to close connections, [see below](#memory-and-connections).
- `file` reads a configuration file of `kanade-client`. The other steps change it further.

### Private networks

[What they are, and what the server needs](README.md#private-networks). Each device makes a key at its first start:

```swift
let key = KanadePrivateNet.makeDeviceKey()          // a secret, for the keychain
let publicKey = KanadePrivateNet.publicKey(of: key) // for the other side
```

The visitor reaches the network through ports that lead into it:

```swift
let visitor = try KanadeClient.Builder()
    .server(server)
    .privateNet(KanadePrivateNet(deviceKey: key)
        .network("home", key: gatewayPublicKey, inbounds: KanadeInbounds().forward(to: "192.168.1.1:80", port: 0)))
    .start(timeout: 10)
let port = visitor.forwardPort(at: 0, network: "home") // the web page of the router
```

`http://127.0.0.1:<port>/` is then that page, for a `URLSession` without a proxy or a `WKWebView`, also before iOS 17. For `http://`, the app needs `NSAllowsLocalNetworking` under `NSAppTransportSecurity` in its `Info.plist`.

The gateway needs no ports, only the devices that may come in, and what each of them may reach:

```swift
let gateway = try KanadeClient.Builder()
    .server(server)
    .privateNet(KanadePrivateNet(deviceKey: key)
        .gateway(KanadeGateway(id: "home")
            .visitor("laptop", key: laptopPublicKey, allow: ["tcp://192.168.1.1:80", "udp://192.168.1.1:53"])))
    .start(timeout: 10)
```

A Mac is the better gateway, because [iOS stops apps in the background](#in-the-background-of-ios). Only the gateway talks to devices in the local network itself. iOS, and macOS from 15 on, ask the user before an app may do that; say why in `NSLocalNetworkUsageDescription` in its `Info.plist`.

## Errors

`start(timeout:)` and `check(timeout:)` throw a `KanadeError` with a `code`:

| Code | Meaning | What to do |
|---|---|---|
| `.argument` | A setting is not what it should be, such as a name instead of an IP address. | If the user typed it, ask again. |
| `.configuration` | A setting is missing or wrong. | The same. |
| `.listen` | The port is most likely taken. | Use port 0 and `socks5Port(at:)`. |
| `.libcronet` | libcronet is not there or does not start. | `Cronet.framework` is missing in the app. |
| `.unreachable` | The server does not answer, or has another certificate. | Try again later. |
| `.refused` | The server does not accept the login, or is no kanade server. | Ask for the login. Do not try again with the same one. |
| `.internal` | A mistake in the library. | Report it. |
| `.stopped` | The client has been stopped. | Start another one. |

After starting has failed, nothing is left running. If the client runs but a page does not load, `URLSession` throws its usual `URLError`.

An app that may start without a network passes 0 as the time. Then it does not ask the server, and the client connects when it is first needed. `check(timeout:)` asks at any time.

For more detail, take the log. The closure is called on several threads at once and must not call `KanadeClient`:

```swift
KanadeClient.setLogLevel(.info) { level, message in
    print("kanade \(level.rawValue): \(message)")
}
```

## While it runs

- A client connects again by itself after the network was gone or changed.
- `stop()` closes all connections and returns when that is done. All methods block and may be called on any thread; keep them off the main one.
- A client also ends when nothing refers to it any more.

### Memory and connections

[What takes memory, and what the limits do](README.md#memory-and-connections). iOS says how much a process may use, and a client keeps to that by itself: it closes quiet connections long before iOS would end your app or your extension. You can set less, and other limits:

```swift
let limits = KanadeLimits()
limits.memory = 40 << 20    // of the whole process, in bytes
limits.connections = 200
limits.idleTimeout = 600    // seconds
builder.limits(limits)
```

`client.statistics` says how many connections and UDP flows are open, how much memory the process uses, and what its limit is.

iOS also tells every process when the whole phone needs memory. That is the moment to close what is not in use:

```swift
let pressure = DispatchSource.makeMemoryPressureSource(eventMask: [.warning, .critical], queue: queue)
pressure.setEventHandler { [weak self] in
    // Quiet for a minute, or everything.
    let closed = self?.client?.releaseConnections(quietFor: pressure.data.contains(.critical) ? 0 : 60)
    print("closed \(closed ?? 0) connections")
}
pressure.resume()
```

In `Tunnel` above, this belongs into `restart`, and `pressure` into a property next to `client`. `releaseConnections(quietFor:)` returns when the memory is free, usually after some milliseconds and at most after about a second.

### In the background of iOS

iOS suspends an app soon after it goes to the background, and takes its ports away, at the latest when the phone is locked. The client does not notice, and its port stays dead when the app comes back. So start it again whenever the app has been in the background, and use the new session:

```swift
.onChange(of: scenePhase) { _, phase in
    switch phase {
    case .background: wasInBackground = true
    case .active where wasInBackground:
        wasInBackground = false
        Task { session = try? await tunnel.start(password: password) }
    default: break
    }
}
```

A client that has to go on while the app is in the background or the phone is locked belongs into a Network Extension, a packet tunnel provider, which iOS does not suspend. It needs a paid Apple developer account, a target of its own with the capability *Network Extensions*, and the user has to allow a VPN.

```swift
import Kanade
import NetworkExtension

final class PacketTunnelProvider: NEPacketTunnelProvider {
    private var client: KanadeClient?

    override func startTunnel(options: [String: NSObject]?) async throws {
        let settings = (protocolConfiguration as? NETunnelProviderProtocol)?.providerConfiguration ?? [:]
        let link = settings["link"] as? String ?? ""
        let login = settings["login"] as? String ?? ""
        client = try KanadeClient.Builder()
            .link(link)
            .proxy(KanadeInbounds().socks5(port: 0, username: "app", password: login))
            .start(timeout: 10)

        // A VPN that routes nothing: only an address, and a route to another one.
        let network = NEPacketTunnelNetworkSettings(tunnelRemoteAddress: "127.0.0.1")
        network.ipv4Settings = NEIPv4Settings(addresses: ["198.18.0.1"], subnetMasks: ["255.255.255.255"])
        network.ipv4Settings?.includedRoutes = [NEIPv4Route(destinationAddress: "198.18.0.2", subnetMask: "255.255.255.255")]
        try await setTunnelNetworkSettings(network)
    }

    override func stopTunnel(with reason: NEProviderStopReason) async {
        client?.stop()
    }

    /// Tells the app the port. The message must not be empty, or nothing arrives here.
    override func handleAppMessage(_ message: Data) async -> Data? {
        client.map { Data("\($0.socks5Port(at: 0))".utf8) }
    }
}
```

The app puts a `kanade://` link and a login for the SOCKS5 proxy into `providerConfiguration`, asks for the port with `NETunnelProviderSession.sendProviderMessage`, and uses it as above. [The complete example](../../ffi/objc/app), in Objective-C, does this from the app's side too. On the virtual iPhone it reached its server all the time while that was locked for five minutes, with 4 MB of memory, and at most 12 MB with 32 downloads at once. iOS ends such an extension at 50 MB.

This is not yet a VPN for the whole phone. For that, something of yours has to read the packets from `packetFlow` and turn them into connections to the SOCKS5 proxy, and it has to fit into the same memory.

## Ship it

- **Privacy manifest.** The two frameworks use the time since the start of the system and the times of files, and have no manifests of their own yet. An app for the App Store has to give the reasons, in its `PrivacyInfo.xcprivacy`:

  ```xml
  <key>NSPrivacyAccessedAPITypes</key>
  <array>
      <dict>
          <key>NSPrivacyAccessedAPIType</key>
          <string>NSPrivacyAccessedAPICategorySystemBootTime</string>
          <key>NSPrivacyAccessedAPITypeReasons</key>
          <array><string>35F9.1</string></array>
      </dict>
      <dict>
          <key>NSPrivacyAccessedAPIType</key>
          <string>NSPrivacyAccessedAPICategoryFileTimestamp</string>
          <key>NSPrivacyAccessedAPITypeReasons</key>
          <array><string>C617.1</string></array>
      </dict>
  </array>
  ```

  No app with kanade has been through the review of the App Store yet.
- **Licences.** Your app has to pass on those in `licenses/` of [`libkanade-0.4.2-beta-ios-arm64.tar.gz`](https://github.com/ShirabeNetwork/Kanade/releases/tag/v0.4.2-beta).

## When it does not work

| What you see | Why |
|---|---|
| `artifact … does not match the checksum` | Something changed the download on its way. Empty the package cache in Xcode. |
| `Library not loaded: @rpath/Cronet.framework` | The app does not contain the framework. Let the app itself depend on the package, not only a framework of yours. |
| Pages load, but not through the proxy | They are on `localhost`, or go through `URLSession.shared` instead of your session. |
| Everything fails after the app was in the background | It still uses the old client or the old session, see above. |
| The app gets no answer from the extension | The message is empty, or an extension of an older version still runs. Stop the VPN first. |
| `.unreachable` though the server runs | It needs UDP, by default to port 443. Some networks block that. |
