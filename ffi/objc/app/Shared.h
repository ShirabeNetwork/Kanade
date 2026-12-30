// What the app and its tunnel have in common.
#import <Kanade/Kanade.h>
#import <mach/mach.h>
#import <os/proc.h>

/// In MB, as iOS counts it against the limit of a process: now, the most so
/// far, and the limit.
typedef struct {
    double now, peak, limit;
} Memory;

static inline Memory memory(void) {
    task_vm_info_data_t info;
    mach_msg_type_number_t count = TASK_VM_INFO_COUNT;
    if (task_info(mach_task_self(), TASK_VM_INFO, (task_info_t)&info, &count) != KERN_SUCCESS) {
        return (Memory){NAN, NAN, NAN};
    }
    double left = os_proc_available_memory() / 1e6, now = info.phys_footprint / 1e6;
    return (Memory){now, info.ledger_phys_footprint_peak / 1e6, left > 0 ? now + left : NAN};
}

/// What a client says about itself.
static inline NSString *summary(KNDClient *client) {
    KNDStatistics *s = client.statistics;
    return [NSString stringWithFormat:@"%llu connections, %llu flows, %.1f MB buffered, %llu closed, %llu refused, %.1f of %.1f MB",
                                      s.connections, s.flows, s.buffered / 1e6, s.closed, s.refused, s.memory / 1e6, s.memoryLimit / 1e6];
}

/// A client for the server in the settings, which scripts/ffi.py explains.
static inline KNDConfiguration *configuration(NSDictionary<NSString *, NSString *> *settings, NSString *password, KNDLoss loss) {
    NSURL *ca = [NSFileManager.defaultManager.temporaryDirectory URLByAppendingPathComponent:@"ca.pem"];
    [settings[@"KANADE_CA"] writeToURL:ca atomically:YES encoding:NSUTF8StringEncoding error:nil];
    KNDServer *server = [[KNDServer alloc] initWithName:settings[@"KANADE_SERVER"] username:settings[@"KANADE_USERNAME"] password:password];
    server.port = (uint16_t)settings[@"KANADE_PORT"].intValue;
    server.ip = settings[@"KANADE_IP"];
    server.ca = ca;
    KNDConfiguration *configuration = [KNDConfiguration new];
    configuration.server = server;
    configuration.loss = @(loss);
    configuration.socks5 = @[ [KNDSocks5 new] ];
    NSURL *website = [NSURL URLWithString:settings[@"KANADE_TEST_URL"]];
    configuration.forward = @[ [[KNDForward alloc] initWithPort:0 target:[NSString stringWithFormat:@"%@:%@", website.host, website.port]] ];
    configuration.forwardUDP = @[ [[KNDForward alloc] initWithPort:0 target:settings[@"KANADE_TEST_UDP"]] ];
    return configuration;
}
