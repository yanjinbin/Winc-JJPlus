//! 解析 `jj` 模板输出与差异摘要。

use std::collections::HashSet;
use std::path::{Path, PathBuf};

use super::{
    JjBookmark, JjChange, JjEvologEntry, JjFileChange, JjFileStatus, JjOpEntry, JjRevisionDetails,
};

/// 字段分隔符（ASCII Unit Separator）。
pub(super) const FIELD_SEP: char = '\x1f';
/// 记录分隔符（ASCII Record Separator）。
pub(super) const RECORD_SEP: char = '\x1e';
/// 分段分隔符（ASCII File Separator）。
pub(super) const SECTION_SEP: char = '\x1c';

/// 解析 `jj log` 模板输出的一批提交记录。
pub(super) fn parse_changes(text: &str) -> Vec<JjChange> {
    text.split(RECORD_SEP)
        .filter_map(|record| {
            let trimmed = record.trim_matches(['\r', '\n']);
            if trimmed.is_empty() {
                return None;
            }
            parse_change_fields(trimmed)
        })
        .collect()
}

/// 解析单个提交的 `\x1f` 分隔字段。
pub(super) fn parse_change_fields(record: &str) -> Option<JjChange> {
    let mut parts = record.split(FIELD_SEP);
    let change_id = parts.next()?.trim().to_owned();
    if change_id.is_empty() {
        return None;
    }
    let change_prefix = parts.next().unwrap_or("");
    let commit_id = parts.next().unwrap_or("").trim().to_owned();
    let commit_prefix = parts.next().unwrap_or("");
    let parents_raw = parts.next().unwrap_or("");
    let author = parts.next().unwrap_or("").to_owned();
    let email = parts.next().unwrap_or("").to_owned();
    let local_time = parts.next().unwrap_or("").to_owned();
    let bookmarks_raw = parts.next().unwrap_or("");
    let tags_raw = parts.next().unwrap_or("");
    let working_copy = parts.next().unwrap_or("0") == "1";
    let empty = parts.next().unwrap_or("0") == "1";
    let conflict = parts.next().unwrap_or("0") == "1";
    let divergent = parts.next().unwrap_or("0") == "1";
    let immutable = parts.next().unwrap_or("0") == "1";
    let description_first_line = parts.next().unwrap_or("").to_owned();

    let parents = parents_raw
        .split_whitespace()
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .collect();
    let bookmarks = bookmarks_raw
        .split(',')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .collect();
    let tags = tags_raw
        .split(',')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .collect();

    let change_prefix_len = change_prefix.len().clamp(1, change_id.len());
    let commit_prefix_len = commit_prefix.len().clamp(1, commit_id.len().max(1));

    Some(JjChange {
        change_id,
        change_prefix_len,
        commit_id,
        commit_prefix_len,
        parents,
        author,
        email,
        local_time,
        bookmarks,
        tags,
        working_copy,
        empty,
        conflict,
        divergent,
        immutable,
        description_first_line,
    })
}

/// 解析合并模板输出的单个版本详情（元数据 + 完整描述 + 改动文件 + 冲突文件）。
pub(super) fn parse_revision_details(text: &str, root: &Path) -> Option<JjRevisionDetails> {
    let mut sections = text.split(SECTION_SEP);
    let meta = sections.next()?.trim_matches(['\r', '\n']);
    let change = parse_change_fields(meta)?;
    let full_description = sections.next().unwrap_or("").trim_end_matches('\n').to_owned();
    let diff_section = sections.next().unwrap_or("");
    let conflict_section = sections.next().unwrap_or("");

    let conflicted_files: Vec<PathBuf> = conflict_section
        .split(RECORD_SEP)
        .map(|s| s.trim_matches(['\r', '\n']))
        .filter(|s| !s.is_empty())
        .map(|rel| root.join(rel))
        .collect();
    let conflicted_set: HashSet<PathBuf> = conflicted_files.iter().cloned().collect();

    let mut files = Vec::new();
    let mut seen: HashSet<PathBuf> = HashSet::new();
    for entry in diff_section.split(RECORD_SEP) {
        let entry = entry.trim_matches(['\r', '\n']);
        if entry.is_empty() {
            continue;
        }
        let mut fields = entry.split(FIELD_SEP);
        let status_raw = fields.next().unwrap_or("");
        let source_raw = fields.next().unwrap_or("");
        let target_raw = fields.next().unwrap_or("");
        let status = match status_raw {
            "added" => JjFileStatus::Added,
            "removed" => JjFileStatus::Deleted,
            "renamed" => JjFileStatus::Renamed,
            "copied" => JjFileStatus::Copied,
            _ => JjFileStatus::Modified,
        };
        let rel_target = if target_raw.is_empty() {
            source_raw
        } else {
            target_raw
        };
        if rel_target.is_empty() {
            continue;
        }
        let path = root.join(rel_target);
        let from = matches!(status, JjFileStatus::Renamed | JjFileStatus::Copied)
            .then(|| (!source_raw.is_empty()).then(|| root.join(source_raw)))
            .flatten();
        let conflicted = conflicted_set.contains(&path);
        seen.insert(path.clone());
        files.push(JjFileChange {
            status: if conflicted {
                JjFileStatus::Conflicted
            } else {
                status
            },
            path,
            from,
            conflicted,
        });
    }

    // 合并提交里冲突文件可能未出现在 `self.diff().files()` 中，补进文件列表便于直接打开处理。
    for path in &conflicted_files {
        if seen.insert(path.clone()) {
            files.push(JjFileChange {
                status: JjFileStatus::Conflicted,
                path: path.clone(),
                from: None,
                conflicted: true,
            });
        }
    }

    Some(JjRevisionDetails {
        change,
        full_description,
        files,
        conflicted_files,
    })
}

/// 解析 `jj diff --summary` 的逐行输出（支持 `R {old => new}` / `R dir/{a => b}/c` 写法）。
pub(super) fn parse_diff_summary(text: &str, root: &Path) -> Vec<JjFileChange> {
    let mut out = Vec::new();
    for line in text.lines() {
        let line = line.trim_end_matches('\r');
        let Some((code, rest)) = line.split_once(' ') else {
            continue;
        };
        let rest = rest.trim();
        if rest.is_empty() {
            continue;
        }
        match code {
            "A" => out.push(JjFileChange {
                status: JjFileStatus::Added,
                path: root.join(rest),
                from: None,
                conflicted: false,
            }),
            "M" => out.push(JjFileChange {
                status: JjFileStatus::Modified,
                path: root.join(rest),
                from: None,
                conflicted: false,
            }),
            "D" => out.push(JjFileChange {
                status: JjFileStatus::Deleted,
                path: root.join(rest),
                from: None,
                conflicted: false,
            }),
            "R" | "C" => {
                let status = if code == "R" {
                    JjFileStatus::Renamed
                } else {
                    JjFileStatus::Copied
                };
                let (from, to) = expand_brace_rename(rest);
                out.push(JjFileChange {
                    status,
                    path: root.join(to),
                    from: Some(root.join(from)),
                    conflicted: false,
                });
            }
            _ => {}
        }
    }
    out
}

/// 展开 `jj diff --summary` 的重命名路径，例如 `src/{old.rs => new.rs}` -> `("src/old.rs", "src/new.rs")`。
pub(super) fn expand_brace_rename(spec: &str) -> (String, String) {
    if let (Some(open), Some(close)) = (spec.find('{'), spec.rfind('}'))
        && open < close
        && let Some((left, right)) = spec[open + 1..close].split_once(" => ")
    {
        let prefix = &spec[..open];
        let suffix = &spec[close + 1..];
        let join = |mid: &str| {
            let mut s = format!("{prefix}{mid}{suffix}");
            while s.contains("//") {
                s = s.replace("//", "/");
            }
            s.trim_start_matches('/').to_owned()
        };
        return (join(left), join(right));
    }
    if let Some((left, right)) = spec.split_once(" => ") {
        return (left.to_owned(), right.to_owned());
    }
    (spec.to_owned(), spec.to_owned())
}

/// 解析 `jj op log` 模板输出。
pub(super) fn parse_op_log(text: &str) -> Vec<JjOpEntry> {
    text.split(RECORD_SEP)
        .filter_map(|record| {
            let record = record.trim_matches(['\r', '\n']);
            if record.is_empty() {
                return None;
            }
            let mut parts = record.split(FIELD_SEP);
            let id = parts.next()?.trim().to_owned();
            if id.is_empty() {
                return None;
            }
            let local_time = parts.next().unwrap_or("").to_owned();
            let current = parts.next().unwrap_or("0") == "1";
            let description = parts.next().unwrap_or("").trim().to_owned();
            Some(JjOpEntry {
                id,
                local_time,
                current,
                description,
            })
        })
        .collect()
}

/// 解析 `jj evolog` 模板输出。
pub(super) fn parse_evolog(text: &str) -> Vec<JjEvologEntry> {
    text.split(RECORD_SEP)
        .filter_map(|record| {
            let record = record.trim_matches(['\r', '\n']);
            if record.is_empty() {
                return None;
            }
            let mut parts = record.split(FIELD_SEP);
            let commit_id = parts.next()?.trim().to_owned();
            if commit_id.is_empty() {
                return None;
            }
            let op_id = parts.next().unwrap_or("").trim().to_owned();
            let local_time = parts.next().unwrap_or("").to_owned();
            let op_description = parts.next().unwrap_or("").trim().to_owned();
            let description_first_line = parts.next().unwrap_or("").to_owned();
            Some(JjEvologEntry {
                commit_id,
                op_id,
                local_time,
                op_description,
                description_first_line,
            })
        })
        .collect()
}

/// 解析 `jj bookmark list` 模板输出。
pub(super) fn parse_bookmarks(text: &str) -> Vec<JjBookmark> {
    text.split(RECORD_SEP)
        .filter_map(|record| {
            let record = record.trim_matches(['\r', '\n']);
            if record.is_empty() {
                return None;
            }
            let mut parts = record.split(FIELD_SEP);
            let name = parts.next()?.trim().to_owned();
            if name.is_empty() {
                return None;
            }
            let remote_raw = parts.next().unwrap_or("").trim();
            let remote = (!remote_raw.is_empty()).then(|| remote_raw.to_owned());
            let present = parts.next().unwrap_or("0") == "1";
            let tracked = parts.next().unwrap_or("0") == "1";
            let conflict = parts.next().unwrap_or("0") == "1";
            let change_id = parts.next().unwrap_or("").trim().to_owned();
            let commit_id = parts.next().unwrap_or("").trim().to_owned();
            Some(JjBookmark {
                name,
                remote,
                present,
                tracked,
                conflict,
                change_id,
                commit_id,
            })
        })
        .collect()
}
