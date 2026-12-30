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
static char *text(JNIEnv *env, jobjectArray texts, jsize index) {
    jstring string = (*env)->GetObjectArrayElement(env, texts, index);
    if (!string) return NULL;
    jbyteArray bytes = (*env)->CallObjectMethod(env, string, get_bytes, utf8);
    (*env)->DeleteLocalRef(env, string);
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

enum { FILE_PATH, LINK, LIBCRONET, NAME, USERNAME, PASSWORD, IP, SNI, CA, TEXTS };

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
    if (ok) return config;
    kanade_config_free(config);
    return NULL;
}

/* Three texts for each: the address, and a login or a target. */
static int add(JNIEnv *env, kanade_config *config, jint kind, jint port, jobjectArray texts, jsize index) {
    char *t[3] = {NULL, NULL, NULL};
    int ok = 1;
    for (int i = 0; ok && i < 3; i++) {
        t[i] = text(env, texts, index * 3 + i);
        ok = !(*env)->ExceptionCheck(env);
    }
    if (ok) {
        uint16_t p = (uint16_t)port;
        kanade_status status = kind == KANADE_INBOUND_SOCKS5 ? kanade_config_add_socks5(config, t[0], p, t[1], t[2])
                               : kind == KANADE_INBOUND_FORWARD
                                   ? kanade_config_add_forward(config, t[0], p, t[1])
                                   : kanade_config_add_forward_udp(config, t[0], p, t[1]);
        ok = check(env, status, NULL, kind == KANADE_INBOUND_SOCKS5 ? "a SOCKS5 proxy" : "a forward");
    }
    for (int i = 0; i < 3; i++) free(t[i]);
    return ok;
}

NATIVE(jlong, start)(JNIEnv *env, jclass class, jobjectArray texts, jint port, jint loss, jlongArray limits,
                     jintArray kinds, jintArray ports, jobjectArray inbounds, jint timeout) {
    (void)class;
    char *t[TEXTS] = {NULL};
    jlong l[3];
    (*env)->GetLongArrayRegion(env, limits, 0, 3, l);
    kanade_config *config = NULL;
    int ok = 1;
    for (jsize i = 0; ok && i < TEXTS; i++) {
        t[i] = text(env, texts, i);
        ok = !(*env)->ExceptionCheck(env);
    }
    if (ok) config = settings(env, t, port, loss, l);
    for (int i = 0; i < TEXTS; i++) free(t[i]);
    if (!config) return 0;

    jsize count = (*env)->GetArrayLength(env, kinds);
    for (jsize i = 0; ok && i < count; i++) {
        jint kind, local_port;
        (*env)->GetIntArrayRegion(env, kinds, i, 1, &kind);
        (*env)->GetIntArrayRegion(env, ports, i, 1, &local_port);
        ok = add(env, config, kind, local_port, inbounds, i);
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

NATIVE(void, check)(JNIEnv *env, jclass class, jlong client, jint timeout) {
    (void)class;
    char *message = NULL;
    kanade_status status = kanade_check((kanade_client *)(intptr_t)client, (uint32_t)timeout, &message);
    check(env, status, message, NULL);
}

NATIVE(jint, port)(JNIEnv *env, jclass class, jlong client, jint kind, jint index) {
    (void)env, (void)class;
    return kanade_port((kanade_client *)(intptr_t)client, kind, (size_t)index);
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
