import CryptoKit
import Foundation
import Kanade
import Network
import XCTest

/// What an app does with the package. scripts/ffi.py passes the settings.
final class ClientTests: XCTestCase {
    private func get(_ name: String) throws -> String {
        guard let value = ProcessInfo.processInfo.environment[name] else {
            throw XCTSkip("scripts/ffi.py runs this")
        }
        return value
    }

    private func builder(password: String? = nil) throws -> KanadeClient.Builder {
        let server = try KanadeServer(
            name: get("KANADE_SERVER"),
            username: get("KANADE_USERNAME"),
            password: password ?? get("KANADE_PASSWORD")
        )
        server.port = try XCTUnwrap(UInt16(get("KANADE_PORT")))
        server.ip = try get("KANADE_IP")
        server.ca = try URL(fileURLWithPath: get("KANADE_CA"))
        return KanadeClient.Builder().server(server)
    }

    private func website() throws -> String {
        let website = try XCTUnwrap(URL(string: get("KANADE_TEST_URL")))
        return try "\(XCTUnwrap(website.host)):\(XCTUnwrap(website.port))"
    }

    /// With a port that leads to the website.
    private func client() throws -> KanadeClient {
        try builder().proxy(KanadeInbounds().forward(to: website(), port: 0)).start(timeout: 20)
    }

    private func download(from port: UInt16) async throws -> String {
        let url = try XCTUnwrap(URL(string: "http://127.0.0.1:\(port)/"))
        let (data, _) = try await URLSession(configuration: .ephemeral).data(from: url)
        return SHA256.hash(data: data).map { String(format: "%02x", $0) }.joined()
    }

    func testDownloadsAndStartsAgain() async throws {
        for _ in 0..<5 {
            let client = try client()
            let digest = try await download(from: client.forwardPort(at: 0))
            XCTAssertEqual(digest, try get("KANADE_TEST_SHA256"))
            client.stop()
            XCTAssertThrowsError(try client.check(timeout: 1)) {
                XCTAssertEqual(($0 as? KanadeError)?.code, .stopped)
            }
        }
    }

    func testVisitsAPrivateNetwork() async throws {
        let (home, laptop) = (KanadePrivateNet.makeDeviceKey(), KanadePrivateNet.makeDeviceKey())
        let homeKey = try XCTUnwrap(KanadePrivateNet.publicKey(of: home))
        let laptopKey = try XCTUnwrap(KanadePrivateNet.publicKey(of: laptop))
        XCTAssertNil(KanadePrivateNet.publicKey(of: "no key"))
        let gateway = try builder()
            .privateNet(KanadePrivateNet(deviceKey: home)
                .gateway(KanadeGateway(id: "home").visitor("laptop", key: laptopKey, allow: ["tcp://\(website())"])))
            .start(timeout: 20)
        let visitor = try builder()
            .proxy(KanadeInbounds().socks5(port: 0))
            .privateNet(KanadePrivateNet(deviceKey: laptop)
                .network("home", key: homeKey, inbounds: KanadeInbounds().forward(to: website(), port: 0)))
            .start(timeout: 20)
        XCTAssertNotEqual(visitor.socks5Port(at: 0), 0)
        XCTAssertEqual(visitor.socks5Port(at: 0, network: "home"), 0)
        XCTAssertEqual(visitor.forwardPort(at: 0), 0)
        // The gateway tells the server that it is there after it has started.
        var digest: String?
        for _ in 0..<100 where digest == nil {
            digest = try? await download(from: visitor.forwardPort(at: 0, network: "home"))
            if digest == nil {
                try await Task.sleep(nanoseconds: 100_000_000)
            }
        }
        XCTAssertEqual(digest, try get("KANADE_TEST_SHA256"))
        visitor.stop()
        gateway.stop()
    }

    /// Only that this is how it is done: a session never takes a proxy to 127.0.0.1.
    @available(iOS 17, macOS 14, *)
    func testGivesASessionTheProxy() throws {
        let client = try builder().proxy(KanadeInbounds().socks5(port: 0)).start(timeout: 20)
        let port = NWEndpoint.Port(integerLiteral: client.socks5Port(at: 0))
        let session = URLSessionConfiguration.ephemeral
        session.proxyConfigurations = [ProxyConfiguration(socksv5Proxy: .hostPort(host: "127.0.0.1", port: port))]
        XCTAssertEqual(session.proxyConfigurations.count, 1)
        XCTAssertNotEqual(port, 0)
    }

    func testSaysWhatIsWrong() throws {
        let proxy = KanadeInbounds().socks5(port: 0)
        let key = KanadePrivateNet.makeDeviceKey()
        for (builder, code) in try [
            (KanadeClient.Builder(), KanadeError.configuration),
            (KanadeClient.Builder().link("kanade://nobody"), .configuration),
            (builder(), .configuration),
            (builder().proxy(KanadeInbounds().forward(to: "nowhere", port: 0)), .argument),
            (builder().privateNet(KanadePrivateNet(deviceKey: "no key")), .argument),
            (builder().privateNet(KanadePrivateNet(deviceKey: key).gateway(KanadeGateway(id: "My home"))), .configuration),
            (builder(password: "wrong").proxy(proxy), .refused),
        ] {
            XCTAssertThrowsError(try builder.start(timeout: 20)) {
                XCTAssertEqual(($0 as? KanadeError)?.code, code)
            }
        }
    }

    func testReleasesWhatIsOpen() async throws {
        let limits = KanadeLimits()
        limits.connections = 100
        limits.idleTimeout = 300
        limits.memory = 4 << 30
        let client = try builder()
            .proxy(KanadeInbounds().forward(to: website(), port: 0))
            .limits(limits)
            .start(timeout: 20)
        let port = NWEndpoint.Port(integerLiteral: client.forwardPort(at: 0))
        let connection = NWConnection(host: "127.0.0.1", port: port, using: .tcp)
        connection.start(queue: .global())
        // The start of an answer that is larger than all buffers.
        connection.send(content: Data("GET / HTTP/1.0\r\n\r\n".utf8), completion: .idempotent)
        let start: Data? = await withCheckedContinuation { done in
            connection.receive(minimumIncompleteLength: 100, maximumLength: 100) { data, _, _, _ in done.resume(returning: data) }
        }
        XCTAssertEqual(start?.count, 100)

        let statistics = client.statistics
        XCTAssertEqual(statistics.connections, 1)
        XCTAssertEqual(statistics.sent, 18)
        XCTAssertGreaterThan(statistics.memory, 0)
        // iOS may say less, but not in a simulator.
        XCTAssertEqual(statistics.memoryLimit, 4 << 30)
        XCTAssertEqual(client.releaseConnections(quietFor: 60), 0)
        XCTAssertEqual(client.releaseConnections(quietFor: 0), 1)
        XCTAssertEqual(client.statistics.connections, 0)
        XCTAssertEqual(client.statistics.closed, 1)
        XCTAssertNoThrow(try client.check(timeout: 5))
        connection.cancel()
        client.stop()
        XCTAssertEqual(client.statistics.memory, 0)
        XCTAssertEqual(client.releaseConnections(quietFor: 0), 0)
    }

    func testStopsWhileInUse() throws {
        final class Lines: @unchecked Sendable {
            let lock = NSLock()
            var count = 0
        }
        let lines = Lines()
        KanadeClient.setLogLevel(.debug) { _, message in
            XCTAssertFalse(message.isEmpty)
            lines.lock.withLock { lines.count += 1 }
        }
        let client = try client()
        let group = DispatchGroup()
        for _ in 0..<8 {
            Thread.detachNewThread {
                group.enter()
                while (try? client.check(timeout: 5)) != nil {}
                group.leave()
            }
        }
        Thread.sleep(forTimeInterval: 0.2)
        client.stop()
        client.stop()
        group.wait()
        KanadeClient.setLogLevel(.debug, handler: nil)
        XCTAssertGreaterThan(lines.lock.withLock { lines.count }, 0)
    }
}
