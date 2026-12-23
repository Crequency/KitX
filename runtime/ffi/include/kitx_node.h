/*
 * KitX Node · C ABI v1（M3：实现落盘，未编译/未在 Android/iOS 构建）
 *
 * 状态：runtime/ffi/src 已实现本 ABI；本头文件与 abi-v1.md 是契约。
 * M3 additive：追加导出 kitx_node_release_completion 与 kitx_node_network_start/stop/status（仍为 v1）。
 * 目标：Android (arm64/armv7/x86_64) 与 iOS (device/sim) 进程内嵌入 Rust Node。
 *
 * 完整语义、请求/响应 JSON、错误分工与可复验用例见：
 *   runtime/ffi/abi-v1.md
 *
 * 约定：
 * - 所有字节串为长度定界的 UTF-8，不依赖 NUL 终止；
 * - 入参在函数返回前由 Rust 同步复制，调用方可立即释放；
 * - M3 additive：完成回调的 payload 在回调返回后仍有效，直到调用方调用
 *   kitx_node_release_completion(handle, request_id)（或同一 request_id 再次 submit
 *   隐式释放 / destroy）。同步宿主可复制后立即 release；release 后不得再读。
 * - 不要求调用方 free Rust 分配的内存（只调用 release_completion 导出）；
 * - 每个导出函数以 catch_unwind 隔离 panic，错误以状态码 + JSON 错误载荷返回；
 * - shutdown/destroy 返回后不再触发任何回调；
 * - 回调不得在持有内部锁时触发；回调内可调用 cancel / release_completion（线程安全、非阻塞），
 *   不得调用 shutdown（会等待）、destroy 或再次 submit 同一句柄。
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
 *         code 取 Node 结果 error.code 原样：M1 契约层 11 码（M0 七码的子集）：
 *         invalid_argument / capability_unavailable / version_not_supported / contract_mismatch /
 *         execution_failed / budget_exceeded / cancelled / timed_out / idempotency_conflict /
 *         outcome_unknown / internal；M2 也可能透传 permission.* / resource.* 等分层码。
 *
 * 回调本身不带 id/status 字段；调用方用 request_id 关联请求。
 * M3：payload 在回调返回后仍有效，直到 kitx_node_release_completion（见 abi-v1.md §1.1）；
 * 同步宿主可立即复制后 release；Dart NativeCallable.listener 在异步回调体里复制后 release。
 * 回调内不得同步 destroy（shutdown 也不能在回调内同步调用）；可安全调用 cancel/release。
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
 * 返回 0：该 request_id 仍在句柄 inflight 中（提交受理到完成回调返回）。包括契约声明
 *         cancellation: none、Kernel 未实际发出取消的情况；结果仍按完成语义回调（Provider 可能已完成/忽略取消）。
 * 返回 1：没有该在途请求（未知 id、已终态 including outcome_unknown、或完成回调已返回并移除 inflight）；
 * 返回 -1：句柄无效/内部错误（不写 error_out）。
 * 取消是请求，不承诺回滚。完成回调返回后 cancel 返回 1；在此之前重复 cancel 沿用 Kernel 的幂等
 * 首次回复（已受理过的取消可能仍返回 0）。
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
 * 返回 0：本次调用完成时无待交付回调（在途已全部结束且回调已交付，或本来为空）；
 *         已 stopped 后的重复 shutdown 幂等返回 0（此时不再代表 inflight 已清空）。
 * 返回 1：首次调用超时（error_out = lifecycle.shutdown_timeout）或 shutdown(0) 仍有在途（已抑制）；
 *         此后不再回调；
 * 返回其它非 0：生命周期/内部错误。
 * timeout_ms = 0 表示不等待在途完成（立即取消/抑制）；但为了“返回后不再有回调”，会先等
 * 已经进入的完成回调返回（回调应迅速返回；不要从回调里调用 shutdown/destroy）。
 * timeout_ms > 0 的窗口内仍可交付取消结果的回调；窗口结束即抑制，超时返回 1。
 * 无论 timeout_ms 为何，函数返回后都不再有回调。重复调用 shutdown 是幂等的（已 stopped 返回 0）。
 */
int32_t kitx_node_shutdown(kitx_node_handle *handle, uint32_t timeout_ms, kitx_slice *error_out);

/*
 * destroy: 等价于 shutdown(0) + 抑制回调 + 释放句柄。
 * 返回后不得再使用该句柄，也不得再有回调；不得在回调内同步调用。
 */
void kitx_node_destroy(kitx_node_handle *handle);

/*
 * M3 additive（v1 内追加导出）：释放一次完成回调后保留的 payload 缓冲。
 * 回调返回后 payload 仍可读，直到调用本函数；幂等，未知/重复 request_id 为安全无操作。
 * 同一 request_id 再次被 submit 受理、或 destroy，会隐式释放旧载荷。
 * 复制完 payload 后调用；调用后不得再读该 payload。destroy 之后不得调用（句柄失效）。
 */
void kitx_node_release_completion(kitx_node_handle *handle, uint64_t request_id);

/*
 * M3 additive（v1 内追加导出）：启动网络 listener。
 * 必须在 kitx_node_start 成功后调用；Node 需为 Ready。
 *
 * config_json 为 UTF-8 JSON 对象：
 * {
 *   "bind":"0.0.0.0:56895",
 *   "identityFile":"/path/identity.json",   // CAP identity bundle；与 CLI --identity-file 同 schema
 *   "revocationsUrl":"https://cap.example",  // identityFile 必填；CAP /v1/revocations
 *   "tlsCa":"/path/cap-ca.pem",              // 可选；或 "tlsWebpkiRoots":true
 *   "revocationsIntervalMs":60000,            // 可选；后台刷新间隔
 *   "peerPolicy":"sameAccountOnly",         // 或 anyVerified
 *   "grants":[{"grantId":"grant-lan-1",
 *               "subject":{"kind":"device","id":"<peerNodeId>",
 *                           "accountId":"<issuer>/<account>","deviceId":"<peerNodeId>"},
 *               "capabilities":["kitx.system.info@1"],"resources":[],
 *               "constraints":{"maxCalls":10}}]
 * }
 * test-only（需 create config testSupport=true 且 test-support feature 构建）：
 *   "ephemeralLabel" 或 "allowAnyVerifiedPeer"+ "testPeerCapabilities"。
 *
 * out_status 为本次调用期间有效的 JSON（thread-local），调用方返回前复制；可传 NULL。
 * 返回 0：已启动（或状态成功）；2：未受理（error_out 为 lifecycle./ffi.）；-1：无效句柄/panic。
 * 同一句柄只能启动一个 listener；重复 start 返回 2（lifecycle.invalid_state）。
 */
int32_t kitx_node_network_start(
    kitx_node_handle *handle,
    const uint8_t *config_json,
    size_t config_len,
    kitx_slice *out_status,
    kitx_slice *error_out);

/*
 * M3 additive（v1 内追加导出）：停止网络 listener。
 * 幂等；未运行也返回 0，并在 out_status 给出当前状态。
 * timeout_ms 是等待握手线程/会话关闭的上限；0 表示立即。
 * 返回 0 / -1（句柄无效）。
 */
int32_t kitx_node_network_stop(
    kitx_node_handle *handle,
    uint32_t timeout_ms,
    kitx_slice *out_status,
    kitx_slice *error_out);

/*
 * M3 additive（v1 内追加导出）：读取网络 listener 状态 JSON。
 * 字段：running/bind/localAddr/nodeId/identity/revocations/acceptedSessions/handshakeFailures/
 * rejectedOverLimit/heldSessions/activeHandshakes/authorizedCalls/deniedCalls/
 * lastSession/lastPeerNode/lastInvocationId/lastCapability（可能为 null）。
 * out_status 仅在本次调用期间有效。返回 0 / -1。
 */
int32_t kitx_node_network_status(
    kitx_node_handle *handle,
    kitx_slice *out_status,
    kitx_slice *error_out);

#ifdef __cplusplus
}
#endif

#endif /* KITX_NODE_H */