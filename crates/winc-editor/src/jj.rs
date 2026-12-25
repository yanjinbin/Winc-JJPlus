//! Jujutsu (`jj`) 模块底层：查找 `jj` 可执行文件、只读查询工作副本/日志/操作日志/演化日志/书签/
//! 文件内容，以及执行变更操作（`describe`、`new`、`edit`、`squash`、`split`、`abandon`、
//! `rebase`、`undo`、`op restore`、`bookmark`、`git fetch/push`）。
//!
//! 与 [`crate::git`] 一致，只调用外部 `jj` CLI，不链接 `jj-lib`：保持极小依赖树与编译速度，
//! 同时兼容用户的 `jj` 全局配置、revset 别名以及 SSH/WSL/Docker 远端仓库。
//!
//! 除显式刷新工作副本和写操作外，只读命令均带 `--ignore-working-copy` 与 `--no-pager`，避免
//! 后台读取触发工作副本快照与编辑器写盘互相争锁。

mod discover;
mod hunk_split;
mod parse;
mod review;
#[cfg(test)]
mod tests;

pub use discover::{are_repositories, find_root, is_repository};
pub use hunk_split::{JjHunkLine, JjSplitHunk, apply_selected_hunks, compute_file_hunks};
pub use review::{JjChangeReview, JjFileReview, JjReviewNote, JjReviewStore};

use std::ffi::{OsStr, OsString};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Duration;

use crate::tools::shell::Shell;
use crate::tools::shell::process::{self, Cancel, RunError};

/// 只读状态与日志查询的超时（30 秒）。
const QUERY_TIMEOUT: Duration = Duration::from_secs(30);
/// 读取单个文件版本的超时（10 秒）。
const SHOW_TIMEOUT: Duration = Duration::from_secs(10);
/// 写操作与联网同步的超时（5 分钟）。
const OPERATION_TIMEOUT: Duration = Duration::from_secs(300);

/// `jj log` 单个提交的结构化模板。
const CHANGE_TEMPLATE: &str = concat!(
    "change_id ++ \"\\x1f\" ++ ",
    "change_id.shortest(8).prefix() ++ \"\\x1f\" ++ ",
    "commit_id ++ \"\\x1f\" ++ ",
    "commit_id.shortest(8).prefix() ++ \"\\x1f\" ++ ",
    "parents.map(|c| c.commit_id()).join(\" \") ++ \"\\x1f\" ++ ",
    "author.name() ++ \"\\x1f\" ++ ",
    "author.email() ++ \"\\x1f\" ++ ",
    "author.timestamp().format(\"%Y-%m-%d %H:%M\") ++ \"\\x1f\" ++ ",
    "bookmarks.map(|b| b.name()).join(\",\") ++ \"\\x1f\" ++ ",
    "tags.map(|t| t.name()).join(\",\") ++ \"\\x1f\" ++ ",
    "if(current_working_copy, \"1\", \"0\") ++ \"\\x1f\" ++ ",
    "if(empty, \"1\", \"0\") ++ \"\\x1f\" ++ ",
    "if(conflict, \"1\", \"0\") ++ \"\\x1f\" ++ ",
    "if(divergent, \"1\", \"0\") ++ \"\\x1f\" ++ ",
    "if(immutable, \"1\", \"0\") ++ \"\\x1f\" ++ ",
    "description.first_line()"
);

/// 单个提交详情模板：元数据 + 完整描述 + 改动文件 + 冲突文件。
const DETAILS_TEMPLATE: &str = concat!(
    "change_id ++ \"\\x1f\" ++ ",
    "change_id.shortest(8).prefix() ++ \"\\x1f\" ++ ",
    "commit_id ++ \"\\x1f\" ++ ",
    "commit_id.shortest(8).prefix() ++ \"\\x1f\" ++ ",
    "parents.map(|c| c.commit_id()).join(\" \") ++ \"\\x1f\" ++ ",
    "author.name() ++ \"\\x1f\" ++ ",
    "author.email() ++ \"\\x1f\" ++ ",
    "author.timestamp().format(\"%Y-%m-%d %H:%M\") ++ \"\\x1f\" ++ ",
    "bookmarks.map(|b| b.name()).join(\",\") ++ \"\\x1f\" ++ ",
    "tags.map(|t| t.name()).join(\",\") ++ \"\\x1f\" ++ ",
    "if(current_working_copy, \"1\", \"0\") ++ \"\\x1f\" ++ ",
    "if(empty, \"1\", \"0\") ++ \"\\x1f\" ++ ",
    "if(conflict, \"1\", \"0\") ++ \"\\x1f\" ++ ",
    "if(divergent, \"1\", \"0\") ++ \"\\x1f\" ++ ",
    "if(immutable, \"1\", \"0\") ++ \"\\x1f\" ++ ",
    "description.first_line() ++ \"\\x1c\" ++ ",
    "description ++ \"\\x1c\" ++ ",
    "self.diff().files().map(|f| f.status() ++ \"\\x1f\" ++ f.source().path() ++ \"\\x1f\" ++ f.target().path()).join(\"\\x1e\") ++ \"\\x1c\" ++ ",
    "self.conflicted_files().map(|f| f.path()).join(\"\\x1e\")"
);

/// `jj op log` 模板。
const OP_LOG_TEMPLATE: &str = concat!(
    "id.short(12) ++ \"\\x1f\" ++ ",
    "time.start().format(\"%Y-%m-%d %H:%M\") ++ \"\\x1f\" ++ ",
    "if(current_operation, \"1\", \"0\") ++ \"\\x1f\" ++ ",
    "description ++ \"\\x1e\""
);

/// `jj evolog` 模板。
const EVOLOG_TEMPLATE: &str = concat!(
    "commit.commit_id().short(12) ++ \"\\x1f\" ++ ",
    "operation.id().short(12) ++ \"\\x1f\" ++ ",
    "operation.time().start().format(\"%Y-%m-%d %H:%M\") ++ \"\\x1f\" ++ ",
    "operation.description() ++ \"\\x1f\" ++ ",
    "commit.description().first_line() ++ \"\\x1e\""
);

/// `jj bookmark list` 模板。
const BOOKMARK_TEMPLATE: &str = concat!(
    "name ++ \"\\x1f\" ++ ",
    "if(remote, remote, \"\") ++ \"\\x1f\" ++ ",
    "if(present, \"1\", \"0\") ++ \"\\x1f\" ++ ",
    "if(tracked, \"1\", \"0\") ++ \"\\x1f\" ++ ",
    "if(conflict, \"1\", \"0\") ++ \"\\x1f\" ++ ",
    "if(normal_target, normal_target.change_id().short(12), \"\") ++ \"\\x1f\" ++ ",
    "if(normal_target, normal_target.commit_id().short(12), \"\") ++ \"\\x1e\""
);

/// 找不到可用 `jj` 的原因。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum JjUnavailable {
    /// `PATH` 中未安装 `jj`。
    NotInstalled,
    /// 配置的 `jj.path` 不存在或不可运行。
    NotFound(String),
}

impl std::fmt::Display for JjUnavailable {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            JjUnavailable::NotInstalled => {
                f.write_str(winc_i18n::t!("jj-unavailable-not-installed"))
            }
            JjUnavailable::NotFound(program) => {
                let program = program.as_str();
                f.write_str(&winc_i18n::t!("jj-unavailable-not-found", program = program))
            }
        }
    }
}

/// 单个文件在 JJ 变更中的状态。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum JjFileStatus {
    /// 新增文件。
    Added,
    /// 修改文件。
    Modified,
    /// 删除文件。
    Deleted,
    /// 重命名文件。
    Renamed,
    /// 复制文件。
    Copied,
    /// 冲突文件。
    Conflicted,
}

impl JjFileStatus {
    /// 状态的单字母标识。
    pub fn letter(self) -> char {
        match self {
            JjFileStatus::Added => 'A',
            JjFileStatus::Modified => 'M',
            JjFileStatus::Deleted => 'D',
            JjFileStatus::Renamed => 'R',
            JjFileStatus::Copied => 'C',
            JjFileStatus::Conflicted => '!',
        }
    }
}

/// 变更中的一个文件条目。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct JjFileChange {
    /// 文件变化类型。
    pub status: JjFileStatus,
    /// 目标文件的绝对路径。
    pub path: PathBuf,
    /// 重命名或复制前的绝对路径。
    pub from: Option<PathBuf>,
    /// 该文件当前是否处于冲突状态。
    pub conflicted: bool,
}

/// JJ 日志中的一个变更节点。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct JjChange {
    /// 完整的 change ID。
    pub change_id: String,
    /// 最短唯一前缀长度（用于高亮显示）。
    pub change_prefix_len: usize,
    /// 完整的 commit ID（供 DAG 图父子连线与精确引用使用）。
    pub commit_id: String,
    /// commit ID 最短唯一前缀长度。
    pub commit_prefix_len: usize,
    /// 父提交的 commit ID 列表。
    pub parents: Vec<String>,
    /// 作者姓名。
    pub author: String,
    /// 作者邮箱。
    pub email: String,
    /// 格式化后的时间文本（`YYYY-MM-DD HH:MM`）。
    pub local_time: String,
    /// 指向该变更的书签名。
    pub bookmarks: Vec<String>,
    /// 指向该变更的标签名。
    pub tags: Vec<String>,
    /// 是否是当前工作副本 `@`。
    pub working_copy: bool,
    /// 内容是否为空变更。
    pub empty: bool,
    /// 是否存在未解决冲突。
    pub conflict: bool,
    /// 是否存在同名分叉变更（divergent）。
    pub divergent: bool,
    /// 是否属于不可变提交（immutable）。
    pub immutable: bool,
    /// 提交说明的第一行。
    pub description_first_line: String,
}

impl JjChange {
    /// 返回用于展示的 8 字符短 change ID，以及其中高亮唯一前缀的长度。
    pub fn short_change_id(&self) -> (&str, usize) {
        let len = self.change_id.len().min(8);
        let short = &self.change_id[..len];
        (short, self.change_prefix_len.min(len))
    }

    /// 返回用于展示的 8 字符短 commit ID。
    pub fn short_commit_id(&self) -> &str {
        let len = self.commit_id.len().min(8);
        &self.commit_id[..len]
    }
}

/// 单个 JJ 版本的完整详情。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct JjRevisionDetails {
    /// 节点元数据。
    pub change: JjChange,
    /// 完整提交说明。
    pub full_description: String,
    /// 改动文件列表（含冲突文件）。
    pub files: Vec<JjFileChange>,
    /// 存在冲突的文件路径列表。
    pub conflicted_files: Vec<PathBuf>,
}

/// 当前工作副本 `@` 的状态快照。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct JjStatus {
    /// `@` 对应的节点元数据。
    pub working_copy: JjChange,
    /// `@` 的完整提交说明。
    pub full_description: String,
    /// `@` 中改动的文件列表（含冲突文件）。
    pub files: Vec<JjFileChange>,
    /// `@` 中存在冲突的文件路径。
    pub conflicted_files: Vec<PathBuf>,
}

/// 操作日志（`jj op log`）中的一条记录。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct JjOpEntry {
    /// 12 字符短操作 ID。
    pub id: String,
    /// 操作时间。
    pub local_time: String,
    /// 是否是当前操作。
    pub current: bool,
    /// 操作说明。
    pub description: String,
}

/// 演化日志（`jj evolog`）中的一条记录。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct JjEvologEntry {
    /// 该演化版本对应的 12 字符短 commit ID。
    pub commit_id: String,
    /// 触发演化的操作 ID。
    pub op_id: String,
    /// 操作时间。
    pub local_time: String,
    /// 操作说明。
    pub op_description: String,
    /// 当时的提交说明首行。
    pub description_first_line: String,
}

/// 书签（`jj bookmark list`）中的一条记录。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct JjBookmark {
    /// 书签名。
    pub name: String,
    /// 远端名；本地书签为 `None`。
    pub remote: Option<String>,
    /// 书签当前是否指向有效提交（未删除）。
    pub present: bool,
    /// 远端书签是否被本地跟踪。
    pub tracked: bool,
    /// 书签自身是否存在冲突。
    pub conflict: bool,
    /// 目标短 change ID。
    pub change_id: String,
    /// 目标短 commit ID。
    pub commit_id: String,
}

impl JjBookmark {
    /// 书签的显示名（远端书签写作 `name@remote`）。
    pub fn display_name(&self) -> String {
        match &self.remote {
            Some(remote) => format!("{}@{remote}", self.name),
            None => self.name.clone(),
        }
    }
}

/// 可用的 `jj` 客户端。
#[derive(Debug, Clone)]
pub struct Jj {
    program: PathBuf,
    local: bool,
    shell: Shell,
}

impl Jj {
    /// 在用户 shell 的 `PATH` 或指定路径中查找 `jj`。
    ///
    /// # Errors
    ///
    /// 未找到或配置的程序不可用时返回 [`JjUnavailable`]。
    pub fn find_with(shell: &Shell, program: Option<&str>) -> Result<Self, JjUnavailable> {
        let custom = program.map(str::trim).filter(|text| !text.is_empty());
        let found = match custom {
            Some(text) => {
                let path = locate_program(shell, text)
                    .ok_or_else(|| JjUnavailable::NotFound(text.to_owned()))?;
                Some(path)
            }
            None => shell.find("jj").or_else(find_jj_fallback),
        };
        let local = found.is_some();
        let program = found
            .or_else(|| {
                (!winc_backend::remote::connected().is_empty()).then(|| PathBuf::from("jj"))
            })
            .ok_or(JjUnavailable::NotInstalled)?;
        Ok(Self {
            program,
            local,
            shell: shell.clone(),
        })
    }

    /// 仓库 `root` 是否有可用的 `jj`。
    pub fn reaches(&self, root: &Path) -> bool {
        self.local || winc_backend::is_remote(root)
    }

    /// 读取当前工作副本 `@` 的状态；`snapshot` 为真时允许 `jj` 先快照工作副本，否则只读。
    ///
    /// # Errors
    ///
    /// `jj` 不可用、执行失败或输出解析失败时返回错误原因。
    pub fn status(&self, root: &Path, snapshot: bool, cancel: &Cancel) -> Result<JjStatus, String> {
        if !self.reaches(root) {
            return Err(JjUnavailable::NotInstalled.to_string());
        }
        let mut command = self.command(root);
        if !snapshot {
            command.arg("--ignore-working-copy");
        }
        command.args(["log", "--no-graph", "-r", "@", "-T", DETAILS_TEMPLATE]);
        let stdout = self.run(&mut command, QUERY_TIMEOUT, cancel)?;
        let text = String::from_utf8_lossy(&stdout);
        let details = parse::parse_revision_details(&text, root)
            .ok_or_else(|| winc_i18n::t!("jj-status-unreadable").to_owned())?;
        Ok(JjStatus {
            working_copy: details.change,
            full_description: details.full_description,
            files: details.files,
            conflicted_files: details.conflicted_files,
        })
    }

    /// 读取 DAG 变更日志。`revset` 为空时使用 `jj` 仓库/用户默认的 `revsets.log`。
    ///
    /// 始终带 `--ignore-working-copy`，避免后台刷图干扰工作副本快照。
    ///
    /// # Errors
    ///
    /// `jj` 执行失败或 revset 语法错误时返回错误原因。
    pub fn log(
        &self,
        root: &Path,
        revset: Option<&str>,
        limit: usize,
        cancel: &Cancel,
    ) -> Result<Vec<JjChange>, String> {
        if !self.reaches(root) {
            return Err(JjUnavailable::NotInstalled.to_string());
        }
        let mut command = self.command(root);
        let template = format!("{CHANGE_TEMPLATE} ++ \"\\x1e\"");
        command.args([
            "--ignore-working-copy",
            "log",
            "--no-graph",
            "-n",
            &limit.to_string(),
            "-T",
            &template,
        ]);
        if let Some(expr) = revset.map(str::trim).filter(|s| !s.is_empty()) {
            command.args(["-r", expr]);
        }
        let stdout = self.run(&mut command, QUERY_TIMEOUT, cancel)?;
        Ok(parse::parse_changes(&String::from_utf8_lossy(&stdout)))
    }

    /// 读取指定版本 `rev` 的完整详情（说明、改动文件与冲突文件）。
    ///
    /// # Errors
    ///
    /// `jj` 执行失败或输出无法解析时返回错误原因。
    pub fn revision_details(
        &self,
        root: &Path,
        rev: &str,
        cancel: &Cancel,
    ) -> Result<JjRevisionDetails, String> {
        if !self.reaches(root) {
            return Err(JjUnavailable::NotInstalled.to_string());
        }
        let mut command = self.command(root);
        command.args([
            "--ignore-working-copy",
            "log",
            "--no-graph",
            "-r",
            rev,
            "-T",
            DETAILS_TEMPLATE,
        ]);
        let stdout = self.run(&mut command, QUERY_TIMEOUT, cancel)?;
        parse::parse_revision_details(&String::from_utf8_lossy(&stdout), root)
            .ok_or_else(|| winc_i18n::t!("jj-status-unreadable").to_owned())
    }

    /// 计算两个版本 `from` 与 `to` 之间的文件差异列表（interdiff）。
    ///
    /// # Errors
    ///
    /// `jj diff` 执行失败时返回错误原因。
    pub fn interdiff_files(
        &self,
        root: &Path,
        from: &str,
        to: &str,
        cancel: &Cancel,
    ) -> Result<Vec<JjFileChange>, String> {
        if !self.reaches(root) {
            return Err(JjUnavailable::NotInstalled.to_string());
        }
        let mut command = self.command(root);
        command.args([
            "--ignore-working-copy",
            "diff",
            "--summary",
            "--from",
            from,
            "--to",
            to,
        ]);
        let stdout = self.run(&mut command, QUERY_TIMEOUT, cancel)?;
        Ok(parse::parse_diff_summary(
            &String::from_utf8_lossy(&stdout),
            root,
        ))
    }

    /// 读取版本 `rev` 中文件 `path` 的原始内容；文件在该版本不存在时返回 `Ok(None)`。
    ///
    /// # Errors
    ///
    /// 路径不在仓库内或命令超时/取消时返回错误原因。
    pub fn file_content(
        &self,
        root: &Path,
        rev: &str,
        path: &Path,
        cancel: &Cancel,
    ) -> Result<Option<Vec<u8>>, String> {
        if !self.reaches(root) {
            return Err(JjUnavailable::NotInstalled.to_string());
        }
        let relative = relative_slash_path(root, path)?;
        let mut command = self.command(root);
        command
            .args(["--ignore-working-copy", "file", "show", "-r", rev, "--"])
            .arg(relative);
        command.stderr(Stdio::piped());
        match process::run(&mut command, Vec::new(), SHOW_TIMEOUT, cancel) {
            Ok(output) if output.status.success() => Ok(Some(output.stdout)),
            Ok(output) => {
                let err = String::from_utf8_lossy(&output.stderr);
                if err.contains("No such path") || err.contains("not found") {
                    Ok(None)
                } else {
                    Err(failure(&output.stderr))
                }
            }
            Err(e) => Err(describe_run_error(&e)),
        }
    }

    /// 读取最近 `limit` 条操作日志（`jj op log`）。
    ///
    /// # Errors
    ///
    /// `jj` 执行失败时返回错误原因。
    pub fn op_log(
        &self,
        root: &Path,
        limit: usize,
        cancel: &Cancel,
    ) -> Result<Vec<JjOpEntry>, String> {
        if !self.reaches(root) {
            return Err(JjUnavailable::NotInstalled.to_string());
        }
        let mut command = self.command(root);
        command.args([
            "--at-op=@",
            "--ignore-working-copy",
            "op",
            "log",
            "--no-graph",
            "-n",
            &limit.to_string(),
            "-T",
            OP_LOG_TEMPLATE,
        ]);
        let stdout = self.run(&mut command, QUERY_TIMEOUT, cancel)?;
        Ok(parse::parse_op_log(&String::from_utf8_lossy(&stdout)))
    }

    /// 读取指定版本 `rev` 的演化历史（`jj evolog`）。
    ///
    /// # Errors
    ///
    /// `jj` 执行失败时返回错误原因。
    pub fn evolog(
        &self,
        root: &Path,
        rev: &str,
        limit: usize,
        cancel: &Cancel,
    ) -> Result<Vec<JjEvologEntry>, String> {
        if !self.reaches(root) {
            return Err(JjUnavailable::NotInstalled.to_string());
        }
        let mut command = self.command(root);
        command.args([
            "--ignore-working-copy",
            "evolog",
            "--no-graph",
            "-r",
            rev,
            "-n",
            &limit.to_string(),
            "-T",
            EVOLOG_TEMPLATE,
        ]);
        let stdout = self.run(&mut command, QUERY_TIMEOUT, cancel)?;
        Ok(parse::parse_evolog(&String::from_utf8_lossy(&stdout)))
    }

    /// 列出本地及远端书签（过滤掉内部 `git` 追踪远端以减少噪音）。
    ///
    /// # Errors
    ///
    /// `jj` 执行失败时返回错误原因。
    pub fn bookmarks(&self, root: &Path, cancel: &Cancel) -> Result<Vec<JjBookmark>, String> {
        if !self.reaches(root) {
            return Err(JjUnavailable::NotInstalled.to_string());
        }
        let mut command = self.command(root);
        command.args([
            "--ignore-working-copy",
            "bookmark",
            "list",
            "--all-remotes",
            "-T",
            BOOKMARK_TEMPLATE,
        ]);
        let stdout = self.run(&mut command, QUERY_TIMEOUT, cancel)?;
        let mut list = parse::parse_bookmarks(&String::from_utf8_lossy(&stdout));
        list.retain(|b| b.remote.as_deref() != Some("git"));
        Ok(list)
    }

    /// 更新指定变更 `rev` 的说明（`jj describe -r <rev> -m <message>`）。
    ///
    /// # Errors
    ///
    /// 命令执行失败时返回 `jj` 的错误说明。
    pub fn describe(&self, root: &Path, rev: &str, message: &str) -> Result<String, String> {
        self.operate(root, &["describe", "-r", rev, "-m", message])
    }

    /// 基于父提交列表 `parents` 创建新变更（`jj new`）；`parents` 为空时默认基于 `@`。
    ///
    /// # Errors
    ///
    /// 命令执行失败时返回 `jj` 的错误说明。
    pub fn new_change(
        &self,
        root: &Path,
        parents: &[&str],
        message: Option<&str>,
    ) -> Result<String, String> {
        let mut args: Vec<&str> = vec!["new"];
        if let Some(msg) = message.filter(|m| !m.is_empty()) {
            args.push("-m");
            args.push(msg);
        }
        args.extend(parents.iter().copied());
        self.operate(root, &args)
    }

    /// 将工作副本切换到 `rev` 进行编辑（`jj edit <rev>`）。
    ///
    /// # Errors
    ///
    /// 命令执行失败时返回 `jj` 的错误说明。
    pub fn edit(&self, root: &Path, rev: &str) -> Result<String, String> {
        self.operate(root, &["edit", rev])
    }

    /// 将 `from` 的改动压缩到父提交或指定目标 `into`（非交互，保留目标说明）。
    ///
    /// # Errors
    ///
    /// 命令执行失败时返回 `jj` 的错误说明。
    pub fn squash(
        &self,
        root: &Path,
        from: &str,
        into: Option<&str>,
        files: &[PathBuf],
    ) -> Result<String, String> {
        let mut args: Vec<OsString> = vec!["squash".into(), "--use-destination-message".into()];
        match into {
            Some(dest) => {
                args.push("--from".into());
                args.push(from.into());
                args.push("--into".into());
                args.push(dest.into());
            }
            None => {
                args.push("-r".into());
                args.push(from.into());
            }
        }
        for path in files {
            args.push(fileset_exact(root, path)?);
        }
        self.operate(root, &args)
    }

    /// 将 `rev` 中指定的 `files` 拆分成独立变更（非交互 `jj split -r <rev> -m <message> <files>`）。
    ///
    /// # Errors
    ///
    /// 文件列表为空、路径不在仓库内或命令执行失败时返回错误原因。
    pub fn split_files(
        &self,
        root: &Path,
        rev: &str,
        message: &str,
        files: &[PathBuf],
        parallel: bool,
    ) -> Result<String, String> {
        if files.is_empty() {
            return Err(winc_i18n::t!("jj-split-no-files").to_owned());
        }
        let mut args: Vec<OsString> = vec![
            "split".into(),
            "-r".into(),
            rev.into(),
            "-m".into(),
            message.into(),
        ];
        if parallel {
            args.push("--parallel".into());
        }
        for path in files {
            args.push(fileset_exact(root, path)?);
        }
        self.operate(root, &args)
    }

    /// 放弃变更 `rev`（`jj abandon <rev>`）。
    ///
    /// # Errors
    ///
    /// 命令执行失败时返回 `jj` 的错误说明。
    pub fn abandon(&self, root: &Path, rev: &str) -> Result<String, String> {
        self.operate(root, &["abandon", rev])
    }

    /// 撤销上一次 JJ 操作（`jj undo`）。
    ///
    /// # Errors
    ///
    /// 命令执行失败时返回 `jj` 的错误说明。
    pub fn undo(&self, root: &Path) -> Result<String, String> {
        self.operate(root, &["undo"])
    }

    /// 将仓库状态恢复到操作日志中的 `op_id`（`jj op restore <op_id>`）。
    ///
    /// # Errors
    ///
    /// 命令执行失败时返回 `jj` 的错误说明。
    pub fn op_restore(&self, root: &Path, op_id: &str) -> Result<String, String> {
        self.operate(root, &["op", "restore", op_id])
    }

    /// 变基单个变更（`jj rebase -r <rev> -d <dest>`）或整条分支（`include_descendants` 为真时用 `-s`）。
    ///
    /// # Errors
    ///
    /// 命令执行失败时返回 `jj` 的错误说明。
    pub fn rebase(
        &self,
        root: &Path,
        rev: &str,
        dest: &str,
        include_descendants: bool,
    ) -> Result<String, String> {
        let mode = if include_descendants { "-s" } else { "-r" };
        self.operate(root, &["rebase", mode, rev, "-d", dest])
    }

    /// 将书签 `name` 设置或移动到 `rev`（`jj bookmark set <name> -r <rev> --allow-backwards`）。
    ///
    /// # Errors
    ///
    /// 书签名为空或命令执行失败时返回错误说明。
    pub fn bookmark_set(&self, root: &Path, name: &str, rev: &str) -> Result<String, String> {
        let name = name.trim();
        if name.is_empty() {
            return Err(winc_i18n::t!("jj-bookmark-empty").to_owned());
        }
        self.operate(
            root,
            &["bookmark", "set", name, "-r", rev, "--allow-backwards"],
        )
    }

    /// 删除书签 `name`（`jj bookmark delete <name>`）。
    ///
    /// # Errors
    ///
    /// 命令执行失败时返回 `jj` 的错误说明。
    pub fn bookmark_delete(&self, root: &Path, name: &str) -> Result<String, String> {
        self.operate(root, &["bookmark", "delete", name])
    }

    /// 跟踪远端书签（`jj bookmark track <name>@<remote>`）。
    ///
    /// # Errors
    ///
    /// 命令执行失败时返回 `jj` 的错误说明。
    pub fn bookmark_track(&self, root: &Path, name: &str, remote: &str) -> Result<String, String> {
        let target = format!("{name}@{remote}");
        self.operate(root, &["bookmark", "track", &target])
    }

    /// 在目录 `root` 中初始化与 Git 共存的 JJ 仓库（`jj git init --colocate`）。
    ///
    /// # Errors
    ///
    /// 命令执行失败时返回 `jj` 的错误说明。
    pub fn git_init_colocate(&self, root: &Path) -> Result<String, String> {
        self.operate(root, &["git", "init", "--colocate"])
    }

    /// 从 Git 远端拉取更新（`jj git fetch`）。
    ///
    /// # Errors
    ///
    /// 命令执行失败时返回 `jj` 的错误说明。
    pub fn git_fetch(&self, root: &Path) -> Result<String, String> {
        self.operate(root, &["git", "fetch"])
    }

    /// 推送书签到 Git 远端（指定书签时 `-b <name>`，否则 `--tracked`）。
    ///
    /// # Errors
    ///
    /// 命令执行失败时返回 `jj` 的错误说明。
    pub fn git_push(&self, root: &Path, bookmark: Option<&str>) -> Result<String, String> {
        match bookmark.map(str::trim).filter(|s| !s.is_empty()) {
            Some(name) => self.operate(root, &["git", "push", "-b", name]),
            None => self.operate(root, &["git", "push", "--tracked"]),
        }
    }

    /// 在仓库 `root` 执行会改动仓库状态的 `jj` 命令并返回摘要输出。
    fn operate<S: AsRef<OsStr>>(&self, root: &Path, args: &[S]) -> Result<String, String> {
        if !self.reaches(root) {
            return Err(JjUnavailable::NotInstalled.to_string());
        }
        let mut command = self.command(root);
        command.args(args);
        command.stderr(Stdio::piped());
        match process::run(&mut command, Vec::new(), OPERATION_TIMEOUT, &Cancel::default()) {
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

    /// 构造指向 `root` 的非交互 `jj` 命令。
    fn command(&self, root: &Path) -> Command {
        let mut command = if winc_backend::is_remote(root) {
            let mut cmd = Command::new("jj");
            cmd.current_dir(root)
                .envs(crate::remote_env::tool_env(root));
            cmd
        } else {
            let mut cmd = self.shell.command(&self.program);
            cmd.current_dir(root).arg("-R").arg(root);
            cmd
        };
        command
            .args(["--no-pager", "--color=never"])
            .env("GIT_TERMINAL_PROMPT", "0")
            .env("JJ_EDITOR", ":");
        command
    }

    fn run(
        &self,
        command: &mut Command,
        timeout: Duration,
        cancel: &Cancel,
    ) -> Result<Vec<u8>, String> {
        command.stderr(Stdio::piped());
        match process::run(command, Vec::new(), timeout, cancel) {
            Ok(output) if output.status.success() => Ok(output.stdout),
            Ok(output) => Err(failure(&output.stderr)),
            Err(e) => Err(describe_run_error(&e)),
        }
    }
}

fn locate_program(shell: &Shell, text: &str) -> Option<PathBuf> {
    if !text.contains(['/', '\\']) {
        return shell.find(text);
    }
    let home = std::env::var_os(if cfg!(windows) { "USERPROFILE" } else { "HOME" });
    let path = match (text.strip_prefix("~/"), home) {
        (Some(rest), Some(home)) => PathBuf::from(home).join(rest),
        _ => PathBuf::from(text),
    };
    winc_backend::fs::is_file(&path).then_some(path)
}

/// 当受限的 `Shell`（例如测试环境或未继承登录 shell 环境的桌面启动）未包含 `jj` 时，
/// 回退查找当前进程 `PATH` 与常见安装目录（Homebrew、Cargo 等）。
fn find_jj_fallback() -> Option<PathBuf> {
    let bin = if cfg!(windows) { "jj.exe" } else { "jj" };
    if let Some(paths) = std::env::var_os("PATH") {
        for dir in std::env::split_paths(&paths) {
            let candidate = dir.join(bin);
            if winc_backend::fs::is_file(&candidate) {
                return Some(candidate);
            }
        }
    }
    let mut extra: Vec<PathBuf> = Vec::new();
    if let Some(home) = std::env::var_os(if cfg!(windows) { "USERPROFILE" } else { "HOME" }) {
        let home = PathBuf::from(home);
        extra.push(home.join(".cargo").join("bin").join(bin));
        extra.push(home.join(".local").join("bin").join(bin));
        extra.push(home.join(".nix-profile").join("bin").join(bin));
    }
    #[cfg(unix)]
    {
        extra.push(PathBuf::from("/opt/homebrew/bin/jj"));
        extra.push(PathBuf::from("/usr/local/bin/jj"));
    }
    extra
        .into_iter()
        .find(|candidate| winc_backend::fs::is_file(candidate))
}

fn relative_slash_path(root: &Path, path: &Path) -> Result<OsString, String> {
    if let (Some(root), Some(path)) = (winc_backend::locate(root), winc_backend::locate(path)) {
        let relative = path
            .relative_to(&root)
            .ok_or_else(|| winc_i18n::t!("git-file-outside-repository").to_owned())?;
        #[cfg(unix)]
        return Ok(std::os::unix::ffi::OsStringExt::from_vec(relative.to_vec()));
        #[cfg(not(unix))]
        return Ok(String::from_utf8_lossy(relative).into_owned().into());
    }
    let relative = path
        .strip_prefix(root)
        .map_err(|_| winc_i18n::t!("git-file-outside-repository").to_owned())?;
    let mut out = OsString::new();
    for (i, part) in relative.components().enumerate() {
        if i > 0 {
            out.push("/");
        }
        out.push(part.as_os_str());
    }
    Ok(out)
}

/// 将路径构造成精确匹配仓库相对路径的 JJ fileset 表达式（`root-file:"..."`）。
fn fileset_exact(root: &Path, path: &Path) -> Result<OsString, String> {
    let rel = relative_slash_path(root, path)?;
    let text = rel.to_string_lossy();
    let escaped = text.replace('\\', "\\\\").replace('"', "\\\"");
    Ok(OsString::from(format!("root-file:\"{escaped}\"")))
}

fn failure(stderr: &[u8]) -> String {
    let text = String::from_utf8_lossy(stderr);
    for line in text.lines() {
        let trimmed = line.trim();
        if trimmed.starts_with("Error:") {
            return trimmed.to_owned();
        }
    }
    let trimmed = text.trim();
    if trimmed.is_empty() {
        winc_i18n::t!("jj-command-failed").to_owned()
    } else {
        trimmed.lines().next().unwrap_or(trimmed).to_owned()
    }
}

fn describe_run_error(error: &RunError) -> String {
    match error {
        RunError::Timeout => winc_i18n::t!("jj-command-timeout").to_owned(),
        RunError::Cancelled => winc_i18n::t!("jj-command-cancelled").to_owned(),
        RunError::Spawn(e) => e.to_string(),
        RunError::TooLarge => error.to_string(),
    }
}
