//! 原子落盘：写临时文件 -> fsync -> rename 覆盖目标文件。
//!
//! 仅用于覆盖式元数据 / 记忆快照（session.json / memory.json）与隔离副本。
//! transcript.jsonl 是追加日志，不走这里。

#[cfg(unix)]
use std::fs::File;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};

use crate::error::SessionError;

static TMP_COUNTER: AtomicU64 = AtomicU64::new(0);

/// 原子写入 path：同目录临时文件 + fsync + rename 覆盖。
///
/// 失败时尽量清理临时文件，并返回带 op / path 的错误。
pub(crate) fn atomic_write(
    path: &Path,
    bytes: &[u8],
    op: &'static str,
) -> Result<(), SessionError> {
    let parent = path.parent().ok_or_else(|| {
        SessionError::InvalidArgument(format!("path {} has no parent directory", path.display()))
    })?;
    if let Err(error) = fs::create_dir_all(parent) {
        return Err(SessionError::io(op, parent, error));
    }
    let file_name = path
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("file");
    let tmp_path = parent.join(format!(
        ".{file_name}.tmp-{}-{}",
        std::process::id(),
        TMP_COUNTER.fetch_add(1, Ordering::Relaxed)
    ));

    let attempt = (|| -> Result<(), SessionError> {
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&tmp_path)
            .map_err(|error| SessionError::io(op, &tmp_path, error))?;
        file.write_all(bytes)
            .map_err(|error| SessionError::io(op, &tmp_path, error))?;
        file.sync_all()
            .map_err(|error| SessionError::io(op, &tmp_path, error))?;
        drop(file);
        fs::rename(&tmp_path, path).map_err(|error| SessionError::io(op, path, error))?;
        sync_parent_dir(parent);
        Ok(())
    })();

    if attempt.is_err() {
        let _ = fs::remove_file(&tmp_path);
    }
    attempt
}

/// 尽力 sync 父目录（仅 Unix 有意义；其他平台为 no-op）。
/// 失败不向上传播：目录项落盘属于 best-effort 持久性强化，不改变已成功的写。
pub(crate) fn sync_parent_dir(parent: &Path) {
    #[cfg(unix)]
    {
        if let Ok(dir) = File::open(parent) {
            let _ = dir.sync_all();
        }
    }
    #[cfg(not(unix))]
    {
        let _ = parent;
    }
}
