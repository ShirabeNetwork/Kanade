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

    private func configuration(password: String? = nil) throws -> KanadeConfiguration {
        let server = try KanadeServer(
            name: get("KANADE_SERVER"),
            username: get("KANADE_USERNAME"),
            password: password ?? get("KANADE_PASSWORD")
        )
        server.port = try XCTUnwrap(UInt16(get("KANADE_PORT")))
        server.ip = try get("KANADE_IP")
        server.ca = try URL(fileURLWithPath: get("KANADE_CA"))
        let configuration = KanadeConfiguration()
        configuration.server = server
        let website = try XCTUnwrap(URL(string: get("KANADE_TEST_URL")))
        configuration.forward = try [KanadeForward(port: 0, target: "\(XCTUnwrap(website.host)):\(XCTUnwrap(website.port))")]
        return configuration
    }

    func testDownloadsAndStartsAgain() async throws {
        for _ in 0..<5 {
            let client = try KanadeClient(configuration: configuration(), timeout: 20)
            let url = try XCTUnwrap(URL(string: "http://127.0.0.1:\(client.forwardPort(at: 0))/"))
            let (data, _) = try await URLSession(configuration: .ephemeral).data(from: url)
            let digest = SHA256.hash(data: data).map { String(format: "%02x", $0) }.joined()
            XCTAssertEqual(digest, try get("KANADE_TEST_SHA256"))
            client.stop()
            XCTAssertThrowsError(try client.check(timeout: 1)) {
                XCTAssertEqual(($0 as? KanadeError)?.code, .stopped)
            }
        }
    }

    /// Only that this is how it is done: a session never takes a proxy to 127.0.0.1.
    @available(iOS 17, macOS 14, *)
    func testGivesASessionTheProxy() throws {
        let configuration = try configuration()
        configuration.socks5 = [KanadeSocks5(port: 0)]
        let client = try KanadeClient(configuration: configuration, timeout: 20)
        let port = NWEndpoint.Port(integerLiteral: client.socks5Port(at: 0))
        let session = URLSessionConfiguration.ephemeral
        session.proxyConfigurations = [ProxyConfiguration(socksv5Proxy: .hostPort(host: "127.0.0.1", port: port))]
        XCTAssertEqual(session.proxyConfigurations.count, 1)
        XCTAssertNotEqual(port, 0)
    }

    func testSaysWhatIsWrong() throws {
        let link = KanadeConfiguration()
        link.link = "kanade://nobody"
        let port = try configuration()
        port.forward = [KanadeForward(port: 0, target: "nowhere")]
        for (configuration, code) in try [
            (KanadeConfiguration(), KanadeError.configuration),
            (link, .configuration),
            (port, .argument),
            (configuration(password: "wrong"), .refused),
        ] {
            XCTAssertThrowsError(try KanadeClient(configuration: configuration, timeout: 20)) {
                XCTAssertEqual(($0 as? KanadeError)?.code, code)
            }
        }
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
        let client = try KanadeClient(configuration: configuration(), timeout: 20)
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
