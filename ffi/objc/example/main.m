// A SOCKS5 proxy on a free port until you press Enter. The settings come from
// the environment, see ffi/c/examples/example.c.
#import <Kanade/Kanade.h>
#import <stdio.h>
#import <stdlib.h>

static NSString *get(const char *name) {
    const char *value = getenv(name);
    return value ? @(value) : nil;
}

static NSURL *path(const char *name) {
    NSString *value = get(name);
    return value ? [NSURL fileURLWithPath:value] : nil;
}

int main(void) {
    @autoreleasepool {
        [KNDClient setLogLevel:KNDLogLevelInfo handler:^(KNDLogLevel level, NSString *message) {
            fprintf(stderr, "[%d] %s\n", level, message.UTF8String);
        }];

        KNDServer *server = [[KNDServer alloc] initWithName:get("KANADE_SERVER") ?: @""
                                                   username:get("KANADE_USERNAME") ?: @""
                                                   password:get("KANADE_PASSWORD") ?: @""];
        server.port = (uint16_t)(get("KANADE_PORT") ?: @"443").intValue;
        server.ip = get("KANADE_IP");
        server.ca = path("KANADE_CA");
        KNDConfiguration *configuration = [KNDConfiguration new];
        configuration.server = server;
        configuration.libcronet = path("KANADE_LIBCRONET");
        configuration.socks5 = @[ [KNDSocks5 new] ];

        NSError *error;
        KNDClient *client = [[KNDClient alloc] initWithConfiguration:configuration timeout:10 error:&error];
        if (!client) {
            printf("error %ld: %s\n", (long)error.code, error.localizedDescription.UTF8String);
            return 1;
        }
        printf("SOCKS5 on 127.0.0.1:%d\n", [client socks5PortAtIndex:0]);
        fflush(stdout);
        (void)getchar();
        [client stop];
        printf("stopped\n");
    }
    return 0;
}
