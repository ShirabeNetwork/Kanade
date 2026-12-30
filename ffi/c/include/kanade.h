/*
 * kanade.h: a kanade client inside of your program.
 *
 * Experimental: this may still change in incompatible ways before 1.0.
 *
 *     kanade_config *config = kanade_config_new();
 *     kanade_config_set_server(config, "proxy.example.org", 443, "alice", password);
 *     kanade_config_add_socks5(config, "127.0.0.1", 1080, NULL, NULL);
 *
 *     kanade_client *client = NULL;
 *     char *error = NULL;
 *     kanade_status status = kanade_start(config, 10000, &client, &error);
 *     kanade_config_free(config);
 *     if (status != KANADE_OK) {
 *         fprintf(stderr, "%s\n", error);
 *         kanade_string_free(error);
 *         return 1;
 *     }
 *     ...            // SOCKS5 on 127.0.0.1:1080
 *     kanade_stop(client);
 *
 * Text. All strings are UTF-8 and end with a zero byte. What you pass in is
 * copied, so you may free it right after the call. Where a function takes a
 * `char **error`, it may be NULL. Otherwise it is set to NULL on success and
 * to a message on failure, which you free with kanade_string_free(). Messages
 * are for people, never contain the password, and may change.
 *
 * Threads. All functions may be called on any thread. They block, so do not
 * start or stop a client on the thread of a user interface. Do not change or
 * free a configuration while another thread uses it, and call nothing with a
 * client that is being stopped or has been.
 *
 * NULL is no crash: a function with a result returns KANADE_ERROR_ARGUMENT or
 * 0, and the others do nothing.
 *
 * Do not call any of this in a child process after fork(), and do not unload
 * the library.
 */
#ifndef KANADE_H
#define KANADE_H

#include <stddef.h>
#include <stdint.h>

#if defined(_WIN32) && !defined(KANADE_NO_IMPORT)
#define KANADE_API __declspec(dllimport)
#else
#define KANADE_API
#endif

#ifdef __cplusplus
extern "C" {
#endif

/* The version of this interface. It grows with every incompatible change. */
#define KANADE_API_VERSION 1

/* KANADE_API_VERSION of the library that is loaded. */
KANADE_API uint32_t kanade_api_version(void);

/* The version of kanade, such as "0.4.0". Do not free it. */
KANADE_API const char *kanade_version(void);

/* What happened. Treat values that you do not know like KANADE_ERROR_INTERNAL. */
typedef int32_t kanade_status;
enum {
    KANADE_OK = 0,
    /* An argument is NULL, not UTF-8 or not what the function asks for. */
    KANADE_ERROR_ARGUMENT = 1,
    /* A setting is missing or wrong. */
    KANADE_ERROR_CONFIG = 2,
    /* It cannot listen, most likely because the port is taken. */
    KANADE_ERROR_LISTEN = 3,
    /* libcronet is not there or does not start. */
    KANADE_ERROR_LIBCRONET = 4,
    /* The server does not answer, or its certificate is not the right one. */
    KANADE_ERROR_UNREACHABLE = 5,
    /* Something answers, but it does not accept the user name and password or
     * is no kanade server. Servers do not tell which. */
    KANADE_ERROR_REFUSED = 6,
    /* A mistake in this library. */
    KANADE_ERROR_INTERNAL = 7
};

/* Free a message or a key. */
KANADE_API void kanade_string_free(char *text);

/* --- Configuration ------------------------------------------------------- */

/* Settings for clients. You free it, also after it has been used. */
typedef struct kanade_config kanade_config;

/* Without any settings. A client needs a server and something to do: inbounds,
 * which are ports for applications, or private networks. */
KANADE_API kanade_config *kanade_config_new(void);

/* Everything from a configuration file of kanade-client. The functions below can
 * do the same without a file, and can change it further. */
KANADE_API kanade_status kanade_config_load(const char *path, kanade_config **config, char **error);

KANADE_API void kanade_config_free(kanade_config *config);

/* The server: its domain name, which is also the name in its certificate, its
 * port (usually 443), and your login. Forgets what was set for another server
 * with the functions below. */
KANADE_API kanade_status kanade_config_set_server(kanade_config *config, const char *name, uint16_t port,
                                                  const char *username, const char *password);

/* The server and the loss strategy from a kanade:// link. Forgets the same. */
KANADE_API kanade_status kanade_config_set_link(kanade_config *config, const char *link, char **error);

/* Connect to this address instead of resolving the name. NULL resolves it. */
KANADE_API kanade_status kanade_config_set_server_ip(kanade_config *config, const char *ip);

/* The name in the certificate, if the server is reached at another one, such
 * as a relay. NULL is the name of the server. */
KANADE_API kanade_status kanade_config_set_server_sni(kanade_config *config, const char *sni);

/* A PEM file with the only root certificates to trust. NULL trusts what
 * Chromium does. The certificate is always checked. */
KANADE_API kanade_status kanade_config_set_server_ca(kanade_config *config, const char *path);

/* What makes uploads survive packet loss. */
typedef int32_t kanade_loss;
enum {
    KANADE_LOSS_B2ON = 0, /* the default */
    KANADE_LOSS_B2ON_RECOVERY = 1
};
KANADE_API kanade_status kanade_config_set_loss(kanade_config *config, kanade_loss loss);

/* Limits, for a device with little memory, see kanade_release(). The default is
 * none, except that iOS sets one for the memory. 0 is the default everywhere.
 *
 * The most TCP connections and UDP flows of applications at once. One more takes
 * the place of the one that has been quiet the longest, or is refused if all of
 * them have been in use during the last two seconds. */
KANADE_API kanade_status kanade_config_set_max_connections(kanade_config *config, uint32_t count);

/* Close every connection without a byte in either direction for this long. */
KANADE_API kanade_status kanade_config_set_idle_timeout(kanade_config *config, uint32_t timeout_ms);

/* The memory that your process may use, in bytes, at least 16 MiB. From three
 * quarters of it on, buffers get smaller and connections that have been quiet
 * for a minute are closed; from nine tenths on, two seconds are enough, and new
 * connections only take the place of others. This is about everything in your
 * process, but only connections can be closed. The default is what iOS says that
 * the process may use, and no limit elsewhere. */
KANADE_API kanade_status kanade_config_set_memory_limit(kanade_config *config, uint64_t bytes);

/* The libcronet shared library. NULL, the default, takes the one next to this
 * library. It becomes a part of your process, so never take the path from
 * somebody you do not trust. */
KANADE_API kanade_status kanade_config_set_libcronet(kanade_config *config, const char *path);

/* Listen for SOCKS5, TCP and UDP. `address` is an IP address, usually
 * "127.0.0.1". Port 0 lets the system choose, see kanade_port(). With a user
 * name and a password, applications have to log in; without, both are NULL.
 * Everybody who can reach the port can use the server, on a computer also the
 * other programs and users. */
KANADE_API kanade_status kanade_config_add_socks5(kanade_config *config, const char *address, uint16_t port,
                                                  const char *username, const char *password);

/* Carry every TCP connection to this port to `target`, a name or an address
 * with a port as the server sees it, such as "example.net:22". */
KANADE_API kanade_status kanade_config_add_forward(kanade_config *config, const char *address, uint16_t port,
                                                   const char *target);

/* The same for UDP packets. */
KANADE_API kanade_status kanade_config_add_forward_udp(kanade_config *config, const char *address, uint16_t port,
                                                       const char *target);

/* --- Private networks ---------------------------------------------------- */

/* A client inside of a private network, its gateway, lets chosen devices, the
 * visitors, reach chosen addresses there. It opens no port to the outside: both
 * only connect to the server, which has to allow it to their users.
 *
 *     // The visitor. Its port 8080 leads to the web page of the router there.
 *     kanade_config_set_device_key(config, key);
 *     kanade_config_add_network(config, "home", gateway_key);
 *     kanade_config_add_forward_via(config, "home", "127.0.0.1", 8080, "192.168.1.1:80");
 *
 *     // The gateway, which lets it.
 *     kanade_config_set_device_key(config, key);
 *     kanade_config_set_gateway(config, "home");
 *     kanade_config_add_visitor(config, "laptop", laptop_key, "tcp://192.168.1.1:80");
 *
 * kanade_start() says what is wrong with these settings. */

/* A new key for this device, 64 digits. It is a secret: make it once and keep it
 * where the system keeps passwords. NULL if that fails. You free it. */
KANADE_API char *kanade_device_key_new(void);

/* The public half of a device key, which others need to know this device. NULL
 * if `key` is not one. You free it. */
KANADE_API char *kanade_device_key_public(const char *key);

/* Who this device is to gateways and visitors: a key from
 * kanade_device_key_new(). */
KANADE_API kanade_status kanade_config_set_device_key(kanade_config *config, const char *key);

/* Visit a private network: the ID of its gateway, and the public key of that
 * device. What goes there is up to the next three functions. */
KANADE_API kanade_status kanade_config_add_network(kanade_config *config, const char *id, const char *key);

/* As without `_via`, but everything that arrives goes into the private network
 * with the ID `network`, and nothing to the internet. Targets are IPv4 addresses
 * there. NULL is the same as without. */
KANADE_API kanade_status kanade_config_add_socks5_via(kanade_config *config, const char *network, const char *address,
                                                      uint16_t port, const char *username, const char *password);
KANADE_API kanade_status kanade_config_add_forward_via(kanade_config *config, const char *network, const char *address,
                                                       uint16_t port, const char *target);
KANADE_API kanade_status kanade_config_add_forward_udp_via(kanade_config *config, const char *network,
                                                           const char *address, uint16_t port, const char *target);

/* Be the gateway with this ID, of up to 63 lowercase letters, digits and hyphens,
 * without visitors yet. A gateway does not need any inbounds. */
KANADE_API kanade_status kanade_config_set_gateway(kanade_config *config, const char *id);

/* Let the device with the public key `key` reach what is in `allow`, and nothing
 * else: rules with spaces in between, each of which is a protocol, an IPv4
 * address or network, and a port or `*`, such as "tcp://192.168.1.16/28:443". The
 * name is for the log. */
KANADE_API kanade_status kanade_config_add_visitor(kanade_config *config, const char *name, const char *key,
                                                   const char *allow);

/* --- Client -------------------------------------------------------------- */

typedef struct kanade_client kanade_client;

/* Start a client and see that the server answers and accepts the login, for up
 * to `timeout_ms`. With 0 it does not ask the server; the client then connects
 * when an application first needs it. That is for a program that starts
 * without a network.
 *
 * On failure nothing is left running and *client is NULL. A client connects
 * again by itself whenever the network comes back. The configuration is only
 * read. Any number of clients can run at once. */
KANADE_API kanade_status kanade_start(const kanade_config *config, uint32_t timeout_ms, kanade_client **client,
                                      char **error);

/* Whether the server answers and accepts the login now. */
KANADE_API kanade_status kanade_check(const kanade_client *client, uint32_t timeout_ms, char **error);

typedef int32_t kanade_inbound;
enum {
    KANADE_INBOUND_SOCKS5 = 0,
    KANADE_INBOUND_FORWARD = 1,
    KANADE_INBOUND_FORWARD_UDP = 2
};

/* The port of the first (`index` 0), second, ... listener of a kind, in the
 * order they were added. 0 if there is none. */
KANADE_API uint16_t kanade_port(const kanade_client *client, kanade_inbound kind, size_t index);

/* The same among those that lead into the private network with the ID `network`,
 * or for NULL among those that do not lead into any. */
KANADE_API uint16_t kanade_port_via(const kanade_client *client, const char *network, kanade_inbound kind,
                                    size_t index);

/* What a client does and holds at the moment. */
typedef struct kanade_stats {
    /* Set this to sizeof(kanade_stats) before the call. Later versions may have
     * more at the end. */
    size_t size;
    /* Open TCP connections of applications. */
    uint64_t connections;
    /* Open UDP flows. */
    uint64_t flows;
    /* Bytes of memory in the buffers of both. What Chromium has received and an
     * application has not taken yet is not in here. */
    uint64_t buffered;
    /* Bytes that applications have sent and got since the start. */
    uint64_t sent;
    uint64_t received;
    /* Connections and flows that a limit or kanade_release() has closed. */
    uint64_t closed;
    /* Those that a limit has kept from opening. */
    uint64_t refused;
    /* The memory of your whole process as the system counts it, and how much that
     * may become, from the configuration or from iOS. 0 if it is not known. */
    uint64_t memory;
    uint64_t memory_limit;
} kanade_stats;

/* Fill `stats`. This is quick, so a user interface may ask every second. */
KANADE_API kanade_status kanade_get_stats(const kanade_client *client, kanade_stats *stats);

/* Close the TCP connections and UDP flows without a byte in either direction for
 * `quiet_ms`, or all of them with 0, and return how many there were. Call this
 * when the system says that memory is low. When it returns, their memory is
 * free. That takes some milliseconds and at most about a second.
 *
 * Applications see a connection that was cut, not one that has ended, and
 * usually open a new one. The client goes on: its ports stay open, and so does
 * its own connection to the server. */
KANADE_API uint32_t kanade_release(const kanade_client *client, uint32_t quiet_ms);

/* End a client and free it. When this returns, its ports are free and all its
 * connections are closed. */
KANADE_API void kanade_stop(kanade_client *client);

/* --- Log ----------------------------------------------------------------- */

typedef int32_t kanade_log_level;
enum {
    KANADE_LOG_ERROR = 1,
    KANADE_LOG_WARN = 2,
    KANADE_LOG_INFO = 3,
    KANADE_LOG_DEBUG = 4
};

/* `message` is only valid during the call. */
typedef void (*kanade_log_function)(void *context, kanade_log_level level, const char *message);

/* Hand every message up to `level` to `function`, for all clients. NULL, the
 * default, logs nothing. When this returns, the function that was set before
 * is not running and will not be called again.
 *
 * It is called on threads of this library, possibly on several at once. It
 * must return soon and must not call this library. Messages of the level DEBUG
 * name the targets that applications connect to. */
KANADE_API void kanade_set_log(kanade_log_level level, kanade_log_function function, void *context);

#ifdef __cplusplus
}
#endif

#endif /* KANADE_H */
