//! Jujutsu (`jj`) 模块的应用状态、异步刷新与命令分发。
//!
//! 与 [`crate::app::git`] 完全共存：在同时含 `.git` 与 `.jj` 的 colocated 仓库中，侧栏同时
//! 提供 Git 提交视图与 JJ 工作副本视图，底部同时支持 Git 面板与 JJ 变更图/操作日志面板。

pub(crate) mod diff;
pub(crate) mod panel;

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use winc_core::Lines;
use winc_core::graph::{Graph, GraphRow};
use winc_editor::format::Cancel;
use winc_editor::jj::{
    Jj, JjBookmark, JjChange, JjEvologEntry, JjFileChange, JjOpEntry, JjReviewStore,
    JjRevisionDetails, JjSplitHunk, JjStatus, JjUnavailable, apply_selected_hunks,
    compute_file_hunks,
};
use winc_editor::shell::Shell;
use winc_i18n::t;
use winc_layout::SidebarView;
use winit::keyboard::{Key, NamedKey};

use crate::field::TextField;
use super::{App, Focus, NoticeKind, UserEvent};

/// 文件监视合并刷新窗口：与 Git 共用同样的防抖节奏，避免密集写盘时触发进程风暴。
const WATCH_COALESCE: Duration = Duration::from_millis(350);
/// DAG 默认最多加载的变更条数。
const LOG_LIMIT: usize = 200;
/// Op log 默认最多加载的条数。
const OP_LOG_LIMIT: usize = 80;
/// Evolog 默认最多加载的条数。
const EVOLOG_LIMIT: usize = 40;

/// 界面线程与后台任务共用的 [`Jj`] 工具实例。
#[derive(Debug, Clone, Default)]
pub(crate) struct SharedJj(Arc<Mutex<Option<Jj>>>);

impl SharedJj {
    /// 返回已查找到的 `jj` 客户端。
    pub(crate) fn get(&self) -> Option<Jj> {
        self.0
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    /// 在后台解析并缓存 `jj` 客户端。
    pub(crate) fn resolve(
        &self,
        shell: &Shell,
        program: Option<&str>,
    ) -> Result<Jj, JjUnavailable> {
        if let Some(jj) = self.get() {
            return Ok(jj);
        }
        let found = Jj::find_with(shell, program)?;
        let mut slot = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        Ok(slot.get_or_insert(found).clone())
    }
}

/// JJ 底部面板的主标签页。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum JjPanelTab {
    /// 变更 DAG 图与右侧详情。
    #[default]
    Graph,
    /// 操作日志（`jj op log`），支持一键恢复。
    OpLog,
}

/// JJ 底部面板右侧详情区的子标签页。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum JjDetailsTab {
    /// 当前选中变更的改动文件列表。
    #[default]
    Files,
    /// 当前选中变更的单个文件块级拆分视图（hunk split）。
    Hunks,
    /// `JayJay` 风格的本地评审笔记（按 `change_id` 持久化，跨变基保留）。
    Review,
    /// 当前选中变更的演化历史（`jj evolog`）。
    Evolog,
    /// 跨版本对比（`compare_base` 到当前选中变更的 interdiff）。
    Interdiff,
}

/// 常用的 Revset 快速预设。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum JjRevsetPreset {
    /// 默认 revset（空，沿用配置或 `jj` 的 `revsets.log`）。
    Default,
    /// 所有可变变更（`mutable()`）。
    Mutable,
    /// 全部变更（`all()`）。
    All,
    /// 存在冲突的变更（`conflicts()`）。
    Conflicts,
    /// 书签及工作副本（`bookmarks() | @`）。
    Bookmarks,
}

impl JjRevsetPreset {
    /// 全部预设按界面排列顺序。
    pub const ALL: [JjRevsetPreset; 5] = [
        JjRevsetPreset::Default,
        JjRevsetPreset::Mutable,
        JjRevsetPreset::All,
        JjRevsetPreset::Conflicts,
        JjRevsetPreset::Bookmarks,
    ];

    /// 对应的 revset 表达式文本。
    pub fn expr(self) -> &'static str {
        match self {
            JjRevsetPreset::Default => "",
            JjRevsetPreset::Mutable => "mutable()",
            JjRevsetPreset::All => "all()",
            JjRevsetPreset::Conflicts => "conflicts()",
            JjRevsetPreset::Bookmarks => "bookmarks() | @",
        }
    }

    /// 界面上显示的短标签。
    pub fn label(self) -> &'static str {
        match self {
            JjRevsetPreset::Default => t!("jj-panel-preset-default"),
            JjRevsetPreset::Mutable => t!("jj-panel-preset-mutable"),
            JjRevsetPreset::All => t!("jj-panel-preset-all"),
            JjRevsetPreset::Conflicts => t!("jj-panel-preset-conflicts"),
            JjRevsetPreset::Bookmarks => t!("jj-panel-preset-bookmarks"),
        }
    }
}

/// 侧栏 JJ 工作副本视图中的可点击目标。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum JjSidebarHit {
    /// 在当前打开的目录中初始化与 Git 共存的 JJ 仓库（`jj git init --colocate`）。
    InitColocate,
    /// 刷新 JJ 状态。
    Refresh,
    /// 切换底部 JJ DAG 面板。
    TogglePanel,
    /// 新建变更（`jj new`）。
    NewChange,
    /// 撤销上一次操作（`jj undo`）。
    Undo,
    /// `jj git fetch`。
    Fetch,
    /// `jj git push`。
    Push,
    /// 工作副本描述输入框。
    DescriptionField,
    /// 保存工作副本描述（`jj describe`）。
    SaveDescription,
    /// 压缩工作副本到父节点（`jj squash`）。
    ActionSquash,
    /// 将已勾选文件拆分为独立变更（`jj split`）。
    ActionSplit,
    /// 放弃工作副本（`jj abandon`）。
    ActionAbandon,
    /// 勾选/取消勾选第 `usize` 个改动文件（用于拆分）。
    FileCheck(usize),
    /// 点击第 `usize` 个改动文件查看并排 Diff。
    FileRow(usize),
    /// 点击第 `usize` 个书签并在 DAG 中选中。
    BookmarkRow(usize),
    /// 推送第 `usize` 个本地书签。
    BookmarkPush(usize),
    /// 删除第 `usize` 个本地书签。
    BookmarkDelete(usize),
}

/// 底部 JJ 面板中的可点击目标。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum JjPanelHit {
    /// 切换面板主标签（变更图 / 操作日志）。
    Tab(JjPanelTab),
    /// 选择 revset 预设。
    Preset(JjRevsetPreset),
    /// 聚焦 revset 筛选输入框。
    RevsetField,
    /// 刷新。
    Refresh,
    /// `jj new`。
    NewChange,
    /// `jj undo`。
    Undo,
    /// `jj git fetch`。
    Fetch,
    /// `jj git push`。
    Push,
    /// 最大化 / 还原面板。
    Maximize,
    /// 隐藏面板。
    Hide,
    /// 上沿分隔条（拖拽调整高度）。
    Divider,
    /// 面板空白区域（获取键盘焦点）。
    Body,
    /// DAG 列表的第 `usize` 行变更。
    ChangeRow(usize),
    /// 右侧详情子标签（文件 / 演化历史 / 跨版本对比）。
    DetailsTab(JjDetailsTab),
    /// 详情按钮：`jj edit`。
    DetailEdit,
    /// 详情按钮：基于选中变更 `jj new`。
    DetailNewChild,
    /// 详情按钮：将选中变更 `jj squash` 到父节点。
    DetailSquash,
    /// 详情按钮：将选中变更变基到 `@`。
    DetailRebaseOntoWc,
    /// 详情按钮：`jj abandon`。
    DetailAbandon,
    /// 详情按钮：将选中变更设为跨版本对比（interdiff）基准。
    DetailSetCompareBase,
    /// 详情按钮：清除跨版本对比基准。
    DetailClearCompare,
    /// 详情书签输入框。
    DetailBookmarkField,
    /// 详情书签保存按钮（`jj bookmark set`）。
    DetailSetBookmark,
    /// 点击详情中的第 `usize` 个改动文件查看并排 Diff。
    DetailFileRow(usize),
    /// 切换详情中第 `usize` 个改动文件的审阅完成标记。
    FileReviewToggle(usize),
    /// 打开详情中第 `usize` 个改动文件的块级拆分（Hunks）视图。
    FileOpenHunks(usize),
    /// 勾选/取消勾选第 `usize` 个差异块。
    HunkToggle(usize),
    /// 聚焦块级拆分描述输入框。
    HunkMessageField,
    /// 执行块级拆分：`false` 为父子顺序拆分，`true` 为 `--parallel` 并行拆分。
    HunkApply(bool),
    /// 聚焦评审笔记输入框。
    ReviewNoteField,
    /// 添加评审笔记按钮。
    ReviewAddNote,
    /// 切换指定 ID 评审笔记的已解决状态。
    ReviewNoteResolve(u64),
    /// 删除指定 ID 评审笔记。
    ReviewNoteDelete(u64),
    /// 点击评审笔记跳转到对应文件与行号。
    ReviewNoteJump(u64),
    /// 点击详情中的第 `usize` 个跨版本对比文件查看并排 Interdiff。
    InterdiffFileRow(usize),
    /// 点击演化历史第 `usize` 项（与当前版本对比或选中）。
    EvologRow(usize),
    /// 操作日志第 `usize` 行。
    OpRow(usize),
    /// 操作日志第 `usize` 行的「恢复」按钮（`jj op restore`）。
    OpRestore(usize),
}

/// 后台主刷新结果。
struct RefreshOutcome {
    root: PathBuf,
    status: Result<JjStatus, String>,
    log: Result<Vec<JjChange>, String>,
    bookmarks: Result<Vec<JjBookmark>, String>,
    op_log: Result<Vec<JjOpEntry>, String>,
}

/// 后台单变更详情（文件 + evolog + interdiff）结果。
struct DetailsOutcome {
    root: PathBuf,
    commit_id: String,
    details: Result<JjRevisionDetails, String>,
    evolog: Result<Vec<JjEvologEntry>, String>,
    interdiff: Option<Result<Vec<JjFileChange>, String>>,
}

/// 后台写操作结果。
struct OpOutcome {
    root: PathBuf,
    notice: String,
    result: Result<String, String>,
}

/// 单个文件的块级拆分会话状态。
#[derive(Debug, Clone)]
pub(crate) struct JjHunkSplitState {
    /// 正在拆分的变更 `commit_id`。
    pub rev: String,
    /// 正在拆分的文件绝对路径。
    pub path: PathBuf,
    /// 父版本内容。
    pub old_text: String,
    /// 当前版本内容。
    pub new_text: String,
    /// 计算出的全部差异块。
    pub hunks: Vec<JjSplitHunk>,
    /// 用户勾选准备拆出的差异块序号集合。
    pub selected: HashSet<usize>,
}

/// 后台加载单文件差异块的结果。
struct HunkLoadOutcome {
    root: PathBuf,
    result: Result<JjHunkSplitState, String>,
}

/// JJ 模块的状态。
pub(crate) struct JjState {
    /// 当前 JJ 仓库根目录（包含 `.jj`）；未启用或目录无 `.jj` 时为 `None`。
    pub root: Option<PathBuf>,
    /// 共用的 `jj` 客户端。
    pub tool: SharedJj,
    /// 当前工作副本 `@` 的状态快照。
    pub status: Option<JjStatus>,
    /// 当前 revset 查出的变更列表。
    pub log: Vec<JjChange>,
    /// 与 `log` 一一对应的提交图车道布局（复用 [`winc_core::graph::Graph`]）。
    pub graph: Vec<GraphRow>,
    /// 仓库的书签列表。
    pub bookmarks: Vec<JjBookmark>,
    /// 最近的操作日志列表。
    pub op_log: Vec<JjOpEntry>,
    /// DAG 面板中当前选中的变更（`commit_id`）。
    pub selected: Option<String>,
    /// 当前选中变更的完整详情。
    pub details: Option<JjRevisionDetails>,
    /// 当前选中变更的演化历史。
    pub evolog: Vec<JjEvologEntry>,
    /// 跨版本对比（interdiff）的基准 `commit_id`。
    pub compare_base: Option<String>,
    /// `compare_base` 到 `selected` 的文件级 interdiff。
    pub interdiff: Vec<JjFileChange>,
    /// 最近一次刷新错误信息。
    pub problem: Option<String>,
    /// 后台刷新是否正在运行。
    running: Option<Cancel>,
    /// 后台详情读取是否正在运行。
    details_running: Option<Cancel>,
    /// 刷新期间又收到变更通知时补刷一次。
    again: bool,
    /// 文件监听合并刷新到期时刻。
    pub(super) refresh_due: Option<Instant>,
    /// 侧栏工作副本描述输入框。
    pub description: TextField,
    /// 用户是否手工修改了描述框且尚未提交。
    pub description_dirty: bool,
    /// 侧栏改动列表中被勾选的文件（用于非交互 `jj split`）。
    pub checked_files: HashSet<PathBuf>,
    /// DAG 面板顶部的 revset 输入框。
    pub revset: TextField,
    /// 详情区快速设置书签的输入框。
    pub bookmark_input: TextField,
    /// 块级拆分的提交说明输入框。
    pub split_message: TextField,
    /// 评审笔记输入框。
    pub review_note: TextField,
    /// 当前仓库的本地代码评审数据（持久化于 `.jj/winc-review.json`）。
    pub review: JjReviewStore,
    /// 当前正在查看的块级拆分状态。
    pub hunk_split: Option<JjHunkSplitState>,
    /// 侧栏滚动量（逻辑像素）。
    pub sidebar_scroll: f32,
    /// DAG 列表滚动量（逻辑像素）。
    pub graph_scroll: f32,
    /// 详情区滚动量（逻辑像素）。
    pub details_scroll: f32,
    /// 操作日志滚动量（逻辑像素）。
    pub oplog_scroll: f32,
    /// 底部面板当前主标签。
    pub panel_tab: JjPanelTab,
    /// 底部面板右侧详情子标签。
    pub details_tab: JjDetailsTab,
    /// 底部 JJ 面板是否展开。
    pub panel_open: bool,
    /// 底部 JJ 面板是否最大化。
    pub panel_full: bool,
    /// 底部 JJ 面板自定义高度（逻辑像素）。
    pub panel_height: Option<f32>,
    refresh_tx: Sender<RefreshOutcome>,
    refresh_rx: Receiver<RefreshOutcome>,
    details_tx: Sender<DetailsOutcome>,
    details_rx: Receiver<DetailsOutcome>,
    op_tx: Sender<OpOutcome>,
    op_rx: Receiver<OpOutcome>,
    diff_tx: Sender<diff::JjPreparedDiff>,
    diff_rx: Receiver<diff::JjPreparedDiff>,
    hunk_tx: Sender<HunkLoadOutcome>,
    hunk_rx: Receiver<HunkLoadOutcome>,
}

impl Default for JjState {
    fn default() -> Self {
        let (refresh_tx, refresh_rx) = channel();
        let (details_tx, details_rx) = channel();
        let (op_tx, op_rx) = channel();
        let (diff_tx, diff_rx) = channel();
        let (hunk_tx, hunk_rx) = channel();
        Self {
            root: None,
            tool: SharedJj::default(),
            status: None,
            log: Vec::new(),
            graph: Vec::new(),
            bookmarks: Vec::new(),
            op_log: Vec::new(),
            selected: None,
            details: None,
            evolog: Vec::new(),
            compare_base: None,
            interdiff: Vec::new(),
            problem: None,
            running: None,
            details_running: None,
            again: false,
            refresh_due: None,
            description: TextField::multiline(),
            description_dirty: false,
            checked_files: HashSet::new(),
            revset: TextField::default(),
            bookmark_input: TextField::default(),
            split_message: TextField::default(),
            review_note: TextField::default(),
            review: JjReviewStore::default(),
            hunk_split: None,
            sidebar_scroll: 0.0,
            graph_scroll: 0.0,
            details_scroll: 0.0,
            oplog_scroll: 0.0,
            panel_tab: JjPanelTab::Graph,
            details_tab: JjDetailsTab::Files,
            panel_open: false,
            panel_full: false,
            panel_height: None,
            refresh_tx,
            refresh_rx,
            details_tx,
            details_rx,
            op_tx,
            op_rx,
            diff_tx,
            diff_rx,
            hunk_tx,
            hunk_rx,
        }
    }
}

impl JjState {
    /// 清空当前仓库状态（切换目录或关闭模块时调用）。
    pub(crate) fn clear(&mut self) {
        if let Some(cancel) = self.running.take() {
            cancel.cancel();
        }
        if let Some(cancel) = self.details_running.take() {
            cancel.cancel();
        }
        self.root = None;
        self.status = None;
        self.log.clear();
        self.graph.clear();
        self.bookmarks.clear();
        self.op_log.clear();
        self.selected = None;
        self.details = None;
        self.evolog.clear();
        self.compare_base = None;
        self.interdiff.clear();
        self.problem = None;
        self.again = false;
        self.refresh_due = None;
        self.description.set_text("");
        self.description_dirty = false;
        self.checked_files.clear();
        self.bookmark_input.set_text("");
        self.split_message.set_text("");
        self.review_note.set_text("");
        self.review = JjReviewStore::default();
        self.hunk_split = None;
        self.panel_open = false;
        self.panel_full = false;
    }

    /// 返回当前工作副本的变动文件数（含冲突）。
    pub(crate) fn change_count(&self) -> usize {
        self.status.as_ref().map_or(0, |s| s.files.len())
    }

    /// 返回当前工作副本是否存在冲突。
    pub(crate) fn has_conflict(&self) -> bool {
        self.status
            .as_ref()
            .is_some_and(|s| s.working_copy.conflict || !s.conflicted_files.is_empty())
    }

    /// 返回当前生效的 revset 表达式（输入框优先，否则采用配置默认值）。
    pub(crate) fn active_revset(&self, configured: Option<&str>) -> Option<String> {
        let typed = self.revset.text().trim();
        if !typed.is_empty() {
            return Some(typed.to_owned());
        }
        configured
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
    }

    /// 返回在状态栏显示的简短 JJ 标签（如 `@ tqltvwoy · feat`）。
    pub(crate) fn status_label(&self) -> Option<String> {
        let status = self.status.as_ref()?;
        let (short, _) = status.working_copy.short_change_id();
        let mut label = format!("jj:{short}");
        if let Some(bm) = status.working_copy.bookmarks.first() {
            label.push(' ');
            label.push_str(bm);
        }
        if status.working_copy.conflict {
            label.push_str(" !");
        }
        Some(label)
    }
}

/// 根据变更列表计算 DAG 车道布局。
fn compute_graph(changes: &[JjChange]) -> Vec<GraphRow> {
    let mut graph = Graph::new();
    changes
        .iter()
        .map(|change| graph.push(&change.commit_id, &change.parents))
        .collect()
}

impl App {
    /// JJ 模块是否启用（默认开启；仅在含 `.jj` 的工作区激活）。
    pub(crate) fn jj_enabled(&self) -> bool {
        self.config.jj_enabled.unwrap_or(true)
    }

    /// 检查当前打开的目录是否属于 JJ 仓库；变化时启动后台刷新。
    pub(in crate::app) fn jj_discover(&mut self) {
        if !self.jj_enabled() {
            if self.jj.root.is_some() {
                self.jj.clear();
                if self.panels.sidebar.view == SidebarView::Jj {
                    self.set_sidebar_view(SidebarView::Files);
                }
            }
            return;
        }
        let found = self
            .editor
            .root()
            .and_then(winc_editor::jj::find_root);
        if found == self.jj.root {
            return;
        }
        self.jj.clear();
        self.jj.root = found;
        if let Some(root) = self.jj.root.as_deref() {
            self.jj.review = JjReviewStore::load(root);
            self.jj_refresh(true);
        } else if self.panels.sidebar.view == SidebarView::Jj {
            self.set_sidebar_view(SidebarView::Files);
        }
    }

    /// `jj.path` 变更后重置缓存的客户端并重新刷新。
    pub(in crate::app) fn jj_program_changed(&mut self) {
        self.jj.tool = SharedJj::default();
        self.jj.problem = None;
        if self.jj.root.is_some() {
            self.jj_refresh(true);
        } else if self.jj_enabled() {
            self.jj_discover();
        }
    }

    /// `jj.revset` 变更后重新加载 JJ 变更图。
    pub(in crate::app) fn jj_revset_changed(&mut self) {
        if self.jj.root.is_some() {
            self.jj_refresh(false);
        }
    }

    /// 收到文件系统变化通知后按需合并调度 JJ 刷新。
    pub(in crate::app) fn jj_paths_changed(
        &mut self,
        changes: &winc_editor::Changes,
        _origin: Option<&Path>,
    ) {
        if !self.jj_enabled() {
            return;
        }
        if self.jj.root.is_none() {
            if changes.rescan || changes.jj {
                self.jj_discover();
            }
            return;
        }
        let relevant = changes.rescan || changes.jj || !changes.paths.is_empty();
        if relevant {
            self.jj.refresh_due = Some(Instant::now() + WATCH_COALESCE);
        }
    }

    /// 驱动 JJ 防抖刷新定时器。
    pub(in crate::app) fn jj_coalesce_tick(&mut self, now: Instant) -> Option<Instant> {
        let due = self.jj.refresh_due?;
        if now >= due {
            self.jj.refresh_due = None;
            if self.jj.running.is_some() {
                self.jj.again = true;
            } else {
                // 侧栏或底部面板可见时刷新并快照；不可见时只读检查即可。
                let snapshot = self.jj_sidebar_shown() || self.jj_panel_shown();
                self.jj_refresh(snapshot);
            }
            None
        } else {
            Some(due)
        }
    }

    /// 侧栏是否显示 JJ 视图图标：JJ 模块启用且已打开目录（含未初始化 `.jj` 时，用于一键初始化）。
    pub(crate) fn jj_tab_visible(&self) -> bool {
        self.jj_enabled() && (self.jj.root.is_some() || self.editor.root().is_some())
    }

    /// 切到侧栏 JJ 工作副本视图。
    pub(in crate::app) fn show_jj(&mut self) {
        if !self.jj_enabled() {
            return;
        }
        if self.jj.root.is_none() {
            self.jj_discover();
        }
        if self.jj.root.is_none() && self.editor.root().is_none() {
            self.notify(NoticeKind::Info, t!("jj-sidebar-no-repo"));
            return;
        }
        if !self.panels.sidebar.visible {
            self.toggle_sidebar();
        }
        self.set_sidebar_view(SidebarView::Jj);
        self.set_focus(Focus::JjSidebar);
        if self.jj.root.is_some() {
            self.jj_refresh(true);
        }
        self.request_redraw();
    }

    /// 在当前打开的目录中初始化与 Git 共存的 JJ 仓库（`jj git init --colocate`）。
    pub(in crate::app) fn jj_init_colocate(&mut self) {
        let Some(dir) = self.editor.root().map(Path::to_path_buf) else {
            return;
        };
        let tool = self.jj.tool.clone();
        let shell = self.format.formatter.shell().clone();
        let program = self.config.jj_path.clone();
        let tx = self.jj.op_tx.clone();
        let notice = t!("jj-notice-initialized").to_owned();
        self.spawn_blocking_then(UserEvent::JjUpdated, move || {
            let result = match tool.resolve(&shell, program.as_deref()) {
                Ok(jj) => jj.git_init_colocate(&dir),
                Err(e) => Err(t!("jj-unusable", error = e.to_string())),
            };
            let _ = tx.send(OpOutcome {
                root: dir,
                notice,
                result,
            });
        });
    }

    /// 发起后台刷新：读取 `@` 状态、DAG 日志、书签与操作日志。
    pub(in crate::app) fn jj_refresh(&mut self, snapshot: bool) {
        let Some(root) = self.jj.root.clone() else {
            return;
        };
        if let Some(cancel) = self.jj.running.take() {
            cancel.cancel();
        }
        let cancel = Cancel::default();
        self.jj.running = Some(cancel.clone());
        let tool = self.jj.tool.clone();
        let shell = self.format.formatter.shell().clone();
        let program = self.config.jj_path.clone();
        let revset = self.jj.active_revset(self.config.jj_revset.as_deref());
        let tx = self.jj.refresh_tx.clone();

        self.spawn_blocking_then(UserEvent::JjUpdated, move || {
            let jj = match tool.resolve(&shell, program.as_deref()) {
                Ok(jj) => jj,
                Err(e) => {
                    let msg = t!("jj-unusable", error = e.to_string());
                    let _ = tx.send(RefreshOutcome {
                        root,
                        status: Err(msg.clone()),
                        log: Err(msg.clone()),
                        bookmarks: Err(msg.clone()),
                        op_log: Err(msg),
                    });
                    return;
                }
            };
            // 先执行一次状态读取（按需快照），随后所有辅助查询全部 `--ignore-working-copy`。
            let status = jj.status(&root, snapshot, &cancel);
            let log = jj.log(&root, revset.as_deref(), LOG_LIMIT, &cancel);
            let bookmarks = jj.bookmarks(&root, &cancel);
            let op_log = jj.op_log(&root, OP_LOG_LIMIT, &cancel);
            let _ = tx.send(RefreshOutcome {
                root,
                status,
                log,
                bookmarks,
                op_log,
            });
        });
    }

    /// 在后台加载选中变更的详情、演化日志和可选的跨版本对比（interdiff）。
    pub(in crate::app) fn jj_load_details(&mut self, commit_id: String) {
        let Some(root) = self.jj.root.clone() else {
            return;
        };
        if let Some(cancel) = self.jj.details_running.take() {
            cancel.cancel();
        }
        let cancel = Cancel::default();
        self.jj.details_running = Some(cancel.clone());
        let tool = self.jj.tool.clone();
        let shell = self.format.formatter.shell().clone();
        let program = self.config.jj_path.clone();
        let compare_base = self.jj.compare_base.clone();
        let tx = self.jj.details_tx.clone();

        self.spawn_blocking_then(UserEvent::JjUpdated, move || {
            let jj = match tool.resolve(&shell, program.as_deref()) {
                Ok(jj) => jj,
                Err(e) => {
                    let msg = t!("jj-unusable", error = e.to_string());
                    let _ = tx.send(DetailsOutcome {
                        root,
                        commit_id,
                        details: Err(msg.clone()),
                        evolog: Err(msg),
                        interdiff: None,
                    });
                    return;
                }
            };
            let details = jj.revision_details(&root, &commit_id, &cancel);
            let evolog = jj.evolog(&root, &commit_id, EVOLOG_LIMIT, &cancel);
            let interdiff = compare_base
                .as_deref()
                .filter(|base| *base != commit_id)
                .map(|base| jj.interdiff_files(&root, base, &commit_id, &cancel));
            let _ = tx.send(DetailsOutcome {
                root,
                commit_id,
                details,
                evolog,
                interdiff,
            });
        });
    }

    /// 收集所有 JJ 后台结果并更新界面状态。
    pub(in crate::app) fn poll_jj(&mut self) {
        let mut changed = false;

        while let Ok(outcome) = self.jj.refresh_rx.try_recv() {
            if self.jj.root.as_deref() != Some(outcome.root.as_path()) {
                continue;
            }
            self.jj.running = None;
            changed = true;
            match outcome.status {
                Ok(status) => {
                    self.jj.problem = None;
                    let valid: HashSet<PathBuf> =
                        status.files.iter().map(|f| f.path.clone()).collect();
                    self.jj.checked_files.retain(|p| valid.contains(p));
                    if !self.jj.description_dirty && self.focus != Focus::JjDescription {
                        self.jj.description.set_text(&status.full_description);
                    }
                    self.jj.status = Some(status);
                }
                Err(err) => {
                    self.jj.problem = Some(err);
                }
            }
            if let Ok(log) = outcome.log {
                self.jj.graph = compute_graph(&log);
                self.jj.log = log;
                // 若当前未选中任何变更或旧选中已消失，默认选中工作副本 `@` 或首行。
                let still_exists = self
                    .jj
                    .selected
                    .as_deref()
                    .is_some_and(|id| self.jj.log.iter().any(|c| c.commit_id == id));
                if !still_exists {
                    self.jj.selected = self
                        .jj
                        .log
                        .iter()
                        .find(|c| c.working_copy)
                        .or_else(|| self.jj.log.first())
                        .map(|c| c.commit_id.clone());
                }
            } else if let Err(err) = outcome.log {
                self.jj.problem = Some(err);
            }
            if let Ok(bookmarks) = outcome.bookmarks {
                self.jj.bookmarks = bookmarks;
            }
            if let Ok(ops) = outcome.op_log {
                self.jj.op_log = ops;
            }
            if let Some(selected) = self.jj.selected.clone() {
                self.jj_load_details(selected);
            }
            if self.jj.again {
                self.jj.again = false;
                self.jj_refresh(true);
            }
        }

        while let Ok(outcome) = self.jj.details_rx.try_recv() {
            if self.jj.root.as_deref() != Some(outcome.root.as_path()) {
                continue;
            }
            if self.jj.selected.as_deref() != Some(outcome.commit_id.as_str()) {
                continue;
            }
            self.jj.details_running = None;
            changed = true;
            if let Ok(details) = outcome.details {
                self.jj.details = Some(details);
            }
            if let Ok(evo) = outcome.evolog {
                self.jj.evolog = evo;
            }
            self.jj.interdiff = outcome
                .interdiff
                .and_then(Result::ok)
                .unwrap_or_default();
        }

        while let Ok(outcome) = self.jj.op_rx.try_recv() {
            let matches_current = self.jj.root.as_deref() == Some(outcome.root.as_path())
                || (self.jj.root.is_none()
                    && self.editor.root() == Some(outcome.root.as_path()));
            if !matches_current {
                continue;
            }
            changed = true;
            match outcome.result {
                Ok(_) => {
                    self.notify(NoticeKind::Info, outcome.notice);
                    self.jj.description_dirty = false;
                    if self.jj.root.is_none() {
                        self.jj_discover();
                    } else {
                        self.jj_refresh(true);
                    }
                    // colocated 仓库中 JJ 写操作也会移动 Git HEAD，顺手刷新 Git 状态。
                    if self.git.root.is_some() {
                        self.git_refresh();
                    }
                }
                Err(err) => {
                    self.notify(NoticeKind::Error, err);
                }
            }
        }

        self.poll_jj_diffs(&mut changed);

        while let Ok(outcome) = self.jj.hunk_rx.try_recv() {
            if self.jj.root.as_deref() != Some(outcome.root.as_path()) {
                continue;
            }
            changed = true;
            match outcome.result {
                Ok(state) => {
                    self.jj.hunk_split = Some(state);
                    self.jj.details_tab = JjDetailsTab::Hunks;
                    self.jj.details_scroll = 0.0;
                }
                Err(err) => {
                    self.notify(NoticeKind::Error, err);
                }
            }
        }

        if changed {
            self.relayout();
            self.request_redraw();
        }
    }

    /// 通用后台执行一个 JJ 写操作并在完成后弹出通知与刷新。
    fn run_jj_op(
        &mut self,
        notice: String,
        action: impl FnOnce(&Jj, &Path) -> Result<String, String> + Send + 'static,
    ) {
        let Some(root) = self.jj.root.clone() else {
            return;
        };
        let tool = self.jj.tool.clone();
        let shell = self.format.formatter.shell().clone();
        let program = self.config.jj_path.clone();
        let tx = self.jj.op_tx.clone();
        self.spawn_blocking_then(UserEvent::JjUpdated, move || {
            let result = match tool.resolve(&shell, program.as_deref()) {
                Ok(jj) => action(&jj, &root),
                Err(e) => Err(t!("jj-unusable", error = e.to_string())),
            };
            let _ = tx.send(OpOutcome {
                root,
                notice,
                result,
            });
        });
    }

    /// 保存工作副本 `@` 的描述。
    pub(in crate::app) fn jj_save_description(&mut self) {
        let msg = self.jj.description.text().to_owned();
        self.run_jj_op(t!("jj-notice-described").to_owned(), move |jj, root| {
            jj.describe(root, "@", &msg)
        });
    }

    /// 在 `@`（或指定父提交）上新建变更。
    pub(in crate::app) fn jj_new_change(&mut self, parent: Option<String>) {
        self.run_jj_op(t!("jj-notice-new").to_owned(), move |jj, root| match parent {
            Some(rev) => jj.new_change(root, &[rev.as_str()], None),
            None => jj.new_change(root, &[], None),
        });
    }

    /// 切换工作副本到指定变更。
    pub(in crate::app) fn jj_edit_change(&mut self, rev: String) {
        self.run_jj_op(t!("jj-notice-edited").to_owned(), move |jj, root| {
            jj.edit(root, &rev)
        });
    }

    /// 将指定变更（默认 `@`）压缩到父提交。
    pub(in crate::app) fn jj_squash_change(&mut self, rev: String) {
        self.run_jj_op(t!("jj-notice-squashed").to_owned(), move |jj, root| {
            jj.squash(root, &rev, None, &[])
        });
    }

    /// 将侧栏中已勾选的文件拆分成新变更（`jj split`）。
    pub(in crate::app) fn jj_split_checked(&mut self) {
        let files: Vec<PathBuf> = self.jj.checked_files.iter().cloned().collect();
        if files.is_empty() {
            self.notify(NoticeKind::Info, t!("jj-split-no-files"));
            return;
        }
        let msg = self.jj.description.text().trim().to_owned();
        self.jj.checked_files.clear();
        self.run_jj_op(t!("jj-notice-split").to_owned(), move |jj, root| {
            jj.split_files(root, "@", &msg, &files, false)
        });
    }

    /// 放弃指定变更。
    pub(in crate::app) fn jj_abandon_change(&mut self, rev: String) {
        self.run_jj_op(t!("jj-notice-abandoned").to_owned(), move |jj, root| {
            jj.abandon(root, &rev)
        });
    }

    /// 撤销上一次 JJ 操作（`jj undo`）。
    pub(in crate::app) fn jj_undo(&mut self) {
        self.run_jj_op(t!("jj-notice-undone").to_owned(), |jj, root| jj.undo(root));
    }

    /// 恢复到指定操作 ID（`jj op restore`）。
    pub(in crate::app) fn jj_op_restore(&mut self, op_id: String) {
        let notice = t!("jj-notice-restored", op = op_id.as_str());
        self.run_jj_op(notice, move |jj, root| jj.op_restore(root, &op_id));
    }

    /// 将指定变更变基到 `@`。
    pub(in crate::app) fn jj_rebase_onto_wc(&mut self, rev: String) {
        self.jj_rebase_onto(rev, "@".to_owned(), false);
    }

    /// 将指定变更 `rev` 变基到 `dest`（`include_descendants` 为真时连同所有后代一起变基 `-s`）。
    pub(in crate::app) fn jj_rebase_onto(
        &mut self,
        rev: String,
        dest: String,
        include_descendants: bool,
    ) {
        self.run_jj_op(t!("jj-notice-rebased").to_owned(), move |jj, root| {
            jj.rebase(root, &rev, &dest, include_descendants)
        });
    }

    /// 返回当前正在拖拽的 DAG 变更信息：（源下标、短 change ID、当前悬停目标下标）。
    pub(crate) fn jj_drag_state(&self) -> Option<(usize, &str, Option<usize>)> {
        match self.pointer.drag {
            crate::app::Drag::JjChange {
                index,
                moving: true,
                target,
                ..
            } => {
                let short = self.jj.log.get(index)?.short_change_id().0;
                Some((index, short, target))
            }
            _ => None,
        }
    }

    /// 在后台加载选中变更中第 `file_index` 个文件的差异块，进入块级拆分视图。
    pub(in crate::app) fn jj_open_file_hunks(&mut self, file_index: usize) {
        let Some(root) = self.jj.root.clone() else {
            return;
        };
        let Some(details) = self.jj.details.clone() else {
            return;
        };
        let Some(file) = details.files.get(file_index).cloned() else {
            return;
        };
        let rev = details.change.commit_id.clone();
        let parent = details.change.parents.first().cloned();
        let is_wc = details.change.working_copy;
        let path = file.path.clone();
        let from_path = file.from.clone().unwrap_or_else(|| path.clone());
        let tool = self.jj.tool.clone();
        let shell = self.format.formatter.shell().clone();
        let program = self.config.jj_path.clone();
        let tx = self.jj.hunk_tx.clone();

        self.spawn_blocking_then(UserEvent::JjUpdated, move || {
            let cancel = Cancel::default();
            let result = (|| -> Result<JjHunkSplitState, String> {
                let jj = tool
                    .resolve(&shell, program.as_deref())
                    .map_err(|e| t!("jj-unusable", error = e.to_string()))?;
                let old_bytes = match parent.as_deref() {
                    Some(p) => jj.file_content(&root, p, &from_path, &cancel)?,
                    None => None,
                };
                let new_bytes = if is_wc {
                    match winc_backend::fs::read(&path) {
                        Ok(b) => Some(b),
                        Err(_) => jj.file_content(&root, &rev, &path, &cancel)?,
                    }
                } else {
                    jj.file_content(&root, &rev, &path, &cancel)?
                };
                let old_text = old_bytes
                    .map(|b| String::from_utf8_lossy(&b).into_owned())
                    .unwrap_or_default();
                let new_text = new_bytes
                    .map(|b| String::from_utf8_lossy(&b).into_owned())
                    .unwrap_or_default();
                let hunks = compute_file_hunks(&old_text, &new_text);
                let mut selected = HashSet::new();
                if !hunks.is_empty() {
                    selected.insert(0);
                }
                Ok(JjHunkSplitState {
                    rev,
                    path,
                    old_text,
                    new_text,
                    hunks,
                    selected,
                })
            })();
            let _ = tx.send(HunkLoadOutcome { root, result });
        });
    }

    /// 执行块级拆分：按勾选的差异块生成中间版本并调用非交互 `jj split -i`。
    pub(in crate::app) fn jj_apply_hunk_split(&mut self, parallel: bool) {
        let Some(state) = self.jj.hunk_split.clone() else {
            return;
        };
        if state.selected.is_empty() {
            self.notify(NoticeKind::Info, t!("jj-hunk-split-no-hunks"));
            return;
        }
        let mut indices: Vec<usize> = state.selected.iter().copied().collect();
        indices.sort_unstable();
        let selected_text = apply_selected_hunks(&state.old_text, &state.new_text, &indices);
        let msg = self.jj.split_message.text().trim().to_owned();
        self.jj.split_message.set_text("");
        self.jj.hunk_split = None;
        self.jj.details_tab = JjDetailsTab::Files;
        self.run_jj_op(t!("jj-notice-hunk-split").to_owned(), move |jj, root| {
            jj.split_file_hunks(root, &state.rev, &state.path, &selected_text, &msg, parallel)
        });
    }

    /// 计算路径相对当前 JJ 仓库根目录的规范 `/` 路径。
    pub(crate) fn jj_rel_path(&self, path: &Path) -> String {
        if let Some(root) = self.jj.root.as_deref()
            && let Ok(rel) = path.strip_prefix(root)
        {
            return rel.to_string_lossy().replace('\\', "/");
        }
        winc_editor::display_name(path).into_owned()
    }

    /// 切换选中变更中第 `file_index` 个文件的审阅完成状态并持久化。
    pub(in crate::app) fn jj_toggle_file_review(&mut self, file_index: usize) {
        let Some(root) = self.jj.root.clone() else {
            return;
        };
        let Some(details) = self.jj.details.as_ref() else {
            return;
        };
        let Some(file) = details.files.get(file_index) else {
            return;
        };
        let change_id = details.change.change_id.clone();
        let commit_id = details.change.commit_id.clone();
        let rel = self.jj_rel_path(&file.path);
        self.jj.review.toggle_reviewed(&change_id, &rel, &commit_id);
        let _ = self.jj.review.save(&root);
        self.request_redraw();
    }

    /// 添加一条锚定到当前变更的评审笔记（支持 `path:line 正文` 前缀，否则自动锚定到当前编辑文件与光标行）。
    pub(in crate::app) fn jj_add_review_note(&mut self) {
        let Some(root) = self.jj.root.clone() else {
            return;
        };
        let Some(details) = self.jj.details.as_ref() else {
            return;
        };
        let raw = self.jj.review_note.text().trim().to_owned();
        if raw.is_empty() {
            return;
        }
        let change_id = details.change.change_id.clone();
        let (rel_path, line, body) = self.parse_review_note_input(&raw, details);
        self.jj.review.add_note(&change_id, &rel_path, line, &body);
        self.jj.review_note.set_text("");
        let _ = self.jj.review.save(&root);
        self.request_redraw();
    }

    fn parse_review_note_input(
        &self,
        raw: &str,
        details: &JjRevisionDetails,
    ) -> (String, usize, String) {
        // 支持 `src/main.rs:42 note text` 显式锚定写法。
        if let Some((head, rest)) = raw.split_once(char::is_whitespace)
            && let Some((path, line_str)) = head.rsplit_once(':')
            && !path.is_empty()
            && let Ok(line) = line_str.parse::<usize>()
        {
            return (path.to_owned(), line, rest.trim().to_owned());
        }
        // 否则自动锚定到当前活动编辑文档及光标所在行。
        if let Some(doc) = self.editor.active()
            && let Some(path) = doc.path.as_deref()
        {
            let (line, _) = doc.text().pos_to_line_col(doc.selection.head);
            return (self.jj_rel_path(path), line + 1, raw.to_owned());
        }
        let fallback = details
            .files
            .first()
            .map(|f| self.jj_rel_path(&f.path))
            .unwrap_or_default();
        (fallback, 0, raw.to_owned())
    }

    /// 切换指定评审笔记的已解决状态并持久化。
    pub(in crate::app) fn jj_toggle_review_note(&mut self, id: u64) {
        let Some(root) = self.jj.root.clone() else {
            return;
        };
        let Some(change_id) = self.jj.details.as_ref().map(|d| d.change.change_id.clone()) else {
            return;
        };
        if self.jj.review.toggle_note_resolved(&change_id, id) {
            let _ = self.jj.review.save(&root);
            self.request_redraw();
        }
    }

    /// 删除指定评审笔记并持久化。
    pub(in crate::app) fn jj_delete_review_note(&mut self, id: u64) {
        let Some(root) = self.jj.root.clone() else {
            return;
        };
        let Some(change_id) = self.jj.details.as_ref().map(|d| d.change.change_id.clone()) else {
            return;
        };
        if self.jj.review.delete_note(&change_id, id) {
            let _ = self.jj.review.save(&root);
            self.request_redraw();
        }
    }

    /// 点击评审笔记后在编辑区打开对应文件并跳转到锚定行号。
    pub(in crate::app) fn jj_jump_to_review_note(&mut self, id: u64) {
        let Some(root) = self.jj.root.clone() else {
            return;
        };
        let Some(change_id) = self.jj.details.as_ref().map(|d| d.change.change_id.clone()) else {
            return;
        };
        let Some(note) = self
            .jj
            .review
            .notes_for(&change_id)
            .iter()
            .find(|n| n.id == id)
            .cloned()
        else {
            return;
        };
        if note.rel_path.is_empty() {
            return;
        }
        let full = root.join(&note.rel_path);
        self.open_path(&full);
        if note.line > 0 {
            self.goto_line(&note.line.to_string());
        }
        self.set_focus(Focus::Editor);
    }

    /// 将书签设置或移动到指定变更。
    pub(in crate::app) fn jj_set_bookmark(&mut self, name: String, rev: String) {
        let trimmed = name.trim().to_owned();
        if trimmed.is_empty() {
            self.notify(NoticeKind::Info, t!("jj-bookmark-empty"));
            return;
        }
        let notice = t!("jj-notice-bookmark-set", name = trimmed.as_str());
        self.jj.bookmark_input.set_text("");
        self.run_jj_op(notice, move |jj, root| jj.bookmark_set(root, &trimmed, &rev));
    }

    /// 删除本地书签。
    pub(in crate::app) fn jj_delete_bookmark(&mut self, name: String) {
        let notice = t!("jj-notice-bookmark-deleted", name = name.as_str());
        self.run_jj_op(notice, move |jj, root| jj.bookmark_delete(root, &name));
    }

    /// 执行 `jj git fetch`。
    pub(in crate::app) fn jj_fetch(&mut self) {
        self.run_jj_op(t!("jj-notice-fetched").to_owned(), |jj, root| {
            jj.git_fetch(root)
        });
    }

    /// 执行 `jj git push`（指定书签或全部已跟踪书签）。
    pub(in crate::app) fn jj_push(&mut self, bookmark: Option<String>) {
        self.run_jj_op(t!("jj-notice-pushed").to_owned(), move |jj, root| {
            jj.git_push(root, bookmark.as_deref())
        });
    }

    /// 在 DAG 中选中第 `index` 行变更并加载详情。
    pub(in crate::app) fn jj_select_index(&mut self, index: usize) {
        let Some(change) = self.jj.log.get(index) else {
            return;
        };
        let id = change.commit_id.clone();
        if self.jj.selected.as_deref() == Some(id.as_str()) {
            return;
        }
        self.jj.selected = Some(id.clone());
        self.jj.details_scroll = 0.0;
        self.jj_load_details(id);
        self.request_redraw();
    }

    /// 处理侧栏 JJ 视图中的点击事件。
    pub(in crate::app) fn press_jj_sidebar(&mut self, hit: JjSidebarHit) {
        match hit {
            JjSidebarHit::InitColocate => self.jj_init_colocate(),
            JjSidebarHit::Refresh => self.jj_refresh(true),
            JjSidebarHit::TogglePanel => self.toggle_jj_panel(),
            JjSidebarHit::NewChange => self.jj_new_change(None),
            JjSidebarHit::Undo => self.jj_undo(),
            JjSidebarHit::Fetch => self.jj_fetch(),
            JjSidebarHit::Push => self.jj_push(None),
            JjSidebarHit::DescriptionField => self.set_focus(Focus::JjDescription),
            JjSidebarHit::SaveDescription => self.jj_save_description(),
            JjSidebarHit::ActionSquash => self.jj_squash_change("@".into()),
            JjSidebarHit::ActionSplit => self.jj_split_checked(),
            JjSidebarHit::ActionAbandon => self.jj_abandon_change("@".into()),
            JjSidebarHit::FileCheck(i) => {
                if let Some(file) = self.jj.status.as_ref().and_then(|s| s.files.get(i)) {
                    let path = file.path.clone();
                    if !self.jj.checked_files.remove(&path) {
                        self.jj.checked_files.insert(path);
                    }
                }
            }
            JjSidebarHit::FileRow(i) => {
                if let Some(file) = self
                    .jj
                    .status
                    .as_ref()
                    .and_then(|s| s.files.get(i))
                    .cloned()
                {
                    self.open_jj_working_copy_diff(&file);
                }
            }
            JjSidebarHit::BookmarkRow(i) => {
                if let Some(bm) = self.jj.bookmarks.get(i).cloned() {
                    self.set_jj_panel_open(true);
                    self.jj.panel_tab = JjPanelTab::Graph;
                    if let Some(pos) = self
                        .jj
                        .log
                        .iter()
                        .position(|c| c.commit_id.starts_with(&bm.commit_id))
                    {
                        self.jj_select_index(pos);
                    }
                }
            }
            JjSidebarHit::BookmarkPush(i) => {
                if let Some(bm) = self.jj.bookmarks.get(i) {
                    self.jj_push(Some(bm.name.clone()));
                }
            }
            JjSidebarHit::BookmarkDelete(i) => {
                if let Some(bm) = self.jj.bookmarks.get(i) {
                    self.jj_delete_bookmark(bm.name.clone());
                }
            }
        }
        self.request_redraw();
    }

    /// 处理底部 JJ 面板中的点击事件。
    pub(in crate::app) fn press_jj_panel(&mut self, hit: JjPanelHit) {
        match hit {
            JjPanelHit::Tab(tab) => {
                self.jj.panel_tab = tab;
                self.set_focus(Focus::JjPanel);
            }
            JjPanelHit::Preset(preset) => {
                self.jj.revset.set_text(preset.expr());
                self.jj_refresh(false);
                self.set_focus(Focus::JjPanel);
            }
            JjPanelHit::RevsetField => {
                self.set_focus(Focus::JjRevset);
            }
            JjPanelHit::Refresh => self.jj_refresh(true),
            JjPanelHit::NewChange => self.jj_new_change(None),
            JjPanelHit::Undo => self.jj_undo(),
            JjPanelHit::Fetch => self.jj_fetch(),
            JjPanelHit::Push => self.jj_push(None),
            JjPanelHit::Maximize => self.toggle_jj_panel_full(),
            JjPanelHit::Hide => self.hide_jj_panel(),
            JjPanelHit::Divider => {}
            JjPanelHit::Body => self.set_focus(Focus::JjPanel),
            JjPanelHit::ChangeRow(i) => {
                self.set_focus(Focus::JjPanel);
                self.jj_select_index(i);
            }
            JjPanelHit::DetailsTab(tab) => {
                self.jj.details_tab = tab;
                self.jj.details_scroll = 0.0;
            }
            JjPanelHit::DetailEdit => {
                if let Some(id) = self.jj.selected.clone() {
                    self.jj_edit_change(id);
                }
            }
            JjPanelHit::DetailNewChild => {
                if let Some(id) = self.jj.selected.clone() {
                    self.jj_new_change(Some(id));
                }
            }
            JjPanelHit::DetailSquash => {
                if let Some(id) = self.jj.selected.clone() {
                    self.jj_squash_change(id);
                }
            }
            JjPanelHit::DetailRebaseOntoWc => {
                if let Some(id) = self.jj.selected.clone() {
                    self.jj_rebase_onto_wc(id);
                }
            }
            JjPanelHit::DetailAbandon => {
                if let Some(id) = self.jj.selected.clone() {
                    self.jj_abandon_change(id);
                }
            }
            JjPanelHit::DetailSetCompareBase => {
                if let Some(id) = self.jj.selected.clone() {
                    self.jj.compare_base = Some(id.clone());
                    self.jj_load_details(id);
                }
            }
            JjPanelHit::DetailClearCompare => {
                self.jj.compare_base = None;
                self.jj.interdiff.clear();
                if self.jj.details_tab == JjDetailsTab::Interdiff {
                    self.jj.details_tab = JjDetailsTab::Files;
                }
            }
            JjPanelHit::DetailBookmarkField => {
                self.set_focus(Focus::JjBookmark);
            }
            JjPanelHit::DetailSetBookmark => {
                if let Some(id) = self.jj.selected.clone() {
                    let name = self.jj.bookmark_input.text().to_owned();
                    self.jj_set_bookmark(name, id);
                }
            }
            JjPanelHit::DetailFileRow(i) => {
                if let Some(details) = self.jj.details.clone()
                    && let Some(file) = details.files.get(i)
                {
                    let parent = details.change.parents.first().cloned();
                    self.open_jj_revision_diff(parent, details.change.commit_id, file);
                }
            }
            JjPanelHit::FileReviewToggle(i) => self.jj_toggle_file_review(i),
            JjPanelHit::FileOpenHunks(i) => self.jj_open_file_hunks(i),
            JjPanelHit::HunkToggle(idx) => {
                if let Some(state) = self.jj.hunk_split.as_mut()
                    && !state.selected.remove(&idx)
                {
                    state.selected.insert(idx);
                }
            }
            JjPanelHit::HunkMessageField => self.set_focus(Focus::JjSplitMessage),
            JjPanelHit::HunkApply(parallel) => self.jj_apply_hunk_split(parallel),
            JjPanelHit::ReviewNoteField => self.set_focus(Focus::JjReviewNote),
            JjPanelHit::ReviewAddNote => self.jj_add_review_note(),
            JjPanelHit::ReviewNoteResolve(id) => self.jj_toggle_review_note(id),
            JjPanelHit::ReviewNoteDelete(id) => self.jj_delete_review_note(id),
            JjPanelHit::ReviewNoteJump(id) => self.jj_jump_to_review_note(id),
            JjPanelHit::InterdiffFileRow(i) => {
                if let (Some(base), Some(target), Some(file)) = (
                    self.jj.compare_base.clone(),
                    self.jj.selected.clone(),
                    self.jj.interdiff.get(i).cloned(),
                ) {
                    self.open_jj_revision_diff(Some(base), target, &file);
                }
            }
            JjPanelHit::EvologRow(i) => {
                if let (Some(entry), Some(selected)) =
                    (self.jj.evolog.get(i).cloned(), self.jj.selected.clone())
                {
                    self.jj.compare_base = Some(entry.commit_id);
                    self.jj.details_tab = JjDetailsTab::Interdiff;
                    self.jj_load_details(selected);
                }
            }
            JjPanelHit::OpRow(_) => {
                self.set_focus(Focus::JjPanel);
            }
            JjPanelHit::OpRestore(i) => {
                if let Some(entry) = self.jj.op_log.get(i) {
                    self.jj_op_restore(entry.id.clone());
                }
            }
        }
        self.request_redraw();
    }

    /// 处理 JJ 面板获焦时的键盘导航（`j`/`k`/上下方向键、`n` 新建、`e` 编辑、`s` 压缩、`u` 撤销、`r` 刷新、`Esc` 隐藏）。
    pub(in crate::app) fn jj_panel_key(&mut self, key: &Key) {
        match key {
            Key::Named(NamedKey::ArrowDown) => self.jj_step_selection(1),
            Key::Named(NamedKey::ArrowUp) => self.jj_step_selection(-1),
            Key::Named(NamedKey::Escape) => self.hide_jj_panel(),
            Key::Character(c) => match c.as_str() {
                "j" => self.jj_step_selection(1),
                "k" => self.jj_step_selection(-1),
                "r" => self.jj_refresh(true),
                "n" => self.jj_new_change(self.jj.selected.clone()),
                "e" => {
                    if let Some(id) = self.jj.selected.clone() {
                        self.jj_edit_change(id);
                    }
                }
                "s" => {
                    if let Some(id) = self.jj.selected.clone() {
                        self.jj_squash_change(id);
                    }
                }
                "u" => self.jj_undo(),
                "/" => self.set_focus(Focus::JjRevset),
                _ => {}
            },
            _ => {}
        }
    }

    fn jj_step_selection(&mut self, delta: isize) {
        if self.jj.log.is_empty() {
            return;
        }
        let current = self
            .jj
            .selected
            .as_deref()
            .and_then(|id| self.jj.log.iter().position(|c| c.commit_id == id))
            .unwrap_or(0);
        let next = (current as isize + delta).clamp(0, self.jj.log.len() as isize - 1) as usize;
        self.jj_select_index(next);
    }
}
