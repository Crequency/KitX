//! kitx-network `ActiveSession` → `RemoteTransport` 的真实适配（P0-01）。
//!
//! - 应用帧使用 `FrameKind::Reserved(0x10)`（kitx-network 的 0x10..=0x7F 为 remote 预留区），
//!   payload = `RemoteFrame::to_json()` 的 UTF-8 JSON 字节；`stream_id >= 1`（0 归网络控制帧）。
//! - 每条会话一个 reader 线程：应答帧按 `requestId` 路由给 `exchange` 的等待者；
//!   入站请求帧交给 `RemoteService::handle`（每个请求一个线程，因此 Cancel 不会被阻塞的
//!   Call handler 挡住），回写时沿用请求的 stream_id。
//! - 所有 `NetworkError` 都映射为标准 RemoteError（transport.* / protocol.*），
//!   原 `net.*` 码只放在 `details.networkCode` 供诊断，不作为对外业务错误码。
//! - `SessionView` 由已认证的 `SessionInfo` 构造（含 `signing_public_key`），绝不取自信封。

use std::collections::HashMap;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::mpsc;
use std::sync::{Arc, Mutex};

use kitx_network::ErrorCode as NetworkErrorCode;
use kitx_network::{
    ActiveSession, Clock, CloseReason, FrameKind, InFrame, NetworkError, OutFrame, SessionInfo,
    SessionReceiver, SessionSender, DEFAULT_FRAME_LIMIT,
};
use kitx_standard::json::{parse_json, to_json_string, JsonValue};

use crate::envelope::{RemoteFailure, RemoteFrame, REMOTE_PROTOCOL_VERSION};
use crate::error::RemoteError;
use crate::service::RemoteService;
use crate::session::{SessionView, VerifiedPeer};
use crate::transport::RemoteTransport;

/// kitx-network FrameKind 的 remote 预留区首值（0x10..=0x7F 给 kitx-remote）。
pub const REMOTE_APPLICATION_FRAME_KIND: u8 = 0x10;
/// JSON 帧载荷的安全上限（为网络层帧头/AEAD tag 等留 4 KiB 余量；chunk_size 默认 64 KiB）。
pub const REMOTE_APPLICATION_FRAME_LIMIT: usize = DEFAULT_FRAME_LIMIT - 4096;

/// `SessionInfo`（握手 + 证书验证产出）→ remote 的只读 `SessionView`。
/// `signing_public_key` 只来自 `SessionInfo.peer`，用于真实 Ed25519 信封验签。
pub fn session_view_from_info(info: &SessionInfo) -> SessionView {
    let peer = &info.peer;
    SessionView::new(
        info.local_node_id.to_string(),
        VerifiedPeer::new(
            info.session_id.to_string(),
            peer.node_id.to_string(),
            peer.issuer_id.clone(),
            peer.account_id.clone(),
            peer.cert_id.clone(),
            peer.signing_public_key,
            info.expires_at_unix_ms,
            info.transcript_digest_text(),
        ),
        info.expires_at_unix_ms,
    )
}

/// `NetworkError` → 标准 RemoteError：只用 transport.* / protocol.* 对外；
/// 原网络码放 `details.networkCode`（诊断用，不作为业务 code）。
pub fn map_network_error(error: &NetworkError) -> RemoteError {
    let code = match error.code() {
        NetworkErrorCode::TransportClosed
        | NetworkErrorCode::SessionClosed
        | NetworkErrorCode::SessionExpired => kitx_kernel::ErrorCode::TRANSPORT_CLOSED,
        NetworkErrorCode::TransportIo => kitx_kernel::ErrorCode::TRANSPORT_UNREACHABLE,
        NetworkErrorCode::DeadlineExceeded => kitx_kernel::ErrorCode::TRANSPORT_TIMEOUT,
        NetworkErrorCode::FrameTooLarge => kitx_kernel::ErrorCode::PROTOCOL_FRAME_TOO_LARGE,
        _ => kitx_kernel::ErrorCode::PROTOCOL_ERROR,
    };
    RemoteError::new(
        code,
        format!("network session transport failure: {}", error.message()),
    )
    .with_detail(
        "networkCode",
        JsonValue::String(error.code().as_str().to_string()),
    )
}

/// 把 RemoteFrame 编成 network 的应用帧 payload（UTF-8 JSON），并做帧长上限检查。
pub fn encode_remote_frame(frame: &RemoteFrame) -> Result<Vec<u8>, RemoteError> {
    let bytes = to_json_string(&frame.to_json()).into_bytes();
    if bytes.len() > REMOTE_APPLICATION_FRAME_LIMIT {
        return Err(RemoteError::new(
            kitx_kernel::ErrorCode::PROTOCOL_FRAME_TOO_LARGE,
            format!(
                "remote frame payload of {} bytes exceeds the application frame limit {}",
                bytes.len(),
                REMOTE_APPLICATION_FRAME_LIMIT
            ),
        ));
    }
    Ok(bytes)
}

/// 解出 network payload 里的 RemoteFrame（非法字节/JSON/kind → 结构化错误）。
pub fn decode_remote_frame(payload: &[u8]) -> Result<RemoteFrame, RemoteError> {
    let text = std::str::from_utf8(payload).map_err(|_| {
        RemoteError::protocol(
            "invalid_frame_encoding",
            "remote application frame payload is not UTF-8",
        )
    })?;
    let value = parse_json(text).map_err(|_| {
        RemoteError::protocol(
            "invalid_frame_json",
            "remote application frame payload is not valid JSON",
        )
    })?;
    RemoteFrame::from_json(&value)
}

/// 一条已认证会话的全双工 remote 传输。
///
/// `RemoteTransport::exchange` 发请求并同步等待应答；reader 线程同时负责入站请求的
/// `RemoteService` 分发（若在 `start` 时提供 inbound）。
pub struct NetworkTransport {
    view: SessionView,
    outbound: Mutex<SessionSender>,
    pending: Arc<Mutex<HashMap<String, mpsc::Sender<RemoteFrame>>>>,
    next_stream_id: AtomicU32,
}

impl NetworkTransport {
    /// 启动一条真实会话的帧驱动。`clock` 用于 reader 线程给入站 `handle` 取当前时间。
    pub fn start(
        session: ActiveSession,
        inbound: Option<Arc<RemoteService>>,
        clock: Arc<dyn Clock>,
    ) -> Arc<NetworkTransport> {
        let view = session_view_from_info(session.info());
        let (sender, receiver) = session.into_split();
        let transport = Arc::new(NetworkTransport {
            view,
            outbound: Mutex::new(sender),
            pending: Arc::new(Mutex::new(HashMap::new())),
            next_stream_id: AtomicU32::new(1),
        });
        let reader_transport = transport.clone();
        std::thread::spawn(move || {
            reader_loop(receiver, reader_transport, inbound, clock);
        });
        transport
    }

    pub fn pending_len(&self) -> usize {
        self.pending
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .len()
    }

    /// 尽力发送关闭控制帧并唤醒仍等待应答的调用（报 transport.closed）。
    pub fn close(&self) {
        let mut sender = self
            .outbound
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let _ = sender.close(CloseReason::Normal);
        drop(sender);
        self.pending
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clear();
    }

    fn allocate_stream_id(&self) -> u32 {
        loop {
            let id = self.next_stream_id.fetch_add(1, Ordering::Relaxed);
            if id != 0 {
                return id;
            }
        }
    }

    fn send_frame(&self, stream_id: u32, frame: RemoteFrame) -> Result<(), RemoteError> {
        let payload = encode_remote_frame(&frame)?;
        let mut sender = self
            .outbound
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        sender
            .send(OutFrame::new(
                stream_id,
                FrameKind::Reserved(REMOTE_APPLICATION_FRAME_KIND),
                payload,
            ))
            .map_err(|error| map_network_error(&error))
    }
}

impl RemoteTransport for NetworkTransport {
    fn session(&self) -> &SessionView {
        &self.view
    }

    fn exchange(&self, frame: RemoteFrame, now_ms: i64) -> Result<RemoteFrame, RemoteError> {
        if !self.view.is_valid_at(now_ms) {
            return Err(RemoteError::new(
                kitx_kernel::ErrorCode::TRANSPORT_CLOSED,
                "the authenticated session is not valid at the requested time",
            )
            .with_reason("session_expired"));
        }
        let Some(request_id) = frame.request_id().map(|id| id.to_string()) else {
            return Err(RemoteError::protocol(
                "missing_request_id",
                "remote frame has no requestId to correlate its response",
            ));
        };
        let (waiter, receiver) = mpsc::channel::<RemoteFrame>();
        {
            let mut pending = self
                .pending
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            if pending.contains_key(&request_id) {
                return Err(RemoteError::protocol(
                    "duplicate_request_id",
                    "another exchange is already pending for this requestId",
                ));
            }
            pending.insert(request_id.clone(), waiter);
        }
        let stream_id = self.allocate_stream_id();
        if let Err(error) = self.send_frame(stream_id, frame) {
            self.pending
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .remove(&request_id);
            return Err(error);
        }
        match receiver.recv() {
            Ok(response) => Ok(response),
            Err(_) => Err(RemoteError::new(
                kitx_kernel::ErrorCode::TRANSPORT_CLOSED,
                "the network session ended before a response arrived",
            )
            .with_reason("transport_closed")),
        }
    }
}

fn reader_loop(
    mut receiver: SessionReceiver,
    transport: Arc<NetworkTransport>,
    inbound: Option<Arc<RemoteService>>,
    clock: Arc<dyn Clock>,
) {
    loop {
        match receiver.recv() {
            Ok(Some(frame)) => {
                handle_incoming_frame(&transport, inbound.as_ref(), &clock, frame);
            }
            Ok(None) => break,
            Err(_) => break,
        }
    }
    // 连接结束：drop 等待者，唤醒被阻塞的 exchange（收到 Err(transport.closed)）。
    transport
        .pending
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .clear();
}

fn handle_incoming_frame(
    transport: &Arc<NetworkTransport>,
    inbound: Option<&Arc<RemoteService>>,
    clock: &Arc<dyn Clock>,
    frame: InFrame,
) {
    if frame.kind != FrameKind::Reserved(REMOTE_APPLICATION_FRAME_KIND) {
        return; // 不是 remote 应用的帧：忽略（网络层已校验过帧本身）
    }
    let Ok(remote) = decode_remote_frame(&frame.payload) else {
        return;
    };
    let request_id = remote.request_id().map(|id| id.to_string());
    if remote.is_response() {
        if let Some(request_id) = request_id {
            let waiter = transport
                .pending
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .remove(&request_id);
            if let Some(waiter) = waiter {
                let _ = waiter.send(remote);
            }
        }
        return;
    }
    let Some(service) = inbound.cloned() else {
        return;
    };
    let stream_id = frame.stream_id;
    let transport = transport.clone();
    let clock = clock.clone();
    let view = transport.view.clone();
    std::thread::spawn(move || {
        let now = clock.now_unix_ms();
        let response = match service.handle(remote, &view, now) {
            Ok(response) => response,
            Err(error) => RemoteFrame::Failure(RemoteFailure {
                protocol: REMOTE_PROTOCOL_VERSION,
                request_id: request_id.unwrap_or_default(),
                from_node: view.local_node_id.clone(),
                to_node: view.peer.node_id.clone(),
                session_id: view.peer.session_id.clone(),
                transcript_digest: view.peer.transcript_digest.clone(),
                request_nonce: None,
                error,
            }),
        };
        let _ = transport.send_frame(stream_id, response);
    });
}
