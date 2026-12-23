//! 单写者 / 会话锁：可替换 LockBackend trait + 基于 std::fs::File 的跨进程文件锁实现。
//!
//! - 默认 FileLockBackend 使用 std 在 Rust 1.89 稳定的 File::try_lock（Unix flock / Windows LockFileEx）。
//!   锁随文件句柄关闭自动释放，进程崩溃不会留下“死锁文件”（OS 回收）。
//! - LockBackend::try_acquire 一次非阻塞尝试；Reject 模式直接返回 SessionError::Locked；
//!   Queue 模式由本模块轮询直到成功或超时（SessionError::LockTimeout）。
//! - 这些是本地进程间互斥，不是安全边界；跨设备“只有 host 可写”由 Agent Runtime / kitx-fs 的
//!   所有权判定负责（本 crate 只提供会话锁与 host_node_id 元数据）。

use std::fs::{File, OpenOptions, TryLockError};
use std::io;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use crate::error::SessionError;

/// Queue 模式轮询间隔（毫秒）。
pub const LOCK_POLL_INTERVAL_MS: u64 = 10;

/// 并发写者策略。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LockMode {
    /// 拿不到锁立刻失败（SessionError::Locked）。
    Reject,
    /// 轮询等待，直到成功或 timeout_ms 到期（SessionError::LockTimeout）。
    Queue { timeout_ms: u64 },
}

impl Default for LockMode {
    fn default() -> Self {
        LockMode::Reject
    }
}

/// 已持有的锁。Drop 时释放（关闭文件句柄）。
pub trait LockGuard: Send + Sync {
    /// 锁文件路径（诊断用）。
    fn path(&self) -> &Path;
}

/// 可替换的锁后端（测试替身 / 未来 OS 原生锁 / 宿主级 lease）。
pub trait LockBackend: Send + Sync {
    /// 一次非阻塞尝试。Ok(None) 表示锁当前被其他持有者占用。
    fn try_acquire(&self, lock_path: &Path) -> io::Result<Option<Box<dyn LockGuard>>>;
}

/// std 文件锁实现。
#[derive(Debug, Clone, Copy, Default)]
pub struct FileLockBackend;

struct FileLockGuard {
    file: File,
    path: PathBuf,
}

impl LockGuard for FileLockGuard {
    fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for FileLockGuard {
    fn drop(&mut self) {
        // 显式 unlock 只是提早释放；即使失败，文件句柄关闭时 OS 也会释放锁。
        let _ = self.file.unlock();
    }
}

impl LockBackend for FileLockBackend {
    fn try_acquire(&self, lock_path: &Path) -> io::Result<Option<Box<dyn LockGuard>>> {
        // Windows 注意：File::lock 要求句柄可读写（不能只以 append 打开）。
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(lock_path)?;
        match file.try_lock() {
            Ok(()) => {
                let guard: Box<dyn LockGuard> = Box::new(FileLockGuard {
                    file,
                    path: lock_path.to_path_buf(),
                });
                Ok(Some(guard))
            }
            Err(TryLockError::WouldBlock) => Ok(None),
            Err(TryLockError::Error(error)) => Err(error),
        }
    }
}

/// 按 LockMode 获取锁（session / memory 写入共用）。
///
/// 调用方必须保证 lock_path 的父目录已存在。
pub(crate) fn acquire_lock(
    backend: &dyn LockBackend,
    lock_path: &Path,
    mode: LockMode,
    resource: &str,
) -> Result<Box<dyn LockGuard>, SessionError> {
    match backend.try_acquire(lock_path) {
        Ok(Some(guard)) => return Ok(guard),
        Ok(None) => {}
        Err(error) => return Err(SessionError::io("acquire file lock", lock_path, error)),
    }

    match mode {
        LockMode::Reject => Err(SessionError::Locked {
            resource: resource.to_string(),
        }),
        LockMode::Queue { timeout_ms } => {
            let deadline = Instant::now() + Duration::from_millis(timeout_ms);
            loop {
                let now = Instant::now();
                if now >= deadline {
                    return Err(SessionError::LockTimeout {
                        resource: resource.to_string(),
                        timeout_ms,
                    });
                }
                let remaining = deadline.saturating_duration_since(now);
                let sleep = remaining.min(Duration::from_millis(LOCK_POLL_INTERVAL_MS));
                std::thread::sleep(sleep);
                match backend.try_acquire(lock_path) {
                    Ok(Some(guard)) => return Ok(guard),
                    Ok(None) => continue,
                    Err(error) => {
                        return Err(SessionError::io("acquire file lock", lock_path, error))
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn file_lock_is_exclusive_between_two_handles() {
        let dir = crate::test_support::TempDir::new("lock-exclusive");
        let path = dir.path().join("session.lock");
        let backend = FileLockBackend;
        let first = backend
            .try_acquire(&path)
            .expect("first try_acquire io")
            .expect("first acquire succeeds");
        assert_eq!(first.path(), path.as_path());
        let second = backend.try_acquire(&path).expect("second try_acquire io");
        assert!(second.is_none(), "second writer must not get the lock");
        drop(first);
        let third = backend
            .try_acquire(&path)
            .expect("third try_acquire io")
            .expect("lock released after drop");
        drop(third);
    }

    #[test]
    fn reject_mode_reports_locked_without_waitting() {
        let dir = crate::test_support::TempDir::new("lock-reject");
        let path = dir.path().join("session.lock");
        let backend = FileLockBackend;
        let _held = backend
            .try_acquire(&path)
            .expect("held io")
            .expect("held lock");
        let error = match acquire_lock(&backend, &path, LockMode::Reject, "demo") {
            Ok(_) => panic!("second writer should be rejected"),
            Err(error) => error,
        };
        assert!(matches!(&error, SessionError::Locked { .. }));
        assert_eq!(error.code(), "session.locked");
        assert!(error.is_lock_contention());
    }

    #[test]
    fn queue_mode_times_out_when_lock_never_released() {
        let dir = crate::test_support::TempDir::new("lock-timeout");
        let path = dir.path().join("session.lock");
        let backend = FileLockBackend;
        let _held = backend
            .try_acquire(&path)
            .expect("held io")
            .expect("held lock");
        let error = match acquire_lock(&backend, &path, LockMode::Queue { timeout_ms: 30 }, "demo")
        {
            Ok(_) => panic!("should time out"),
            Err(error) => error,
        };
        match error {
            SessionError::LockTimeout { timeout_ms, .. } => assert_eq!(timeout_ms, 30),
            other => panic!("unexpected error: {other:?}"),
        }
    }
}
