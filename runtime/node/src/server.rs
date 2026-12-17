//! stdio NDJSON 服务（桌面宿主用）。
//!
//! - stdout：只有协议帧；每行一个 JSON 对象，UTF-8，无 BOM；
//! - stderr：启动/关闭日志与 `[kitx-record]` 调用记录；
//! - stdin 关闭（EOF）视为父进程结束：取消在途调用、关闭 Node 后退出，不留孤儿进程。

use std::collections::HashMap;
use std::io::{self, BufRead, Write};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

use kitx_kernel::InvocationRequest;

use crate::node::{Node, NodeError};
use crate::protocol::{self, CancelTarget, ProtocolMethod};

type SharedWriter = Arc<Mutex<io::Stdout>>;
type InflightMap = Arc<Mutex<HashMap<String, String>>>;

fn remember_invocation(map: &InflightMap, request_id: &str, invocation_id: &str) {
    if let Ok(mut entries) = map.lock() {
        entries.insert(request_id.to_string(), invocation_id.to_string());
    }
}

fn forget_invocation(map: &InflightMap, request_id: &str) {
    if let Ok(mut entries) = map.lock() {
        entries.remove(request_id);
    }
}

fn lookup_invocation(map: &InflightMap, request_id: &str) -> Option<String> {
    map.lock()
        .ok()
        .and_then(|entries| entries.get(request_id).cloned())
}

fn write_frame(writer: &SharedWriter, frame: &kitx_kernel::JsonValue) {
    if let Ok(mut out) = writer.lock() {
        let _ = out.write_all(frame.to_json_string().as_bytes());
        let _ = out.write_all(b"\n");
        let _ = out.flush();
    }
}

/// 在 stdin/stdout 上提供 NDJSON 协议，直到 stdin 关闭或收到 shutdown。
/// 调用方必须先 `node.start()`。
pub fn serve_stdio(node: Node) -> Result<(), NodeError> {
    if !node.is_ready() {
        return Err(NodeError::InvalidState {
            expected: "ready",
            actual: node.state(),
        });
    }
    let writer: SharedWriter = Arc::new(Mutex::new(io::stdout()));
    let inflight_ids: InflightMap = Arc::new(Mutex::new(HashMap::new()));
    write_frame(&writer, &protocol::ready_frame(&node));

    let stdin = io::stdin();
    let mut lines = stdin.lock().lines();
    let mut handles: Vec<thread::JoinHandle<()>> = Vec::new();

    while let Some(line) = lines.next() {
        let line = match line {
            Ok(line) => line,
            Err(_) => break,
        };
        if line.trim().is_empty() {
            continue;
        }
        let request = match protocol::parse_request(&line) {
            Ok(request) => request,
            Err(error) => {
                write_frame(
                    &writer,
                    &protocol::error_frame("protocol-error", "protocol_error", &error.to_string()),
                );
                continue;
            }
        };
        match request.method {
            ProtocolMethod::Invoke {
                capability,
                major,
                input,
            } => {
                let request_id = request.id;
                let invocation_id = node.allocate_call_id();
                let invocation =
                    InvocationRequest::new(invocation_id.clone(), capability, major, input);
                remember_invocation(&inflight_ids, &request_id, &invocation_id);
                // 在读取线程内同步 submit，确保 control 已注册；随后再起等待线程。
                let pending = match node.submit(invocation) {
                    Ok(pending) => pending,
                    Err(error) => {
                        forget_invocation(&inflight_ids, &request_id);
                        write_frame(
                            &writer,
                            &protocol::error_frame(
                                &request_id,
                                "node_not_ready",
                                &error.to_string(),
                            ),
                        );
                        continue;
                    }
                };
                let thread_writer = Arc::clone(&writer);
                let thread_request_id = request_id.clone();
                let thread_ids = Arc::clone(&inflight_ids);
                let handle = thread::Builder::new()
                    .name(format!("kitx-protocol-{request_id}"))
                    .spawn(move || {
                        let outcome = pending.wait();
                        forget_invocation(&thread_ids, &thread_request_id);
                        write_frame(
                            &thread_writer,
                            &protocol::outcome_frame(&thread_request_id, &outcome),
                        );
                    });
                match handle {
                    Ok(handle) => handles.push(handle),
                    Err(error) => {
                        let _ = node.cancel(&invocation_id);
                        forget_invocation(&inflight_ids, &request_id);
                        write_frame(
                            &writer,
                            &protocol::error_frame(&request_id, "internal", &error.to_string()),
                        );
                    }
                }
            }
            ProtocolMethod::Cancel { target } => {
                let (cancelled, request_id, invocation_id) = match target {
                    CancelTarget::InvocationId(invocation_id) => {
                        (node.cancel(&invocation_id), None, Some(invocation_id))
                    }
                    CancelTarget::RequestId(request_id) => {
                        let resolved = lookup_invocation(&inflight_ids, &request_id);
                        let cancelled = match &resolved {
                            Some(invocation_id) => node.cancel(invocation_id),
                            None => false,
                        };
                        (cancelled, Some(request_id), resolved)
                    }
                };
                let mut result = kitx_kernel::JsonValue::object()
                    .with("cancelled", kitx_kernel::JsonValue::Bool(cancelled));
                if let Some(request_id) = request_id {
                    result = result.with("requestId", kitx_kernel::JsonValue::String(request_id));
                }
                if let Some(invocation_id) = invocation_id {
                    result = result.with(
                        "invocationId",
                        kitx_kernel::JsonValue::String(invocation_id),
                    );
                }
                write_frame(&writer, &protocol::ok_frame(&request.id, result));
            }
            ProtocolMethod::Ping => {
                let result = kitx_kernel::JsonValue::object()
                    .with("pong", kitx_kernel::JsonValue::Bool(true))
                    .with(
                        "state",
                        kitx_kernel::JsonValue::String(node.state().as_str().to_string()),
                    );
                write_frame(&writer, &protocol::ok_frame(&request.id, result));
            }
            ProtocolMethod::Shutdown => {
                write_frame(
                    &writer,
                    &protocol::ok_frame(&request.id, kitx_kernel::JsonValue::object()),
                );
                break;
            }
        }
    }

    let cancelled = node.cancel_all();
    let report = node.shutdown(Duration::from_secs(2));
    eprintln!(
        "[kitx-node] transport=stdio closed cancelled={} completed={} pending={:?}",
        cancelled, report.completed, report.pending_invocations
    );
    if report.completed {
        for handle in handles {
            let _ = handle.join();
        }
    }
    Ok(())
}
