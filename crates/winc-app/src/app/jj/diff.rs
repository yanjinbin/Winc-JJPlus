//! JJ 文件并排差异（工作副本 `@-` ↔ `@`、任意提交 `parent` ↔ `rev` 及跨版本 interdiff）。
//!
//! 直接复用 Winc 现成的 [`DiffView`]（并排/单栏、语法高亮、词级差异高亮）。

use std::path::PathBuf;

use winc_editor::diff_view::{DiffSide, DiffView};
use winc_editor::encoding::decode_unknown;
use winc_editor::format::Cancel;
use winc_editor::jj::JjFileChange;
use winc_editor::{LARGE_FILE, looks_binary};
use winc_i18n::t;

use crate::app::{App, NoticeKind, UserEvent};

/// 后台准备好的 JJ 差异视图。
pub(super) struct JjPreparedDiff {
    root: PathBuf,
    title: String,
    view: Result<DiffView, String>,
}

fn decode_optional(bytes: Option<Vec<u8>>, name: &str) -> Result<Option<String>, String> {
    let Some(bytes) = bytes else {
        return Ok(None);
    };
    if bytes.len() as u64 > LARGE_FILE {
        return Err(t!("git-diff-too-large", name = name));
    }
    if looks_binary(&bytes) {
        return Err(t!("git-diff-binary", name = name));
    }
    let (mut text, _) = decode_unknown(&bytes);
    if text.starts_with('\u{feff}') {
        text.remove(0);
    }
    Ok(Some(text))
}

impl App {
    /// 打开工作副本 `@` 中某个改动文件的并排差异（对比 `@-` 与磁盘/工作副本内容）。
    pub(in crate::app) fn open_jj_working_copy_diff(&mut self, file: &JjFileChange) {
        let Some(root) = self.jj.root.clone() else {
            return;
        };
        let tool = self.jj.tool.clone();
        let shell = self.format.formatter.shell().clone();
        let program = self.config.jj_path.clone();
        let path = file.path.clone();
        let from_path = file.from.clone().unwrap_or_else(|| path.clone());
        let name = winc_editor::display_name(&path).into_owned();
        let title = format!("{name} (jj @)");
        let indent_heuristic = self.editor.diff_indent_heuristic;
        let language = winc_syntax::detect(&name);
        let tx = self.jj.diff_tx.clone();

        self.spawn_blocking_then(UserEvent::JjUpdated, move || {
            let cancel = Cancel::default();
            let view = (|| -> Result<DiffView, String> {
                let jj = tool
                    .resolve(&shell, program.as_deref())
                    .map_err(|e| t!("jj-unusable", error = e.to_string()))?;
                let old_bytes = jj.file_content(&root, "@-", &from_path, &cancel)?;
                let old_text = decode_optional(old_bytes, &name)?;
                let new_bytes = match winc_backend::fs::read(&path) {
                    Ok(bytes) => Some(bytes),
                    Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
                    Err(_) => jj.file_content(&root, "@", &path, &cancel)?,
                };
                let new_text = decode_optional(new_bytes, &name)?;
                let old_side = DiffSide::new(
                    format!("{name} (@-)"),
                    old_text.as_deref().unwrap_or(""),
                    None,
                    language,
                )
                .with_missing(old_text.is_none());
                let new_side = DiffSide::new(
                    format!("{name} (@)"),
                    new_text.as_deref().unwrap_or(""),
                    Some(path.clone()),
                    language,
                )
                .with_missing(new_text.is_none());
                let mut diff = DiffView::new_with(old_side, new_side, indent_heuristic);
                diff.snapshot_path = Some(path);
                Ok(diff)
            })();
            let _ = tx.send(JjPreparedDiff { root, title, view });
        });
    }

    /// 打开任意两个 JJ 版本 `old_rev` 与 `new_rev` 之间某文件的并排差异（支持单提交 diff 与 interdiff）。
    pub(in crate::app) fn open_jj_revision_diff(
        &mut self,
        old_rev: Option<String>,
        new_rev: String,
        file: &JjFileChange,
    ) {
        let Some(root) = self.jj.root.clone() else {
            return;
        };
        let tool = self.jj.tool.clone();
        let shell = self.format.formatter.shell().clone();
        let program = self.config.jj_path.clone();
        let path = file.path.clone();
        let from_path = file.from.clone().unwrap_or_else(|| path.clone());
        let name = winc_editor::display_name(&path).into_owned();
        let short_new = &new_rev[..new_rev.len().min(8)];
        let title = match &old_rev {
            Some(old) => {
                let short_old = &old[..old.len().min(8)];
                format!("{name} ({short_old}..{short_new})")
            }
            None => format!("{name} ({short_new})"),
        };
        let indent_heuristic = self.editor.diff_indent_heuristic;
        let language = winc_syntax::detect(&name);
        let tx = self.jj.diff_tx.clone();

        self.spawn_blocking_then(UserEvent::JjUpdated, move || {
            let cancel = Cancel::default();
            let view = (|| -> Result<DiffView, String> {
                let jj = tool
                    .resolve(&shell, program.as_deref())
                    .map_err(|e| t!("jj-unusable", error = e.to_string()))?;
                let old_bytes = match old_rev.as_deref() {
                    Some(rev) => jj.file_content(&root, rev, &from_path, &cancel)?,
                    None => None,
                };
                let new_bytes = jj.file_content(&root, &new_rev, &path, &cancel)?;
                let old_text = decode_optional(old_bytes, &name)?;
                let new_text = decode_optional(new_bytes, &name)?;
                let old_label = old_rev
                    .as_deref()
                    .map(|r| format!("{name} ({})", &r[..r.len().min(8)]))
                    .unwrap_or_else(|| format!("{name} (root)"));
                let new_label = format!("{name} ({})", &new_rev[..new_rev.len().min(8)]);
                let old_side = DiffSide::new(
                    old_label,
                    old_text.as_deref().unwrap_or(""),
                    None,
                    language,
                )
                .with_missing(old_text.is_none());
                let new_side = DiffSide::new(
                    new_label,
                    new_text.as_deref().unwrap_or(""),
                    None,
                    language,
                )
                .with_missing(new_text.is_none());
                let mut diff = DiffView::new_with(old_side, new_side, indent_heuristic);
                diff.snapshot_path = Some(path);
                Ok(diff)
            })();
            let _ = tx.send(JjPreparedDiff { root, title, view });
        });
    }

    /// 接收后台准备好的 JJ 差异并在编辑区打开。
    pub(super) fn poll_jj_diffs(&mut self, changed: &mut bool) {
        while let Ok(prepared) = self.jj.diff_rx.try_recv() {
            if self.jj.root.as_deref() != Some(prepared.root.as_path()) {
                continue;
            }
            *changed = true;
            match prepared.view {
                Ok(view) => {
                    self.editor.show_diff(&prepared.title, view);
                    self.set_focus(crate::app::Focus::Editor);
                }
                Err(err) => {
                    self.notify(NoticeKind::Error, err);
                }
            }
        }
    }
}
