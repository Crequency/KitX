/*
 * KitX Node · M0 C ABI 草案（v1）
 *
 * 状态：仅设计草案，未实现、未编译、不可链接。
 * 目标：Android (arm64/armv7/x86_64) 与 iOS (device/sim) 进程内嵌入 Rust Node。
 *
 * 完整语义、请求/响应 JSON、错误分工与可复验用例见：
 *   runtime/ffi/abi-v1.md
 *
 * 约定：
 * - 所有字节串为长度定界的 UTF-8，不依赖 NUL 终止；
 * - 入参在函数返回前由 Rust 同步复制，调用方可立即释放；
 * - 回调参数中的缓冲区只在本次回调期间有效，回调方必须先复制；
 * - 不要求调用方 free Rust 分配的内存；
 * - 每个导出函数以 catch_unwind 隔离 panic，错误以状态码 + JSON 错误载荷返回；
 * - shutdown/destroy 返回后不再触发任何回调；
 * - 回调不得在持有内部锁时触发；回调内只允许发起线程安全调用（如 cancel），
 *   不得同步调用 destroy 或再次 submit 同一句柄。
 */

#ifndef KITX_NODE_H
#define KITX_NODE_H

#include <stddef.h>
#include <stdint.h>

#ifdef __cplusplus
extern "C" {
#endif

#define KITX_NODE_ABI_VERSION 1u

typedef struct kitx_node_handle kitx_node_handle;

typedef struct kitx_slice {
    const uint8_t *ptr;
    size_t len;
} kitx_slice;

/*
 * 完成回调：每个被 submit 受理的请求最终最多回调一次。
 *
 * ok = 1：payload 是能力响应对象（例如 {"message":"Hello, X!"}）。
 * ok = 0：payload 是契约错误对象（{"code":"...","message":"..."}），
 *         code 只允许 7 个 wire code：invalid_argument / capability_unavailable /
 *         version_not_supported / execution_failed / cancelled / timed_out / internal。
 *
 * 回调本身不带 id/status 字段；调用方用 request_id 关联请求。
 * payload 只在本次回调期间有效；回调返回后不得继续使用。
 * 回调只允许立即复制并投递到宿主事件循环；不得在回调内同步 destroy。
 */
typedef void (*kitx_complete_cb)(
    uint64_t request_id,
    int32_t ok,
    const uint8_t *payload,
    size_t payload_len,
    void *user_data);

/* 事件回调：M0 保留，不产生事件；不可为空时也必须能被安全忽略。 */
typedef void (*kitx_event_cb)(
    const uint8_t *event_json,
    size_t event_len,
    void *user_data);

/*
 * ABI 版本：宿主启动时先比对。
 * 不兼容时宿主必须拒绝加载/调用，不得猜测语义。
 */
uint32_t kitx_node_abi_version(void);

/*
 * create: config_json 为 UTF-8 JSON 对象；空串/NULL 等价空对象。
 * 成功：返回 0 且 *out_handle 非空；失败：返回非 0 且 error_out 指向 {"code","message"}。
 * error_out 只在本次调用期间有效；成功时可为 NULL（调用方传 NULL 表示不接收）。
 */
int32_t kitx_node_create(
    const uint8_t *config_json,
    size_t config_len,
    kitx_node_handle **out_handle,
    kitx_slice *error_out);

/*
 * start: 未启动 → starting → ready。已 ready 时重复调用返回 0（幂等）。
 * 失败返回非 0，error_out 为 lifecycle.invalid_state / ffi.internal。
 */
int32_t kitx_node_start(kitx_node_handle *handle, kitx_slice *error_out);

/*
 * submit: 仅在 ready 时接受；request_id 非 0，且在**在途**请求中唯一。
 * request_json 使用 hello-kitx 的 invocation 形状：
 *   {"capability":"kitx.example.greet","major":1,"params":{"name":"Dynesshely"}}
 * 不接受 capability 内嵌 "@major"；major 单独给出。
 * 返回 0 表示已受理（之后恰好一次 complete 回调，除非 shutdown/destroy 抑制）；
 * 返回非 0 表示未受理，不产生回调，error_out 给出 lifecycle./protocol./ffi. 错误。
 */
int32_t kitx_node_submit(
    kitx_node_handle *handle,
    uint64_t request_id,
    const uint8_t *request_json,
    size_t request_len,
    kitx_complete_cb on_complete,
    kitx_event_cb on_event,
    void *user_data,
    kitx_slice *error_out);

/*
 * cancel: 必须可从另一线程调用；幂等，不产生回调。
 * 返回 0：找到在途请求并发出取消（Provider 可能已完成，结果仍按完成语义回调）；
 * 返回 1：没有该在途请求（未知 id 或已完成）；
 * 返回 -1：句柄无效/内部错误（不写 error_out）。
 * 取消是请求，不承诺回滚；完成后 cancel 返回 1。
 */
int32_t kitx_node_cancel(kitx_node_handle *handle, uint64_t request_id);

/*
 * suspend / resume：M0 未实现，固定返回 3（lifecycle.unsupported_operation）。
 * 适配层只应改本地 Bridge 状态，不得向 UI 宣称 Node 已挂起。
 */
int32_t kitx_node_suspend(kitx_node_handle *handle);
int32_t kitx_node_resume(kitx_node_handle *handle);

/*
 * shutdown: 立即停止接受新调用，取消在途调用，最多等待 timeout_ms。
 * 返回 0：在途调用已全部结束且回调已交付（或本来为空）；
 * 返回 1：超时（error_out = lifecycle.shutdown_timeout）；此后不再回调；
 * 返回其它非 0：生命周期/内部错误。
 * timeout_ms = 0 表示不等待；无论是否超时，函数返回后都不再有回调。
 * 重复调用 shutdown 是幂等的（已 stopped 返回 0）。
 */
int32_t kitx_node_shutdown(kitx_node_handle *handle, uint32_t timeout_ms, kitx_slice *error_out);

/*
 * destroy: 等价于 shutdown(0) + 抑制回调 + 释放句柄。
 * 返回后不得再使用该句柄，也不得再有回调；不得在回调内同步调用。
 */
void kitx_node_destroy(kitx_node_handle *handle);

#ifdef __cplusplus
}
#endif

#endif /* KITX_NODE_H */