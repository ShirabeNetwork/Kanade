// An app that tests the library on an iPhone or in a simulator, inside of the
// sandbox that apps have. scripts/ios-app.sh builds it.
//
// It reads Documents/kanade.json, which scripts/ffi.py's variables fill, writes
// what it finds to Documents/kanade.log and ends that with "passed" or "failed".
// It goes on after that: a client stays, and gets tested again whenever the app
// comes back from the background. With "KANADE_TEST_TUNNEL" in the file, another
// client is in a packet tunnel, see Tunnel.m. A simulator cannot do that.
#import "Shared.h"
#import <CommonCrypto/CommonDigest.h>
#import <NetworkExtension/NetworkExtension.h>
#import <UIKit/UIKit.h>
#import <arpa/inet.h>
#import <stdatomic.h>
#import <sys/resource.h>
#import <sys/socket.h>

@interface App : UIResponder <UIApplicationDelegate>
@property (nonatomic, strong) UIWindow *window;
@end

@implementation App {
    UITextView *_text;
    NSFileHandle *_log;
    NSDictionary<NSString *, NSString *> *_settings;
    dispatch_queue_t _work;
    KNDClient *_client;
    NETunnelProviderSession *_tunnel;
    NSUInteger _failures;
}

- (BOOL)application:(UIApplication *)application didFinishLaunchingWithOptions:(NSDictionary *)options {
    self.window = [[UIWindow alloc] initWithFrame:UIScreen.mainScreen.bounds];
    UIViewController *controller = [UIViewController new];
    _text = [[UITextView alloc] initWithFrame:self.window.bounds];
    _text.editable = NO;
    _text.font = [UIFont monospacedSystemFontOfSize:11 weight:UIFontWeightRegular];
    _text.textContainerInset = UIEdgeInsetsMake(70, 8, 40, 8);
    controller.view = _text;
    self.window.rootViewController = controller;
    [self.window makeKeyAndVisible];

    NSURL *documents = [NSFileManager.defaultManager URLsForDirectory:NSDocumentDirectory inDomains:NSUserDomainMask].firstObject;
    NSURL *log = [documents URLByAppendingPathComponent:@"kanade.log"];
    [NSData.data writeToURL:log atomically:YES];
    _log = [NSFileHandle fileHandleForWritingToURL:log error:nil];
    NSData *settings = [NSData dataWithContentsOfURL:[documents URLByAppendingPathComponent:@"kanade.json"]];
    _settings = settings ? [NSJSONSerialization JSONObjectWithData:settings options:0 error:nil] : nil;
    _work = dispatch_queue_create("work", DISPATCH_QUEUE_SERIAL);
    dispatch_async(_work, ^{
        [self run];
    });
    return YES;
}

- (void)applicationWillEnterForeground:(UIApplication *)application {
    dispatch_async(_work, ^{
        [self comeBack];
    });
}

- (void)say:(NSString *)format, ... NS_FORMAT_FUNCTION(1, 2) {
    va_list arguments;
    va_start(arguments, format);
    NSString *line = [[NSString alloc] initWithFormat:format arguments:arguments];
    va_end(arguments);
    line = [line stringByAppendingString:@"\n"];
    [_log writeData:[line dataUsingEncoding:NSUTF8StringEncoding]];
    dispatch_async(dispatch_get_main_queue(), ^{
        self->_text.text = [self->_text.text stringByAppendingString:line];
    });
}

- (BOOL)expect:(BOOL)condition what:(NSString *)what {
    if (!condition) {
        _failures++;
        [self say:@"FAILED: %@", what];
    }
    return condition;
}

static NSString *digest(NSData *data) {
    unsigned char hash[CC_SHA256_DIGEST_LENGTH];
    CC_SHA256(data.bytes, (CC_LONG)data.length, hash);
    NSMutableString *text = [NSMutableString new];
    for (size_t i = 0; i < sizeof hash; i++) {
        [text appendFormat:@"%02x", hash[i]];
    }
    return text;
}

/// What comes back from the forwarded port. With a body it is a POST.
- (NSData *)request:(NSData *)body port:(uint16_t)port {
    NSURLSession *session = [NSURLSession sessionWithConfiguration:NSURLSessionConfiguration.ephemeralSessionConfiguration];
    NSURL *url = [NSURL URLWithString:[NSString stringWithFormat:@"http://127.0.0.1:%d/", port]];
    NSMutableURLRequest *request = [NSMutableURLRequest requestWithURL:url cachePolicy:NSURLRequestReloadIgnoringLocalCacheData timeoutInterval:30];
    if (body) {
        request.HTTPMethod = @"POST";
        request.HTTPBody = body;
    }
    __block NSData *answer;
    dispatch_semaphore_t done = dispatch_semaphore_create(0);
    [[session dataTaskWithRequest:request completionHandler:^(NSData *data, NSURLResponse *response, NSError *error) {
        if (error) {
            [self say:@"%@", error.localizedDescription];
        }
        answer = error ? nil : data;
        dispatch_semaphore_signal(done);
    }] resume];
    dispatch_semaphore_wait(done, DISPATCH_TIME_FOREVER);
    [session finishTasksAndInvalidate];
    return answer;
}

static BOOL receive(int s, void *buffer, size_t size) {
    for (size_t got = 0; got < size;) {
        ssize_t n = recv(s, (char *)buffer + got, size - got, 0);
        if (n <= 0) {
            return NO;
        }
        got += (size_t)n;
    }
    return YES;
}

/// A download through the SOCKS5 proxy. NSURLSession is no test of that: it
/// does not take a proxy to 127.0.0.1.
static NSData *overSocks(uint16_t port, NSURL *website) {
    int s = socket(AF_INET, SOCK_STREAM, 0);
    struct sockaddr_in address = {.sin_len = sizeof address, .sin_family = AF_INET, .sin_port = htons(port)};
    address.sin_addr.s_addr = htonl(INADDR_LOOPBACK);
    struct timeval limit = {.tv_sec = 30};
    setsockopt(s, SOL_SOCKET, SO_RCVTIMEO, &limit, sizeof limit);
    NSData *host = [website.host dataUsingEncoding:NSASCIIStringEncoding];
    uint16_t target = htons(website.port.unsignedShortValue);
    NSMutableData *hello = [NSMutableData dataWithBytes:(uint8_t[]){5, 1, 0, 5, 1, 0, 3, (uint8_t)host.length} length:8];
    [hello appendData:host];
    [hello appendBytes:&target length:sizeof target];
    [hello appendData:[@"GET / HTTP/1.0\r\n\r\n" dataUsingEncoding:NSASCIIStringEncoding]];
    uint8_t answer[12];
    NSMutableData *all = [NSMutableData new];
    if (!connect(s, (struct sockaddr *)&address, sizeof address) && send(s, hello.bytes, hello.length, 0) == (ssize_t)hello.length &&
        receive(s, answer, sizeof answer) && !memcmp(answer, (uint8_t[]){5, 0, 5, 0, 0, 1}, 6)) {
        char buffer[65536];
        for (ssize_t n; (n = recv(s, buffer, sizeof buffer, 0)) > 0;) {
            [all appendBytes:buffer length:(size_t)n];
        }
    }
    close(s);
    NSRange end = [all rangeOfData:[NSData dataWithBytes:"\r\n\r\n" length:4] options:0 range:NSMakeRange(0, all.length)];
    return end.location == NSNotFound ? nil : [all subdataWithRange:NSMakeRange(NSMaxRange(end), all.length - NSMaxRange(end))];
}

/// How many of 40 packets come back.
static int echoes(uint16_t port) {
    int s = socket(AF_INET, SOCK_DGRAM, 0);
    struct sockaddr_in address = {.sin_len = sizeof address, .sin_family = AF_INET, .sin_port = htons(port)};
    address.sin_addr.s_addr = htonl(INADDR_LOOPBACK);
    struct timeval second = {.tv_sec = 1};
    setsockopt(s, SOL_SOCKET, SO_RCVTIMEO, &second, sizeof second);
    int back = 0;
    char sent[4600], received[5000];
    for (int i = 0; i < 40; i++) {
        const size_t sizes[] = {4, 200, 1200, 1400, 4600};
        size_t size = sizes[i % 5];
        memset(sent, i + 1, size);
        sendto(s, sent, size, 0, (struct sockaddr *)&address, sizeof address);
        ssize_t got = recv(s, received, sizeof received, 0);
        back += got == (ssize_t)size && !memcmp(sent, received, size);
    }
    close(s);
    return back;
}

- (void)use:(KNDClient *)client {
    [self useSocks:[client socks5PortAtIndex:0] forward:[client forwardPortAtIndex:0] udp:[client forwardUDPPortAtIndex:0]];
}

- (void)useSocks:(uint16_t)socks forward:(uint16_t)port udp:(uint16_t)udp {
    NSURL *website = [NSURL URLWithString:_settings[@"KANADE_TEST_URL"]];
    NSDate *start = NSDate.date;
    [self expect:[digest(overSocks(socks, website)) isEqual:_settings[@"KANADE_TEST_SHA256"]] what:@"SOCKS5"];
    NSDate *downloads = NSDate.date;
    NSData *data = [self request:nil port:port];
    [self expect:[digest(data) isEqual:_settings[@"KANADE_TEST_SHA256"]] what:@"download"];
    NSDate *upload = NSDate.date;
    NSData *answer = [self request:data port:port];
    [self say:@"SOCKS5 %.2f s, download %.2f s, upload %.2f s", [downloads timeIntervalSinceDate:start],
              [upload timeIntervalSinceDate:downloads], -upload.timeIntervalSinceNow];
    [self expect:[[[NSString alloc] initWithData:answer ?: NSData.data encoding:NSUTF8StringEncoding] isEqual:digest(data)]
            what:@"upload"];
    int back = echoes(udp);
    [self say:@"UDP: %d of 40 came back", back];
    [self expect:back >= 36 what:@"UDP"];
}

/// What a method answers that calls back.
static id waitFor(void (^start)(void (^done)(id))) {
    __block id answer;
    dispatch_semaphore_t called = dispatch_semaphore_create(0);
    start(^(id what) {
        answer = what;
        dispatch_semaphore_signal(called);
    });
    dispatch_semaphore_wait(called, dispatch_time(DISPATCH_TIME_NOW, 60 * NSEC_PER_SEC));
    return answer;
}

/// Starts the client in the tunnel. iOS asks whether that is wanted.
- (BOOL)startTunnel {
    NSArray<NETunnelProviderManager *> *all = waitFor(^(void (^done)(id)) {
        [NETunnelProviderManager loadAllFromPreferencesWithCompletionHandler:^(NSArray *managers, NSError *error) {
            done(managers);
        }];
    });
    NETunnelProviderManager *manager = all.firstObject ?: [NETunnelProviderManager new];
    NETunnelProviderProtocol *protocol = [NETunnelProviderProtocol new];
    protocol.providerBundleIdentifier = [NSBundle.mainBundle.bundleIdentifier stringByAppendingString:@".tunnel"];
    protocol.serverAddress = _settings[@"KANADE_IP"];
    // The password belongs into the keychain. This one is only for a test.
    protocol.providerConfiguration = _settings;
    manager.protocolConfiguration = protocol;
    manager.localizedDescription = @"KanadeTest";
    manager.enabled = YES;
    NSError *error = waitFor(^(void (^done)(id)) {
        [manager saveToPreferencesWithCompletionHandler:done];
    });
    error = error ?: waitFor(^(void (^done)(id)) {
        [manager loadFromPreferencesWithCompletionHandler:done];
    });
    _tunnel = (NETunnelProviderSession *)manager.connection;
    // It may still run since the last time, even with an older version of the app.
    [_tunnel stopTunnel];
    [self awaitTunnel:NEVPNStatusDisconnected];
    if (error || ![_tunnel startTunnelWithOptions:nil andReturnError:&error]) {
        [self say:@"tunnel: %@", error];
        return NO;
    }
    return [self awaitTunnel:NEVPNStatusConnected];
}

- (BOOL)awaitTunnel:(NEVPNStatus)status {
    for (int i = 0; i < 100 && _tunnel.status != status; i++) {
        usleep(200000);
    }
    [self say:@"tunnel: status %ld", (long)_tunnel.status];
    return _tunnel.status == status;
}

/// What the tunnel says about itself.
- (NSDictionary *)askTunnel:(NSString *)message {
    NSData *answer = waitFor(^(void (^done)(id)) {
        NSError *error;
        // It does not take an empty message.
        NSData *data = [message dataUsingEncoding:NSUTF8StringEncoding];
        if (![self->_tunnel sendProviderMessage:data returnError:&error responseHandler:done]) {
            [self say:@"%@", error];
            done(nil);
        }
    });
    NSDictionary *where = answer ? [NSJSONSerialization JSONObjectWithData:answer options:0 error:nil] : nil;
    if ([self expect:where != nil what:@"the tunnel does not answer"]) {
        [self say:@"tunnel: %@; %@", where[@"summary"], where[@"client"]];
    }
    return where;
}

/// Many connections at once, and some of them have an answer that nobody
/// reads. iOS ends the tunnel if it takes too much memory for them.
- (void)floodTunnel:(int)count {
    struct rlimit files;
    getrlimit(RLIMIT_NOFILE, &files);
    [self say:@"this app may open %llu files, at most %llu", files.rlim_cur, files.rlim_max];
    files.rlim_cur = MIN(files.rlim_max, 4096);
    setrlimit(RLIMIT_NOFILE, &files);
    NSDictionary *before = [self askTunnel:@"?"];
    if (!before) {
        return;
    }
    int *open = calloc((size_t)count, sizeof *open);
    for (int i = 0; i < count; i++) {
        struct sockaddr_in address = {.sin_len = sizeof address, .sin_family = AF_INET, .sin_port = htons([before[@"forward"] unsignedShortValue])};
        address.sin_addr.s_addr = htonl(INADDR_LOOPBACK);
        int on = 1, small = 4096;
        struct timeval limit = {.tv_sec = 5};
        open[i] = socket(AF_INET, SOCK_STREAM, 0);
        setsockopt(open[i], SOL_SOCKET, SO_NOSIGPIPE, &on, sizeof on);
        setsockopt(open[i], SOL_SOCKET, SO_RCVBUF, &small, sizeof small);
        setsockopt(open[i], SOL_SOCKET, SO_RCVTIMEO, &limit, sizeof limit);
        const char request[] = "GET / HTTP/1.0\r\n\r\n";
        if (!connect(open[i], (struct sockaddr *)&address, sizeof address) && i % (count / 8) == 0) {
            send(open[i], request, sizeof request - 1, 0);
        }
        // Not faster than an app would.
        usleep(10000);
        if (i % 100 == 99) {
            [self askTunnel:@"?"];
        }
    }
    sleep(3);
    NSDictionary *full = [self askTunnel:@"?"];
    [self expect:[full[@"process"] isEqual:before[@"process"]] what:@"iOS has ended the tunnel"];
    NSDictionary *empty = [self askTunnel:@"release"];
    [self say:@"released %@", empty[@"released"]];
    [self expect:[empty[@"released"] intValue] > 0 && ![empty[@"connections"] intValue] what:@"release"];
    for (int i = 0; i < count; i++) {
        close(open[i]);
    }
    free(open);
}

- (void)useTunnel:(int)times {
    for (int i = 0; i <= times; i++) {
        NSDictionary *where = [self askTunnel:@"?"];
        if (!where) {
            return;
        }
        if (i == times) {
            return;
        }
        uint16_t socks = [where[@"socks5"] unsignedShortValue], forward = [where[@"forward"] unsignedShortValue];
        [self useSocks:socks forward:forward udp:[where[@"udp"] unsignedShortValue]];
        // Many at once need more memory.
        NSURL *website = [NSURL URLWithString:_settings[@"KANADE_TEST_URL"]];
        NSString *wanted = _settings[@"KANADE_TEST_SHA256"];
        dispatch_group_t all = dispatch_group_create();
        atomic_int good = 0, *count = &good;
        for (int j = 0; j < 32; j++) {
            dispatch_group_async(all, dispatch_get_global_queue(QOS_CLASS_USER_INITIATED, 0), ^{
                atomic_fetch_add(count, [digest(overSocks(socks, website)) isEqual:wanted]);
            });
        }
        dispatch_group_wait(all, DISPATCH_TIME_FOREVER);
        [self expect:good == 32 what:[NSString stringWithFormat:@"only %d of 32 downloads at once", good]];
    }
}

- (void)run {
    [self say:@"kanade %@, iOS %@, %.1f MB", KNDClient.version, UIDevice.currentDevice.systemVersion, memory().now];
    if (![self expect:_settings != nil what:@"there is no Documents/kanade.json"]) {
        [self say:@"failed"];
        return;
    }
    NSString *password = _settings[@"KANADE_PASSWORD"];
    NSError *error;
    // Somebody may have to allow it to use the local network first.
    for (int i = 0; i < 12 && !_client; i++) {
        _client = [[KNDClient alloc] initWithConfiguration:configuration(_settings, password, KNDLossB2on) timeout:5 error:&error];
        if (!_client) {
            [self say:@"%ld: %@", (long)error.code, error.localizedDescription];
        }
    }
    if (![self expect:_client != nil what:@"start"]) {
        [self say:@"failed"];
        return;
    }
    [self say:@"started, %.1f MB", memory().now];
    [self use:_client];
    [self say:@"used, %.1f MB; %@", memory().now, summary(_client)];
    // What NSURLSession still has open.
    [_client releaseConnectionsQuietFor:0];
    [self expect:!_client.statistics.connections && !_client.statistics.buffered what:@"release"];
    [_client stop];

    for (int i = 0; i < 40; i++) {
        KNDClient *client = [[KNDClient alloc] initWithConfiguration:configuration(_settings, password, (KNDLoss)(i % 2))
                                                             timeout:10
                                                               error:&error];
        if (![self expect:client != nil what:[NSString stringWithFormat:@"start %d: %@", i, error.localizedDescription]]) {
            break;
        }
        if (i < 4) {
            [self use:client];
        }
        [client stop];
        if (i % 10 == 9) {
            [self say:@"started and stopped %d times, %.1f MB", i + 1, memory().now];
        }
    }

    KNDClient *wrong = [[KNDClient alloc] initWithConfiguration:configuration(_settings, @"wrong", KNDLossB2on) timeout:10 error:&error];
    [self expect:!wrong && error.code == KNDErrorRefused what:@"a wrong password"];
    [self say:@"wrong password: %@", error.localizedDescription];

    _client = [[KNDClient alloc] initWithConfiguration:configuration(_settings, password, KNDLossB2on) timeout:10 error:&error];
    if (_settings[@"KANADE_TEST_TUNNEL"] && [self expect:[self startTunnel] what:@"the tunnel does not start"]) {
        [self useTunnel:3];
        [self floodTunnel:1000];
        [self useTunnel:1];
    }
    [self say:_failures ? @"failed" : @"passed"];
}

/// Whether a client survives the background, and that a new one works.
- (void)comeBack {
    NSError *error;
    BOOL answers = [_client checkWithTimeout:10 error:&error];
    NSData *data = [self request:nil port:[_client forwardPortAtIndex:0]];
    [self say:@"back: the old client %@, its port %@", answers ? @"reaches the server" : error.localizedDescription,
              data ? @"works" : @"does not work"];
    [_client stop];
    _failures = 0;
    _client = [[KNDClient alloc] initWithConfiguration:configuration(_settings, _settings[@"KANADE_PASSWORD"], KNDLossB2on)
                                               timeout:10
                                                 error:&error];
    if ([self expect:_client != nil what:@"start again"]) {
        [self use:_client];
    }
    if (_tunnel) {
        [self useTunnel:1];
    }
    [self say:_failures ? @"back: failed" : @"back: passed"];
}

@end

int main(int argc, char *argv[]) {
    @autoreleasepool {
        return UIApplicationMain(argc, argv, nil, NSStringFromClass(App.class));
    }
}
