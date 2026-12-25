//! 查找 Jujutsu (`jj`) 仓库：沿祖先目录检查 `.jj`，不运行 `jj` 进程。

use std::path::{Path, PathBuf};

/// 判断 `candidates` 中的各目录是否为 JJ 仓库根目录（包含 `.jj` 目录）。
///
/// 远端目录一次往返批量检查。
pub fn are_repositories<P: AsRef<Path>>(candidates: &[P]) -> Vec<bool> {
    let markers: Vec<PathBuf> = candidates
        .iter()
        .map(|dir| dir.as_ref().join(".jj"))
        .collect();
    winc_backend::fs::metadata_many(&markers)
        .into_iter()
        .map(|meta| meta.is_ok_and(|m| m.is_dir()))
        .collect()
}

/// 判断 `dir` 是否为 JJ 仓库根目录。
pub fn is_repository(dir: &Path) -> bool {
    are_repositories(&[dir]) == [true]
}

/// 从 `dir` 向上查找最近的 JJ 仓库根目录。
///
/// 只查文件系统，不运行 `jj`。
pub fn find_root(dir: &Path) -> Option<PathBuf> {
    let remote = winc_backend::is_remote(dir);
    let ancestors: Vec<&Path> = dir
        .ancestors()
        .take_while(|d| !remote || winc_backend::is_remote(d))
        .collect();
    let found = are_repositories(&ancestors);
    ancestors
        .into_iter()
        .zip(found)
        .find(|(_, is_repo)| *is_repo)
        .map(|(dir, _)| dir.to_path_buf())
}
