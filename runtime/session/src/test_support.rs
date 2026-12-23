//! 仅单测使用的临时目录（不引入 tempfile 依赖）。

use std::path::{Path, PathBuf};

use crate::ids::fresh_hex;

pub(crate) struct TempDir {
    path: PathBuf,
}

impl TempDir {
    pub(crate) fn new(tag: &str) -> Self {
        let path = std::env::temp_dir().join(format!(
            "kitx-agent-session-{tag}-{}-{}",
            std::process::id(),
            fresh_hex(8)
        ));
        std::fs::create_dir_all(&path).expect("create test temp dir");
        Self { path }
    }

    pub(crate) fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.path);
    }
}
