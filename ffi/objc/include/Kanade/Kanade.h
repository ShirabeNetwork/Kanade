/*
 * A kanade client inside of an app, for Objective-C and Swift.
 *
 * Experimental: this may still change in incompatible ways before 1.0.
 *
 * All methods block, so do not call them on the main thread, and may be called
 * on any other.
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

/// A SOCKS5 proxy for TCP and UDP.
NS_SWIFT_NAME(KanadeSocks5)
@interface KNDSocks5 : NSObject <NSCopying>
/// The IP address to listen on, 127.0.0.1 by default. Everybody who can reach it can use the
/// server; on a Mac also the other programs and users.
@property (nonatomic, copy) NSString *address;
/// 0, the default, lets the system choose, see -[KNDClient socks5PortAtIndex:].
@property (nonatomic) uint16_t port;
/// With a user name and a password, applications have to log in.
@property (nonatomic, copy, nullable) NSString *username;
@property (nonatomic, copy, nullable) NSString *password;

- (instancetype)initWithPort:(uint16_t)port;
@end

/// A port that leads to one target.
NS_SWIFT_NAME(KanadeForward)
@interface KNDForward : NSObject <NSCopying>
/// 127.0.0.1 by default.
@property (nonatomic, copy) NSString *address;
@property (nonatomic) uint16_t port;
/// A name or an address with a port as the server sees it, such as "example.net:22".
@property (nonatomic, copy) NSString *target;

- (instancetype)initWithPort:(uint16_t)port target:(NSString *)target NS_DESIGNATED_INITIALIZER;
- (instancetype)init NS_UNAVAILABLE;
@end

/// For a device with little memory. A client that comes to a limit closes connections and UDP flows,
/// those that have been quiet the longest first, and applications see that they have been cut. 0, the
/// default, leaves what the file says, or else no limit, except that iOS sets one for the memory.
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

/// What a client needs: a server, from any of `file`, `link` and `server`, and something to listen on.
NS_SWIFT_NAME(KanadeConfiguration)
@interface KNDConfiguration : NSObject <NSCopying>
/// A configuration file of kanade-client. This is the only way to private networks for now. The
/// other settings change it further.
@property (nonatomic, copy, nullable) NSURL *file;
/// A kanade:// link with a server.
@property (nonatomic, copy, nullable) NSString *link;
@property (nonatomic, copy, nullable) KNDServer *server;
/// A `KNDLoss`. nil, the default, is what the file or the link says, or else `KNDLossB2on`.
@property (nonatomic, copy, nullable) NSNumber *loss;
@property (nonatomic, copy) KNDLimits *limits;
/// The libcronet library, by default the one that comes with this package. It becomes a part of
/// the process, so never take the path from somebody you do not trust.
@property (nonatomic, copy, nullable) NSURL *libcronet;
@property (nonatomic, copy) NSArray<KNDSocks5 *> *socks5;
@property (nonatomic, copy) NSArray<KNDForward *> *forward;
/// The same for UDP.
@property (nonatomic, copy) NSArray<KNDForward *> *forwardUDP;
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

/// A running client. It ends when it is stopped or deallocated. iOS suspends apps in the
/// background and takes their ports away, so stop it there and start it again afterwards, or run
/// it in a packet tunnel extension.
NS_SWIFT_NAME(KanadeClient) NS_SWIFT_SENDABLE
@interface KNDClient : NSObject

/// The version of the library.
@property (class, nonatomic, readonly) NSString *version;

/// Start a client and see that the server answers and accepts the login, for up to `timeout`
/// seconds. With 0 it does not ask the server; the client then connects when an application first
/// needs it. A client connects again by itself whenever the network comes back.
- (nullable instancetype)initWithConfiguration:(KNDConfiguration *)configuration
                                       timeout:(NSTimeInterval)timeout
                                         error:(NSError **)error NS_DESIGNATED_INITIALIZER;
- (instancetype)init NS_UNAVAILABLE;

/// Whether the server answers and accepts the login now.
- (BOOL)checkWithTimeout:(NSTimeInterval)timeout error:(NSError **)error NS_SWIFT_NAME(check(timeout:));

/// The port of the listener with this index in the configuration, 0 if there is none.
- (uint16_t)socks5PortAtIndex:(NSUInteger)index NS_SWIFT_NAME(socks5Port(at:));
- (uint16_t)forwardPortAtIndex:(NSUInteger)index NS_SWIFT_NAME(forwardPort(at:));
- (uint16_t)forwardUDPPortAtIndex:(NSUInteger)index NS_SWIFT_NAME(forwardUDPPort(at:));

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

NS_ASSUME_NONNULL_END
