/* A SOCKS5 proxy on a free port until you press Enter.
 *
 * All the examples take the same settings from the environment:
 * KANADE_SERVER, KANADE_USERNAME, KANADE_PASSWORD, and if needed KANADE_PORT,
 * KANADE_IP, KANADE_CA and KANADE_LIBCRONET. */
#include <stdio.h>
#include <stdlib.h>

#include "kanade.h"

static void print_log(void *context, kanade_log_level level, const char *message) {
    (void)context;
    fprintf(stderr, "[%d] %s\n", (int)level, message);
}

int main(void) {
    const char *port = getenv("KANADE_PORT");
    kanade_set_log(KANADE_LOG_INFO, print_log, NULL);

    kanade_config *config = kanade_config_new();
    kanade_status status = kanade_config_set_server(config, getenv("KANADE_SERVER"), port ? (uint16_t)atoi(port) : 443,
                                                    getenv("KANADE_USERNAME"), getenv("KANADE_PASSWORD"));
    /* These do nothing if the variable is not set: getenv() returns NULL. */
    if (!status) status = kanade_config_set_server_ip(config, getenv("KANADE_IP"));
    if (!status) status = kanade_config_set_server_ca(config, getenv("KANADE_CA"));
    if (!status) status = kanade_config_set_libcronet(config, getenv("KANADE_LIBCRONET"));
    if (!status) status = kanade_config_add_socks5(config, "127.0.0.1", 0, NULL, NULL);

    kanade_client *client = NULL;
    char *error = NULL;
    if (!status) status = kanade_start(config, 10000, &client, &error);
    kanade_config_free(config);
    if (status) {
        printf("error %d: %s\n", (int)status, error ? error : "a setting is wrong");
        kanade_string_free(error);
        return 1;
    }

    printf("SOCKS5 on 127.0.0.1:%d\n", (int)kanade_port(client, KANADE_INBOUND_SOCKS5, 0));
    fflush(stdout);
    (void)getchar();
    kanade_stop(client);
    printf("stopped\n");
    return 0;
}
