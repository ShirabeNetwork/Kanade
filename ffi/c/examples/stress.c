/* What a careful program does not do, and starting and stopping many times.
 * scripts/ffi.py runs it, with the same variables as for example.c. */
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

#include "kanade.h"

#ifdef __cplusplus
#error "this is C"
#endif

#if defined(_WIN32)
#include <windows.h>
#include <tlhelp32.h>
static int threads(void) {
    HANDLE all = CreateToolhelp32Snapshot(TH32CS_SNAPTHREAD, 0);
    THREADENTRY32 entry = {.dwSize = sizeof entry};
    int count = 0;
    for (BOOL more = Thread32First(all, &entry); more; more = Thread32Next(all, &entry))
        count += entry.th32OwnerProcessID == GetCurrentProcessId();
    CloseHandle(all);
    return count;
}
static int files(void) {
    DWORD count = 0;
    GetProcessHandleCount(GetCurrentProcess(), &count);
    return (int)count;
}
#else
#include <dirent.h>
#include <unistd.h>
static int entries(const char *path) {
    DIR *directory = opendir(path);
    int count = 0;
    while (directory && readdir(directory)) count++;
    if (directory) closedir(directory);
    return count;
}
#if defined(__APPLE__)
#include <mach/mach.h>
#include <sys/socket.h>
static int threads(void) {
    thread_act_array_t list;
    mach_msg_type_number_t count = 0;
    task_threads(mach_task_self(), &list, &count);
    for (mach_msg_type_number_t i = 0; i < count; i++) mach_port_deallocate(mach_task_self(), list[i]);
    vm_deallocate(mach_task_self(), (vm_address_t)list, count * sizeof *list);
    return (int)count;
}
static int files(void) { return entries("/dev/fd"); }
/* Sockets to a network that raise SIGPIPE, which ends a program that does not
 * expect it. iOS brings that about by taking the sockets of suspended apps away.
 * -1 if there are no sockets at all. */
static int dangerous(void) {
    int all = 0, found = 0;
    for (int fd = 3; fd < 256; fd++) {
        struct sockaddr_storage name = {0};
        int off = 1;
        socklen_t size = sizeof off, length = sizeof name;
        if (!getsockname(fd, (struct sockaddr *)&name, &length) &&
            (name.ss_family == AF_INET || name.ss_family == AF_INET6)) {
            all++;
            found += getsockopt(fd, SOL_SOCKET, SO_NOSIGPIPE, &off, &size) || !off;
        }
    }
    return all ? found : -1;
}
#else
static int threads(void) { return entries("/proc/self/task"); }
static int files(void) { return entries("/proc/self/fd"); }
#endif
#endif

static int failures;
#define EXPECT(condition)                                     \
    do {                                                      \
        if (!(condition)) {                                   \
            printf("line %d: not %s\n", __LINE__, #condition); \
            failures++;                                       \
        }                                                     \
    } while (0)

static kanade_config *configured(const char *password) {
    kanade_config *config = kanade_config_new();
    EXPECT(!kanade_config_set_server(config, getenv("KANADE_SERVER"), (uint16_t)atoi(getenv("KANADE_PORT")),
                                     getenv("KANADE_USERNAME"), password));
    EXPECT(!kanade_config_set_server_ip(config, getenv("KANADE_IP")));
    EXPECT(!kanade_config_set_server_ca(config, getenv("KANADE_CA")));
    EXPECT(!kanade_config_set_libcronet(config, getenv("KANADE_LIBCRONET")));
    return config;
}

/* Its status, with nothing left behind. */
static kanade_status fails(const kanade_config *config, uint32_t timeout, const char *word) {
    kanade_client *client = (kanade_client *)&client;
    char *error = NULL;
    kanade_status status = kanade_start(config, timeout, &client, &error);
    EXPECT(client == NULL);
    EXPECT(error != NULL);
    if (error) {
        printf("%d: %s\n", (int)status, error);
        EXPECT(strstr(error, word) != NULL);
        EXPECT(strstr(error, getenv("KANADE_PASSWORD")) == NULL);
    }
    kanade_string_free(error);
    EXPECT(kanade_start(config, timeout, &client, NULL) == status);
    return status;
}

static void misuse(void) {
    kanade_config *config = kanade_config_new();
    kanade_client *client = NULL;
    char *error = NULL;
    const char *broken = "\xff\xfe";
    EXPECT(kanade_api_version() == KANADE_API_VERSION);
    EXPECT(strchr(kanade_version(), '.') != NULL);

    kanade_string_free(NULL);
    kanade_config_free(NULL);
    kanade_stop(NULL);
    EXPECT(kanade_port(NULL, 0, 0) == 0);
    EXPECT(kanade_check(NULL, 1, NULL) == KANADE_ERROR_ARGUMENT);
    EXPECT(kanade_release(NULL, 0) == 0);
    kanade_stats stats = {.size = sizeof stats};
    EXPECT(kanade_get_stats(NULL, &stats) == KANADE_ERROR_ARGUMENT);
    EXPECT(kanade_config_set_max_connections(NULL, 1) == KANADE_ERROR_ARGUMENT);
    EXPECT(kanade_config_set_idle_timeout(NULL, 1) == KANADE_ERROR_ARGUMENT);
    EXPECT(kanade_config_set_memory_limit(NULL, 0) == KANADE_ERROR_ARGUMENT);
    EXPECT(kanade_config_set_memory_limit(config, (16 << 20) - 1) == KANADE_ERROR_ARGUMENT);
    EXPECT(kanade_config_set_memory_limit(config, 16 << 20) == KANADE_OK);
    EXPECT(kanade_start(NULL, 0, &client, &error) == KANADE_ERROR_ARGUMENT);
    kanade_string_free(error);
    EXPECT(kanade_start(config, 0, NULL, NULL) == KANADE_ERROR_ARGUMENT);
    EXPECT(kanade_config_load("nowhere.toml", NULL, NULL) == KANADE_ERROR_ARGUMENT);
    EXPECT(kanade_config_set_link(config, NULL, NULL) == KANADE_ERROR_ARGUMENT);
    EXPECT(kanade_config_set_link(config, "kanade://nobody", NULL) == KANADE_ERROR_CONFIG);
    EXPECT(kanade_config_set_server(NULL, "a.example", 443, "a", "b") == KANADE_ERROR_ARGUMENT);
    EXPECT(kanade_config_set_server(config, NULL, 443, "a", "b") == KANADE_ERROR_ARGUMENT);
    EXPECT(kanade_config_set_server(config, broken, 443, "a", "b") == KANADE_ERROR_ARGUMENT);
    EXPECT(kanade_config_set_server(config, "a.example", 0, "a", "b") == KANADE_ERROR_ARGUMENT);
    EXPECT(kanade_config_set_server_ip(config, "a.example") == KANADE_ERROR_ARGUMENT);
    EXPECT(kanade_config_set_loss(config, 2) == KANADE_ERROR_ARGUMENT);
    EXPECT(kanade_config_add_socks5(config, "localhost", 0, NULL, NULL) == KANADE_ERROR_ARGUMENT);
    EXPECT(kanade_config_add_socks5(config, "127.0.0.1", 0, "a", NULL) == KANADE_ERROR_ARGUMENT);
    EXPECT(kanade_config_add_forward(config, "127.0.0.1", 0, "nowhere") == KANADE_ERROR_ARGUMENT);
    EXPECT(kanade_config_add_forward_udp(config, "127.0.0.1", 0, NULL) == KANADE_ERROR_ARGUMENT);

    EXPECT(fails(config, 0, "no server") == KANADE_ERROR_CONFIG);
    kanade_config *loaded = config;
    EXPECT(kanade_config_load("nowhere.toml", &loaded, &error) == KANADE_ERROR_CONFIG);
    EXPECT(loaded == NULL && error != NULL);
    kanade_string_free(error);
    kanade_config_free(config);
}

static void private_networks(void) {
    char *key = kanade_device_key_new(), *other = kanade_device_key_new();
    char *shown = kanade_device_key_public(key);
    EXPECT(key && other && strlen(key) == 64 && strcmp(key, other) != 0);
    EXPECT(shown && strlen(shown) == 64 && strcmp(key, shown) != 0);
    EXPECT(kanade_device_key_public(NULL) == NULL);
    EXPECT(kanade_device_key_public("no key") == NULL);

    kanade_config *config = configured(getenv("KANADE_PASSWORD"));
    EXPECT(kanade_config_set_device_key(config, NULL) == KANADE_ERROR_ARGUMENT);
    EXPECT(kanade_config_set_device_key(config, "no key") == KANADE_ERROR_ARGUMENT);
    EXPECT(kanade_config_add_network(config, "home", NULL) == KANADE_ERROR_ARGUMENT);
    EXPECT(kanade_config_set_gateway(config, NULL) == KANADE_ERROR_ARGUMENT);
    /* There is no gateway to visit. */
    EXPECT(kanade_config_add_visitor(config, "laptop", shown, "") == KANADE_ERROR_ARGUMENT);
    EXPECT(!kanade_config_add_forward_via(config, "home", "127.0.0.1", 0, "192.168.1.1:80"));
    EXPECT(fails(config, 0, "no network") == KANADE_ERROR_CONFIG);
    EXPECT(!kanade_config_add_network(config, "home", shown));
    EXPECT(fails(config, 0, "key of this device") == KANADE_ERROR_CONFIG);
    EXPECT(!kanade_config_set_device_key(config, other));
    EXPECT(!kanade_config_add_socks5_via(config, NULL, "127.0.0.1", 0, NULL, NULL));
    EXPECT(!kanade_config_add_socks5_via(config, "home", "127.0.0.1", 0, NULL, NULL));
    EXPECT(!kanade_config_add_forward_udp_via(config, "home", "127.0.0.1", 0, "192.168.1.1:53"));

    kanade_client *client = NULL;
    EXPECT(!kanade_start(config, 10000, &client, NULL));
    for (kanade_inbound kind = KANADE_INBOUND_SOCKS5; kind <= KANADE_INBOUND_FORWARD_UDP; kind++) {
        /* Only the first kind has one that does not go there. */
        size_t before = kind == KANADE_INBOUND_SOCKS5;
        EXPECT(kanade_port_via(client, "home", kind, 0) != 0);
        EXPECT(kanade_port_via(client, "home", kind, 0) == kanade_port(client, kind, before));
        EXPECT(kanade_port_via(client, "home", kind, 1) == 0);
        EXPECT(kanade_port_via(client, NULL, kind, 0) == (before ? kanade_port(client, kind, 0) : 0));
        EXPECT(kanade_port_via(client, "office", kind, 0) == 0);
    }
    EXPECT(kanade_port_via(client, "home", 7, 0) == 0 && kanade_port_via(client, "home", -1, 0) == 0);
    EXPECT(kanade_port_via(NULL, "home", 0, 0) == 0);
    kanade_stop(client);

    EXPECT(!kanade_config_add_forward_via(config, "home", "127.0.0.1", 0, "nas.example:80"));
    EXPECT(fails(config, 0, "IPv4") == KANADE_ERROR_CONFIG);
    kanade_config_free(config);

    /* A gateway needs no port. */
    config = configured(getenv("KANADE_PASSWORD"));
    EXPECT(!kanade_config_set_device_key(config, key));
    EXPECT(!kanade_config_set_gateway(config, "home"));
    EXPECT(!kanade_config_add_visitor(config, "laptop", shown, " tcp://192.168.1.1:80  udp://192.168.1.0/24:* "));
    EXPECT(!kanade_start(config, 10000, &client, NULL));
    kanade_stop(client);
    EXPECT(!kanade_config_add_visitor(config, "phone", shown, ""));
    EXPECT(fails(config, 0, "the same key") == KANADE_ERROR_CONFIG);
    EXPECT(!kanade_config_set_gateway(config, "home"));
    EXPECT(!kanade_config_add_visitor(config, "laptop", shown, "192.168.1.1:80"));
    EXPECT(fails(config, 0, "expected tcp://") == KANADE_ERROR_CONFIG);
    EXPECT(!kanade_config_set_gateway(config, "My home"));
    EXPECT(fails(config, 0, "an ID") == KANADE_ERROR_CONFIG);
    kanade_config_free(config);
    kanade_string_free(key);
    kanade_string_free(other);
    kanade_string_free(shown);
}

static void statistics(void) {
    kanade_config *config = configured(getenv("KANADE_PASSWORD"));
    EXPECT(!kanade_config_add_socks5(config, "127.0.0.1", 0, NULL, NULL));
    EXPECT(!kanade_config_set_max_connections(config, 100));
    EXPECT(!kanade_config_set_idle_timeout(config, 60000));
    EXPECT(!kanade_config_set_memory_limit(config, (uint64_t)5 << 30));
    kanade_client *client = NULL;
    EXPECT(!kanade_start(config, 10000, &client, NULL));
    /* As a program sees it whose header is newer or older. */
    struct {
        kanade_stats known;
        uint64_t more;
    } newer;
    memset(&newer, 0xff, sizeof newer);
    EXPECT(kanade_get_stats(client, NULL) == KANADE_ERROR_ARGUMENT);
    newer.known.size = 0;
    EXPECT(kanade_get_stats(client, &newer.known) == KANADE_ERROR_ARGUMENT);
    newer.known.size = sizeof newer.known;
    EXPECT(!kanade_get_stats(client, &newer.known));
    EXPECT(newer.more == UINT64_MAX);
    newer.known.size = sizeof newer;
    EXPECT(!kanade_get_stats(client, &newer.known));
    EXPECT(newer.known.size == sizeof newer && newer.more == 0);
    EXPECT(newer.known.connections == 0 && newer.known.flows == 0 && newer.known.closed == 0);
    EXPECT(newer.known.memory > 1 << 18 && newer.known.memory < newer.known.memory_limit);
    EXPECT(newer.known.memory_limit == (uint64_t)5 << 30);
    printf("%.1f MB with a client\n", (double)newer.known.memory / 1e6);
    EXPECT(kanade_release(client, 0) == 0);
    EXPECT(kanade_check(client, 5000, NULL) == KANADE_OK);
    kanade_stop(client);
    kanade_config_free(config);
}

static void refusals(void) {
    kanade_client *client = NULL, *other = NULL;
    kanade_config *config = configured(getenv("KANADE_PASSWORD"));
    EXPECT(fails(config, 0, "listen") == KANADE_ERROR_CONFIG);
    EXPECT(!kanade_config_add_socks5(config, "127.0.0.1", 0, NULL, NULL));
    EXPECT(!kanade_start(config, 10000, &client, NULL));
    uint16_t taken = kanade_port(client, KANADE_INBOUND_SOCKS5, 0);
    EXPECT(taken != 0);
    EXPECT(kanade_port(client, KANADE_INBOUND_SOCKS5, 1) == 0);
    EXPECT(kanade_port(client, KANADE_INBOUND_FORWARD, 0) == 0);
    EXPECT(kanade_port(client, 7, 0) == 0);
    EXPECT(kanade_check(client, 5000, NULL) == KANADE_OK);

    kanade_config *same = configured(getenv("KANADE_PASSWORD"));
    EXPECT(!kanade_config_add_socks5(same, "127.0.0.1", taken, NULL, NULL));
    EXPECT(fails(same, 0, "listen") == KANADE_ERROR_LISTEN);
    /* Two at once, and each ends on its own. */
    EXPECT(!kanade_start(config, 10000, &other, NULL));
    EXPECT(kanade_port(other, KANADE_INBOUND_SOCKS5, 0) != taken);
    kanade_stop(client);
    EXPECT(kanade_check(other, 5000, NULL) == KANADE_OK);
    /* The port is free as soon as the first has stopped. */
    client = NULL;
    EXPECT(!kanade_start(same, 10000, &client, NULL));
    EXPECT(kanade_port(client, KANADE_INBOUND_SOCKS5, 0) == taken);
    kanade_stop(client);
    kanade_stop(other);

    EXPECT(!kanade_config_set_libcronet(same, "nowhere.so"));
    EXPECT(fails(same, 0, "nowhere") == KANADE_ERROR_LIBCRONET);
    kanade_config_free(same);

    same = configured("wrong");
    EXPECT(!kanade_config_add_socks5(same, "127.0.0.1", 0, NULL, NULL));
    EXPECT(fails(same, 10000, "password") == KANADE_ERROR_REFUSED);
    kanade_config_free(same);

    /* Nobody is at this port. */
    same = configured(getenv("KANADE_PASSWORD"));
    EXPECT(!kanade_config_set_server(same, getenv("KANADE_SERVER"), 47999, "a", "b"));
    EXPECT(!kanade_config_set_server_ip(same, "127.0.0.1"));
    EXPECT(!kanade_config_set_libcronet(same, getenv("KANADE_LIBCRONET")));
    EXPECT(!kanade_config_add_socks5(same, "127.0.0.1", 0, NULL, NULL));
    EXPECT(fails(same, 1000, "") == KANADE_ERROR_UNREACHABLE);
    /* It starts all the same if nobody asks. */
    EXPECT(!kanade_start(same, 0, &client, NULL));
    kanade_stop(client);
    kanade_config_free(same);
    kanade_config_free(config);
}

static int lines;
static void count(void *context, kanade_log_level level, const char *message) {
    EXPECT(context == &lines && level == KANADE_LOG_INFO && message[0] != 0);
    lines++;
}

static void again_and_again(int rounds) {
    kanade_config *config = configured(getenv("KANADE_PASSWORD"));
    EXPECT(!kanade_config_add_socks5(config, "127.0.0.1", 0, NULL, NULL));
    int first_threads = 0, first_files = 0;
    for (int i = 0; i < rounds; i++) {
        kanade_client *client = NULL;
        EXPECT(!kanade_config_set_loss(config, i % 2 ? KANADE_LOSS_B2ON_RECOVERY : KANADE_LOSS_B2ON));
        EXPECT(!kanade_start(config, 10000, &client, NULL));
#if defined(__APPLE__)
        EXPECT(dangerous() == 0);
#endif
        kanade_stop(client);
        /* Chromium's pool of threads is there after a few. */
        if (i == rounds / 4) {
            first_threads = threads();
            first_files = files();
        }
    }
    int last_threads = threads(), last_files = files();
    printf("%d rounds: %d threads, then %d; %d files, then %d\n", rounds, first_threads, last_threads, first_files,
           last_files);
    EXPECT(last_threads <= first_threads + 4);
    EXPECT(last_files <= first_files + 8);

    /* The log goes where it is told, and stops. */
    kanade_client *client = NULL;
    kanade_set_log(KANADE_LOG_INFO, count, &lines);
    EXPECT(!kanade_start(config, 0, &client, NULL));
    kanade_stop(client);
    kanade_set_log(KANADE_LOG_INFO, NULL, NULL);
    int before = lines;
    EXPECT(before > 0);
    EXPECT(!kanade_start(config, 0, &client, NULL));
    kanade_stop(client);
    EXPECT(lines == before);
    kanade_config_free(config);
}

int main(int argc, char **argv) {
    misuse();
    private_networks();
    statistics();
    refusals();
    again_and_again(argc > 1 ? atoi(argv[1]) : 40);
    printf("%d failures\n", failures);
    return failures != 0;
}
