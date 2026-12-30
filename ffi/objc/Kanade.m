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

@implementation KNDSocks5

- (instancetype)init {
    return [self initWithPort:0];
}

- (instancetype)initWithPort:(uint16_t)port {
    if ((self = [super init])) {
        _address = @"127.0.0.1";
        _port = port;
    }
    return self;
}

- (id)copyWithZone:(NSZone *)zone {
    KNDSocks5 *copy = [[[self class] allocWithZone:zone] initWithPort:_port];
    copy.address = _address;
    copy.username = _username;
    copy.password = _password;
    return copy;
}

@end

@implementation KNDForward

- (instancetype)initWithPort:(uint16_t)port target:(NSString *)target {
    if ((self = [super init])) {
        _address = @"127.0.0.1";
        _port = port;
        _target = [target copy];
    }
    return self;
}

- (id)copyWithZone:(NSZone *)zone {
    KNDForward *copy = [[[self class] allocWithZone:zone] initWithPort:_port target:_target];
    copy.address = _address;
    return copy;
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

@implementation KNDConfiguration

- (instancetype)init {
    if ((self = [super init])) {
        _limits = [[KNDLimits alloc] init];
        _socks5 = @[];
        _forward = @[];
        _forwardUDP = @[];
    }
    return self;
}

- (id)copyWithZone:(NSZone *)zone {
    KNDConfiguration *copy = [[[self class] allocWithZone:zone] init];
    copy.file = _file;
    copy.link = _link;
    copy.server = _server;
    copy.loss = _loss;
    copy.limits = _limits;
    copy.libcronet = _libcronet;
    copy.socks5 = [[NSArray alloc] initWithArray:_socks5 copyItems:YES];
    copy.forward = [[NSArray alloc] initWithArray:_forward copyItems:YES];
    copy.forwardUDP = [[NSArray alloc] initWithArray:_forwardUDP copyItems:YES];
    return copy;
}

@end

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

static uint32_t milliseconds(NSTimeInterval timeout) {
    // This way around, it also stops what is not a number.
    return timeout > 0 ? (uint32_t)fmin(ceil(timeout * 1000), UINT32_MAX) : 0;
}

/// Settings as the library wants them, to be freed, or NULL.
static kanade_config *settings(KNDConfiguration *configuration, NSError **error) {
    kanade_config *config = NULL;
    char *message = NULL;
    BOOL ok = YES;
    if (configuration.file) {
        ok = check(kanade_config_load(configuration.file.fileSystemRepresentation, &config, &message), message, @"the file", error);
    } else {
        config = kanade_config_new();
    }
    if (ok && configuration.link) {
        message = NULL;
        ok = check(kanade_config_set_link(config, configuration.link.UTF8String, &message), message, @"the link", error);
    }
    KNDServer *server = configuration.server;
    if (ok && server) {
        ok = check(kanade_config_set_server(config, server.name.UTF8String, server.port, server.username.UTF8String, server.password.UTF8String),
                   NULL, @"the server", error) &&
             check(kanade_config_set_server_ip(config, server.ip.UTF8String), NULL, @"the server's IP address", error) &&
             check(kanade_config_set_server_sni(config, server.sni.UTF8String), NULL, @"the server's SNI", error) &&
             check(kanade_config_set_server_ca(config, server.ca ? server.ca.fileSystemRepresentation : NULL), NULL, @"the server's CA", error);
    }
    if (ok && configuration.loss) {
        ok = check(kanade_config_set_loss(config, configuration.loss.intValue), NULL, @"the loss strategy", error);
    }
    KNDLimits *limits = configuration.limits;
    if (ok && limits.connections) {
        ok = check(kanade_config_set_max_connections(config, limits.connections), NULL, @"the limit of connections", error);
    }
    if (ok && limits.idleTimeout > 0) {
        ok = check(kanade_config_set_idle_timeout(config, milliseconds(limits.idleTimeout)), NULL, @"the idle timeout", error);
    }
    if (ok && limits.memory) {
        ok = check(kanade_config_set_memory_limit(config, limits.memory), NULL, @"the memory limit", error);
    }
    if (ok && configuration.libcronet) {
        ok = check(kanade_config_set_libcronet(config, configuration.libcronet.fileSystemRepresentation), NULL, @"the path of libcronet", error);
    }
    for (KNDSocks5 *s in configuration.socks5) {
        ok = ok && check(kanade_config_add_socks5(config, s.address.UTF8String, s.port, s.username.UTF8String, s.password.UTF8String),
                         NULL, @"a SOCKS5 proxy", error);
    }
    for (KNDForward *f in configuration.forward) {
        ok = ok && check(kanade_config_add_forward(config, f.address.UTF8String, f.port, f.target.UTF8String), NULL, @"a forward", error);
    }
    for (KNDForward *f in configuration.forwardUDP) {
        ok = ok && check(kanade_config_add_forward_udp(config, f.address.UTF8String, f.port, f.target.UTF8String), NULL, @"a UDP forward", error);
    }
    if (!ok) {
        kanade_config_free(config);
        return NULL;
    }
    return config;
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

- (nullable instancetype)initWithConfiguration:(KNDConfiguration *)configuration timeout:(NSTimeInterval)timeout error:(NSError **)error {
    if (!(self = [super init])) {
        return nil;
    }
    pthread_rwlock_init(&_lock, NULL);
    if (kanade_api_version() != KANADE_API_VERSION) {
        fail(error, KNDErrorInternal, @"the library has another version of the interface");
        return nil;
    }
    kanade_config *config = settings(configuration, error);
    if (!config) {
        return nil;
    }
    char *message = NULL;
    kanade_status status = kanade_start(config, milliseconds(timeout), &_client, &message);
    kanade_config_free(config);
    return check(status, message, @"a setting", error) ? self : nil;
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

- (uint16_t)port:(kanade_inbound)kind atIndex:(NSUInteger)index {
    pthread_rwlock_rdlock(&_lock);
    uint16_t port = kanade_port(_client, kind, index);
    pthread_rwlock_unlock(&_lock);
    return port;
}

- (uint16_t)socks5PortAtIndex:(NSUInteger)index {
    return [self port:KANADE_INBOUND_SOCKS5 atIndex:index];
}

- (uint16_t)forwardPortAtIndex:(NSUInteger)index {
    return [self port:KANADE_INBOUND_FORWARD atIndex:index];
}

- (uint16_t)forwardUDPPortAtIndex:(NSUInteger)index {
    return [self port:KANADE_INBOUND_FORWARD_UDP atIndex:index];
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
