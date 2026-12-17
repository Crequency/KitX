//! KitX Session：握手之后的认证加密帧通道。
//!
//! - 每个方向独立密钥（c2s / s2c），计数器 nonce（epoch u32be || counter u64be），
//!   对端只接受严格递增的计数器（防重放/重排）；
//! - 单向 rekey（TLS 1.3 KeyUpdate 形态）：发送方用旧密钥发出控制帧通告新 epoch，
//!   随后立即用新密钥；接收方处理控制帧后同步切换；
//! - 会话有绝对期限（min(双方证书到期, handshake 时刻 + ttl)）与可选空闲超时，
//!   每次收发前自检；期限到后一律拒绝；
//! - 网络层只在 stream_id 0 上使用控制帧；应用帧（>=1）原样透传给 runtime/remote。

use std::sync::atomic::{AtomicI64, Ordering};
use std::sync::Arc;
use std::time::Duration;

use crate::clock::Clock;
use crate::crypto::{nonce_for, CryptoSuite, SuiteId, AEAD_TAG_LEN};
use crate::error::{ErrorCode, NetworkError, Result};
use crate::handshake::keys;
use crate::identity::{AccountKey, NodeId, PeerIdentity};
use crate::transport::{FrameReader, FrameWriter};
use crate::wire::{Reader, Writer};

/// 网络层保留的流编号（控制帧）。
pub const CONTROL_STREAM_ID: u32 = 0;

const OP_REKEY: u8 = 1;
const OP_CLOSE: u8 = 2;

/// 单帧上限（密文长度，含认证标签）。
pub const DEFAULT_FRAME_LIMIT: usize = crate::transport::DEFAULT_MAX_FRAME_LEN;

/// 安全上限：单个 epoch 的计数器不会超过 u32::MAX，避免 nonce 复用。
pub const MAX_COUNTER_PER_EPOCH: u64 = u32::MAX as u64;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SessionRole {
    Client,
    Server,
}

impl SessionRole {
    pub fn is_client(self) -> bool {
        self == SessionRole::Client
    }

    pub fn as_str(self) -> &'static str {
        match self {
            SessionRole::Client => "client",
            SessionRole::Server => "server",
        }
    }
}

/// 会话标识：由握手 transcript 派生（双方一致、不可伪造、可写进日志与审计）。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct SessionId([u8; 16]);

impl SessionId {
    pub(crate) fn derive(transcript_digest: &[u8; 32]) -> Self {
        let digest = keys::hash_parts(&[keys::LABEL_SESSION_ID, transcript_digest]);
        let mut id = [0u8; 16];
        id.copy_from_slice(&digest[..16]);
        SessionId(id)
    }

    pub fn as_bytes(&self) -> &[u8; 16] {
        &self.0
    }

    pub fn to_text(self) -> String {
        crate::b64::encode(&self.0)
    }
}

impl std::fmt::Display for SessionId {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.to_text())
    }
}

/// 只读会话元数据。全部由证书验证与握手 transcript 生成，绝不取自对端信封自称。
#[derive(Clone, Debug)]
pub struct SessionInfo {
    pub session_id: SessionId,
    pub role: SessionRole,
    pub suite: SuiteId,
    pub local_node_id: NodeId,
    pub peer: PeerIdentity,
    pub established_at_unix_ms: i64,
    pub expires_at_unix_ms: i64,
    pub transcript_digest: [u8; 32],
}

impl SessionInfo {
    pub fn peer_node_id(&self) -> NodeId {
        self.peer.node_id
    }

    pub fn peer_account(&self) -> AccountKey {
        self.peer.account()
    }

    pub fn is_valid_at(&self, now_unix_ms: i64) -> bool {
        now_unix_ms < self.expires_at_unix_ms
    }

    /// 会话绑定摘要（"sha256:<hex>"），可放进远程调用信封做 channel binding / 审计。
    pub fn transcript_digest_text(&self) -> String {
        let mut hex = String::with_capacity(71);
        hex.push_str("sha256:");
        for byte in self.transcript_digest.iter() {
            hex.push_str(&format!("{:02x}", byte));
        }
        hex
    }

    pub fn remaining_ms(&self, now_unix_ms: i64) -> i64 {
        (self.expires_at_unix_ms - now_unix_ms).max(0)
    }
}

/// 帧类别。0x00 由网络层保留；0x10..=0x7F 供 runtime/remote 使用；0x80.. 为扩展区。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum FrameKind {
    Control,
    Request,
    Response,
    Progress,
    Cancel,
    ResourceChunk,
    Ack,
    Reserved(u8),
    Extension(u8),
}

impl FrameKind {
    pub fn to_u8(self) -> u8 {
        match self {
            FrameKind::Control => 0x00,
            FrameKind::Request => 0x01,
            FrameKind::Response => 0x02,
            FrameKind::Progress => 0x03,
            FrameKind::Cancel => 0x04,
            FrameKind::ResourceChunk => 0x05,
            FrameKind::Ack => 0x06,
            FrameKind::Reserved(value) => value,
            FrameKind::Extension(value) => value,
        }
    }

    pub fn from_u8(value: u8) -> Result<Self> {
        let kind = match value {
            0x00 => FrameKind::Control,
            0x01 => FrameKind::Request,
            0x02 => FrameKind::Response,
            0x03 => FrameKind::Progress,
            0x04 => FrameKind::Cancel,
            0x05 => FrameKind::ResourceChunk,
            0x06 => FrameKind::Ack,
            0x07..=0x0F => {
                return Err(NetworkError::new(
                    ErrorCode::MalformedFrame,
                    format!("frame kind 0x{:02x} is reserved and undefined", value),
                ))
            }
            0x10..=0x7F => FrameKind::Reserved(value),
            0x80..=0xFF => FrameKind::Extension(value),
        };
        Ok(kind)
    }

    pub fn is_control(self) -> bool {
        self == FrameKind::Control
    }
}

/// 应用层发往对端的一帧。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OutFrame {
    pub stream_id: u32,
    pub kind: FrameKind,
    pub payload: Vec<u8>,
}

impl OutFrame {
    pub fn new(stream_id: u32, kind: FrameKind, payload: impl Into<Vec<u8>>) -> Self {
        OutFrame {
            stream_id,
            kind,
            payload: payload.into(),
        }
    }
}

/// 从对端收到的一帧（已解密、已认证）。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct InFrame {
    pub stream_id: u32,
    pub kind: FrameKind,
    pub payload: Vec<u8>,
}

impl InFrame {
    pub fn into_out(self) -> OutFrame {
        OutFrame {
            stream_id: self.stream_id,
            kind: self.kind,
            payload: self.payload,
        }
    }
}

/// rekey 触发阈值（按方向）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RekeyPolicy {
    pub max_frames_per_epoch: u32,
    pub max_bytes_per_epoch: u64,
}

impl Default for RekeyPolicy {
    fn default() -> Self {
        // 1M 帧 / 1 GiB 触发一次 rekey；远低于 nonce 复用风险。
        RekeyPolicy {
            max_frames_per_epoch: 1 << 20,
            max_bytes_per_epoch: 1 << 30,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RekeyOutcome {
    NotDue,
    Rekeyed { epoch: u32 },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CloseReason {
    Normal,
    IdleTimeout,
    PeerClosed,
    ProtocolError,
    LocalShutdown,
}

impl CloseReason {
    pub fn to_u8(self) -> u8 {
        match self {
            CloseReason::Normal => 0,
            CloseReason::IdleTimeout => 1,
            CloseReason::PeerClosed => 2,
            CloseReason::ProtocolError => 3,
            CloseReason::LocalShutdown => 4,
        }
    }

    pub fn from_u8(value: u8) -> Result<Self> {
        Ok(match value {
            0 => CloseReason::Normal,
            1 => CloseReason::IdleTimeout,
            2 => CloseReason::PeerClosed,
            3 => CloseReason::ProtocolError,
            4 => CloseReason::LocalShutdown,
            other => {
                return Err(NetworkError::new(
                    ErrorCode::MalformedFrame,
                    format!("unknown close reason {}", other),
                ))
            }
        })
    }
}

/// 会话两侧共享的运行时上下文。
pub(crate) struct SessionShared {
    pub crypto: Arc<dyn CryptoSuite>,
    pub info: Arc<SessionInfo>,
    pub clock: Arc<dyn Clock>,
    pub rekey: RekeyPolicy,
    pub max_frame_len: usize,
    pub idle_timeout_ms: Option<i64>,
    pub last_activity_unix_ms: AtomicI64,
}

impl SessionShared {
    pub(crate) fn new(
        crypto: Arc<dyn CryptoSuite>,
        info: Arc<SessionInfo>,
        clock: Arc<dyn Clock>,
        rekey: RekeyPolicy,
        max_frame_len: usize,
        idle_timeout_ms: Option<i64>,
    ) -> Arc<Self> {
        let now = clock.now_unix_ms();
        Arc::new(SessionShared {
            crypto,
            info,
            clock,
            rekey,
            max_frame_len,
            idle_timeout_ms,
            last_activity_unix_ms: AtomicI64::new(now),
        })
    }

    fn now(&self) -> i64 {
        self.clock.now_unix_ms()
    }

    fn touch(&self) {
        self.last_activity_unix_ms
            .store(self.now(), Ordering::SeqCst);
    }

    fn ensure_usable(&self) -> Result<()> {
        let now = self.now();
        if !self.info.is_valid_at(now) {
            return Err(NetworkError::new(
                ErrorCode::SessionExpired,
                format!(
                    "session expired at {} (now {})",
                    self.info.expires_at_unix_ms, now
                ),
            ));
        }
        if let Some(idle) = self.idle_timeout_ms {
            let last = self.last_activity_unix_ms.load(Ordering::SeqCst);
            if now.saturating_sub(last) > idle {
                return Err(NetworkError::new(
                    ErrorCode::SessionClosed,
                    format!("session idle for {} ms (limit {})", now - last, idle),
                ));
            }
        }
        Ok(())
    }
}

/// 发送端：持有本方向密钥与计数器，可独立 rekey。
pub struct SessionSender {
    writer: Box<dyn FrameWriter>,
    secret: [u8; 32],
    epoch: u32,
    counter: u64,
    frames_in_epoch: u32,
    bytes_in_epoch: u64,
    shared: Arc<SessionShared>,
    closed: bool,
}

impl SessionSender {
    pub(crate) fn new(
        writer: Box<dyn FrameWriter>,
        secret: [u8; 32],
        shared: Arc<SessionShared>,
    ) -> Self {
        SessionSender {
            writer,
            secret,
            epoch: 0,
            counter: 0,
            frames_in_epoch: 0,
            bytes_in_epoch: 0,
            shared,
            closed: false,
        }
    }

    pub fn info(&self) -> &Arc<SessionInfo> {
        &self.shared.info
    }

    pub fn epoch(&self) -> u32 {
        self.epoch
    }

    /// 应用帧发送。Control 类型只能由网络层产生（rekey/close）。
    pub fn send(&mut self, frame: OutFrame) -> Result<()> {
        if frame.kind.is_control() {
            return Err(NetworkError::new(
                ErrorCode::Unsupported,
                "control frames are generated by the network layer, not by applications",
            ));
        }
        self.send_frame(frame)
    }

    fn send_frame(&mut self, frame: OutFrame) -> Result<()> {
        self.ensure_usable()?;
        if self.counter > MAX_COUNTER_PER_EPOCH {
            return Err(NetworkError::new(
                ErrorCode::SessionCounterExhausted,
                "send counter exhausted for the current epoch",
            ));
        }
        let plaintext = encode_frame(&frame)?;
        if plaintext.len() + AEAD_TAG_LEN > self.shared.max_frame_len {
            return Err(NetworkError::new(
                ErrorCode::FrameTooLarge,
                format!(
                    "frame of {} bytes exceeds session limit {}",
                    plaintext.len() + AEAD_TAG_LEN,
                    self.shared.max_frame_len
                ),
            ));
        }
        let key = keys::epoch_key(&self.secret, self.epoch)?;
        let nonce = nonce_for(self.epoch, self.counter);
        let ciphertext_len = plaintext.len() + AEAD_TAG_LEN;
        let aad = frame_aad(ciphertext_len, self.epoch, self.counter, plaintext.len());
        let ciphertext = self
            .shared
            .crypto
            .aead_seal(&key, &nonce, &aad, &plaintext)?;

        // 硬超时：写预算 = 会话到期剩余时间。超时后会话不可继续使用。
        let now = self.shared.clock.now_unix_ms();
        let remaining_ms = self.shared.info.expires_at_unix_ms - now;
        if remaining_ms <= 0 {
            return Err(NetworkError::new(
                ErrorCode::SessionExpired,
                format!(
                    "session expired at {} (now {})",
                    self.shared.info.expires_at_unix_ms, now
                ),
            ));
        }
        self.writer
            .set_write_timeout(Some(Duration::from_millis(remaining_ms as u64)))?;
        if let Err(err) = self.writer.send_frame(&ciphertext) {
            if err.code() == ErrorCode::DeadlineExceeded {
                return Err(NetworkError::new(
                    ErrorCode::SessionExpired,
                    "session expired while waiting to write a frame",
                ));
            }
            return Err(err);
        }

        self.counter += 1;
        self.frames_in_epoch = self.frames_in_epoch.saturating_add(1);
        self.bytes_in_epoch = self.bytes_in_epoch.saturating_add(ciphertext.len() as u64);
        self.shared.touch();
        Ok(())
    }

    /// 立即单向 rekey（旧密钥发控制帧 -> 切换新密钥）。
    pub fn rekey(&mut self) -> Result<u32> {
        self.ensure_usable()?;
        let next_epoch = self.epoch.checked_add(1).ok_or_else(|| {
            NetworkError::new(ErrorCode::SessionCounterExhausted, "rekey epoch overflow")
        })?;
        let mut payload = Writer::new();
        payload.u8(OP_REKEY).u32(next_epoch);
        self.send_frame(OutFrame {
            stream_id: CONTROL_STREAM_ID,
            kind: FrameKind::Control,
            payload: payload.finish(),
        })?;

        self.secret = keys::next_secret(&self.secret)?;
        self.epoch = next_epoch;
        self.counter = 0;
        self.frames_in_epoch = 0;
        self.bytes_in_epoch = 0;
        Ok(next_epoch)
    }

    /// 按策略判断是否需要 rekey；需要则立即执行。
    pub fn rekey_if_due(&mut self) -> Result<RekeyOutcome> {
        let frames_due = self.frames_in_epoch >= self.shared.rekey.max_frames_per_epoch;
        let bytes_due = self.bytes_in_epoch >= self.shared.rekey.max_bytes_per_epoch;
        if frames_due || bytes_due {
            let epoch = self.rekey()?;
            Ok(RekeyOutcome::Rekeyed { epoch })
        } else {
            Ok(RekeyOutcome::NotDue)
        }
    }

    /// 发送关闭控制帧并拒绝后续发送。失败也要标记为已关闭（本地状态优先）。
    pub fn close(&mut self, reason: CloseReason) -> Result<()> {
        if self.closed {
            return Ok(());
        }
        let mut payload = Writer::new();
        payload.u8(OP_CLOSE).u8(reason.to_u8());
        let result = self.send_frame(OutFrame {
            stream_id: CONTROL_STREAM_ID,
            kind: FrameKind::Control,
            payload: payload.finish(),
        });
        self.closed = true;
        result
    }

    fn ensure_usable(&mut self) -> Result<()> {
        if self.closed {
            return Err(NetworkError::new(
                ErrorCode::SessionClosed,
                "session sender is closed",
            ));
        }
        self.shared.ensure_usable()
    }
}

enum ControlAction {
    Continue,
    PeerClosed,
}

/// 接收端：持有反方向密钥与期望计数器，处理控制帧。
pub struct SessionReceiver {
    reader: Box<dyn FrameReader>,
    secret: [u8; 32],
    epoch: u32,
    expected_counter: u64,
    shared: Arc<SessionShared>,
    closed: bool,
}

impl SessionReceiver {
    pub(crate) fn new(
        reader: Box<dyn FrameReader>,
        secret: [u8; 32],
        shared: Arc<SessionShared>,
    ) -> Self {
        SessionReceiver {
            reader,
            secret,
            epoch: 0,
            expected_counter: 0,
            shared,
            closed: false,
        }
    }

    pub fn info(&self) -> &Arc<SessionInfo> {
        &self.shared.info
    }

    pub fn epoch(&self) -> u32 {
        self.epoch
    }

    /// 读一帧。控制帧（rekey/close）在内部消化；对端干净关闭返回 Ok(None)。
    pub fn recv(&mut self) -> Result<Option<InFrame>> {
        loop {
            self.ensure_usable()?;

            // 硬超时：读预算 = min(会话到期, idle 截止) 的剩余毫秒。
            // 阻塞读由 transport 的超时打断；超时后按「到期 or 空闲」给出准确错误并关闭本端。
            let now = self.shared.clock.now_unix_ms();
            let mut budget_ms = self.shared.info.expires_at_unix_ms - now;
            if let Some(idle) = self.shared.idle_timeout_ms {
                let last = self.shared.last_activity_unix_ms.load(Ordering::SeqCst);
                let idle_deadline = last.saturating_add(idle).saturating_add(1);
                budget_ms = budget_ms.min(idle_deadline - now);
            }
            if budget_ms <= 0 {
                self.closed = true;
                return Err(self.expired_or_idle(now));
            }
            self.reader
                .set_read_timeout(Some(Duration::from_millis(budget_ms as u64)))?;

            let ciphertext = match self.reader.recv_frame() {
                Ok(Some(bytes)) => bytes,
                Ok(None) => {
                    self.closed = true;
                    return Ok(None);
                }
                Err(err) if err.code() == ErrorCode::DeadlineExceeded => {
                    let now_after = self.shared.clock.now_unix_ms();
                    self.closed = true;
                    return Err(self.expired_or_idle(now_after));
                }
                Err(err) => return Err(err),
            };
            let frame = self.open_frame(&ciphertext)?;
            if frame.kind.is_control() {
                if frame.stream_id != CONTROL_STREAM_ID {
                    return Err(NetworkError::new(
                        ErrorCode::MalformedFrame,
                        "control frame must use stream 0",
                    ));
                }
                match self.handle_control(&frame.payload)? {
                    ControlAction::Continue => continue,
                    ControlAction::PeerClosed => {
                        self.closed = true;
                        return Ok(None);
                    }
                }
            }
            self.shared.touch();
            return Ok(Some(frame));
        }
    }

    fn open_frame(&mut self, ciphertext: &[u8]) -> Result<InFrame> {
        if ciphertext.len() > self.shared.max_frame_len {
            return Err(NetworkError::new(
                ErrorCode::FrameTooLarge,
                format!("frame of {} bytes exceeds session limit", ciphertext.len()),
            ));
        }
        if ciphertext.len() < 6 + AEAD_TAG_LEN {
            return Err(NetworkError::malformed(
                "ciphertext shorter than frame header",
            ));
        }
        if self.expected_counter > MAX_COUNTER_PER_EPOCH {
            return Err(NetworkError::new(
                ErrorCode::SessionCounterExhausted,
                "receive counter exhausted for the current epoch",
            ));
        }
        let plaintext_len = ciphertext.len() - AEAD_TAG_LEN;
        let key = keys::epoch_key(&self.secret, self.epoch)?;
        let nonce = nonce_for(self.epoch, self.expected_counter);
        let aad = frame_aad(
            ciphertext.len(),
            self.epoch,
            self.expected_counter,
            plaintext_len,
        );
        let plaintext = self
            .shared
            .crypto
            .aead_open(&key, &nonce, &aad, ciphertext)
            .map_err(|_| {
                // 认证失败：可能是篡改、重放或密钥不同步。对外统一为可重试的协议错误，内部记录原因。
                NetworkError::new(
                    ErrorCode::SessionReplay,
                    format!(
                        "frame authentication failed (epoch {}, counter {})",
                        self.epoch, self.expected_counter
                    ),
                )
            })?;
        self.expected_counter += 1;
        decode_frame(&plaintext)
    }

    fn handle_control(&mut self, payload: &[u8]) -> Result<ControlAction> {
        let mut reader = Reader::new(payload);
        let op = reader.u8()?;
        match op {
            OP_REKEY => {
                let next_epoch = reader.u32()?;
                reader.finish()?;
                if next_epoch != self.epoch.saturating_add(1) {
                    return Err(NetworkError::new(
                        ErrorCode::MalformedFrame,
                        format!(
                            "rekey to unexpected epoch {} (current {})",
                            next_epoch, self.epoch
                        ),
                    ));
                }
                self.secret = keys::next_secret(&self.secret)?;
                self.epoch = next_epoch;
                self.expected_counter = 0;
                Ok(ControlAction::Continue)
            }
            OP_CLOSE => {
                let reason = CloseReason::from_u8(reader.u8()?)?;
                reader.finish()?;
                let _ = reason;
                Ok(ControlAction::PeerClosed)
            }
            other => Err(NetworkError::new(
                ErrorCode::MalformedFrame,
                format!("unknown control op {}", other),
            )),
        }
    }

    fn ensure_usable(&mut self) -> Result<()> {
        if self.closed {
            return Err(NetworkError::new(
                ErrorCode::SessionClosed,
                "session receiver is closed",
            ));
        }
        self.shared.ensure_usable()
    }

    /// 阻塞读超时/预算耗尽后，区分为「会话到期」还是「空闲超时」。
    fn expired_or_idle(&self, now_unix_ms: i64) -> NetworkError {
        if now_unix_ms >= self.shared.info.expires_at_unix_ms {
            NetworkError::new(
                ErrorCode::SessionExpired,
                format!(
                    "session expired at {} (now {})",
                    self.shared.info.expires_at_unix_ms, now_unix_ms
                ),
            )
        } else {
            let last = self.shared.last_activity_unix_ms.load(Ordering::SeqCst);
            NetworkError::new(
                ErrorCode::SessionClosed,
                format!(
                    "session idle timeout: no activity for {} ms (limit {:?})",
                    now_unix_ms.saturating_sub(last),
                    self.shared.idle_timeout_ms
                ),
            )
        }
    }
}

/// 未拆分的会话：一条连接上同时收发（单线程或外部加锁）。
pub struct ActiveSession {
    sender: SessionSender,
    receiver: SessionReceiver,
    shared: Arc<SessionShared>,
}

impl ActiveSession {
    pub(crate) fn new(
        sender: SessionSender,
        receiver: SessionReceiver,
        shared: Arc<SessionShared>,
    ) -> Self {
        ActiveSession {
            sender,
            receiver,
            shared,
        }
    }

    pub fn info(&self) -> &Arc<SessionInfo> {
        &self.shared.info
    }

    pub fn send(&mut self, frame: OutFrame) -> Result<()> {
        self.sender.send(frame)
    }

    pub fn recv(&mut self) -> Result<Option<InFrame>> {
        self.receiver.recv()
    }

    pub fn rekey(&mut self) -> Result<u32> {
        self.sender.rekey()
    }

    pub fn rekey_if_due(&mut self) -> Result<RekeyOutcome> {
        self.sender.rekey_if_due()
    }

    pub fn close(&mut self, reason: CloseReason) -> Result<()> {
        self.sender.close(reason)
    }

    /// 拆成可分别移动到不同线程的两端（TCP 由 try_clone 提供全双工）。
    pub fn into_split(self) -> (SessionSender, SessionReceiver) {
        (self.sender, self.receiver)
    }

    pub fn check_alive(&self) -> Result<()> {
        self.shared.ensure_usable()
    }
}

/// 供 runtime/remote 使用的会话接缝（trait 对象）。实现只做转发，不增加语义。
pub trait SessionTransport {
    fn info(&self) -> &SessionInfo;

    fn send(&mut self, frame: OutFrame) -> Result<()>;

    fn recv(&mut self) -> Result<Option<InFrame>>;

    fn rekey_if_due(&mut self) -> Result<RekeyOutcome>;

    fn close(&mut self, reason: CloseReason) -> Result<()>;
}

impl SessionTransport for ActiveSession {
    fn info(&self) -> &SessionInfo {
        self.shared.info.as_ref()
    }

    fn send(&mut self, frame: OutFrame) -> Result<()> {
        ActiveSession::send(self, frame)
    }

    fn recv(&mut self) -> Result<Option<InFrame>> {
        ActiveSession::recv(self)
    }

    fn rekey_if_due(&mut self) -> Result<RekeyOutcome> {
        ActiveSession::rekey_if_due(self)
    }

    fn close(&mut self, reason: CloseReason) -> Result<()> {
        ActiveSession::close(self, reason)
    }
}

fn encode_frame(frame: &OutFrame) -> Result<Vec<u8>> {
    if frame.kind.is_control() && frame.stream_id != CONTROL_STREAM_ID {
        return Err(NetworkError::new(
            ErrorCode::MalformedFrame,
            "control frame must use stream 0",
        ));
    }
    let mut writer = Writer::with_capacity(6 + frame.payload.len());
    writer.u32(frame.stream_id).u8(frame.kind.to_u8()).u8(0);
    writer.fixed(&frame.payload);
    Ok(writer.finish())
}

fn decode_frame(plaintext: &[u8]) -> Result<InFrame> {
    let mut reader = Reader::new(plaintext);
    let stream_id = reader.u32()?;
    let kind = FrameKind::from_u8(reader.u8()?)?;
    let flags = reader.u8()?;
    if flags != 0 {
        return Err(NetworkError::new(
            ErrorCode::MalformedFrame,
            format!("unsupported frame flags 0x{:02x}", flags),
        ));
    }
    let payload_len = reader.remaining();
    let payload = reader.fixed(payload_len)?.to_vec();
    Ok(InFrame {
        stream_id,
        kind,
        payload,
    })
}

fn frame_aad(ciphertext_len: usize, epoch: u32, counter: u64, plaintext_len: usize) -> Vec<u8> {
    let mut aad = Vec::with_capacity(20);
    aad.extend_from_slice(&(ciphertext_len as u32).to_be_bytes());
    aad.extend_from_slice(&epoch.to_be_bytes());
    aad.extend_from_slice(&counter.to_be_bytes());
    aad.extend_from_slice(&(plaintext_len as u32).to_be_bytes());
    aad
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn frame_kind_roundtrip_and_reserved_gap() {
        for kind in [
            FrameKind::Control,
            FrameKind::Request,
            FrameKind::Response,
            FrameKind::Progress,
            FrameKind::Cancel,
            FrameKind::ResourceChunk,
            FrameKind::Ack,
            FrameKind::Reserved(0x20),
            FrameKind::Extension(0x80),
        ] {
            assert_eq!(FrameKind::from_u8(kind.to_u8()).unwrap(), kind);
        }
        assert!(FrameKind::from_u8(0x0A).is_err());
        assert!(FrameKind::from_u8(0xFF).unwrap() == FrameKind::Extension(0xFF));
    }

    #[test]
    fn frame_codec_roundtrip() {
        let frame = OutFrame::new(7, FrameKind::Request, b"payload".to_vec());
        let encoded = encode_frame(&frame).unwrap();
        let decoded = decode_frame(&encoded).unwrap();
        assert_eq!(decoded.stream_id, 7);
        assert_eq!(decoded.kind, FrameKind::Request);
        assert_eq!(decoded.payload, b"payload");

        let empty = decode_frame(&encode_frame(&OutFrame::new(1, FrameKind::Ack, vec![])).unwrap())
            .unwrap();
        assert!(empty.payload.is_empty());
    }

    #[test]
    fn control_frame_needs_stream_zero() {
        assert!(encode_frame(&OutFrame::new(1, FrameKind::Control, vec![1])).is_err());
        assert!(encode_frame(&OutFrame::new(0, FrameKind::Control, vec![1])).is_ok());
    }

    #[test]
    fn aad_binds_length_epoch_and_counter() {
        assert_ne!(frame_aad(10, 0, 1, 4), frame_aad(11, 0, 1, 5));
        assert_ne!(frame_aad(10, 0, 1, 4), frame_aad(10, 1, 1, 4));
        assert_ne!(frame_aad(10, 0, 1, 4), frame_aad(10, 0, 2, 4));
    }

    #[test]
    fn session_id_is_derived_and_stable() {
        let digest = [0x11u8; 32];
        let a = SessionId::derive(&digest);
        let b = SessionId::derive(&digest);
        assert_eq!(a, b);
        assert_ne!(a, SessionId::derive(&[0x12u8; 32]));
        assert_eq!(a.to_text().len(), 22);
    }

    #[test]
    fn frame_kind_namespace_is_documented() {
        assert_eq!(FrameKind::Control.to_u8(), 0x00);
        assert_eq!(FrameKind::Request.to_u8(), 0x01);
        assert_eq!(FrameKind::ResourceChunk.to_u8(), 0x05);
        assert_eq!(FrameKind::Reserved(0x7F).to_u8(), 0x7F);
    }
}
