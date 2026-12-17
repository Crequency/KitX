# Mobile Node bridge (M0 skeleton)

This directory is the transport-neutral Dart boundary between the Flutter UI and
the local KitX Node. It contains no FFI binding and no wire format yet.

- `node_bridge.dart`: the `NodeBridge` contract, request/result types and the two
  separate error families.
- `unavailable_node_bridge.dart`: the safe default for builds without a linked
  native runtime. It throws a bridge failure and never fakes a result.

## Error families (aligned with hello-kitx, 2026-12-17)

- **Contract wire errors** — `NodeContractError.code` is one of the seven exact
  strings from `examples/hello-kitx/contract/manifests/error-codes.json`:
  `invalid_argument`, `capability_unavailable`, `version_not_supported`,
  `execution_failed`, `cancelled`, `timed_out`, `internal`. The `message` text
  of an error, and the success `message` in `output`, always come from the Node
  response; never synthesize greeting text.
- **Bridge/lifecycle failures** — `NodeBridgeException` / `NodeBridgeFailure`
  (not started, native library unavailable, closed, malformed envelope, transport
  lost). These are not contract codes and must be shown/logged as a different
  kind of failure.
- `timed_out` is a reserved code with no producer in M0. The bridge's own wait
  expiry is returned as `callerTimedOut` with a `timed_out` error whose
  `origin` is `callerWaitTimeout`; never describe it as a Node timeout.

Status: skeleton only. Nothing in `lib/main.dart` imports these files and no
native library is packaged. The candidate transport and open questions are
tracked in the relaunch M0 mobile record; do not wire the stub into a page as
if it were a working Node.

## Adapter mapping (ABI v1 draft, confirmed 2026-12-17)

`runtime/ffi/include/kitx_node.h` and `runtime/ffi/abi-v1.md` are an ABI v1 design
draft only: not implemented, not compiled, not a Cargo member, and not linkable.
Keep `UnavailableNodeBridge` until a linkable artifact exists; do not write an
adapter against the draft. When it is implemented, map as follows:

- **Request**: `NodeInvocationRequest.capability` + `majorVersion` + `params` is
  already identical to the canonical ABI JSON
  `{"capability":"kitx.example.greet","major":1,"params":{...}}`.
  Do not send the desktop `@major` + `input` alias; do not include `id` in the
  JSON (`request_id` is passed separately).
- **Completion**: `ok=1` + payload (capability response object, e.g.
  `{"message":"Hello, X!"}`) becomes `succeeded` with copied `output`;
  `ok=0` + payload `{code,message}` becomes `failed` with a `NodeContractError`
  whose `code` is that exact wire string (`origin: node`). Callbacks carry no
  `id`/`status`; correlate with `request_id`; at most one callback per accepted
  request; copy payload bytes before returning. A structurally valid success
  payload missing a required field (`message`) becomes contract code `internal`
  (never local text); malformed bytes/JSON become `protocolViolation`.
- **Bridge errors**: `error_out.code` (`lifecycle.*`, `protocol.*`,
  `ffi.internal`) maps to `NodeBridgeException` and is preserved in
  `runtimeCode`; e.g. `protocol.duplicate_request_id` →
  `NodeBridgeFailure.duplicateInvocationId`, `ffi.internal` → `runtimeInternal`,
  `protocol.unsupported_abi` → `unsupportedAbi`. These are never the seven
  contract codes and never enter the `ok=0` payload. A missing `.so`/symbol is
  bridge-local `nodeUnavailable` (no `error_out`).
- **Cancel**: ABI `0` (in flight) and `1` (unknown/completed) complete normally;
  `-1` is a bridge failure. Cancellation is not a guarantee: wait for `cancelled`
  in the completion payload.
- **Close**: shutdown/destroy suppress callbacks; settle pending futures with
  `NodeBridgeFailure.closed`, never with a fabricated contract error. A shutdown
  timeout (ABI `1` + `lifecycle.shutdown_timeout`) is recorded as `runtimeCode`
  and still leaves no callbacks after return.
- **Suspend/resume**: M0 ABI returns `3` (`lifecycle.unsupported_operation`).
  Only change local bridge state; never tell the UI that the Node itself suspended.
- **Threads/ownership**: M0 is one thread per invocation; send one invocation at
  a time when measuring. Callbacks may come from any Rust worker thread: use
  `NativeCallable.listener`, copy, and post to the isolate; never
  `NativeCallable.isolateLocal` across threads. Memory rules are in `abi-v1.md`.

These mappings (including the shutdown-timeout and missing-`message` rules) were
confirmed by m0-runtime on 2026-12-17 and written into `abi-v1.md` §1/§3/§4.7.
See section 14 of the relaunch M0 mobile record for the full mapping table and
the remaining M2 verification items (linkability, 16 KB pages, iOS symbols,
NativeCallable on AOT, the 16 ABI acceptance cases).
