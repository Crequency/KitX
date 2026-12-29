//! 本地 stdio NDJSON 服务（协议 1）。
//!
//! - stdout：只有协议帧，每行一个 JSON 对象，UTF-8，无 BOM；
//! - stderr：启动/关闭日志与 `[kitx-record]` 调用记录（由 Kernel/Node 写）；
//! - stdin EOF：取消在途调用、关闭 Node 后退出；
//! - 并发：每个 invoke 在独立线程里跑，读取线程继续处理 cancel/ping/…；结果帧可乱序。
//! - 信任边界：同 OS 用户可信的本地 stdio IPC；stdin owner 是 authority。无 caller 认证/授权，
//!   同一 OS 用户能写 stdin 的任何本机进程都可控制该 Node；stdout 不应交给其他进程；
//!   未来多 client 共享 Node 必须重新设计认证/授权。

use std::io::{self, BufRead, Read, Write};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

use kitx_standard::json::JsonValue;

use crate::node::{Node, NodeError};
use crate::protocol::{self, Request};
use crate::wire::{self, WireError, MAX_FRAME_BYTES};

type SharedWriter = Arc<Mutex<Box<dyn Write + Send>>>;

fn write_frame(writer: &SharedWriter, frame: &JsonValue) {
    let line = wire::to_line(frame);
    if let Ok(mut out) = writer.lock() {
        let _ = out.write_all(line.as_bytes());
        let _ = out.write_all(b"\n");
        let _ = out.flush();
    }
}

/// 一帧有界读取的结果。
enum FrameRead {
    Eof,
    Line(Vec<u8>),
    TooLarge,
}

/// 有界 NDJSON 行读取（替代无界 read_until）：用 BufRead::fill_buf / consume 分块扫描，
/// 最多缓存 MAX_FRAME_BYTES + 1 字节（4 MiB payload + 可选 CR；\n 不入缓存）。
/// 语义与旧实现一致：payload 不含行结束符（行尾 CR 全去掉），payload 长度 <= 4 MiB 才接受。
/// 超限时立即返回 TooLarge（不继续缓存/解析巨行），由调用方回 protocol.frame_too_large 并关闭服务。
fn read_frame_bounded<R: BufRead>(reader: &mut R) -> io::Result<FrameRead> {
    // 4 MiB payload 之外至多允许一个 CR（CRLF 的 \r）；\n 不计入缓存。
    const RAW_LIMIT: usize = MAX_FRAME_BYTES + 1;
    let mut raw: Vec<u8> = Vec::new();
    let mut saw_any = false;
    loop {
        let available = match reader.fill_buf() {
            Ok(bytes) => bytes,
            Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
            Err(error) => return Err(error),
        };
        if available.is_empty() {
            if !saw_any {
                return Ok(FrameRead::Eof);
            }
            break;
        }
        let newline = available.iter().position(|byte| *byte == b'\n');
        let content = newline.unwrap_or(available.len());
        let take = newline
            .map(|position| position + 1)
            .unwrap_or(available.len());
        if raw.len().saturating_add(content) > RAW_LIMIT {
            return Ok(FrameRead::TooLarge);
        }
        raw.extend_from_slice(&available[..content]);
        reader.consume(take);
        saw_any = true;
        if newline.is_some() {
            break;
        }
    }
    while raw.last() == Some(&b'\r') {
        raw.pop();
    }
    if raw.len() > MAX_FRAME_BYTES {
        return Ok(FrameRead::TooLarge);
    }
    Ok(FrameRead::Line(raw))
}

/// 在进程 stdin/stdout 上提供协议 1 的 NDJSON 服务，直到 stdin 关闭或收到 shutdown。
/// 调用方必须先 `node.start()` 让 Node 进入 ready。信任边界同 §0：stdio owner 是 authority。
pub fn serve_stdio(node: Node) -> Result<(), NodeError> {
    let stdin = io::stdin();
    serve_stdio_io(node, stdin.lock(), io::stdout())
}

/// 与 serve_stdio 相同的 NDJSON 服务器循环，但把输入/输出流作为参数传入
/// （进程管道 / 测试内存 pipe 均可）。调用方必须先 `node.start()`。
/// 安全语义不变：没有 caller 认证；谁拥有 input 的所有权谁就是 authority。
pub fn serve_stdio_io<R, W>(node: Node, input: R, output: W) -> Result<(), NodeError>
where
    R: Read,
    W: Write + Send + 'static,
{
    if !node.is_ready() {
        return Err(NodeError::InvalidState {
            expected: "ready",
            actual: node.state(),
        });
    }
    let node = Arc::new(node);
    let writer: SharedWriter = Arc::new(Mutex::new(Box::new(output) as Box<dyn Write + Send>));
    write_frame(&writer, &node.ready_frame());

    let mut reader = io::BufReader::new(input);
    let mut workers: Vec<thread::JoinHandle<()>> = Vec::new();

    loop {
        // 有界读帧：不再用 read_until（会在检查 4 MiB 前无界分配巨行）。
        let buffer = match read_frame_bounded(&mut reader) {
            Ok(FrameRead::Eof) => break,
            Ok(FrameRead::TooLarge) => {
                // 未解析超长帧，因此 id 未知（省略）；回 frame_too_large 后结束服务关闭连接，
                // 与 Console NodeIpcClient 的 MaxFrameBytes 超限关闭行为对齐。
                write_frame(
                    &writer,
                    &wire::error_frame(
                        None,
                        &WireError::protocol("protocol.frame_too_large", "frame exceeds 4 MiB"),
                    ),
                );
                break;
            }
            Ok(FrameRead::Line(buffer)) => buffer,
            Err(_) => break,
        };
        if buffer.is_empty() {
            continue;
        }
        let line = match std::str::from_utf8(&buffer) {
            Ok(line) => line,
            Err(_) => {
                write_frame(
                    &writer,
                    &wire::error_frame(
                        None,
                        &WireError::protocol("protocol.error", "frame is not valid UTF-8"),
                    ),
                );
                continue;
            }
        };
        let envelope = match protocol::parse_request(line) {
            Ok(envelope) => envelope,
            Err(rejection) => {
                write_frame(
                    &writer,
                    &wire::error_frame(rejection.id.as_deref(), &rejection.error),
                );
                if rejection.close_connection {
                    break;
                }
                continue;
            }
        };

        match envelope.request {
            Request::Invoke(invoke) => match node.begin_invoke(&envelope.id, invoke) {
                Ok(pending) => {
                    let thread_writer = Arc::clone(&writer);
                    let thread_name = format!("kitx-result-{}", envelope.id);
                    match thread::Builder::new().name(thread_name).spawn(move || {
                        let frame = pending.wait();
                        write_frame(&thread_writer, &frame);
                    }) {
                        Ok(handle) => workers.push(handle),
                        Err(_) => {
                            // 极端情况：结果等待线程起不来。调用本身已开始，不能静默丢结果。
                            write_frame(
                                &writer,
                                &wire::error_frame(
                                    Some(&envelope.id),
                                    &WireError::from_code(
                                        "internal",
                                        "failed to spawn the invocation result thread",
                                    ),
                                ),
                            );
                        }
                    }
                }
                Err(error) => {
                    write_frame(&writer, &wire::error_frame(Some(&envelope.id), &error));
                }
            },
            Request::Cancel(target) => {
                let outcome = node.cancel(&target);
                let mut pairs: Vec<(&str, JsonValue)> = vec![
                    ("protocol", wire::number(wire::PROTOCOL_VERSION as i64)),
                    ("id", wire::string(&envelope.id)),
                ];
                if let Some(invocation_id) = &outcome.invocation_id {
                    pairs.push(("invocationId", wire::string(invocation_id)));
                }
                pairs.push(("cancelled", wire::boolean(outcome.cancelled)));
                pairs.push(("reason", wire::string(&outcome.reason)));
                write_frame(&writer, &wire::object(pairs));
            }
            Request::Status(query) => match node.status(&query) {
                Ok(result) => write_frame(&writer, &wire::control_result(&envelope.id, result)),
                Err(error) => write_frame(&writer, &wire::error_frame(Some(&envelope.id), &error)),
            },
            Request::Capabilities { include_test_only } => {
                let result = node.capabilities_payload(include_test_only);
                write_frame(&writer, &wire::control_result(&envelope.id, result));
            }
            Request::Ping => {
                let result = wire::object(vec![
                    ("pong", wire::boolean(true)),
                    ("state", wire::string(node.state().as_str())),
                    ("nodeVersion", wire::string(node.node_version())),
                    ("instanceId", wire::string(node.instance_id())),
                    ("standardVersion", wire::string(wire::STANDARD_VERSION)),
                ]);
                write_frame(&writer, &wire::control_result(&envelope.id, result));
            }
            Request::Shutdown => {
                let result = wire::object(vec![("shuttingDown", wire::boolean(true))]);
                write_frame(&writer, &wire::control_result(&envelope.id, result));
                break;
            }
            Request::Package { method, params } => {
                match node.package_call(&method, params.as_ref()) {
                    Ok(result) => write_frame(&writer, &wire::control_result(&envelope.id, result)),
                    Err(error) => {
                        write_frame(&writer, &wire::error_frame(Some(&envelope.id), &error))
                    }
                }
            }
            Request::GrantsList => match node.grants_list() {
                Ok(result) => write_frame(&writer, &wire::control_result(&envelope.id, result)),
                Err(error) => write_frame(&writer, &wire::error_frame(Some(&envelope.id), &error)),
            },
            Request::DevicesList => match node.devices_list() {
                Ok(result) => write_frame(&writer, &wire::control_result(&envelope.id, result)),
                Err(error) => write_frame(&writer, &wire::error_frame(Some(&envelope.id), &error)),
            },
            Request::DiscoveryList => match node.discovery_list() {
                Ok(result) => write_frame(&writer, &wire::control_result(&envelope.id, result)),
                Err(error) => write_frame(&writer, &wire::error_frame(Some(&envelope.id), &error)),
            },
            Request::GrantsRevoke { grant_id } => match node.grants_revoke(&grant_id) {
                Ok(result) => write_frame(&writer, &wire::control_result(&envelope.id, result)),
                Err(error) => write_frame(&writer, &wire::error_frame(Some(&envelope.id), &error)),
            },
            Request::AuditList(query) => match node.audit_list(&query) {
                Ok(result) => write_frame(&writer, &wire::control_result(&envelope.id, result)),
                Err(error) => write_frame(&writer, &wire::error_frame(Some(&envelope.id), &error)),
            },
            Request::InvocationsList(query) => {
                let result = node.invocations_list(&query);
                write_frame(&writer, &wire::control_result(&envelope.id, result));
            }
            Request::ApprovalsList(query) => match node.approvals_list(&query) {
                Ok(result) => write_frame(&writer, &wire::control_result(&envelope.id, result)),
                Err(error) => write_frame(&writer, &wire::error_frame(Some(&envelope.id), &error)),
            },
            Request::ApprovalsResolve(query) => match node.approvals_resolve(&query) {
                Ok(result) => write_frame(&writer, &wire::control_result(&envelope.id, result)),
                Err(error) => write_frame(&writer, &wire::error_frame(Some(&envelope.id), &error)),
            },
            Request::RunStart(query) => match node.run_start(&query) {
                Ok(result) => write_frame(&writer, &wire::control_result(&envelope.id, result)),
                Err(error) => write_frame(&writer, &wire::error_frame(Some(&envelope.id), &error)),
            },
            Request::WorkflowValidate(query) => match node.workflow_validate(&query) {
                Ok(result) => write_frame(&writer, &wire::control_result(&envelope.id, result)),
                Err(error) => write_frame(&writer, &wire::error_frame(Some(&envelope.id), &error)),
            },
            Request::RunTrace(query) => match node.run_trace(&query) {
                Ok(result) => write_frame(&writer, &wire::control_result(&envelope.id, result)),
                Err(error) => write_frame(&writer, &wire::error_frame(Some(&envelope.id), &error)),
            },
            Request::RunAuthorize(query) => match node.run_authorize(&query) {
                Ok(result) => write_frame(&writer, &wire::control_result(&envelope.id, result)),
                Err(error) => write_frame(&writer, &wire::error_frame(Some(&envelope.id), &error)),
            },
            Request::RunStatus { run_id } => match node.run_status(&run_id) {
                Ok(result) => write_frame(&writer, &wire::control_result(&envelope.id, result)),
                Err(error) => write_frame(&writer, &wire::error_frame(Some(&envelope.id), &error)),
            },
            Request::RunCancel { run_id } => match node.run_cancel(&run_id) {
                Ok(result) => write_frame(&writer, &wire::control_result(&envelope.id, result)),
                Err(error) => write_frame(&writer, &wire::error_frame(Some(&envelope.id), &error)),
            },
            // 旧 resolve_approval {requestId, approved} → approvals.resolve 的一次性兼容别名（deprecated）。
            Request::ResolveApproval {
                request_id,
                approved,
            } => match node.approvals_resolve_legacy(&request_id, approved) {
                Ok(result) => write_frame(&writer, &wire::control_result(&envelope.id, result)),
                Err(error) => write_frame(&writer, &wire::error_frame(Some(&envelope.id), &error)),
            },
        }
    }

    let report = node.shutdown(Duration::from_secs(2));
    eprintln!(
        "[kitx-node] transport=stdio closed completed={} cancelled={} pending={}",
        report.completed,
        report.cancelled_calls,
        report.pending_invocations.len()
    );
    // 已完成的调用线程把结果帧写完后自然退出；shutdown 超时仍有在途调用时不无限等待
    // （进程退出会回收线程；M2 的 Provider 都是协作式取消）。
    if report.completed {
        for worker in workers {
            let _ = worker.join();
        }
    }
    Ok(())
}

#[cfg(test)]
mod frame_limit_tests {
    use super::*;
    use std::io::Cursor;

    #[test]
    fn bounded_reader_accepts_exact_max_payload_with_crlf_terminator() {
        let mut payload = vec![b'a'; MAX_FRAME_BYTES];
        payload.extend_from_slice(b"\r\n");
        let mut reader = Cursor::new(payload);
        match read_frame_bounded(&mut reader).expect("bounded read") {
            FrameRead::Line(line) => assert_eq!(line.len(), MAX_FRAME_BYTES),
            _ => panic!("exact 4 MiB payload + CRLF must be accepted"),
        }
        assert!(matches!(
            read_frame_bounded(&mut reader).expect("eof read"),
            FrameRead::Eof
        ));
    }

    #[test]
    fn bounded_reader_rejects_oversize_line_without_consuming_it_all() {
        let mut oversized = vec![b'a'; MAX_FRAME_BYTES + 2];
        let total = oversized.len();
        oversized.push(b'\n');
        let mut reader = Cursor::new(oversized);
        assert!(matches!(
            read_frame_bounded(&mut reader).expect("oversize read"),
            FrameRead::TooLarge
        ));
        // 第一块就超限时直接 TooLarge，不会把整行读进额外缓冲；游标没被推到整行末尾。
        assert!(
            reader.position() < total as u64,
            "must stop before consuming the whole oversize line"
        );
    }

    #[test]
    fn bounded_reader_keeps_normal_lines_and_blank_lines() {
        let mut reader = Cursor::new(b"one\n\r\ntwo\r\nlast".to_vec());
        match read_frame_bounded(&mut reader).unwrap() {
            FrameRead::Line(line) => assert_eq!(line, b"one"),
            _ => panic!("first line"),
        }
        match read_frame_bounded(&mut reader).unwrap() {
            FrameRead::Line(line) => assert!(line.is_empty()),
            _ => panic!("blank line"),
        }
        match read_frame_bounded(&mut reader).unwrap() {
            FrameRead::Line(line) => assert_eq!(line, b"two"),
            _ => panic!("crlf line"),
        }
        match read_frame_bounded(&mut reader).unwrap() {
            FrameRead::Line(line) => assert_eq!(line, b"last"),
            _ => panic!("last line without newline"),
        }
        assert!(matches!(
            read_frame_bounded(&mut reader).unwrap(),
            FrameRead::Eof
        ));
    }
}
