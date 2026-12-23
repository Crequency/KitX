//! M2 KXP v2 最小容器：确定性 POSIX ustar tar（仅普通文件条目）。
//!
//! 拒绝：symlink / hardlink / 目录条目 / PAX / GNU 扩展 / 设备 / FIFO、非 ustar 头、
//! 重复路径、绝对路径、`..`、反斜杠、盘符、Windows 保留名、控制字符、超限。
//! 不做任何解压缩，因此不存在压缩层炸弹；总量上限按 tar 声明的文件大小在读取前检查。

use crate::error::PackageError;

pub const MAX_PATH_BYTES: usize = 240;
const MAX_SEGMENT_BYTES: usize = 100;
const MAX_SEGMENTS: usize = 16;

#[derive(Debug, Clone)]
pub struct ArchiveLimits {
    pub max_archive_bytes: u64,
    pub max_entries: usize,
    pub max_file_bytes: u64,
    pub max_total_bytes: u64,
}

impl Default for ArchiveLimits {
    fn default() -> Self {
        ArchiveLimits {
            max_archive_bytes: 32 * 1024 * 1024,
            max_entries: 2048,
            max_file_bytes: 8 * 1024 * 1024,
            max_total_bytes: 32 * 1024 * 1024,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ArchiveEntry {
    /// 归档内的相对路径（`/` 分隔，已通过 validate_relative_path）。
    pub path: String,
    pub bytes: Vec<u8>,
}

fn limit_error(message: &str) -> PackageError {
    PackageError::invalid("limit_exceeded", message.to_string())
}

fn is_windows_reserved(segment: &str) -> bool {
    let base = match segment.find('.') {
        Some(index) => &segment[..index],
        None => segment,
    };
    let upper = base.trim_end().to_ascii_uppercase();
    match upper.as_str() {
        "CON" | "PRN" | "AUX" | "NUL" => true,
        _ => {
            let bytes = upper.as_bytes();
            bytes.len() == 4
                && (upper.starts_with("COM") || upper.starts_with("LPT"))
                && bytes[3].is_ascii_digit()
        }
    }
}

/// 跨平台安全的相对文件路径（`/` 分隔）。任何不满足都拒绝，不做“清洗后接受”。
pub fn validate_relative_path(path: &str) -> Result<(), PackageError> {
    let unsafe_path = || {
        PackageError::invalid(
            "unsafe_path",
            "archive path is not a safe relative file path",
        )
    };
    if path.is_empty() || path.len() > MAX_PATH_BYTES {
        return Err(unsafe_path());
    }
    if path.starts_with('/') || path.ends_with('/') || path.contains('\\') || path.contains(':') {
        return Err(unsafe_path());
    }
    if path.chars().any(|c| c.is_control()) {
        return Err(unsafe_path());
    }
    let mut count = 0usize;
    for segment in path.split('/') {
        count += 1;
        if count > MAX_SEGMENTS {
            return Err(unsafe_path());
        }
        if segment.is_empty() || segment == "." || segment == ".." {
            return Err(unsafe_path());
        }
        if segment.len() > MAX_SEGMENT_BYTES {
            return Err(unsafe_path());
        }
        if segment.ends_with('.') || segment.ends_with(' ') {
            return Err(unsafe_path());
        }
        if segment
            .chars()
            .any(|c| matches!(c, '<' | '>' | '"' | '|' | '?' | '*' | ':'))
        {
            return Err(unsafe_path());
        }
        if is_windows_reserved(segment) {
            return Err(unsafe_path());
        }
    }
    Ok(())
}

fn parse_octal(field: &[u8]) -> Option<u64> {
    let mut start = 0usize;
    let mut end = field.len();
    while start < end && (field[start] == b' ' || field[start] == 0) {
        start += 1;
    }
    while end > start && (field[end - 1] == b' ' || field[end - 1] == 0) {
        end -= 1;
    }
    if start == end {
        return Some(0);
    }
    let mut value: u64 = 0;
    for &byte in &field[start..end] {
        if !(b'0'..=b'7').contains(&byte) {
            return None;
        }
        value = value.checked_mul(8)?.checked_add((byte - b'0') as u64)?;
    }
    Some(value)
}

fn field_string(field: &[u8]) -> Option<String> {
    let end = match field.iter().position(|b| *b == 0) {
        Some(index) => index,
        None => field.len(),
    };
    std::str::from_utf8(&field[..end])
        .ok()
        .map(|s| s.to_string())
}

/// 读 tar 并逐条校验结构；不写盘。返回值按归档顺序。
pub fn read_tar(bytes: &[u8], limits: &ArchiveLimits) -> Result<Vec<ArchiveEntry>, PackageError> {
    if bytes.len() as u64 > limits.max_archive_bytes {
        return Err(limit_error("archive exceeds the size limit"));
    }
    if bytes.len() < 512 {
        return Err(PackageError::invalid(
            "archive_format",
            "archive is too short to be a ustar container",
        ));
    }
    let mut entries: Vec<ArchiveEntry> = Vec::new();
    let mut offset: usize = 0;
    let mut total: u64 = 0;
    let mut terminated = false;

    while offset < bytes.len() {
        if bytes.len() - offset < 512 {
            return Err(PackageError::invalid(
                "archive_format",
                "archive ends inside a tar header",
            ));
        }
        let header = &bytes[offset..offset + 512];
        if header.iter().all(|b| *b == 0) {
            if bytes[offset..].iter().any(|b| *b != 0) {
                return Err(PackageError::invalid(
                    "archive_format",
                    "non-zero data after the tar end marker",
                ));
            }
            terminated = true;
            break;
        }
        if &header[257..262] != b"ustar" {
            return Err(PackageError::invalid(
                "archive_format",
                "archive entry is not a POSIX ustar header",
            ));
        }
        let typeflag = header[156];
        if typeflag != b'0' && typeflag != 0 {
            return Err(PackageError::invalid(
                "archive_entry_type",
                "archive may contain regular file entries only",
            ));
        }
        let stored_checksum = match parse_octal(&header[148..156]) {
            Some(value) => value,
            None => {
                return Err(PackageError::invalid(
                    "archive_checksum",
                    "tar header checksum is not a valid octal number",
                ));
            }
        };
        let mut checksum: u64 = 0;
        for (index, byte) in header.iter().enumerate() {
            checksum += if (148..156).contains(&index) {
                b' ' as u64
            } else {
                *byte as u64
            };
        }
        if checksum != stored_checksum {
            return Err(PackageError::invalid(
                "archive_checksum",
                "tar header checksum does not match the header bytes",
            ));
        }
        let name = match field_string(&header[0..100]) {
            Some(text) if !text.is_empty() => text,
            _ => {
                return Err(PackageError::invalid(
                    "archive_format",
                    "tar header has no valid name",
                ));
            }
        };
        let prefix = field_string(&header[345..500]).unwrap_or_default();
        let path = if prefix.is_empty() {
            name
        } else {
            format!("{}/{}", prefix, name)
        };
        validate_relative_path(&path)?;

        let size = match parse_octal(&header[124..136]) {
            Some(value) => value,
            None => {
                return Err(PackageError::invalid(
                    "archive_format",
                    "tar header size is not a valid octal number",
                ));
            }
        };
        if size > limits.max_file_bytes {
            return Err(limit_error("archive entry exceeds the per-file size limit"));
        }
        total = match total.checked_add(size) {
            Some(value) => value,
            None => return Err(limit_error("archive total size overflow")),
        };
        if total > limits.max_total_bytes {
            return Err(limit_error("archive exceeds the total size limit"));
        }
        if entries.len() >= limits.max_entries {
            return Err(limit_error("archive exceeds the entry count limit"));
        }
        if entries.iter().any(|entry| entry.path == path) {
            return Err(PackageError::invalid(
                "archive_duplicate_path",
                "archive contains a duplicate path",
            ));
        }

        let data_start = offset + 512;
        let size_usize = usize::try_from(size)
            .map_err(|_| limit_error("archive entry size is not addressable on this platform"))?;
        let data_end = data_start
            .checked_add(size_usize)
            .ok_or_else(|| limit_error("archive entry size overflow"))?;
        if data_end > bytes.len() {
            return Err(PackageError::invalid(
                "archive_truncated",
                "archive entry data is truncated",
            ));
        }
        let padded = (size_usize + 511) / 512 * 512;
        let next = data_start
            .checked_add(padded)
            .ok_or_else(|| limit_error("archive entry padding overflow"))?;
        if next > bytes.len() {
            return Err(PackageError::invalid(
                "archive_truncated",
                "archive entry padding is truncated",
            ));
        }
        entries.push(ArchiveEntry {
            path,
            bytes: bytes[data_start..data_end].to_vec(),
        });
        offset = next;
    }

    if !terminated {
        return Err(PackageError::invalid(
            "archive_format",
            "archive is missing the tar end marker",
        ));
    }
    if entries.is_empty() {
        return Err(PackageError::invalid(
            "archive_format",
            "archive contains no entries",
        ));
    }
    Ok(entries)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn accepts_plain_relative_paths() {
        assert!(validate_relative_path("manifest.json").is_ok());
        assert!(validate_relative_path(
            "providers/kitx.example.hello-kitx/0.2.0-m2/provider-manifest.json"
        )
        .is_ok());
        assert!(validate_relative_path("assets/icons/icon-16.png").is_ok());
    }

    #[test]
    fn rejects_traversal_and_windows_aliases() {
        for path in [
            "../manifest.json",
            "a/../../b",
            "/abs/path",
            "a//b",
            "a/./b",
            "a\\b",
            "C:evil",
            "con.txt",
            "dir/COM1",
            "trailing.",
            "trailing ",
            "bad:stream",
            "nul\u{0000}byte",
            "",
        ] {
            assert!(
                validate_relative_path(path).is_err(),
                "path unexpectedly accepted: {:?}",
                path
            );
        }
    }

    #[test]
    fn short_archive_is_invalid() {
        let limits = ArchiveLimits::default();
        assert!(read_tar(b"not a tar", &limits).is_err());
    }
}
