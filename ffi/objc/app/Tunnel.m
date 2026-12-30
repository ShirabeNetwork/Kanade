// A packet tunnel that keeps a client running while iOS suspends the app. It
// routes nothing: what uses the client are the ports that it opens, which the
// app reaches too. A VPN would also have to turn the packets of packetFlow
// into connections to the SOCKS5 proxy.
#import "Shared.h"
#import <NetworkExtension/NetworkExtension.h>

@interface Tunnel : NEPacketTunnelProvider
@end

@implementation Tunnel {
    dispatch_queue_t _work;
    dispatch_source_t _timer;
    KNDClient *_client;
    NSUInteger _checks, _failed;
    uint64_t _last;
    double _pause;
}

- (void)startTunnelWithOptions:(NSDictionary<NSString *, NSObject *> *)options completionHandler:(void (^)(NSError *))done {
    _work = dispatch_queue_create("work", DISPATCH_QUEUE_SERIAL);
    NSDictionary *wanted = ((NETunnelProviderProtocol *)self.protocolConfiguration).providerConfiguration;
    dispatch_async(_work, ^{
        NSError *error;
        self->_client = [[KNDClient alloc] initWithConfiguration:configuration(wanted, wanted[@"KANADE_PASSWORD"], KNDLossB2on)
                                                         timeout:10
                                                           error:&error];
        if (!self->_client) {
            done(error);
            return;
        }
        [self watch];
        NEPacketTunnelNetworkSettings *settings = [[NEPacketTunnelNetworkSettings alloc] initWithTunnelRemoteAddress:wanted[@"KANADE_IP"]];
        // An address of the range for tests, and a route to nothing but another one.
        settings.IPv4Settings = [[NEIPv4Settings alloc] initWithAddresses:@[ @"198.18.0.1" ] subnetMasks:@[ @"255.255.255.255" ]];
        settings.IPv4Settings.includedRoutes = @[ [[NEIPv4Route alloc] initWithDestinationAddress:@"198.18.0.2" subnetMask:@"255.255.255.255"] ];
        [self setTunnelNetworkSettings:settings completionHandler:done];
    });
}

/// Asks the server every 5 seconds, also while nobody uses the phone.
- (void)watch {
    _last = clock_gettime_nsec_np(CLOCK_MONOTONIC_RAW);
    _timer = dispatch_source_create(DISPATCH_SOURCE_TYPE_TIMER, 0, 0, _work);
    dispatch_source_set_timer(_timer, dispatch_walltime(NULL, 0), 5 * NSEC_PER_SEC, 0);
    dispatch_source_set_event_handler(_timer, ^{
        uint64_t now = clock_gettime_nsec_np(CLOCK_MONOTONIC_RAW);
        self->_pause = MAX(self->_pause, (now - self->_last) / 1e9);
        self->_last = now;
        self->_checks++;
        self->_failed += ![self->_client checkWithTimeout:4 error:nil];
    });
    dispatch_resume(_timer);
}

- (void)stopTunnelWithReason:(NEProviderStopReason)reason completionHandler:(void (^)(void))done {
    dispatch_async(_work, ^{
        if (self->_timer) {
            dispatch_source_cancel(self->_timer);
        }
        [self->_client stop];
        done();
    });
}

/// Tells the app where the client is and how it does.
- (void)handleAppMessage:(NSData *)message completionHandler:(void (^)(NSData *))answer {
    NSUInteger closed = 0;
    if ([message isEqual:[@"release" dataUsingEncoding:NSUTF8StringEncoding]]) {
        closed = [_client releaseConnectionsQuietFor:0];
    }
    dispatch_async(_work, ^{
        Memory m = memory();
        answer([NSJSONSerialization dataWithJSONObject:@{
            @"socks5" : @([self->_client socks5PortAtIndex:0]),
            @"forward" : @([self->_client forwardPortAtIndex:0]),
            @"udp" : @([self->_client forwardUDPPortAtIndex:0]),
            // Another one if iOS has ended it and started it again.
            @"process" : @(getpid()),
            @"connections" : @(self->_client.statistics.connections),
            @"released" : @(closed),
            @"client" : summary(self->_client),
            @"summary" : [NSString stringWithFormat:@"%lu checks, %lu failed, longest pause %.0f s, %.1f MB, at most %.1f of %.0f MB",
                                                    (unsigned long)self->_checks, (unsigned long)self->_failed, self->_pause, m.now, m.peak, m.limit],
        } options:0 error:nil]);
        self->_checks = self->_failed = 0;
        self->_pause = 0;
    });
}

@end
