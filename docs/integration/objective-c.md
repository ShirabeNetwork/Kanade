# kanade in Objective-C, on iOS and macOS

[All integrations](README.md) · **Experimental**

For iOS 15 or later and macOS 13 or later. It is the same package as for [Swift](swift.md), whose guide has more about the background of iOS and the App Store.

## Install

In Xcode, *File › Add Package Dependencies…*, with the address `https://github.com/ShirabeNetwork/Kanade` and the exact version `0.4.1-beta`. Add the product `Kanade` to the target of your app. It brings two frameworks, `CKanade` and `Cronet`, which Xcode puts into your app and signs.

```objc
#import <Kanade/Kanade.h>
```

## Use it

One client, and an `NSURLSession` that uses it. That needs iOS 17 or macOS 14. Older ones have no setting for a SOCKS5 proxy; there, open a port that leads to one target with `KNDForward`.

```objc
#import <Kanade/Kanade.h>
#import <Network/NSURLSession+Network.h>

static NSString *advice(NSError *error) {
    if (![error.domain isEqualToString:KNDErrorDomain]) {
        return @"not an error of kanade";
    }
    switch (error.code) {
    case KNDErrorArgument:
    case KNDErrorConfiguration:
        return @"check the settings";
    case KNDErrorListen:
        return @"the port is taken";
    case KNDErrorLibcronet:
        return @"install this app again";
    case KNDErrorUnreachable:
        return @"check the network and try again";
    case KNDErrorRefused:
        return @"check the user name and the password";
    default: // KNDErrorInternal, and what later versions add
        return @"please report this";
    }
}

/// nil if it does not start. Blocks for up to 10 seconds, so not on the main thread.
static KNDClient *start(NSString *password, NSString *login, NSError **error) {
    KNDSocks5 *socks5 = [[KNDSocks5 alloc] initWithPort:0];
    // Without a login, others on the same device could use the server.
    socks5.username = @"app";
    socks5.password = login;
    KNDConfiguration *configuration = [KNDConfiguration new];
    configuration.server = [[KNDServer alloc] initWithName:@"proxy.example.org" username:@"alice" password:password];
    configuration.socks5 = @[ socks5 ];
    return [[KNDClient alloc] initWithConfiguration:configuration timeout:10 error:error];
}

API_AVAILABLE(ios(17), macos(14))
static NSURLSession *sessionThrough(KNDClient *client, NSString *login) {
    NSString *port = @([client socks5PortAtIndex:0]).stringValue;
    nw_proxy_config_t proxy = nw_proxy_config_create_socksv5(nw_endpoint_create_host("127.0.0.1", port.UTF8String));
    nw_proxy_config_set_username_and_password(proxy, "app", login.UTF8String);
    NSURLSessionConfiguration *configuration = NSURLSessionConfiguration.ephemeralSessionConfiguration;
    configuration.proxyConfigurations = @[ proxy ];
    return [NSURLSession sessionWithConfiguration:configuration];
}
```

And a page through it:

```objc
dispatch_async(dispatch_get_global_queue(QOS_CLASS_USER_INITIATED, 0), ^{
    NSError *error;
    NSString *login = NSUUID.UUID.UUIDString;
    KNDClient *client = start(password, login, &error);
    if (!client) {
        NSLog(@"%@: %@", error.localizedDescription, advice(error));
        return;
    }
    NSURL *url = [NSURL URLWithString:@"https://example.com/"];
    [[sessionThrough(client, login) dataTaskWithURL:url completionHandler:^(NSData *data, NSURLResponse *response, NSError *failed) {
        NSLog(@"%@", failed ? failed.localizedDescription : [[NSString alloc] initWithData:data encoding:NSUTF8StringEncoding]);
        [client stop];
    }] resume];
});
```

Keep the client in a property if you need it longer than for one request: it ends when nothing refers to it any more. `NSURLSession` never uses a proxy for `localhost` and `127.0.0.1`, so do not test with a website on the same computer.

### More settings

- `configuration.link` takes the server from a `kanade://` link instead.
- `configuration.forward` and `configuration.forwardUDP` take a `KNDForward`, a port that leads to one target. `-forwardPortAtIndex:` says which port it is.
- `configuration.limits` says when to close connections, see [below](#while-it-runs).
- `configuration.file` reads a configuration file of `kanade-client`. Private networks need that.

## Errors

`-initWithConfiguration:timeout:error:` returns `nil`, and `-checkWithTimeout:error:` returns `NO`, with an error of the domain `KNDErrorDomain`:

| Code | Meaning | What to do |
|---|---|---|
| `KNDErrorArgument` | A setting is not what it should be, such as a name instead of an IP address. | If the user typed it, ask again. |
| `KNDErrorConfiguration` | A setting is missing or wrong. | The same. |
| `KNDErrorListen` | The port is most likely taken. | Use port 0 and `-socks5PortAtIndex:`. |
| `KNDErrorLibcronet` | libcronet is not there or does not start. | `Cronet.framework` is missing in the app. |
| `KNDErrorUnreachable` | The server does not answer, or has another certificate. | Try again later. |
| `KNDErrorRefused` | The server does not accept the login, or is no kanade server. | Ask for the login. Do not try again with the same one. |
| `KNDErrorInternal` | A mistake in the library. | Report it. |
| `KNDErrorStopped` | The client has been stopped. | Start another one. |

After starting has failed, nothing is left running. If the client runs but a page does not load, `NSURLSession` gives its usual error of the domain `NSURLErrorDomain`.

An app that may start without a network passes 0 as the time. Then it does not ask the server, and the client connects when it is first needed.

For more detail, take the log. The block is called on several threads at once and must not call `KNDClient`:

```objc
[KNDClient setLogLevel:KNDLogLevelInfo handler:^(KNDLogLevel level, NSString *message) {
    NSLog(@"kanade %d: %@", level, message);
}];
```

## While it runs

- A client connects again by itself after the network was gone or changed.
- `-stop` closes all connections and returns when that is done. All methods block and may be called on any thread; keep them off the main one.
- `client.statistics` says how many connections are open and how much memory the process uses. `-releaseConnectionsQuietFor:` closes those that have been quiet for so many seconds, or all with 0; call it when iOS needs memory. [More about both, and the limits](swift.md#memory-and-connections).
- iOS suspends an app in the background and takes its ports away, and the client does not notice. Start another one when the app comes back. To go on in the background, it has to be in a Network Extension: [how](swift.md#in-the-background-of-ios), and [a complete example in Objective-C](../../ffi/objc/app).

## Ship it, and when it does not work

As [in Swift](swift.md#ship-it): the privacy manifest, the licences, and the usual problems are the same.
