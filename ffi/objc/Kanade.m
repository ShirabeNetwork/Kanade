#import "Kanade/Kanade.h"

#import <math.h>
#import <pthread.h>
#if __has_include(<CKanade/kanade.h>)
#import <CKanade/kanade.h>
#else
#import "kanade.h"
#endif

#if !__has_feature(objc_arc)
#error "This needs ARC."
#endif

NSErrorDomain const KNDErrorDomain = @"io.github.shirabenetwork.kanade";

@implementation KNDServer

- (instancetype)initWithName:(NSString *)name username:(NSString *)username password:(NSString *)password {
    if ((self = [super init])) {
        _name = [name copy];
        _port = 443;
        _username = [username copy];
        _password = [password copy];
    }
    return self;
}

- (id)copyWithZone:(NSZone *)zone {
    KNDServer *copy = [[[self class] allocWithZone:zone] initWithName:_name username:_username password:_password];
    copy.port = _port;
    copy.ip = _ip;
    copy.sni = _sni;
    copy.ca = _ca;
    return copy;
}

@end

/// What adds one setting, and whether it worked.
typedef BOOL (^KNDStep)(kanade_config *config, NSError **error);
/// The same for an inbound, which leads into a network unless that is NULL.
typedef BOOL (^KNDInbound)(kanade_config *config, const char *network, NSError **error);

static BOOL fail(NSError **error, NSInteger code, NSString *message) {
    if (error) {
        *error = [NSError errorWithDomain:KNDErrorDomain code:code userInfo:@{NSLocalizedDescriptionKey : message}];
    }
    return NO;
}

/// Whether it worked. Frees the message.
static BOOL check(kanade_status status, char *message, NSString *what, NSError **error) {
    if (status == KANADE_OK) {
        return YES;
    }
    NSString *text = message ? @(message) : nil;
    kanade_string_free(message);
    return fail(error, status, text ?: [what stringByAppendingString:@" is not what it should be"]);
}

/// Text that the library has made.
static NSString *take(char *text) {
    NSString *taken = text ? @(text) : nil;
    kanade_string_free(text);
    return taken;
}

@interface KNDInbounds ()
- (BOOL)addTo:(kanade_config *)config network:(NSString *)network error:(NSError **)error;
@end

@implementation KNDInbounds {
    NSArray<KNDInbound> *_all;
}

- (instancetype)init {
    if ((self = [super init])) {
        _all = @[];
    }
    return self;
}

- (id)copyWithZone:(NSZone *)zone {
    KNDInbounds *copy = [[[self class] allocWithZone:zone] init];
    copy->_all = _all;
    return copy;
}

- (instancetype)with:(KNDInbound)inbound {
    // It may still be on the stack.
    _all = [_all arrayByAddingObject:[inbound copy]];
    return self;
}

- (instancetype)socks5WithPort:(uint16_t)port {
    return [self socks5WithPort:port username:nil password:nil];
}

- (instancetype)socks5WithPort:(uint16_t)port username:(NSString *)username password:(NSString *)password {
    return [self socks5WithPort:port address:@"127.0.0.1" username:username password:password];
}

- (instancetype)socks5WithPort:(uint16_t)port address:(NSString *)address username:(NSString *)username password:(NSString *)password {
    return [self with:^BOOL(kanade_config *config, const char *network, NSError **error) {
        return check(kanade_config_add_socks5_via(config, network, address.UTF8String, port, username.UTF8String, password.UTF8String),
                     NULL, @"a SOCKS5 proxy", error);
    }];
}

- (instancetype)forwardTo:(NSString *)target port:(uint16_t)port {
    return [self forwardTo:target port:port address:@"127.0.0.1"];
}

- (instancetype)forwardTo:(NSString *)target port:(uint16_t)port address:(NSString *)address {
    return [self with:^BOOL(kanade_config *config, const char *network, NSError **error) {
        return check(kanade_config_add_forward_via(config, network, address.UTF8String, port, target.UTF8String), NULL, @"a forward", error);
    }];
}

- (instancetype)forwardUDPTo:(NSString *)target port:(uint16_t)port {
    return [self forwardUDPTo:target port:port address:@"127.0.0.1"];
}

- (instancetype)forwardUDPTo:(NSString *)target port:(uint16_t)port address:(NSString *)address {
    return [self with:^BOOL(kanade_config *config, const char *network, NSError **error) {
        return check(kanade_config_add_forward_udp_via(config, network, address.UTF8String, port, target.UTF8String), NULL, @"a UDP forward", error);
    }];
}

- (BOOL)addTo:(kanade_config *)config network:(NSString *)network error:(NSError **)error {
    for (KNDInbound add in _all) {
        if (!add(config, network.UTF8String, error)) {
            return NO;
        }
    }
    return YES;
}

@end

static BOOL addAll(NSArray<KNDStep> *steps, kanade_config *config, NSError **error) {
    for (KNDStep add in steps) {
        if (!add(config, error)) {
            return NO;
        }
    }
    return YES;
}

@interface KNDGateway ()
- (BOOL)addTo:(kanade_config *)config error:(NSError **)error;
@end

@implementation KNDGateway {
    NSString *_id;
    NSArray<KNDStep> *_visitors;
}

- (instancetype)initWithID:(NSString *)identifier {
    if ((self = [super init])) {
        _id = [identifier copy];
        _visitors = @[];
    }
    return self;
}

- (id)copyWithZone:(NSZone *)zone {
    KNDGateway *copy = [[[self class] allocWithZone:zone] initWithID:_id];
    copy->_visitors = _visitors;
    return copy;
}

- (instancetype)visitor:(NSString *)name key:(NSString *)key allow:(NSArray<NSString *> *)rules {
    NSString *allow = [rules componentsJoinedByString:@" "];
    KNDStep add = ^BOOL(kanade_config *config, NSError **error) {
        return check(kanade_config_add_visitor(config, name.UTF8String, key.UTF8String, allow.UTF8String), NULL, @"a visitor", error);
    };
    _visitors = [_visitors arrayByAddingObject:[add copy]];
    return self;
}

- (BOOL)addTo:(kanade_config *)config error:(NSError **)error {
    return check(kanade_config_set_gateway(config, _id.UTF8String), NULL, @"the gateway", error) && addAll(_visitors, config, error);
}

@end

@interface KNDPrivateNet ()
- (BOOL)addTo:(kanade_config *)config error:(NSError **)error;
@end

@implementation KNDPrivateNet {
    NSString *_deviceKey;
    NSArray<KNDStep> *_networks;
    KNDGateway *_gateway;
}

- (instancetype)initWithDeviceKey:(NSString *)deviceKey {
    if ((self = [super init])) {
        _deviceKey = [deviceKey copy];
        _networks = @[];
    }
    return self;
}

- (id)copyWithZone:(NSZone *)zone {
    KNDPrivateNet *copy = [[[self class] allocWithZone:zone] initWithDeviceKey:_deviceKey];
    copy->_networks = _networks;
    copy->_gateway = _gateway;
    return copy;
}

- (instancetype)network:(NSString *)identifier key:(NSString *)key inbounds:(KNDInbounds *)inbounds {
    KNDInbounds *all = [inbounds copy];
    KNDStep add = ^BOOL(kanade_config *config, NSError **error) {
        return check(kanade_config_add_network(config, identifier.UTF8String, key.UTF8String), NULL, @"a private network", error) &&
               [all addTo:config network:identifier error:error];
    };
    _networks = [_networks arrayByAddingObject:[add copy]];
    return self;
}

- (instancetype)gateway:(KNDGateway *)gateway {
    _gateway = [gateway copy];
    return self;
}

- (BOOL)addTo:(kanade_config *)config error:(NSError **)error {
    return check(kanade_config_set_device_key(config, _deviceKey.UTF8String), NULL, @"the device key", error) &&
           addAll(_networks, config, error) && (!_gateway || [_gateway addTo:config error:error]);
}

+ (NSString *)makeDeviceKey {
    NSString *key = take(kanade_device_key_new());
    // Only without a source of random numbers.
    NSAssert(key, @"cannot make a key");
    return key;
}

+ (NSString *)publicKeyOf:(NSString *)deviceKey {
    return take(kanade_device_key_public(deviceKey.UTF8String));
}

@end

@implementation KNDLimits

- (id)copyWithZone:(NSZone *)zone {
    KNDLimits *copy = [[[self class] allocWithZone:zone] init];
    copy.connections = _connections;
    copy.idleTimeout = _idleTimeout;
    copy.memory = _memory;
    return copy;
}

@end

static uint32_t milliseconds(NSTimeInterval timeout) {
    // This way around, it also stops what is not a number.
    return timeout > 0 ? (uint32_t)fmin(ceil(timeout * 1000), UINT32_MAX) : 0;
}

@implementation KNDStatistics {
    kanade_stats _stats;
}

- (instancetype)initWithStats:(kanade_stats)stats {
    if ((self = [super init])) {
        _stats = stats;
    }
    return self;
}

- (uint64_t)connections {
    return _stats.connections;
}

- (uint64_t)flows {
    return _stats.flows;
}

- (uint64_t)buffered {
    return _stats.buffered;
}

- (uint64_t)sent {
    return _stats.sent;
}

- (uint64_t)received {
    return _stats.received;
}

- (uint64_t)closed {
    return _stats.closed;
}

- (uint64_t)refused {
    return _stats.refused;
}

- (uint64_t)memory {
    return _stats.memory;
}

- (uint64_t)memoryLimit {
    return _stats.memory_limit;
}

@end

@interface KNDClient ()
/// Takes the client.
- (instancetype)initWithClient:(kanade_client *)client NS_DESIGNATED_INITIALIZER;
@end

/// Called with what `setLogLevel:handler:` was given.
static void forwardLog(void *context, kanade_log_level level, const char *message) {
    @autoreleasepool {
        void (^handler)(KNDLogLevel, NSString *) = (__bridge id)context;
        handler((KNDLogLevel)level, @(message) ?: @"");
    }
}

@implementation KNDClient {
    /// Written to stop it, read for everything else.
    pthread_rwlock_t _lock;
    kanade_client *_client;
}

+ (NSString *)version {
    return @(kanade_version());
}

- (instancetype)initWithClient:(kanade_client *)client {
    if ((self = [super init])) {
        pthread_rwlock_init(&_lock, NULL);
        _client = client;
    }
    return self;
}

- (void)dealloc {
    kanade_stop(_client);
    pthread_rwlock_destroy(&_lock);
}

- (BOOL)checkWithTimeout:(NSTimeInterval)timeout error:(NSError **)error {
    pthread_rwlock_rdlock(&_lock);
    char *message = NULL;
    BOOL ok = _client ? check(kanade_check(_client, milliseconds(timeout), &message), message, @"the timeout", error)
                      : fail(error, KNDErrorStopped, @"the client has been stopped");
    pthread_rwlock_unlock(&_lock);
    return ok;
}

- (uint16_t)port:(kanade_inbound)kind atIndex:(NSUInteger)index network:(NSString *)network {
    pthread_rwlock_rdlock(&_lock);
    uint16_t port = kanade_port_via(_client, network.UTF8String, kind, index);
    pthread_rwlock_unlock(&_lock);
    return port;
}

- (uint16_t)socks5PortAtIndex:(NSUInteger)index {
    return [self port:KANADE_INBOUND_SOCKS5 atIndex:index network:nil];
}

- (uint16_t)forwardPortAtIndex:(NSUInteger)index {
    return [self port:KANADE_INBOUND_FORWARD atIndex:index network:nil];
}

- (uint16_t)forwardUDPPortAtIndex:(NSUInteger)index {
    return [self port:KANADE_INBOUND_FORWARD_UDP atIndex:index network:nil];
}

- (uint16_t)socks5PortAtIndex:(NSUInteger)index network:(NSString *)identifier {
    return [self port:KANADE_INBOUND_SOCKS5 atIndex:index network:identifier];
}

- (uint16_t)forwardPortAtIndex:(NSUInteger)index network:(NSString *)identifier {
    return [self port:KANADE_INBOUND_FORWARD atIndex:index network:identifier];
}

- (uint16_t)forwardUDPPortAtIndex:(NSUInteger)index network:(NSString *)identifier {
    return [self port:KANADE_INBOUND_FORWARD_UDP atIndex:index network:identifier];
}

- (KNDStatistics *)statistics {
    kanade_stats stats = {.size = sizeof stats};
    pthread_rwlock_rdlock(&_lock);
    // Only fails without a client.
    kanade_get_stats(_client, &stats);
    pthread_rwlock_unlock(&_lock);
    return [[KNDStatistics alloc] initWithStats:stats];
}

- (NSUInteger)releaseConnectionsQuietFor:(NSTimeInterval)seconds {
    pthread_rwlock_rdlock(&_lock);
    uint32_t count = kanade_release(_client, milliseconds(seconds));
    pthread_rwlock_unlock(&_lock);
    return count;
}

- (void)stop {
    pthread_rwlock_wrlock(&_lock);
    kanade_stop(_client);
    _client = NULL;
    pthread_rwlock_unlock(&_lock);
}

+ (void)setLogLevel:(KNDLogLevel)level handler:(void (^)(KNDLogLevel, NSString *))handler {
    static void *current;
    @synchronized(self) {
        void *next = handler ? (__bridge_retained void *)[handler copy] : NULL;
        kanade_set_log(level, next ? forwardLog : NULL, next);
        // Nobody calls the old one any more.
        if (current) {
            CFRelease(current);
        }
        current = next;
    }
}

@end

@implementation KNDClientBuilder {
    NSURL *_file;
    NSString *_link;
    KNDServer *_server;
    KNDInbounds *_proxy;
    KNDPrivateNet *_privateNet;
    NSNumber *_loss;
    KNDLimits *_limits;
    NSURL *_libcronet;
}

- (instancetype)server:(KNDServer *)server {
    _server = [server copy];
    return self;
}

- (instancetype)link:(NSString *)link {
    _link = [link copy];
    return self;
}

- (instancetype)proxy:(KNDInbounds *)inbounds {
    _proxy = [inbounds copy];
    return self;
}

- (instancetype)privateNet:(KNDPrivateNet *)net {
    _privateNet = [net copy];
    return self;
}

- (instancetype)loss:(KNDLoss)loss {
    _loss = @(loss);
    return self;
}

- (instancetype)limits:(KNDLimits *)limits {
    _limits = [limits copy];
    return self;
}

- (instancetype)libcronet:(NSURL *)library {
    _libcronet = [library copy];
    return self;
}

- (instancetype)file:(NSURL *)file {
    _file = [file copy];
    return self;
}

- (KNDClient *)startWithTimeout:(NSTimeInterval)timeout error:(NSError **)error {
    if (kanade_api_version() != KANADE_API_VERSION) {
        fail(error, KNDErrorInternal, @"the library has another version of the interface");
        return nil;
    }
    kanade_config *config = NULL;
    char *message = NULL;
    if (!_file) {
        config = kanade_config_new();
    } else if (!check(kanade_config_load(_file.fileSystemRepresentation, &config, &message), message, @"the file", error)) {
        return nil;
    }
    kanade_client *client = NULL;
    BOOL ok = [self addTo:config error:error];
    if (ok) {
        message = NULL;
        ok = check(kanade_start(config, milliseconds(timeout), &client, &message), message, @"a setting", error);
    }
    kanade_config_free(config);
    return ok ? [[KNDClient alloc] initWithClient:client] : nil;
}

- (BOOL)addTo:(kanade_config *)config error:(NSError **)error {
    if (_link) {
        char *message = NULL;
        if (!check(kanade_config_set_link(config, _link.UTF8String, &message), message, @"the link", error)) {
            return NO;
        }
    }
    KNDServer *server = _server;
    if (server &&
        !(check(kanade_config_set_server(config, server.name.UTF8String, server.port, server.username.UTF8String, server.password.UTF8String),
                NULL, @"the server", error) &&
          check(kanade_config_set_server_ip(config, server.ip.UTF8String), NULL, @"the server's IP address", error) &&
          check(kanade_config_set_server_sni(config, server.sni.UTF8String), NULL, @"the server's SNI", error) &&
          check(kanade_config_set_server_ca(config, server.ca ? server.ca.fileSystemRepresentation : NULL), NULL, @"the server's CA", error))) {
        return NO;
    }
    if (_loss && !check(kanade_config_set_loss(config, _loss.intValue), NULL, @"the loss strategy", error)) {
        return NO;
    }
    KNDLimits *limits = _limits;
    if (limits.connections && !check(kanade_config_set_max_connections(config, limits.connections), NULL, @"the limit of connections", error)) {
        return NO;
    }
    if (limits.idleTimeout > 0 &&
        !check(kanade_config_set_idle_timeout(config, milliseconds(limits.idleTimeout)), NULL, @"the idle timeout", error)) {
        return NO;
    }
    if (limits.memory && !check(kanade_config_set_memory_limit(config, limits.memory), NULL, @"the memory limit", error)) {
        return NO;
    }
    if (_libcronet && !check(kanade_config_set_libcronet(config, _libcronet.fileSystemRepresentation), NULL, @"the path of libcronet", error)) {
        return NO;
    }
    return (!_proxy || [_proxy addTo:config network:nil error:error]) && (!_privateNet || [_privateNet addTo:config error:error]);
}

@end
