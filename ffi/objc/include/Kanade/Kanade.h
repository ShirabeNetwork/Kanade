/*
 * A kanade client inside of an app, for Objective-C and Swift.
 *
 *     let client = try KanadeClient.Builder()
 *         .server(KanadeServer(name: "proxy.example.org", username: "alice", password: password))
 *         .proxy(KanadeInbounds().socks5(port: 1080))
 *         .start(timeout: 10)
 *
 * Experimental: this may still change in incompatible ways before 1.0.
 *
 * All methods of a client block, so do not call them on the main thread, and may
 * be called on any other.
 */
#import <Foundation/Foundation.h>

NS_ASSUME_NONNULL_BEGIN

/// What makes uploads survive packet loss.
typedef NS_ENUM(int32_t, KNDLoss) {
    KNDLossB2on NS_SWIFT_NAME(b2on) = 0,
    KNDLossB2onRecovery NS_SWIFT_NAME(b2onRecovery) = 1,
} NS_SWIFT_NAME(KanadeLoss);

/// A server and a login.
NS_SWIFT_NAME(KanadeServer)
@interface KNDServer : NSObject <NSCopying>
/// Its domain name, which is also the name in its certificate.
@property (nonatomic, copy) NSString *name;
/// 443 by default.
@property (nonatomic) uint16_t port;
@property (nonatomic, copy) NSString *username;
@property (nonatomic, copy) NSString *password;
/// Connect to this address instead of resolving the name.
@property (nonatomic, copy, nullable) NSString *ip;
/// The name in the certificate, for a server that is reached at another one, such as a relay.
@property (nonatomic, copy, nullable) NSString *sni;
/// A PEM file with the only root certificates to trust.
@property (nonatomic, copy, nullable) NSURL *ca;

- (instancetype)initWithName:(NSString *)name username:(NSString *)username password:(NSString *)password NS_DESIGNATED_INITIALIZER;
- (instancetype)init NS_UNAVAILABLE;
@end

/// Ports of this device for its applications. What they lead to depends on where these are given: to
/// -[KNDClientBuilder proxy:] or to -[KNDPrivateNet network:key:inbounds:].
///
/// They are at 127.0.0.1 unless there is an `address`. Everybody who can reach it can use the port; on
/// a Mac also the other programs and users. Port 0 lets the system choose, see
/// -[KNDClient socks5PortAtIndex:].
NS_SWIFT_NAME(KanadeInbounds)
@interface KNDInbounds : NSObject <NSCopying>
/// A SOCKS5 proxy for TCP and UDP.
- (instancetype)socks5WithPort:(uint16_t)port NS_SWIFT_NAME(socks5(port:));
/// With a user name and a password, applications have to log in.
- (instancetype)socks5WithPort:(uint16_t)port username:(nullable NSString *)username password:(nullable NSString *)password NS_SWIFT_NAME(socks5(port:username:password:));
- (instancetype)socks5WithPort:(uint16_t)port address:(NSString *)address username:(nullable NSString *)username password:(nullable NSString *)password NS_SWIFT_NAME(socks5(port:address:username:password:));

/// A TCP port that leads to one target: a name or an address with a port as the server sees it, such
/// as "example.net:22", or an IPv4 address in a private network.
- (instancetype)forwardTo:(NSString *)target port:(uint16_t)port NS_SWIFT_NAME(forward(to:port:));
- (instancetype)forwardTo:(NSString *)target port:(uint16_t)port address:(NSString *)address NS_SWIFT_NAME(forward(to:port:address:));
/// The same for UDP.
- (instancetype)forwardUDPTo:(NSString *)target port:(uint16_t)port NS_SWIFT_NAME(forwardUDP(to:port:));
- (instancetype)forwardUDPTo:(NSString *)target port:(uint16_t)port address:(NSString *)address NS_SWIFT_NAME(forwardUDP(to:port:address:));
@end

/// Who may come into the network that this device is in. Nobody at first.
NS_SWIFT_NAME(KanadeGateway)
@interface KNDGateway : NSObject <NSCopying>
/// The ID is what the server and visitors call it: up to 63 lowercase letters, digits and hyphens.
- (instancetype)initWithID:(NSString *)identifier NS_SWIFT_NAME(init(id:)) NS_DESIGNATED_INITIALIZER;
- (instancetype)init NS_UNAVAILABLE;
/// Let the device with this public key reach what the rules allow, and nothing else. A rule is a
/// protocol, an IPv4 address or network, and a port or *, such as "tcp://192.168.1.1:80" or
/// "udp://192.168.1.16/28:*". The name is for the log.
- (instancetype)visitor:(NSString *)name key:(NSString *)key allow:(NSArray<NSString *> *)rules;
@end

/// What a client has to do with private networks: visit them, or let others into the one that this
/// device is in. No port to the outside is open for that; both sides only connect to the server, which
/// has to allow it.
NS_SWIFT_NAME(KanadePrivateNet)
@interface KNDPrivateNet : NSObject <NSCopying>
/// The key is from `newDeviceKey`. It is how others recognize this device.
- (instancetype)initWithDeviceKey:(NSString *)deviceKey NS_DESIGNATED_INITIALIZER;
- (instancetype)init NS_UNAVAILABLE;
/// Visit the network behind the gateway with this ID and this public key. Everything that arrives at
/// the inbounds goes into it, and nothing to the internet.
- (instancetype)network:(NSString *)identifier key:(NSString *)key inbounds:(KNDInbounds *)inbounds;
/// Let others into the network that this device is in.
- (instancetype)gateway:(KNDGateway *)gateway;

/// Make a key. It is a secret: make it once for each device and keep it in the keychain.
+ (NSString *)makeDeviceKey;
/// The half of a device key that others need to know this device. nil if it is not a device key.
+ (nullable NSString *)publicKeyOf:(NSString *)deviceKey NS_SWIFT_NAME(publicKey(of:));
@end

/// For a device with little memory. A client that comes to a limit closes connections and UDP flows,
/// those that have been quiet the longest first, and applications see that they have been cut. 0, the
/// default, leaves what a file says, or else no limit, except that iOS sets one for the memory.
NS_SWIFT_NAME(KanadeLimits)
@interface KNDLimits : NSObject <NSCopying>
/// The most TCP connections and UDP flows at once. One more takes the place of a quiet one, or is
/// refused if there is none.
@property (nonatomic) uint32_t connections;
/// Close those without a byte in either direction for this many seconds.
@property (nonatomic) NSTimeInterval idleTimeout;
/// What the process may use, in bytes, at least 16 MiB. This is about everything in it, but only
/// connections can be closed.
@property (nonatomic) uint64_t memory;
@end

FOUNDATION_EXPORT NSErrorDomain const KNDErrorDomain;

/// What went wrong. The description of an error is for people, never contains the password, and may
/// change.
typedef NS_ERROR_ENUM(KNDErrorDomain, KNDError) {
    /// A setting is not what it should be.
    KNDErrorArgument = 1,
    /// A setting is missing or wrong.
    KNDErrorConfiguration = 2,
    /// It cannot listen, most likely because the port is taken.
    KNDErrorListen = 3,
    /// libcronet is not there or does not start.
    KNDErrorLibcronet = 4,
    /// The server does not answer or has another certificate.
    KNDErrorUnreachable = 5,
    /// The server does not accept the login or is not a kanade server. Servers do not tell which.
    KNDErrorRefused = 6,
    /// A mistake in the library.
    KNDErrorInternal = 7,
    /// The client has been stopped.
    KNDErrorStopped = 100,
} NS_SWIFT_NAME(KanadeError);

typedef NS_ENUM(int32_t, KNDLogLevel) {
    KNDLogLevelError = 1,
    KNDLogLevelWarn = 2,
    KNDLogLevelInfo = 3,
    /// Names the targets that applications connect to.
    KNDLogLevelDebug = 4,
} NS_SWIFT_NAME(KanadeLogLevel);

/// What a client does and holds at the moment.
NS_SWIFT_NAME(KanadeStatistics) NS_SWIFT_SENDABLE
@interface KNDStatistics : NSObject
/// Open TCP connections of applications.
@property (nonatomic, readonly) uint64_t connections;
/// Open UDP flows.
@property (nonatomic, readonly) uint64_t flows;
/// The memory in the buffers of both. What Chromium has received and an application has not taken yet
/// is not in here.
@property (nonatomic, readonly) uint64_t buffered;
/// Bytes that applications have sent and got since the start.
@property (nonatomic, readonly) uint64_t sent;
@property (nonatomic, readonly) uint64_t received;
/// Connections and flows that a limit or -[KNDClient releaseConnectionsQuietFor:] has closed.
@property (nonatomic, readonly) uint64_t closed;
/// Those that a limit has kept from opening.
@property (nonatomic, readonly) uint64_t refused;
/// What the whole process uses, as the system counts it, and how much that may become, from the
/// configuration or from iOS. 0 if it is not known.
@property (nonatomic, readonly) uint64_t memory;
@property (nonatomic, readonly) uint64_t memoryLimit;

- (instancetype)init NS_UNAVAILABLE;
@end

/// A running client, from `KNDClientBuilder`. It ends when it is stopped or deallocated. iOS suspends apps in the
/// background and takes their ports away, so stop it there and start it again afterwards, or run
/// it in a packet tunnel extension.
NS_SWIFT_NAME(KanadeClient) NS_SWIFT_SENDABLE
@interface KNDClient : NSObject

/// The version of the library.
@property (class, nonatomic, readonly) NSString *version;

- (instancetype)init NS_UNAVAILABLE;

/// Whether the server answers and accepts the login now.
- (BOOL)checkWithTimeout:(NSTimeInterval)timeout error:(NSError **)error NS_SWIFT_NAME(check(timeout:));

/// The port of the inbound with this index among those of its kind that the proxy has, in the order in
/// which they were added. 0 if there is none.
- (uint16_t)socks5PortAtIndex:(NSUInteger)index NS_SWIFT_NAME(socks5Port(at:));
- (uint16_t)forwardPortAtIndex:(NSUInteger)index NS_SWIFT_NAME(forwardPort(at:));
- (uint16_t)forwardUDPPortAtIndex:(NSUInteger)index NS_SWIFT_NAME(forwardUDPPort(at:));

/// The same for what leads into the private network with this ID.
- (uint16_t)socks5PortAtIndex:(NSUInteger)index network:(NSString *)identifier NS_SWIFT_NAME(socks5Port(at:network:));
- (uint16_t)forwardPortAtIndex:(NSUInteger)index network:(NSString *)identifier NS_SWIFT_NAME(forwardPort(at:network:));
- (uint16_t)forwardUDPPortAtIndex:(NSUInteger)index network:(NSString *)identifier NS_SWIFT_NAME(forwardUDPPort(at:network:));

/// This is quick. All of it is 0 once the client has been stopped.
@property (nonatomic, readonly) KNDStatistics *statistics;

/// Close the TCP connections and UDP flows without a byte in either direction for this many seconds,
/// or all of them with 0, and return how many there were. This is for when the system says that memory
/// is low; when it returns, theirs is free. Applications see connections that were cut and usually open
/// new ones: the ports stay open, and so does the connection to the server.
- (NSUInteger)releaseConnectionsQuietFor:(NSTimeInterval)seconds NS_SWIFT_NAME(releaseConnections(quietFor:));

/// End the client. When this returns, its ports are free and all its connections are closed.
- (void)stop;

/// Hand every message up to `level` to `handler`, for all clients. nil, the default, logs nothing.
/// The handler is called on several threads at once, must return soon and must not call this class.
+ (void)setLogLevel:(KNDLogLevel)level handler:(nullable void (NS_SWIFT_SENDABLE ^)(KNDLogLevel level, NSString *message))handler;

@end

/// Puts a client together. Every step is optional, but there must be a server, from `server:` or
/// `link:`, and something to do: a proxy or a private network. What is wrong with the settings,
/// `startWithTimeout:error:` says.
NS_SWIFT_NAME(KanadeClient.Builder)
@interface KNDClientBuilder : NSObject
- (instancetype)server:(KNDServer *)server;
/// Take the server from a kanade:// link.
- (instancetype)link:(NSString *)link;
/// Lead applications through the server to the internet.
- (instancetype)proxy:(KNDInbounds *)inbounds;
/// Visit private networks, or let others into this one.
- (instancetype)privateNet:(KNDPrivateNet *)net;
/// `KNDLossB2on` by default.
- (instancetype)loss:(KNDLoss)loss;
/// When to close connections.
- (instancetype)limits:(KNDLimits *)limits;
/// The libcronet library, by default the one that comes with this package. It becomes a part of the
/// process, so never take the path from somebody you do not trust.
- (instancetype)libcronet:(nullable NSURL *)library;
/// Read a configuration file of the program kanade-client first. All other steps change it further.
- (instancetype)file:(NSURL *)file;

/// Start a client and see that the server answers and accepts the login, for up to `timeout`
/// seconds. With 0 it does not ask the server; the client then connects when an application first
/// needs it. A client connects again by itself whenever the network comes back.
- (nullable KNDClient *)startWithTimeout:(NSTimeInterval)timeout error:(NSError **)error NS_SWIFT_NAME(start(timeout:));
@end

NS_ASSUME_NONNULL_END
