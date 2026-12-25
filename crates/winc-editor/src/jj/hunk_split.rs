//! Hunk 级拆分（非交互 `jj split -i`）：基于 `winc_core::diff` 将单个文件的差异切分为独立块，
//! 仅将用户勾选的块合入中间版本，再经受控的 `ui.diff-editor` 完成无界面拆分。

use std::collections::HashSet;
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use winc_core::diff::line_hunks_with;

use super::{Jj, OPERATION_TIMEOUT, describe_run_error, failure, fileset_exact, relative_slash_path};
use crate::tools::shell::process::{self, Cancel};

/// 差异块中的一行预览。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum JjHunkLine {
    /// 保留的上下文行。
    Context(String),
    /// 删除的旧行。
    Removed(String),
    /// 新增的新行。
    Added(String),
}

/// 单个文件的可勾选差异块。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct JjSplitHunk {
    /// 该块在文件全部差异块中的序号（从 0 起）。
    pub index: usize,
    /// 在旧文本中的行号范围（0-based）。
    pub old_range: Range<usize>,
    /// 在新文本中的行号范围（0-based）。
    pub new_range: Range<usize>,
    /// 类似 `@@ -1,3 +1,4 @@` 的块标题。
    pub header: String,
    /// 块内的行预览（用于界面展示）。
    pub lines: Vec<JjHunkLine>,
}

/// 按换行符切分行并保留每行自带的换行符（`\n` 或 `\r\n`）。
fn split_lines_keep_ending(text: &str) -> Vec<&str> {
    if text.is_empty() {
        return Vec::new();
    }
    text.split_inclusive('\n').collect()
}

/// 计算 `old_text` 到 `new_text` 的全部差异块。
pub fn compute_file_hunks(old_text: &str, new_text: &str) -> Vec<JjSplitHunk> {
    let old_lines = split_lines_keep_ending(old_text);
    let new_lines = split_lines_keep_ending(new_text);
    let raw = line_hunks_with(old_text, new_text, true);

    raw.into_iter()
        .enumerate()
        .map(|(index, hunk)| {
            let old_start = hunk.old.start + 1;
            let old_len = hunk.old.len();
            let new_start = hunk.new.start + 1;
            let new_len = hunk.new.len();
            let header = format!("@@ -{old_start},{old_len} +{new_start},{new_len} @@");

            let mut lines = Vec::new();
            if hunk.old.start > 0
                && let Some(ctx) = old_lines.get(hunk.old.start - 1)
            {
                lines.push(JjHunkLine::Context(
                    ctx.trim_end_matches(['\r', '\n']).to_owned(),
                ));
            }
            for &line in &old_lines[hunk.old.start..hunk.old.end.min(old_lines.len())] {
                lines.push(JjHunkLine::Removed(
                    line.trim_end_matches(['\r', '\n']).to_owned(),
                ));
            }
            for &line in &new_lines[hunk.new.start..hunk.new.end.min(new_lines.len())] {
                lines.push(JjHunkLine::Added(
                    line.trim_end_matches(['\r', '\n']).to_owned(),
                ));
            }
            if let Some(ctx) = old_lines.get(hunk.old.end) {
                lines.push(JjHunkLine::Context(
                    ctx.trim_end_matches(['\r', '\n']).to_owned(),
                ));
            }
            JjSplitHunk {
                index,
                old_range: hunk.old,
                new_range: hunk.new,
                header,
                lines,
            }
        })
        .collect()
}

/// 将 `old_text` 中对应 `selected_indices` 的差异块替换为 `new_text` 中的内容，其余行保持 `old_text`。
pub fn apply_selected_hunks(
    old_text: &str,
    new_text: &str,
    selected_indices: &[usize],
) -> String {
    let old_lines = split_lines_keep_ending(old_text);
    let new_lines = split_lines_keep_ending(new_text);
    let raw = line_hunks_with(old_text, new_text, true);
    let selected: HashSet<usize> = selected_indices.iter().copied().collect();

    let mut out = String::with_capacity(old_text.len().max(new_text.len()));
    let mut cursor = 0usize;
    for (idx, hunk) in raw.into_iter().enumerate() {
        if !selected.contains(&idx) {
            continue;
        }
        let start = hunk.old.start.min(old_lines.len());
        let end = hunk.old.end.min(old_lines.len());
        if cursor < start {
            for &line in &old_lines[cursor..start] {
                out.push_str(line);
            }
        }
        let new_start = hunk.new.start.min(new_lines.len());
        let new_end = hunk.new.end.min(new_lines.len());
        for &line in &new_lines[new_start..new_end] {
            out.push_str(line);
        }
        cursor = end;
    }
    if cursor < old_lines.len() {
        for &line in &old_lines[cursor..] {
            out.push_str(line);
        }
    }
    out
}

/// 临时文件 RAII 清理守卫。
struct TempFile(PathBuf);

impl Drop for TempFile {
    fn drop(&mut self) {
        let _ = winc_backend::fs::remove_file(&self.0);
    }
}

static TEMP_SEQ: AtomicU64 = AtomicU64::new(1);

impl Jj {
    /// 将版本 `rev` 中单个文件 `path` 按给定中间内容 `selected_text` 执行非交互块级拆分
    /// （`jj split -i` 配合受控 `ui.diff-editor`）。
    ///
    /// # Errors
    ///
    /// 仓库位于远端主机、无法写入临时文件、路径不在仓库内或 `jj split` 失败时返回错误原因。
    pub fn split_file_hunks(
        &self,
        root: &Path,
        rev: &str,
        path: &Path,
        selected_text: &str,
        message: &str,
        parallel: bool,
    ) -> Result<String, String> {
        if winc_backend::is_remote(root) {
            return Err(winc_i18n::t!("jj-hunk-split-local-only").to_owned());
        }
        if !self.reaches(root) {
            return Err(super::JjUnavailable::NotInstalled.to_string());
        }
        let rel = relative_slash_path(root, path)?;
        let fileset = fileset_exact(root, path)?;

        let seq = TEMP_SEQ.fetch_add(1, Ordering::Relaxed);
        let temp_path = std::env::temp_dir().join(format!(
            "winc-jj-split-{}-{seq}.tmp",
            std::process::id()
        ));
        winc_backend::fs::write(&temp_path, selected_text.as_bytes())
            .map_err(|e| e.to_string())?;
        let _guard = TempFile(temp_path.clone());

        let mut command = self.command(root);
        let editor_cfg = if cfg!(windows) {
            r#"ui.diff-editor=["cmd","/C","copy /Y \"%WINC_JJ_MID%\" \"%~2\\%WINC_JJ_REL%\" >NUL","$left","$right"]"#
        } else {
            r#"ui.diff-editor=["sh","-c","mkdir -p \"$(dirname \"$2/$WINC_JJ_REL\")\" && cp \"$WINC_JJ_MID\" \"$2/$WINC_JJ_REL\"","_","$left","$right"]"#
        };
        command
            .env("WINC_JJ_MID", &temp_path)
            .env("WINC_JJ_REL", &rel)
            .args(["split", "-i", "-r", rev, "-m", message, "--config", editor_cfg]);
        if parallel {
            command.arg("--parallel");
        }
        command.arg(fileset);
        command.stderr(std::process::Stdio::piped());

        match process::run(
            &mut command,
            Vec::new(),
            OPERATION_TIMEOUT,
            &Cancel::default(),
        ) {
            Ok(output) if output.status.success() => {
                let text = String::from_utf8_lossy(&output.stderr);
                let msg = text.trim();
                if msg.is_empty() {
                    Ok(String::from_utf8_lossy(&output.stdout).trim().to_owned())
                } else {
                    Ok(msg.to_owned())
                }
            }
            Ok(output) => Err(failure(&output.stderr)),
            Err(e) => Err(describe_run_error(&e)),
        }
    }
}
