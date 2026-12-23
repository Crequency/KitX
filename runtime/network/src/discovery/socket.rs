//! 发现通道：UDP 组播/广播或单播。只做字节收发，不做可信判断。
//!
//! 本实现使用 std::net::UdpSocket：绑定一个端口，可选加入 IPv4 组播组。
//! 读端在超时/无数据时返回 Ok(None)，便于 Node 的轮询循环。

use std::io::ErrorKind;
use std::net::{Ipv4Addr, SocketAddr, UdpSocket};
use std::time::Duration;

use crate::error::{ErrorCode, NetworkError, Result};

use super::announce::ANNOUNCE_MAX_BYTES;

/// 发现数据报收发接缝（测试可替换为内存实现）。
pub trait DiscoverySocket: Send {
    fn send_to(&mut self, datagram: &[u8], dest: SocketAddr) -> Result<()>;
    fn recv_from(&mut self, buffer: &mut [u8]) -> Result<Option<(usize, SocketAddr)>>;
}

pub struct UdpDiscoverySocket {
    socket: UdpSocket,
}

impl UdpDiscoverySocket {
    /// 绑定监听地址；给出组播组时加入（interface 为 0.0.0.0 表示由系统选择）。
    pub fn bind(listen: SocketAddr, multicast_group: Option<Ipv4Addr>) -> Result<Self> {
        let socket = UdpSocket::bind(listen).map_err(|err| {
            NetworkError::new(
                ErrorCode::TransportIo,
                format!("udp bind failed on {}: {}", listen, err.kind()),
            )
        })?;
        if let Some(group) = multicast_group {
            socket
                .join_multicast_v4(&group, &Ipv4Addr::UNSPECIFIED)
                .map_err(|err| {
                    NetworkError::new(
                        ErrorCode::TransportIo,
                        format!("join multicast {} failed: {}", group, err.kind()),
                    )
                })?;
            let _ = socket.set_multicast_loop_v4(true);
        }
        Ok(UdpDiscoverySocket { socket })
    }

    pub fn local_addr(&self) -> Result<SocketAddr> {
        self.socket
            .local_addr()
            .map_err(|err| NetworkError::io(format!("udp local addr failed: {}", err.kind())))
    }

    pub fn set_read_timeout(&self, timeout: Option<Duration>) -> Result<()> {
        self.socket
            .set_read_timeout(timeout)
            .map_err(|err| NetworkError::io(format!("udp read timeout failed: {}", err.kind())))
    }

    pub fn set_multicast_ttl(&self, ttl: u32) -> Result<()> {
        self.socket
            .set_multicast_ttl_v4(ttl)
            .map_err(|err| NetworkError::io(format!("udp multicast ttl failed: {}", err.kind())))
    }

    pub fn set_broadcast(&self, enabled: bool) -> Result<()> {
        self.socket
            .set_broadcast(enabled)
            .map_err(|err| NetworkError::io(format!("udp broadcast flag failed: {}", err.kind())))
    }
}

impl DiscoverySocket for UdpDiscoverySocket {
    fn send_to(&mut self, datagram: &[u8], dest: SocketAddr) -> Result<()> {
        if datagram.is_empty() || datagram.len() > ANNOUNCE_MAX_BYTES {
            return Err(NetworkError::new(
                ErrorCode::AnnounceMalformed,
                "discovery datagram size out of range",
            ));
        }
        self.socket
            .send_to(datagram, dest)
            .map(|_| ())
            .map_err(|err| NetworkError::io(format!("udp send failed: {}", err.kind())))
    }

    fn recv_from(&mut self, buffer: &mut [u8]) -> Result<Option<(usize, SocketAddr)>> {
        match self.socket.recv_from(buffer) {
            Ok((len, source)) => Ok(Some((len, source))),
            Err(err)
                if err.kind() == ErrorKind::WouldBlock || err.kind() == ErrorKind::TimedOut =>
            {
                Ok(None)
            }
            Err(err) => Err(NetworkError::io(format!("udp recv failed: {}", err.kind()))),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn udp_socket_roundtrips_a_datagram() {
        let mut receiver =
            UdpDiscoverySocket::bind(SocketAddr::from((Ipv4Addr::LOCALHOST, 0)), None).unwrap();
        receiver
            .set_read_timeout(Some(Duration::from_millis(200)))
            .unwrap();
        let receiver_addr = receiver.local_addr().unwrap();

        let mut sender =
            UdpDiscoverySocket::bind(SocketAddr::from((Ipv4Addr::LOCALHOST, 0)), None).unwrap();
        sender.send_to(b"announce", receiver_addr).unwrap();

        let mut buffer = [0u8; ANNOUNCE_MAX_BYTES];
        let (len, source) = receiver.recv_from(&mut buffer).unwrap().unwrap();
        assert_eq!(&buffer[..len], b"announce");
        assert_eq!(source.ip(), Ipv4Addr::LOCALHOST);
    }

    #[test]
    fn empty_datagram_is_rejected() {
        let mut socket =
            UdpDiscoverySocket::bind(SocketAddr::from((Ipv4Addr::LOCALHOST, 0)), None).unwrap();
        assert!(socket
            .send_to(&[], SocketAddr::from((Ipv4Addr::LOCALHOST, 9)))
            .is_err());
    }
}
