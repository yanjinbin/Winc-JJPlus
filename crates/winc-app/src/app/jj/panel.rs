//! JJ 面板的停靠、高度调整、显示开关与滚动边界。
//!
//! 面板位于窗口底部，与 [`crate::app::git::panel`] 共存：大屏下可同时展示，高度不足时打开
//! JJ 面板自动收起 Git 面板，保证编辑区始终留出足够高度。

use cpui_render::Rect;
use winc_layout::SidebarView;
use winc_theme::{ISLAND_GAP, ISLAND_MARGIN};

use crate::app::{App, Focus};

/// JJ 面板标题行高度（逻辑像素），与 Git 面板、终端面板一致。
pub(crate) const PANEL_HEADER: f32 = 32.0;
/// JJ 面板默认高度（逻辑像素）。
const DEFAULT_HEIGHT: f32 = 340.0;
/// JJ 面板最矮高度（逻辑像素）。
pub(crate) const MIN_HEIGHT: f32 = 200.0;
/// 编辑区保留的最小高度（逻辑像素）。
const EDITOR_MIN: f32 = crate::app::terminal::EDITOR_MIN;

impl App {
    /// 侧栏当前是否显示 JJ 工作副本视图。
    pub(crate) fn jj_sidebar_shown(&self) -> bool {
        self.panels.sidebar.visible
            && self.panels.sidebar.view == SidebarView::Jj
            && self.jj.root.is_some()
    }

    /// 状态栏是否显示 JJ 面板切换按钮。
    pub(crate) fn jj_panel_button(&self) -> bool {
        self.jj_enabled() && self.jj.root.is_some()
    }

    /// 底部 JJ 面板当前是否可见。
    pub(crate) fn jj_panel_shown(&self) -> bool {
        self.jj.panel_open && self.jj.root.is_some() && self.layout.jj_panel.h > 0.0
    }

    /// (`x`, `y`) 是否落在可见的 JJ 面板内。
    pub(in crate::app) fn in_jj_panel(&self, x: f32, y: f32) -> bool {
        self.jj_panel_shown() && self.layout.jj_panel.contains(x, y)
    }

    /// 打开或关闭底部 JJ 面板。
    pub(in crate::app) fn set_jj_panel_open(&mut self, open: bool) {
        if open {
            if !self.jj_enabled() {
                return;
            }
            if self.jj.root.is_none() {
                self.jj_discover();
            }
            if self.jj.root.is_none() {
                self.notify(
                    crate::app::NoticeKind::Info,
                    winc_i18n::t!("jj-sidebar-no-repo"),
                );
                return;
            }
            // 若同时打开 Git 面板会导致编辑区空间不足，先平滑收起 Git 面板，确保互不挤压。
            let needed = self.jj.panel_height.unwrap_or(DEFAULT_HEIGHT) + ISLAND_GAP + EDITOR_MIN;
            if self.git_panel_shown() && self.layout.editor.h < needed {
                self.hide_git_panel();
            }
            self.jj.panel_open = true;
            self.jj_refresh(true);
        } else {
            self.jj.panel_open = false;
            self.jj.panel_full = false;
            if matches!(
                self.focus,
                Focus::JjPanel
                    | Focus::JjRevset
                    | Focus::JjBookmark
                    | Focus::JjSplitMessage
                    | Focus::JjReviewNote
            ) {
                self.set_focus(Focus::Editor);
            }
        }
        self.relayout();
        self.request_redraw();
    }

    /// 切换底部 JJ 面板显示状态。
    pub(in crate::app) fn toggle_jj_panel(&mut self) {
        if self.jj.panel_open {
            self.hide_jj_panel();
        } else {
            self.set_jj_panel_open(true);
            self.set_focus(Focus::JjPanel);
        }
    }

    /// 状态栏 JJ 面板开关按钮的点击处理。
    pub(in crate::app) fn click_jj_panel_button(&mut self) {
        self.toggle_jj_panel();
    }

    /// 隐藏底部 JJ 面板。
    pub(in crate::app) fn hide_jj_panel(&mut self) {
        self.set_jj_panel_open(false);
    }

    /// 切换底部 JJ 面板最大化/还原。
    pub(in crate::app) fn toggle_jj_panel_full(&mut self) {
        self.jj.panel_full = !self.jj.panel_full;
        self.relayout();
        self.request_redraw();
    }

    /// 拖动 JJ 面板上沿调整高度。
    pub(in crate::app) fn drag_jj_panel(&mut self, wanted: f32) {
        let panel = self.layout.jj_panel;
        let room = panel.bottom() - self.layout.editor.y - EDITOR_MIN - ISLAND_GAP;
        let h = wanted.clamp(MIN_HEIGHT, room.max(MIN_HEIGHT));
        self.jj.panel_height = Some(h.round());
        self.relayout();
        self.request_redraw();
    }

    /// 恢复 JJ 面板默认高度。
    pub(in crate::app) fn reset_jj_panel_height(&mut self) {
        self.jj.panel_height = None;
        self.relayout();
        self.request_redraw();
    }

    /// 排版时放置底部 JJ 面板（紧随 `place_git_panel` 调用）。
    pub(in crate::app) fn place_jj_panel(&mut self) {
        let shown = self.jj.panel_open && self.jj.root.is_some();
        let full = self.jj.panel_full;
        let height = self.jj.panel_height.unwrap_or(DEFAULT_HEIGHT);
        let l = &mut self.layout;
        l.jj_panel = Rect::default();
        l.jj_divider = Rect::default();
        if !shown {
            return;
        }
        let (left, right) = (ISLAND_MARGIN, l.window.right() - ISLAND_MARGIN);
        let bottom = l.editor.bottom();
        if full {
            let top = l.top_bar.bottom();
            l.jj_panel = Rect::new(left, top, right - left, bottom - top);
            return;
        }
        let room = l.editor.h - EDITOR_MIN - ISLAND_GAP;
        if room < MIN_HEIGHT {
            return;
        }
        let h = height.clamp(MIN_HEIGHT, room);
        let cut = (h + ISLAND_GAP).round();
        for rect in [
            &mut l.editor,
            &mut l.gutter,
            &mut l.text,
            &mut l.sidebar,
            &mut l.tree,
            &mut l.splitter,
        ] {
            rect.h = (rect.h - cut).max(0.0);
        }
        l.jj_panel = Rect::new(left, bottom - cut + ISLAND_GAP, right - left, h);
        l.jj_divider = Rect::new(left, bottom - cut, right - left, ISLAND_GAP);
    }
}
