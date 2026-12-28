// An app that tests the library on an iPhone or in a simulator, inside of the
// sandbox that apps have. scripts/ios-app.sh builds it.
//
// It reads Documents/kanade.json, which scripts/ffi.py's variables fill, writes
// what it finds to Documents/kanade.log and ends that with "passed" or "failed".
// It goes on after that: a client stays, and gets tested again whenever the app
// comes back from the background.
#import <CommonCrypto/CommonDigest.h>
#import <Kanade/Kanade.h>
#import <UIKit/UIKit.h>
#import <arpa/inet.h>
#import <mach/mach.h>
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

/// In MB, as iOS counts it against the limit of an app.
static double footprint(void) {
    task_vm_info_data_t info;
    mach_msg_type_number_t count = TASK_VM_INFO_COUNT;
    kern_return_t result = task_info(mach_task_self(), TASK_VM_INFO, (task_info_t)&info, &count);
    return result == KERN_SUCCESS ? info.phys_footprint / 1e6 : NAN;
}

- (KNDConfiguration *)configurationWithPassword:(NSString *)password loss:(KNDLoss)loss {
    NSURL *ca = [NSFileManager.defaultManager.temporaryDirectory URLByAppendingPathComponent:@"ca.pem"];
    [_settings[@"KANADE_CA"] writeToURL:ca atomically:YES encoding:NSUTF8StringEncoding error:nil];
    KNDServer *server = [[KNDServer alloc] initWithName:_settings[@"KANADE_SERVER"]
                                               username:_settings[@"KANADE_USERNAME"]
                                               password:password];
    server.port = (uint16_t)_settings[@"KANADE_PORT"].intValue;
    server.ip = _settings[@"KANADE_IP"];
    server.ca = ca;
    KNDConfiguration *configuration = [KNDConfiguration new];
    configuration.server = server;
    configuration.loss = @(loss);
    configuration.socks5 = @[ [KNDSocks5 new] ];
    NSURL *website = [NSURL URLWithString:_settings[@"KANADE_TEST_URL"]];
    configuration.forward = @[ [[KNDForward alloc] initWithPort:0 target:[NSString stringWithFormat:@"%@:%@", website.host, website.port]] ];
    configuration.forwardUDP = @[ [[KNDForward alloc] initWithPort:0 target:_settings[@"KANADE_TEST_UDP"]] ];
    return configuration;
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
    NSURL *website = [NSURL URLWithString:_settings[@"KANADE_TEST_URL"]];
    [self expect:[digest(overSocks([client socks5PortAtIndex:0], website)) isEqual:_settings[@"KANADE_TEST_SHA256"]] what:@"SOCKS5"];
    uint16_t port = [client forwardPortAtIndex:0];
    NSData *data = [self request:nil port:port];
    [self expect:[digest(data) isEqual:_settings[@"KANADE_TEST_SHA256"]] what:@"download"];
    NSData *answer = [self request:data port:port];
    [self expect:[[[NSString alloc] initWithData:answer ?: NSData.data encoding:NSUTF8StringEncoding] isEqual:digest(data)]
            what:@"upload"];
    int back = echoes([client forwardUDPPortAtIndex:0]);
    [self say:@"UDP: %d of 40 came back", back];
    [self expect:back >= 36 what:@"UDP"];
}

- (void)run {
    [self say:@"kanade %@, iOS %@, %.1f MB", KNDClient.version, UIDevice.currentDevice.systemVersion, footprint()];
    if (![self expect:_settings != nil what:@"there is no Documents/kanade.json"]) {
        [self say:@"failed"];
        return;
    }
    NSString *password = _settings[@"KANADE_PASSWORD"];
    NSError *error;
    // Somebody may have to allow it to use the local network first.
    for (int i = 0; i < 12 && !_client; i++) {
        _client = [[KNDClient alloc] initWithConfiguration:[self configurationWithPassword:password loss:KNDLossB2on] timeout:5 error:&error];
        if (!_client) {
            [self say:@"%ld: %@", (long)error.code, error.localizedDescription];
        }
    }
    if (![self expect:_client != nil what:@"start"]) {
        [self say:@"failed"];
        return;
    }
    [self say:@"started, %.1f MB", footprint()];
    [self use:_client];
    [self say:@"used, %.1f MB", footprint()];
    [_client stop];

    for (int i = 0; i < 40; i++) {
        KNDClient *client = [[KNDClient alloc] initWithConfiguration:[self configurationWithPassword:password loss:(KNDLoss)(i % 2)]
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
            [self say:@"started and stopped %d times, %.1f MB", i + 1, footprint()];
        }
    }

    KNDClient *wrong = [[KNDClient alloc] initWithConfiguration:[self configurationWithPassword:@"wrong" loss:KNDLossB2on] timeout:10 error:&error];
    [self expect:!wrong && error.code == KNDErrorRefused what:@"a wrong password"];
    [self say:@"wrong password: %@", error.localizedDescription];

    _client = [[KNDClient alloc] initWithConfiguration:[self configurationWithPassword:password loss:KNDLossB2on] timeout:10 error:&error];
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
    _client = [[KNDClient alloc] initWithConfiguration:[self configurationWithPassword:_settings[@"KANADE_PASSWORD"] loss:KNDLossB2on]
                                               timeout:10
                                                 error:&error];
    if ([self expect:_client != nil what:@"start again"]) {
        [self use:_client];
    }
    [self say:_failures ? @"back: failed" : @"back: passed"];
}

@end

int main(int argc, char *argv[]) {
    @autoreleasepool {
        return UIApplicationMain(argc, argv, nil, NSStringFromClass(App.class));
    }
}
