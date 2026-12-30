/* The native methods of Kanade.kt. */
#include <jni.h>
#include <stdlib.h>
#include <string.h>

#include "kanade.h"

#define NATIVE(result, name) JNIEXPORT result JNICALL Java_io_github_shirabenetwork_kanade_Native_##name

static JavaVM *machine;
static jclass exception_class, native_class, string_class;
static jmethodID exception_init, log_method, get_bytes, string_init;
static jstring utf8;

static jclass global_class(JNIEnv *env, const char *name) {
    jclass local = (*env)->FindClass(env, name);
    if (!local) return NULL;
    jclass global = (*env)->NewGlobalRef(env, local);
    (*env)->DeleteLocalRef(env, local);
    return global;
}

JNIEXPORT jint JNICALL JNI_OnLoad(JavaVM *vm, void *reserved) {
    (void)reserved;
    machine = vm;
    JNIEnv *env;
    if ((*vm)->GetEnv(vm, (void **)&env, JNI_VERSION_1_6) != JNI_OK) return JNI_ERR;
    if (!(exception_class = global_class(env, "io/github/shirabenetwork/kanade/KanadeException")) ||
        !(native_class = global_class(env, "io/github/shirabenetwork/kanade/Native")) ||
        !(string_class = global_class(env, "java/lang/String")) ||
        !(exception_init = (*env)->GetMethodID(env, exception_class, "<init>", "(ILjava/lang/String;)V")) ||
        !(log_method = (*env)->GetStaticMethodID(env, native_class, "log",
                                                 "(Lio/github/shirabenetwork/kanade/KanadeLog;I[B)V")) ||
        !(get_bytes = (*env)->GetMethodID(env, string_class, "getBytes", "(Ljava/lang/String;)[B")) ||
        !(string_init = (*env)->GetMethodID(env, string_class, "<init>", "([BLjava/lang/String;)V")))
        return JNI_ERR;
    jstring name = (*env)->NewStringUTF(env, "UTF-8");
    if (!name) return JNI_ERR;
    utf8 = (*env)->NewGlobalRef(env, name);
    (*env)->DeleteLocalRef(env, name);
    return JNI_VERSION_1_6;
}

/* JNI's own functions for text speak a variant of UTF-8, so these go through
 * the methods of String. */

/* To be freed. NULL for null, or with an exception pending. */
static char *text(JNIEnv *env, jstring string) {
    if (!string) return NULL;
    jbyteArray bytes = (*env)->CallObjectMethod(env, string, get_bytes, utf8);
    if ((*env)->ExceptionCheck(env)) return NULL;
    jsize length = (*env)->GetArrayLength(env, bytes);
    char *copy = malloc((size_t)length + 1);
    if (copy) {
        (*env)->GetByteArrayRegion(env, bytes, 0, length, (jbyte *)copy);
        copy[length] = 0;
        /* What is behind a zero must not get lost in silence. */
        if (memchr(copy, 0, (size_t)length)) copy[0] = (char)0xff, copy[1] = 0;
    }
    (*env)->DeleteLocalRef(env, bytes);
    return copy;
}

/* The element `index` of an array that has `count` texts for each. Free them with
 * drop() in any case. 0 with an exception pending. */
static int read_texts(JNIEnv *env, jobjectArray all, jsize index, char **t, int count) {
    memset(t, 0, (size_t)count * sizeof *t);
    for (int i = 0; i < count; i++) {
        jstring string = (*env)->GetObjectArrayElement(env, all, index * count + i);
        t[i] = text(env, string);
        (*env)->DeleteLocalRef(env, string);
        if ((*env)->ExceptionCheck(env)) return 0;
    }
    return 1;
}

static void drop(char **t, int count) {
    for (int i = 0; i < count; i++) free(t[i]);
}

static jbyteArray to_bytes(JNIEnv *env, const char *message) {
    jsize length = (jsize)strlen(message);
    jbyteArray bytes = (*env)->NewByteArray(env, length);
    if (bytes) (*env)->SetByteArrayRegion(env, bytes, 0, length, (const jbyte *)message);
    return bytes;
}

static jstring to_string(JNIEnv *env, const char *message) {
    jbyteArray bytes = to_bytes(env, message);
    return bytes ? (*env)->NewObject(env, string_class, string_init, bytes, utf8) : NULL;
}

/* Whether it worked. Throws otherwise, and frees the message. */
static int check(JNIEnv *env, kanade_status status, char *message, const char *what) {
    if (status == KANADE_OK) return 1;
    jstring string = NULL;
    if (message) {
        string = to_string(env, message);
        kanade_string_free(message);
    } else if (what) {
        char buffer[100] = {0};
        strncat(buffer, what, 60);
        strcat(buffer, " is not what it should be");
        string = to_string(env, buffer);
    }
    if ((*env)->ExceptionCheck(env)) return 0;
    jobject exception = (*env)->NewObject(env, exception_class, exception_init, (jint)status, string);
    if (exception) (*env)->Throw(env, exception);
    return 0;
}

NATIVE(jint, apiVersion)(JNIEnv *env, jclass class) {
    (void)env, (void)class;
    return (jint)kanade_api_version();
}

NATIVE(jstring, version)(JNIEnv *env, jclass class) {
    (void)class;
    return to_string(env, kanade_version());
}

enum { FILE_PATH, LINK, LIBCRONET, NAME, USERNAME, PASSWORD, IP, SNI, CA, DEVICE_KEY, GATEWAY, TEXTS };

/* Settings, to be freed, or NULL with an exception. */
static kanade_config *settings(JNIEnv *env, char *const *t, jint port, jint loss, const jlong *limits) {
    kanade_config *config = NULL;
    char *message = NULL;
    if (t[FILE_PATH]) {
        if (!check(env, kanade_config_load(t[FILE_PATH], &config, &message), message, "file")) return NULL;
    } else {
        config = kanade_config_new();
    }
    int ok = 1;
    if (t[LINK]) {
        message = NULL;
        ok = check(env, kanade_config_set_link(config, t[LINK], &message), message, "link");
    }
    if (ok && t[NAME])
        ok = check(env, kanade_config_set_server(config, t[NAME], (uint16_t)port, t[USERNAME], t[PASSWORD]), NULL,
                   "server") &&
             check(env, kanade_config_set_server_ip(config, t[IP]), NULL, "ip") &&
             check(env, kanade_config_set_server_sni(config, t[SNI]), NULL, "sni") &&
             check(env, kanade_config_set_server_ca(config, t[CA]), NULL, "ca");
    if (ok && loss >= 0) ok = check(env, kanade_config_set_loss(config, loss), NULL, "loss");
    if (ok && limits[0])
        ok = check(env, kanade_config_set_max_connections(config, (uint32_t)limits[0]), NULL, "limits.connections");
    if (ok && limits[1])
        ok = check(env, kanade_config_set_idle_timeout(config, (uint32_t)limits[1]), NULL, "limits.idleTimeoutMillis");
    if (ok && limits[2])
        ok = check(env, kanade_config_set_memory_limit(config, (uint64_t)limits[2]), NULL, "limits.memory");
    if (ok && t[LIBCRONET]) ok = check(env, kanade_config_set_libcronet(config, t[LIBCRONET]), NULL, "libcronet");
    if (ok && t[DEVICE_KEY])
        ok = check(env, kanade_config_set_device_key(config, t[DEVICE_KEY]), NULL, "the device key");
    if (ok && t[GATEWAY]) ok = check(env, kanade_config_set_gateway(config, t[GATEWAY]), NULL, "the gateway");
    if (ok) return config;
    kanade_config_free(config);
    return NULL;
}

/* Its ID and its key. */
static int add_network(JNIEnv *env, kanade_config *config, jobjectArray networks, jsize index) {
    char *t[2];
    int ok = read_texts(env, networks, index, t, 2) &&
             check(env, kanade_config_add_network(config, t[0], t[1]), NULL, "a private network");
    drop(t, 2);
    return ok;
}

/* Its name, its key and what it may reach. */
static int add_visitor(JNIEnv *env, kanade_config *config, jobjectArray visitors, jsize index) {
    char *t[3];
    int ok = read_texts(env, visitors, index, t, 3) &&
             check(env, kanade_config_add_visitor(config, t[0], t[1], t[2]), NULL, "a visitor");
    drop(t, 3);
    return ok;
}

/* Four texts for each: the network or NULL, the address, and a login or a target. */
static int add_inbound(JNIEnv *env, kanade_config *config, jint kind, jint port, jobjectArray inbounds, jsize index) {
    char *t[4];
    int ok = read_texts(env, inbounds, index, t, 4);
    if (ok) {
        uint16_t p = (uint16_t)port;
        kanade_status status = kind == KANADE_INBOUND_SOCKS5
                                   ? kanade_config_add_socks5_via(config, t[0], t[1], p, t[2], t[3])
                               : kind == KANADE_INBOUND_FORWARD
                                   ? kanade_config_add_forward_via(config, t[0], t[1], p, t[2])
                                   : kanade_config_add_forward_udp_via(config, t[0], t[1], p, t[2]);
        ok = check(env, status, NULL, kind == KANADE_INBOUND_SOCKS5 ? "a SOCKS5 proxy" : "a forward");
    }
    drop(t, 4);
    return ok;
}

NATIVE(jlong, start)(JNIEnv *env, jclass class, jobjectArray texts, jint port, jint loss, jlongArray limits,
                     jobjectArray networks, jobjectArray visitors, jintArray kinds, jintArray ports,
                     jobjectArray inbounds, jint timeout) {
    (void)class;
    char *t[TEXTS];
    jlong l[3];
    (*env)->GetLongArrayRegion(env, limits, 0, 3, l);
    kanade_config *config = read_texts(env, texts, 0, t, TEXTS) ? settings(env, t, port, loss, l) : NULL;
    drop(t, TEXTS);
    if (!config) return 0;

    int ok = 1;
    jsize count = (*env)->GetArrayLength(env, networks) / 2;
    for (jsize i = 0; ok && i < count; i++) ok = add_network(env, config, networks, i);
    count = (*env)->GetArrayLength(env, visitors) / 3;
    for (jsize i = 0; ok && i < count; i++) ok = add_visitor(env, config, visitors, i);
    count = (*env)->GetArrayLength(env, kinds);
    for (jsize i = 0; ok && i < count; i++) {
        jint kind, local_port;
        (*env)->GetIntArrayRegion(env, kinds, i, 1, &kind);
        (*env)->GetIntArrayRegion(env, ports, i, 1, &local_port);
        ok = add_inbound(env, config, kind, local_port, inbounds, i);
    }
    kanade_client *client = NULL;
    if (ok) {
        char *message = NULL;
        kanade_status status = kanade_start(config, (uint32_t)timeout, &client, &message);
        check(env, status, message, NULL);
    }
    kanade_config_free(config);
    return (jlong)(intptr_t)client;
}

/* Text that the library has made, or null. */
static jstring take(JNIEnv *env, char *made) {
    jstring string = made ? to_string(env, made) : NULL;
    kanade_string_free(made);
    return string;
}

NATIVE(jstring, newDeviceKey)(JNIEnv *env, jclass class) {
    (void)class;
    return take(env, kanade_device_key_new());
}

NATIVE(jstring, publicKey)(JNIEnv *env, jclass class, jstring device_key) {
    (void)class;
    char *key = text(env, device_key);
    jstring public_key = (*env)->ExceptionCheck(env) ? NULL : take(env, kanade_device_key_public(key));
    free(key);
    return public_key;
}

NATIVE(void, check)(JNIEnv *env, jclass class, jlong client, jint timeout) {
    (void)class;
    char *message = NULL;
    kanade_status status = kanade_check((kanade_client *)(intptr_t)client, (uint32_t)timeout, &message);
    check(env, status, message, NULL);
}

NATIVE(jint, port)(JNIEnv *env, jclass class, jlong client, jstring network, jint kind, jint index) {
    (void)class;
    char *id = text(env, network);
    if ((*env)->ExceptionCheck(env)) return 0;
    jint port = kanade_port_via((kanade_client *)(intptr_t)client, id, kind, (size_t)index);
    free(id);
    return port;
}

NATIVE(void, stats)(JNIEnv *env, jclass class, jlong client, jlongArray values) {
    (void)class;
    kanade_stats s = {.size = sizeof s};
    if (!check(env, kanade_get_stats((kanade_client *)(intptr_t)client, &s), NULL, "client")) return;
    const jlong v[] = {(jlong)s.connections, (jlong)s.flows,    (jlong)s.buffered,
                       (jlong)s.sent,        (jlong)s.received, (jlong)s.closed,
                       (jlong)s.refused,     (jlong)s.memory,   (jlong)s.memory_limit};
    (*env)->SetLongArrayRegion(env, values, 0, sizeof v / sizeof *v, v);
}

NATIVE(jint, release)(JNIEnv *env, jclass class, jlong client, jint quiet) {
    (void)env, (void)class;
    return (jint)kanade_release((kanade_client *)(intptr_t)client, (uint32_t)quiet);
}

NATIVE(void, stop)(JNIEnv *env, jclass class, jlong client) {
    (void)env, (void)class;
    kanade_stop((kanade_client *)(intptr_t)client);
}

/* On a thread of the library, which the virtual machine does not know. */
static void forward_log(void *context, kanade_log_level level, const char *message) {
    JNIEnv *env = NULL;
    int attached = 0;
    if ((*machine)->GetEnv(machine, (void **)&env, JNI_VERSION_1_6) != JNI_OK) {
        JavaVMAttachArgs arguments = {JNI_VERSION_1_6, "kanade", NULL};
#ifdef __ANDROID__
        if ((*machine)->AttachCurrentThreadAsDaemon(machine, &env, &arguments) != JNI_OK) return;
#else
        if ((*machine)->AttachCurrentThreadAsDaemon(machine, (void **)&env, &arguments) != JNI_OK) return;
#endif
        attached = 1;
    } else if ((*env)->ExceptionCheck(env)) {
        return;
    }
    jbyteArray bytes = to_bytes(env, message);
    if (bytes) {
        (*env)->CallStaticVoidMethod(env, native_class, log_method, (jobject)context, (jint)level, bytes);
        (*env)->DeleteLocalRef(env, bytes);
    }
    if ((*env)->ExceptionCheck(env)) (*env)->ExceptionClear(env);
    if (attached) (*machine)->DetachCurrentThread(machine);
}

NATIVE(void, setLog)(JNIEnv *env, jclass class, jint level, jobject log) {
    static jobject current;
    if ((*env)->MonitorEnter(env, class) != JNI_OK) return;
    jobject next = log ? (*env)->NewGlobalRef(env, log) : NULL;
    kanade_set_log(level, next ? forward_log : NULL, next);
    /* Nobody uses the old one any more. */
    if (current) (*env)->DeleteGlobalRef(env, current);
    current = next;
    (*env)->MonitorExit(env, class);
}
