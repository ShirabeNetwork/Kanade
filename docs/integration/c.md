# kanade in C and C++

[All integrations](README.md) · **Experimental**

For Linux with glibc 2.34 or later (x64, arm64), macOS 13 or later, and Windows 10 or later (x64). The library also exists for Android and iOS, where the packages for [Android](android.md), [Swift](swift.md) and [Objective-C](objective-c.md) are easier.

## Install

```sh
version=0.4.2-beta
target=linux-x64   # or linux-arm64, macos-arm64, macos-x64
url=https://github.com/ShirabeNetwork/Kanade/releases/download/v$version
curl -L -O $url/libkanade-$version-$target.tar.gz -O $url/SHA256SUMS
shasum -a 256 --check --ignore-missing SHA256SUMS
tar xzf libkanade-$version-$target.tar.gz
```

For Windows it is `libkanade-0.4.2-beta-windows-x64.zip`.

| | |
|---|---|
| `include/kanade.h` | The interface. It documents every function. |
| `lib/` | libkanade, and libcronet, which it loads from the directory that it is in itself. On Windows also `kanade.lib`. |
| `example/example.c` | A SOCKS5 proxy until you press Enter. |
| `licenses/` | What your program has to pass on. |

## Use it

This starts a client, loads a page through it with libcurl, and stops it.

```c
#include <stdio.h>
#include <stdlib.h>

#include <curl/curl.h>
#include <kanade.h>

static const char *advice(kanade_status status) {
    switch (status) {
    case KANADE_ERROR_ARGUMENT:
    case KANADE_ERROR_CONFIG:
        return "check the settings";
    case KANADE_ERROR_LISTEN:
        return "the port is taken";
    case KANADE_ERROR_LIBCRONET:
        return "install this program again";
    case KANADE_ERROR_UNREACHABLE:
        return "check the network and try again";
    case KANADE_ERROR_REFUSED:
        return "check the user name and the password";
    default: /* KANADE_ERROR_INTERNAL, and what later versions add */
        return "please report this";
    }
}

/* NULL if it does not start. Blocks for up to 10 seconds. */
static kanade_client *start(const char *password) {
    kanade_client *client = NULL;
    char *error = NULL;
    kanade_config *config = kanade_config_new();
    kanade_status status = kanade_config_set_server(config, "proxy.example.org", 443, "alice", password);
    if (!status) status = kanade_config_add_socks5(config, "127.0.0.1", 0, NULL, NULL);
    if (!status) status = kanade_start(config, 10000, &client, &error);
    kanade_config_free(config);
    if (status) {
        fprintf(stderr, "%s: %s\n", error ? error : "a setting is wrong", advice(status));
        kanade_string_free(error);
    }
    return client;
}

int main(void) {
    kanade_client *client = start(getenv("KANADE_PASSWORD"));
    if (!client) return 1;

    char proxy[64];
    snprintf(proxy, sizeof proxy, "socks5h://127.0.0.1:%d", kanade_port(client, KANADE_INBOUND_SOCKS5, 0));
    CURL *curl = curl_easy_init();
    curl_easy_setopt(curl, CURLOPT_URL, "https://example.com/");
    curl_easy_setopt(curl, CURLOPT_PROXY, proxy);
    CURLcode code = curl_easy_perform(curl);
    if (code) fprintf(stderr, "%s\n", curl_easy_strerror(code));
    curl_easy_cleanup(curl);

    kanade_stop(client);
    return code != 0;
}
```

```sh
sdk=$PWD/libkanade-0.4.2-beta-linux-x64
cc app.c -I$sdk/include -L$sdk/lib -lkanade -lcurl -Wl,-rpath,$sdk/lib -o app
KANADE_PASSWORD=... ./app
```

It is `socks5h` and not `socks5`: with the `h`, curl leaves the name to the proxy. Otherwise your computer looks it up itself, outside of the tunnel.

All text is UTF-8 and copied, so you may free it right after the call. Every function of `kanade.h` may be called on any thread. Most block, so keep them off the thread of a user interface.

With CMake:

```cmake
set(KANADE "${CMAKE_SOURCE_DIR}/libkanade-0.4.2-beta-linux-x64")
add_library(kanade SHARED IMPORTED)
set_target_properties(kanade PROPERTIES
    IMPORTED_LOCATION "${KANADE}/lib/${CMAKE_SHARED_LIBRARY_PREFIX}kanade${CMAKE_SHARED_LIBRARY_SUFFIX}"
    IMPORTED_IMPLIB "${KANADE}/lib/kanade.lib"
    INTERFACE_INCLUDE_DIRECTORIES "${KANADE}/include")
target_link_libraries(app PRIVATE kanade)
```

### More settings

- `kanade_config_set_link()` takes the server from a `kanade://` link instead.
- `kanade_config_add_forward()` and `kanade_config_add_forward_udp()` open a port that leads to one target, for programs that know no SOCKS5.
- `kanade_config_add_socks5(config, "127.0.0.1", 0, "app", secret)` demands a login. Make `secret` anew at each start, and give both to curl with `CURLOPT_PROXYUSERPWD`.
- `kanade_config_set_max_connections()`, `kanade_config_set_idle_timeout()` and `kanade_config_set_memory_limit()` are for devices with little memory, [see below](#memory-and-connections).
- `kanade_config_load()` reads a configuration file of `kanade-client`. The other functions can change it further.

### Private networks

[What they are, and what the server needs](README.md#private-networks). Each device makes a key at its first start:

```c
char *key = kanade_device_key_new();              /* a secret, to keep like a password */
char *public_key = kanade_device_key_public(key); /* for the other side */
```

You free both with `kanade_string_free()`. The visitor reaches the network through ports that lead into it:

```c
kanade_config_set_device_key(config, key);
kanade_config_add_network(config, "home", gateway_public_key);
kanade_config_add_forward_via(config, "home", "127.0.0.1", 0, "192.168.1.1:80");
```

Start the client as above. Then `kanade_port_via(client, "home", KANADE_INBOUND_FORWARD, 0)` is the port of the router's web page. `kanade_config_add_socks5_via()` and `kanade_config_add_forward_udp_via()` do the same for a SOCKS5 proxy and for UDP.

The gateway needs no ports, only the devices that may come in, and what each of them may reach, with spaces in between:

```c
kanade_config_set_device_key(config, key);
kanade_config_set_gateway(config, "home");
kanade_config_add_visitor(config, "laptop", laptop_public_key, "tcp://192.168.1.1:80 udp://192.168.1.1:53");
```

All of these return a `kanade_status`. What is wrong with an ID, a public key or a rule, `kanade_start()` says.

## Errors

Functions that can fail return a `kanade_status`, and `KANADE_OK` is 0.

| Status | Meaning | What to do |
|---|---|---|
| `KANADE_ERROR_ARGUMENT` | An argument is `NULL`, not UTF-8 or not what the function asks for. | If the user typed it, ask again. |
| `KANADE_ERROR_CONFIG` | A setting is missing or wrong. | The same. |
| `KANADE_ERROR_LISTEN` | The port is most likely taken. | Use port 0 and `kanade_port()`. |
| `KANADE_ERROR_LIBCRONET` | libcronet is not there or does not start. | It has to be in the same directory as libkanade. |
| `KANADE_ERROR_UNREACHABLE` | The server does not answer, or has another certificate. | Try again later. |
| `KANADE_ERROR_REFUSED` | The server does not accept the login, or is no kanade server. | Ask for the login. Do not try again with the same one. |
| `KANADE_ERROR_INTERNAL` | A mistake in the library. | Report it. |

A function with a `char **error` sets it to a message on failure, which you free with `kanade_string_free()`. After `kanade_start()` has failed, nothing is left running and there is nothing to stop.

A program that may start without a network passes 0 as the time of `kanade_start()`. Then it does not ask the server, and the client connects when it is first needed. `kanade_check()` asks at any time, and returns the same errors.

For more detail, take the log:

```c
static void on_log(void *context, kanade_log_level level, const char *message) {
    (void)context;
    fprintf(stderr, "kanade[%d]: %s\n", (int)level, message);
}

kanade_set_log(KANADE_LOG_INFO, on_log, NULL);
```

The function is called on other threads, possibly on several at once. It must return soon and must not call the library.

## While it runs

- A client connects again by itself after the network was gone.
- `kanade_stop()` closes all connections and returns when that is done. Nothing may use the client from then on, also not on another thread.
- Any number of clients can run at once.
- Call nothing of this in a child process after `fork()`, and never unload the library.

### Memory and connections

[What takes memory, and what the limits do](README.md#memory-and-connections). To see what a client holds:

```c
kanade_stats stats = {.size = sizeof stats};
if (kanade_get_stats(client, &stats) == KANADE_OK)
    printf("%llu connections, %llu UDP flows, %.1f MB\n", (unsigned long long)stats.connections,
           (unsigned long long)stats.flows, (double)stats.memory / 1e6);
```

`size` lets later versions add something at the end without breaking your program.

When the system says that it needs memory, close what is not in use:

```c
kanade_release(client, 60000); /* what has been quiet for a minute */
kanade_release(client, 0);     /* everything */
```

It returns the number of connections it closed, once their memory is free. That takes some milliseconds, and at most about a second.

## Ship it

Put libkanade and libcronet into the same directory, whichever that is.

- **Linux:** link with `-Wl,-rpath,'$ORIGIN'` if that is the directory of your program.
- **macOS:** link with `-Wl,-rpath,@executable_path/../Frameworks` for an app, and sign both libraries with your own identity. They have only an ad hoc signature.
- **Windows:** both DLLs go next to the `.exe`.

Pass on what is in `licenses/`.

## From other languages

Whatever can call C can use the library: opaque pointers, integers and text, and a callback only for the log. Load libkanade, see that `kanade_api_version()` returns the `KANADE_API_VERSION` that you wrote your code for. In languages that fork their processes, start the client in the child.

## When it does not work

| What you see | Why |
|---|---|
| `error while loading shared libraries: libkanade.so` | The system does not know where it is. Set the rpath as above. |
| `version 'GLIBC_2.34' not found` | The system is older than Debian 12, Ubuntu 22.04 or RHEL 9. |
| macOS refuses to open the library | A browser downloaded it. `xattr -d com.apple.quarantine lib/*` allows it. |
| `KANADE_ERROR_UNREACHABLE` though the server runs | It needs UDP, by default to port 443. Many company networks block that. |
