/*
 * KitX FFI LAN harness（Linux x86_64，真实 dlopen + C ABI v1）。
 *
 * 用法：
 *   ./kitx-ffi-lan-node <libkitx_node.so> <create.json|-> <network.json> [seconds]
 *
 * 它不实现 KSH-1 客户端；只启动 FFI Node 的网络 listener，把 status JSON 打到 stdout，
 * 随后由另一进程/主机上的 RemoteClient（例如 runtime/ffi/examples/lan_probe.rs）连接。
 * 仅用于本地/VM LAN 验收，不提交身份私钥。
 */
#define _POSIX_C_SOURCE 200809L
#include <dlfcn.h>
#include <errno.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <time.h>

typedef struct kitx_node_handle kitx_node_handle;
typedef struct kitx_slice {
    const uint8_t *ptr;
    size_t len;
} kitx_slice;

typedef uint32_t (*abi_version_fn)(void);
typedef int32_t (*create_fn)(const uint8_t *, size_t, kitx_node_handle **, kitx_slice *);
typedef int32_t (*start_fn)(kitx_node_handle *, kitx_slice *);
typedef int32_t (*shutdown_fn)(kitx_node_handle *, uint32_t, kitx_slice *);
typedef void (*destroy_fn)(kitx_node_handle *);
typedef int32_t (*network_start_fn)(kitx_node_handle *, const uint8_t *, size_t, kitx_slice *, kitx_slice *);
typedef int32_t (*network_stop_fn)(kitx_node_handle *, uint32_t, kitx_slice *, kitx_slice *);
typedef int32_t (*network_status_fn)(kitx_node_handle *, kitx_slice *, kitx_slice *);

static void print_slice(const char *label, const kitx_slice *slice) {
    if (slice->ptr == NULL || slice->len == 0) {
        printf("%s: (empty)\n", label);
        return;
    }
    printf("%s: %.*s\n", label, (int)slice->len, (const char *)slice->ptr);
    fflush(stdout);
}

static int read_file(const char *path, uint8_t **out, size_t *out_len) {
    if (strcmp(path, "-") == 0) {
        *out = NULL;
        *out_len = 0;
        return 0;
    }
    FILE *file = fopen(path, "rb");
    if (file == NULL) {
        fprintf(stderr, "cannot open %s: %s\n", path, strerror(errno));
        return -1;
    }
    if (fseek(file, 0, SEEK_END) != 0) { fclose(file); return -1; }
    long size = ftell(file);
    if (size < 0) { fclose(file); return -1; }
    rewind(file);
    uint8_t *buffer = (uint8_t *)malloc((size_t)size);
    if (buffer == NULL && size > 0) { fclose(file); return -1; }
    if (size > 0 && fread(buffer, 1, (size_t)size, file) != (size_t)size) {
        free(buffer); fclose(file); return -1;
    }
    fclose(file);
    *out = buffer;
    *out_len = (size_t)size;
    return 0;
}

static void *load_symbol(void *library, const char *name) {
    void *symbol = dlsym(library, name);
    if (symbol == NULL) {
        fprintf(stderr, "missing symbol %s: %s\n", name, dlerror());
        exit(2);
    }
    return symbol;
}

#define LOAD(type, name) type name = (type)load_symbol(library, #name)

int main(int argc, char **argv) {
    if (argc < 4) {
        fprintf(stderr, "usage: %s <libkitx_node_ffi.so> <create.json|-> <network.json> [seconds]\n", argv[0]);
        return 2;
    }
    const char *library_path = argv[1];
    const char *create_path = argv[2];
    const char *network_path = argv[3];
    int seconds = argc >= 5 ? atoi(argv[4]) : 30;
    if (seconds < 1) seconds = 1;

    void *library = dlopen(library_path, RTLD_NOW | RTLD_LOCAL);
    if (library == NULL) {
        fprintf(stderr, "dlopen(%s): %s\n", library_path, dlerror());
        return 2;
    }
    LOAD(abi_version_fn, kitx_node_abi_version);
    LOAD(create_fn, kitx_node_create);
    LOAD(start_fn, kitx_node_start);
    LOAD(shutdown_fn, kitx_node_shutdown);
    LOAD(destroy_fn, kitx_node_destroy);
    LOAD(network_start_fn, kitx_node_network_start);
    LOAD(network_stop_fn, kitx_node_network_stop);
    LOAD(network_status_fn, kitx_node_network_status);

    uint32_t version = kitx_node_abi_version();
    printf("abiVersion=%u\n", (unsigned)version);
    if (version != 1u) { fprintf(stderr, "unsupported ABI\n"); return 2; }

    uint8_t *create_json = NULL;
    size_t create_len = 0;
    uint8_t *network_json = NULL;
    size_t network_len = 0;
    if (read_file(create_path, &create_json, &create_len) != 0 ||
        read_file(network_path, &network_json, &network_len) != 0) {
        return 2;
    }

    kitx_node_handle *handle = NULL;
    kitx_slice error = {0};
    int32_t code = kitx_node_create(create_json, create_len, &handle, &error);
    if (code != 0) { print_slice("create.error", &error); kitx_node_destroy(handle); return 3; }
    code = kitx_node_start(handle, &error);
    if (code != 0) { print_slice("start.error", &error); kitx_node_destroy(handle); return 3; }

    kitx_slice status = {0};
    code = kitx_node_network_start(handle, network_json, network_len, &status, &error);
    if (code != 0) { print_slice("networkStart.error", &error); kitx_node_destroy(handle); return 3; }
    print_slice("networkStatus", &status);

    /* 显式验证 kitx_node_network_status（M3 WP2）在 start 后可读取状态。 */
    code = kitx_node_network_status(handle, &status, &error);
    if (code != 0) print_slice("networkStatus.error", &error);
    else print_slice("networkStatusAfterStart", &status);

    struct timespec pause = { .tv_sec = seconds, .tv_nsec = 0 };
    while (nanosleep(&pause, &pause) != 0 && errno == EINTR) {}

    /* 客户端调用结束后再读一次 status，便于核对 acceptedSessions/authorizedCalls/deniedCalls。 */
    code = kitx_node_network_status(handle, &status, &error);
    if (code != 0) print_slice("networkStatusAfterCalls.error", &error);
    else print_slice("networkStatusAfterCalls", &status);

    code = kitx_node_network_stop(handle, 2000, &status, &error);
    if (code != 0) print_slice("networkStop.error", &error);
    else print_slice("networkStopped", &status);
    (void)kitx_node_shutdown(handle, 2000, &error);
    kitx_node_destroy(handle);
    free(create_json);
    free(network_json);
    dlclose(library);
    return 0;
}
