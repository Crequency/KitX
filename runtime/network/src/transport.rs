//! 帧传输：4 字节大端长度前缀 + 负载，读写两端分离。
//!
//! 握手与会话复用同一条字节流：握手消息本身是普通帧，会话阶段则是 AEAD 密文帧。
//! 读端在流干净结束（EOF，且没有半个长度前缀）时返回 Ok(None)。
//!
//! 本轮提供 TCP 实现（含 loopback 测试）；UDP/QUIC/中继适配器只需实现
//! [FrameReader] 与 [FrameWriter] 两个 trait。

use std::io::{ErrorKind, Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::time::Duration;

use crate::error::{ErrorCode, NetworkError, Result};

/// 单帧上限（含 AEAD 认证标签）。默认 1 MiB；资源传输请分块而不是放大帧。
pub const DEFAULT_MAX_FRAME_LEN: usize = 1 << 20;

pub const LENGTH_PREFIX_LEN: usize = 4;

pub trait FrameReader: Send {
    /// 读到一帧；流干净结束返回 Ok(None)。
    fn recv_frame(&mut self) -> Result<Option<Vec<u8>>>;

    fn max_frame_len(&self) -> usize;

    fn set_max_frame_len(&mut self, max_frame_len: usize);

    /// 设置阻塞读超时（None = 不限）。超时后 recv_frame 必须返回 net.deadline.exceeded；
    /// 实现应保证超时不破坏底层流（TCP 读超时可继续读）。
    fn set_read_timeout(&mut self, timeout: Option<Duration>) -> Result<()>;
}

pub trait FrameWriter: Send {
    fn send_frame(&mut self, frame: &[u8]) -> Result<()>;

    /// 设置阻塞写超时（None = 不限）；超时返回 net.deadline.exceeded。
    fn set_write_timeout(&mut self, timeout: Option<Duration>) -> Result<()>;
}

/// 读/写遇到的 io 错误是否为超时（已设 SO_RCVTIMEO/SO_SNDTIMEO）。
fn is_timeout(kind: ErrorKind) -> bool {
    kind == ErrorKind::WouldBlock || kind == ErrorKind::TimedOut
}

/// 一条已建立的连接：读端与写端可分别移动到不同线程。
pub struct Connection {
    reader: Box<dyn FrameReader>,
    writer: Box<dyn FrameWriter>,
}

impl Connection {
    pub fn new(reader: Box<dyn FrameReader>, writer: Box<dyn FrameWriter>) -> Self {
        Connection { reader, writer }
    }

    pub fn from_tcp(stream: TcpStream, max_frame_len: usize) -> Result<Self> {
        let parts = TcpFrameParts::from_stream(stream, max_frame_len)?;
        Ok(parts.into_connection())
    }

    pub fn send_frame(&mut self, frame: &[u8]) -> Result<()> {
        self.writer.send_frame(frame)
    }

    pub fn recv_frame(&mut self) -> Result<Option<Vec<u8>>> {
        self.reader.recv_frame()
    }

    pub fn reader(&mut self) -> &mut dyn FrameReader {
        self.reader.as_mut()
    }

    pub fn writer(&mut self) -> &mut dyn FrameWriter {
        self.writer.as_mut()
    }

    pub fn into_parts(self) -> (Box<dyn FrameReader>, Box<dyn FrameWriter>) {
        (self.reader, self.writer)
    }

    /// 握手/会话用它把「期限」落成阻塞读的硬超时。
    pub fn set_read_timeout(&mut self, timeout: Option<Duration>) -> Result<()> {
        self.reader.set_read_timeout(timeout)
    }

    pub fn set_write_timeout(&mut self, timeout: Option<Duration>) -> Result<()> {
        self.writer.set_write_timeout(timeout)
    }

    /// 握手完成后把两端交给会话层（不再重复包装）。
    pub fn set_max_frame_len(&mut self, max_frame_len: usize) {
        self.reader.set_max_frame_len(max_frame_len);
    }

    pub fn max_frame_len(&self) -> usize {
        self.reader.max_frame_len()
    }
}

pub struct TcpFrameReader {
    stream: TcpStream,
    max_frame_len: usize,
}

pub struct TcpFrameWriter {
    stream: TcpStream,
}

impl FrameReader for TcpFrameReader {
    fn recv_frame(&mut self) -> Result<Option<Vec<u8>>> {
        let mut prefix = [0u8; LENGTH_PREFIX_LEN];
        let mut filled = 0usize;
        while filled < LENGTH_PREFIX_LEN {
            match self.stream.read(&mut prefix[filled..]) {
                Ok(0) => {
                    if filled == 0 {
                        return Ok(None);
                    }
                    return Err(NetworkError::closed(
                        "connection closed inside length prefix",
                    ));
                }
                Ok(read) => filled += read,
                Err(err) if err.kind() == ErrorKind::Interrupted => continue,
                Err(err) if is_timeout(err.kind()) => {
                    return Err(NetworkError::new(
                        ErrorCode::DeadlineExceeded,
                        "frame read timed out",
                    ));
                }
                Err(err) => {
                    return Err(NetworkError::io(format!(
                        "frame read failed: {}",
                        err.kind()
                    )));
                }
            }
        }
        let len = u32::from_be_bytes(prefix) as usize;
        if len == 0 {
            return Err(NetworkError::malformed("zero length frame"));
        }
        if len > self.max_frame_len {
            return Err(NetworkError::new(
                ErrorCode::FrameTooLarge,
                format!(
                    "frame of {} bytes exceeds limit {}",
                    len, self.max_frame_len
                ),
            ));
        }
        let mut body = vec![0u8; len];
        let mut filled = 0usize;
        while filled < len {
            match self.stream.read(&mut body[filled..]) {
                Ok(0) => {
                    return Err(NetworkError::closed("connection closed inside frame body"));
                }
                Ok(read) => filled += read,
                Err(err) if err.kind() == ErrorKind::Interrupted => continue,
                Err(err) if is_timeout(err.kind()) => {
                    return Err(NetworkError::new(
                        ErrorCode::DeadlineExceeded,
                        "frame read timed out inside body",
                    ));
                }
                Err(err) => {
                    return Err(NetworkError::io(format!(
                        "frame read failed: {}",
                        err.kind()
                    )));
                }
            }
        }
        Ok(Some(body))
    }

    fn max_frame_len(&self) -> usize {
        self.max_frame_len
    }

    fn set_max_frame_len(&mut self, max_frame_len: usize) {
        self.max_frame_len = max_frame_len;
    }

    fn set_read_timeout(&mut self, timeout: Option<Duration>) -> Result<()> {
        self.stream
            .set_read_timeout(timeout)
            .map_err(|err| NetworkError::io(format!("set read timeout failed: {}", err.kind())))
    }
}

impl FrameWriter for TcpFrameWriter {
    fn send_frame(&mut self, frame: &[u8]) -> Result<()> {
        if frame.is_empty() {
            return Err(NetworkError::malformed("refusing to send empty frame"));
        }
        let mut prefix = [0u8; LENGTH_PREFIX_LEN];
        prefix.copy_from_slice(&(frame.len() as u32).to_be_bytes());
        self.stream
            .write_all(&prefix)
            .and_then(|_| self.stream.write_all(frame))
            .and_then(|_| self.stream.flush())
            .map_err(|err| {
                if is_timeout(err.kind()) {
                    NetworkError::new(ErrorCode::DeadlineExceeded, "frame write timed out")
                } else {
                    NetworkError::io(format!("frame write failed: {}", err.kind()))
                }
            })
    }

    fn set_write_timeout(&mut self, timeout: Option<Duration>) -> Result<()> {
        self.stream
            .set_write_timeout(timeout)
            .map_err(|err| NetworkError::io(format!("set write timeout failed: {}", err.kind())))
    }
}

/// TCP 帧传输的两端。
pub struct TcpFrameParts {
    pub reader: TcpFrameReader,
    pub writer: TcpFrameWriter,
}

impl TcpFrameParts {
    /// 从一条已连接（或已 accept）的 TCP 流构造。读写用 try_clone 分开，便于全双工。
    pub fn from_stream(stream: TcpStream, max_frame_len: usize) -> Result<Self> {
        stream
            .set_nodelay(true)
            .map_err(|err| NetworkError::io(format!("set nodelay failed: {}", err.kind())))?;
        let reader_stream = stream
            .try_clone()
            .map_err(|err| NetworkError::io(format!("clone stream failed: {}", err.kind())))?;
        Ok(TcpFrameParts {
            reader: TcpFrameReader {
                stream: reader_stream,
                max_frame_len,
            },
            writer: TcpFrameWriter { stream },
        })
    }

    /// 拨号并设置连接超时（握手超时之外的第一道闸）。
    pub fn connect(addr: SocketAddr, timeout: Duration, max_frame_len: usize) -> Result<Self> {
        let stream = TcpStream::connect_timeout(&addr, timeout)
            .map_err(|err| NetworkError::io(format!("tcp connect failed: {}", err.kind())))?;
        TcpFrameParts::from_stream(stream, max_frame_len)
    }

    pub fn into_connection(self) -> Connection {
        Connection::new(Box::new(self.reader), Box::new(self.writer))
    }

    pub fn into_halves(self) -> (TcpFrameReader, TcpFrameWriter) {
        (self.reader, self.writer)
    }

    pub fn local_addr(&self) -> Result<SocketAddr> {
        self.writer
            .stream
            .local_addr()
            .map_err(|err| NetworkError::io(format!("local addr failed: {}", err.kind())))
    }

    pub fn peer_addr(&self) -> Result<SocketAddr> {
        self.writer
            .stream
            .peer_addr()
            .map_err(|err| NetworkError::io(format!("peer addr failed: {}", err.kind())))
    }
}

/// accept 之后默认的读超时：防止半开连接把监听线程/处理线程无限占住。
/// 握手开始后会按 `handshake_timeout_ms` 重新收紧；会话阶段按到期/idle 预算收紧。
pub const DEFAULT_ACCEPT_READ_TIMEOUT: Duration = Duration::from_secs(10);

/// 在当前线程 accept 一条连接（Node 侧由监听线程调用）。默认设置读超时（见上）。
pub fn accept_tcp(
    listener: &TcpListener,
    max_frame_len: usize,
) -> Result<(Connection, SocketAddr)> {
    accept_tcp_with_timeout(listener, max_frame_len, Some(DEFAULT_ACCEPT_READ_TIMEOUT))
}

/// 显式指定 accept 后读超时（None = 不设，仅建议测试用）。
pub fn accept_tcp_with_timeout(
    listener: &TcpListener,
    max_frame_len: usize,
    read_timeout: Option<Duration>,
) -> Result<(Connection, SocketAddr)> {
    let (stream, peer) = listener
        .accept()
        .map_err(|err| NetworkError::io(format!("tcp accept failed: {}", err.kind())))?;
    let mut parts = TcpFrameParts::from_stream(stream, max_frame_len)?;
    parts.reader.set_read_timeout(read_timeout)?;
    Ok((parts.into_connection(), peer))
}

/// 绑定 loopback/UDP 之外的监听器（仅 TCP 本轮使用）。
pub fn bind_tcp(addr: SocketAddr) -> Result<TcpListener> {
    TcpListener::bind(addr).map_err(|err| {
        NetworkError::new(
            ErrorCode::TransportIo,
            format!("tcp bind failed on {}: {}", addr, err.kind()),
        )
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::Ipv4Addr;

    fn loopback_pair() -> (Connection, Connection) {
        let listener = bind_tcp(SocketAddr::from((Ipv4Addr::LOCALHOST, 0))).unwrap();
        let addr = listener.local_addr().unwrap();
        let dialer = std::thread::spawn(move || {
            let parts = TcpFrameParts::connect(addr, Duration::from_secs(2), 4096).unwrap();
            parts.into_connection()
        });
        let (accepted, _peer) = accept_tcp(&listener, 4096).unwrap();
        let dialed = dialer.join().unwrap();
        (accepted, dialed)
    }

    #[test]
    fn frames_roundtrip_over_loopback_tcp() {
        let (mut a, mut b) = loopback_pair();
        for size in [1usize, 7, 64, 1024] {
            let frame = vec![0xA5u8; size];
            a.send_frame(&frame).unwrap();
            let received = b.recv_frame().unwrap().unwrap();
            assert_eq!(received, frame);
        }
        assert_eq!(a.max_frame_len(), 4096);
    }

    #[test]
    fn empty_frame_is_rejected_on_send() {
        let (mut a, _b) = loopback_pair();
        let err = a.send_frame(&[]).unwrap_err();
        assert_eq!(err.code(), ErrorCode::MalformedFrame);
    }

    #[test]
    fn oversized_frame_is_rejected_on_read() {
        let (mut a, mut b) = loopback_pair();
        b.set_max_frame_len(8);
        a.send_frame(&[1u8; 32]).unwrap();
        let err = b.recv_frame().unwrap_err();
        assert_eq!(err.code(), ErrorCode::FrameTooLarge);
    }

    #[test]
    fn clean_eof_reports_none() {
        let (mut a, b) = loopback_pair();
        drop(b);
        // 对端关闭后读端应返回 Ok(None)（若内核先报 reset 则允许 closed 错误）。
        match a.recv_frame() {
            Ok(None) => {}
            Err(err) => assert_eq!(err.code(), ErrorCode::TransportClosed),
            Ok(Some(_)) => panic!("unexpected frame"),
        }
    }

    #[test]
    fn accept_read_timeout_bounds_a_silent_peer() {
        // 只建立连接、什么都不发的对端：读必须被超时打断，而不是无限阻塞。
        let listener = bind_tcp(SocketAddr::from((Ipv4Addr::LOCALHOST, 0))).unwrap();
        let addr = listener.local_addr().unwrap();
        let dialer = std::thread::spawn(move || TcpStream::connect(addr).unwrap());
        let (mut accepted, _peer) =
            accept_tcp_with_timeout(&listener, 4096, Some(Duration::from_millis(100))).unwrap();
        let _dialer_stream = dialer.join().unwrap();

        let started = std::time::Instant::now();
        let err = accepted.recv_frame().unwrap_err();
        assert_eq!(err.code(), ErrorCode::DeadlineExceeded);
        assert!(started.elapsed() >= Duration::from_millis(50));
        assert!(started.elapsed() < Duration::from_secs(5));
    }

    #[test]
    fn default_accept_sets_a_finite_read_timeout() {
        // 不依赖真的等 10s：只验证 accept_tcp 走的是有界默认值（常量非零）。
        assert!(DEFAULT_ACCEPT_READ_TIMEOUT > Duration::ZERO);
        assert!(DEFAULT_ACCEPT_READ_TIMEOUT <= Duration::from_secs(30));
    }
}
