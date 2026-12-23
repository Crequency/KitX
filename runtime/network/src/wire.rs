//! 二进制编解码原语：大端定长整数、长度前缀字节串（u32 长度）。
//!
//! 手写而非 serde：wire 格式是本 crate 的协议契约（见 SESSION-PROTOCOL.md），
//! 字段顺序与长度必须一眼可审计；解析必须拒绝尾随字节。

use crate::error::{ErrorCode, NetworkError, Result};

pub const MAX_CERTIFICATE_LEN: usize = 8 * 1024;
pub const MAX_SIGNATURE_LEN: usize = 128;
pub const MAX_SUITE_COUNT: usize = 8;

#[derive(Clone, Debug, Default)]
pub struct Writer {
    buf: Vec<u8>,
}

impl Writer {
    pub fn new() -> Self {
        Writer::default()
    }

    pub fn with_capacity(capacity: usize) -> Self {
        Writer {
            buf: Vec::with_capacity(capacity),
        }
    }

    pub fn u8(&mut self, value: u8) -> &mut Self {
        self.buf.push(value);
        self
    }

    pub fn u16(&mut self, value: u16) -> &mut Self {
        self.buf.extend_from_slice(&value.to_be_bytes());
        self
    }

    pub fn u32(&mut self, value: u32) -> &mut Self {
        self.buf.extend_from_slice(&value.to_be_bytes());
        self
    }

    pub fn u64(&mut self, value: u64) -> &mut Self {
        self.buf.extend_from_slice(&value.to_be_bytes());
        self
    }

    pub fn i64(&mut self, value: i64) -> &mut Self {
        self.buf.extend_from_slice(&value.to_be_bytes());
        self
    }

    pub fn fixed(&mut self, value: &[u8]) -> &mut Self {
        self.buf.extend_from_slice(value);
        self
    }

    /// u32 长度前缀 + 字节串。
    pub fn sized(&mut self, value: &[u8]) -> &mut Self {
        self.buf
            .extend_from_slice(&(value.len() as u32).to_be_bytes());
        self.buf.extend_from_slice(value);
        self
    }

    pub fn as_slice(&self) -> &[u8] {
        &self.buf
    }

    pub fn len(&self) -> usize {
        self.buf.len()
    }

    pub fn is_empty(&self) -> bool {
        self.buf.is_empty()
    }

    pub fn finish(self) -> Vec<u8> {
        self.buf
    }

    pub fn into_vec(self) -> Vec<u8> {
        self.buf
    }
}

#[derive(Clone, Debug)]
pub struct Reader<'a> {
    buf: &'a [u8],
    pos: usize,
}

impl<'a> Reader<'a> {
    pub fn new(buf: &'a [u8]) -> Self {
        Reader { buf, pos: 0 }
    }

    pub fn remaining(&self) -> usize {
        self.buf.len().saturating_sub(self.pos)
    }

    /// 当前解析位置（用于确认某段字节在原始帧中的范围，例如 transcript 前缀）。
    pub fn position(&self) -> usize {
        self.pos
    }

    pub fn is_empty(&self) -> bool {
        self.remaining() == 0
    }

    fn take(&mut self, len: usize) -> Result<&'a [u8]> {
        let end = self.pos.saturating_add(len);
        if end > self.buf.len() {
            return Err(NetworkError::malformed("truncated wire field"));
        }
        let slice = &self.buf[self.pos..end];
        self.pos = end;
        Ok(slice)
    }

    pub fn u8(&mut self) -> Result<u8> {
        Ok(self.take(1)?[0])
    }

    pub fn u16(&mut self) -> Result<u16> {
        let bytes = self.take(2)?;
        Ok(u16::from_be_bytes([bytes[0], bytes[1]]))
    }

    pub fn u32(&mut self) -> Result<u32> {
        let bytes = self.take(4)?;
        Ok(u32::from_be_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]))
    }

    pub fn u64(&mut self) -> Result<u64> {
        let bytes = self.take(8)?;
        let mut out = [0u8; 8];
        out.copy_from_slice(bytes);
        Ok(u64::from_be_bytes(out))
    }

    pub fn i64(&mut self) -> Result<i64> {
        Ok(self.u64()? as i64)
    }

    pub fn fixed(&mut self, len: usize) -> Result<&'a [u8]> {
        self.take(len)
    }

    pub fn fixed_array<const N: usize>(&mut self) -> Result<[u8; N]> {
        let bytes = self.take(N)?;
        let mut out = [0u8; N];
        out.copy_from_slice(bytes);
        Ok(out)
    }

    /// u32 长度前缀字节串；调用方可给上限做拒绝服务保护。
    pub fn sized(&mut self, max_len: usize) -> Result<&'a [u8]> {
        let len = self.u32()? as usize;
        if len > max_len {
            return Err(NetworkError::new(
                ErrorCode::MalformedFrame,
                format!("wire field exceeds limit: {} > {}", len, max_len),
            ));
        }
        self.take(len)
    }

    /// 解析结束必须无尾随字节（协议封闭性）。
    pub fn finish(&self) -> Result<()> {
        if self.remaining() != 0 {
            return Err(NetworkError::malformed(format!(
                "trailing bytes after wire message: {}",
                self.remaining()
            )));
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roundtrip_primitives() {
        let mut writer = Writer::new();
        writer
            .u8(1)
            .u16(0x0203)
            .u32(0x0405_0607)
            .u64(0x0809_0a0b_0c0d_0e0f)
            .fixed(b"xyz")
            .sized(b"hello");
        let bytes = writer.finish();

        let mut reader = Reader::new(&bytes);
        assert_eq!(reader.u8().unwrap(), 1);
        assert_eq!(reader.u16().unwrap(), 0x0203);
        assert_eq!(reader.u32().unwrap(), 0x0405_0607);
        assert_eq!(reader.u64().unwrap(), 0x0809_0a0b_0c0d_0e0f);
        assert_eq!(reader.fixed(3).unwrap(), b"xyz");
        assert_eq!(reader.sized(16).unwrap(), b"hello");
        assert!(reader.finish().is_ok());
    }

    #[test]
    fn rejects_truncation_and_trailing_bytes() {
        let mut reader = Reader::new(&[0, 1]);
        assert!(reader.u32().is_err());

        // "abcd" 的前 4 字节被当成 u32 长度 0x61626364，远超上限 -> 必须拒绝。
        let mut reader = Reader::new(b"abcd");
        assert!(reader.sized(8).is_err());
    }

    #[test]
    fn sized_rejects_oversized_field() {
        let mut writer = Writer::new();
        writer.sized(b"0123456789");
        let bytes = writer.finish();
        let mut reader = Reader::new(&bytes);
        assert!(reader.sized(4).is_err());
    }

    #[test]
    fn finish_rejects_trailing_bytes() {
        let mut reader = Reader::new(&[0x00, 0x00, 0x00, 0x00, 0xff]);
        let _ = reader.sized(4).unwrap();
        assert!(reader.finish().is_err());
    }
}
