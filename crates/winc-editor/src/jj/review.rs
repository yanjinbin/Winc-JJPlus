//! `JayJay` 风格的本地代码评审状态与行锚定评审笔记。
//!
//! 数据保存在 `<repo>/.jj/winc-review.json` 中（位于 `.jj` 内，绝不会污染工作区或 Git 状态）。
//! 以 JJ 稳定的 `change_id` 为键保存各文件的审阅标记（附带审阅时的 `commit_id`，变基或修改后可
//! 自动识别是否过期）及行锚定批注，跨 `rebase` / `describe` / `squash` 后持续保留。

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use winc_config::Json;

/// 仓库内评审状态文件名（位于 `.jj/` 目录下）。
const REVIEW_FILE: &str = "winc-review.json";

/// 单个文件在某 `change_id` 下的审阅状态。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct JjFileReview {
    /// 是否已标记为审阅完成。
    pub reviewed: bool,
    /// 标记审阅完成时该变更的 `commit_id`；后续提交演化后可据此提示已变更。
    pub commit_id: String,
}

/// 锚定在特定文件与行号上的本地评审笔记。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct JjReviewNote {
    /// 仓库内唯一编号。
    pub id: u64,
    /// 相对仓库根目录的路径（以 `/` 分隔）。
    pub rel_path: String,
    /// 1-based 行号（0 表示文件级整体批注）。
    pub line: usize,
    /// 批注正文。
    pub body: String,
    /// 是否已标记为已解决。
    pub resolved: bool,
}

/// 单个 `change_id` 对应的评审数据。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct JjChangeReview {
    /// 相对路径 -> 审阅状态。
    pub files: BTreeMap<String, JjFileReview>,
    /// 挂在该变更下的评审笔记列表。
    pub notes: Vec<JjReviewNote>,
}

/// 整个仓库的 JJ 本地评审数据存储。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct JjReviewStore {
    next_id: u64,
    changes: BTreeMap<String, JjChangeReview>,
}

impl JjReviewStore {
    /// 返回评审状态文件路径 `<root>/.jj/winc-review.json`。
    pub fn store_path(root: &Path) -> PathBuf {
        root.join(".jj").join(REVIEW_FILE)
    }

    /// 从 `<root>/.jj/winc-review.json` 读取评审数据；文件不存在或损坏时返回空存储。
    pub fn load(root: &Path) -> Self {
        let path = Self::store_path(root);
        let Ok(text) = winc_backend::fs::read_to_string(&path) else {
            return Self::default();
        };
        Self::from_json_str(&text).unwrap_or_default()
    }

    /// 将当前评审数据写回 `<root>/.jj/winc-review.json`。
    ///
    /// # Errors
    ///
    /// 写入文件系统失败时返回错误原因。
    pub fn save(&self, root: &Path) -> Result<(), String> {
        let path = Self::store_path(root);
        let text = self.to_json().write(0);
        winc_backend::fs::write(&path, text.as_bytes()).map_err(|e| e.to_string())
    }

    /// 切换 `change_id` 下文件 `rel_path` 的审阅标记，返回切换后的状态。
    pub fn toggle_reviewed(
        &mut self,
        change_id: &str,
        rel_path: &str,
        commit_id: &str,
    ) -> bool {
        let entry = self
            .changes
            .entry(change_id.to_owned())
            .or_default()
            .files
            .entry(rel_path.to_owned())
            .or_insert_with(|| JjFileReview {
                reviewed: false,
                commit_id: String::new(),
            });
        if entry.reviewed && entry.commit_id == commit_id {
            entry.reviewed = false;
        } else {
            entry.reviewed = true;
            entry.commit_id = commit_id.to_owned();
        }
        entry.reviewed
    }

    /// 查询 `change_id` 下文件 `rel_path` 的审阅状态。
    pub fn file_review(&self, change_id: &str, rel_path: &str) -> Option<&JjFileReview> {
        self.changes.get(change_id)?.files.get(rel_path)
    }

    /// 统计 `paths` 中已标记为审阅完成的文件数量。
    pub fn reviewed_count<'a>(
        &self,
        change_id: &str,
        paths: impl IntoIterator<Item = &'a str>,
    ) -> usize {
        let Some(change) = self.changes.get(change_id) else {
            return 0;
        };
        paths
            .into_iter()
            .filter(|rel| change.files.get(*rel).is_some_and(|r| r.reviewed))
            .count()
    }

    /// 在 `change_id` 下新增一条行锚定评审笔记，返回分配的笔记 ID。
    pub fn add_note(
        &mut self,
        change_id: &str,
        rel_path: &str,
        line: usize,
        body: &str,
    ) -> u64 {
        self.next_id += 1;
        let id = self.next_id;
        let notes = &mut self
            .changes
            .entry(change_id.to_owned())
            .or_default()
            .notes;
        notes.push(JjReviewNote {
            id,
            rel_path: rel_path.to_owned(),
            line,
            body: body.trim().to_owned(),
            resolved: false,
        });
        id
    }

    /// 切换指定笔记的已解决状态。
    pub fn toggle_note_resolved(&mut self, change_id: &str, id: u64) -> bool {
        let Some(notes) = self.changes.get_mut(change_id).map(|c| &mut c.notes) else {
            return false;
        };
        if let Some(note) = notes.iter_mut().find(|n| n.id == id) {
            note.resolved = !note.resolved;
            return true;
        }
        false
    }

    /// 删除指定笔记。
    pub fn delete_note(&mut self, change_id: &str, id: u64) -> bool {
        let Some(notes) = self.changes.get_mut(change_id).map(|c| &mut c.notes) else {
            return false;
        };
        let before = notes.len();
        notes.retain(|n| n.id != id);
        notes.len() != before
    }

    /// 返回 `change_id` 下的全部评审笔记。
    pub fn notes_for(&self, change_id: &str) -> &[JjReviewNote] {
        self.changes
            .get(change_id)
            .map_or(&[], |c| c.notes.as_slice())
    }

    /// 序列化为 [`Json`]。
    pub fn to_json(&self) -> Json {
        let changes_map: BTreeMap<String, Json> = self
            .changes
            .iter()
            .map(|(cid, cr)| {
                let files_map: BTreeMap<String, Json> = cr
                    .files
                    .iter()
                    .map(|(path, review)| {
                        (
                            path.clone(),
                            Json::object([
                                ("reviewed", Json::Bool(review.reviewed)),
                                ("commitId", Json::String(review.commit_id.clone())),
                            ]),
                        )
                    })
                    .collect();
                let notes_arr: Vec<Json> = cr
                    .notes
                    .iter()
                    .map(|n| {
                        Json::object([
                            ("id", Json::Number(n.id as f64)),
                            ("path", Json::String(n.rel_path.clone())),
                            ("line", Json::Number(n.line as f64)),
                            ("body", Json::String(n.body.clone())),
                            ("resolved", Json::Bool(n.resolved)),
                        ])
                    })
                    .collect();
                (
                    cid.clone(),
                    Json::object([
                        ("files", Json::Object(files_map)),
                        ("notes", Json::Array(notes_arr)),
                    ]),
                )
            })
            .collect();
        Json::object([
            ("version", Json::Number(1.0)),
            ("nextId", Json::Number(self.next_id as f64)),
            ("changes", Json::Object(changes_map)),
        ])
    }

    /// 从 JSON 文本反序列化。
    pub fn from_json_str(text: &str) -> Option<Self> {
        let root = Json::parse(text)?;
        let mut store = Self {
            next_id: root
                .get("nextId")
                .and_then(Json::as_number)
                .map_or(0, |n| n.max(0.0) as u64),
            changes: BTreeMap::new(),
        };
        let mut max_id = store.next_id;
        if let Some(changes_obj) = root.get("changes").and_then(Json::as_object) {
            for (cid, entry) in changes_obj {
                let mut cr = JjChangeReview::default();
                if let Some(files_obj) = entry.get("files").and_then(Json::as_object) {
                    for (path, f) in files_obj {
                        let reviewed = f.get("reviewed").and_then(Json::as_bool).unwrap_or(false);
                        let commit_id = f
                            .get("commitId")
                            .and_then(Json::as_str)
                            .unwrap_or("")
                            .to_owned();
                        cr.files.insert(
                            path.clone(),
                            JjFileReview {
                                reviewed,
                                commit_id,
                            },
                        );
                    }
                }
                if let Some(notes_arr) = entry.get("notes").and_then(Json::as_array) {
                    for item in notes_arr {
                        let id = item
                            .get("id")
                            .and_then(Json::as_number)
                            .map_or(0, |n| n.max(0.0) as u64);
                        let rel_path = item
                            .get("path")
                            .and_then(Json::as_str)
                            .unwrap_or("")
                            .to_owned();
                        let line = item
                            .get("line")
                            .and_then(Json::as_number)
                            .map_or(0, |n| n.max(0.0) as usize);
                        let body = item
                            .get("body")
                            .and_then(Json::as_str)
                            .unwrap_or("")
                            .to_owned();
                        let resolved = item
                            .get("resolved")
                            .and_then(Json::as_bool)
                            .unwrap_or(false);
                        if !body.is_empty() {
                            max_id = max_id.max(id);
                            cr.notes.push(JjReviewNote {
                                id,
                                rel_path,
                                line,
                                body,
                                resolved,
                            });
                        }
                    }
                }
                store.changes.insert(cid.clone(), cr);
            }
        }
        store.next_id = max_id;
        Some(store)
    }
}
