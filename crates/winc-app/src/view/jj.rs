//! Jujutsu (`jj`) 界面绘制：侧栏工作副本视图（`@`）与窗口底部可停靠的 DAG / 操作日志面板。

use std::path::Path;

use cpui_render::{Font, Stroke};
use winc_core::graph::GraphRow;
use winc_editor::jj::{JjChange, JjFileChange, JjFileStatus, JjHunkLine};
use winc_i18n::t;

use crate::app::jj::panel::PANEL_HEADER;
use crate::app::jj::{JjDetailsTab, JjPanelHit, JjPanelTab, JjRevsetPreset, JjSidebarHit};
use crate::app::{Focus, Hover};
use crate::view::workspace::panel::over;
use crate::view::*;

/// 工具按钮尺寸（逻辑像素）。
const BTN: f32 = 24.0;
/// 列表行高（逻辑像素）。
const ROW_H: f32 = 24.0;
/// 按钮与徽章之间的间距（逻辑像素）。
const GAP: f32 = 4.0;
/// DAG 车道间距（逻辑像素）。
const LANE: f32 = 12.0;
/// DAG 最多绘制的车道数。
const MAX_LANES: usize = 8;

/// 返回 JJ 文件状态对应的主题色。
fn status_color(p: &Palette, status: JjFileStatus) -> Color {
    match status {
        JjFileStatus::Added | JjFileStatus::Copied => p.git_added,
        JjFileStatus::Modified | JjFileStatus::Renamed => p.git_modified,
        JjFileStatus::Deleted => p.git_deleted,
        JjFileStatus::Conflicted => p.error,
    }
}

/// 返回相对于仓库根目录的可读路径文本。
fn rel_display(root: Option<&Path>, path: &Path) -> String {
    if let Some(root) = root
        && let Ok(rel) = path.strip_prefix(root)
    {
        return rel.to_string_lossy().into_owned();
    }
    winc_editor::display_name(path).into_owned()
}

/// 绘制一个带文字的小按钮胶囊，返回是否悬停并记录命中区域。
#[allow(clippy::too_many_arguments)]
fn draw_pill_button<H: Copy + PartialEq>(
    app: &App,
    frame: &mut Frame<'_>,
    rect: Rect,
    text: &str,
    active: bool,
    hovered: bool,
    accent: bool,
    clip: Rect,
    hits: &mut Vec<(Rect, H)>,
    hit: H,
) {
    let p = &*app.palette;
    let bg = if accent {
        if hovered {
            over(p.accent, Color::hex(0xFFFFFF).alpha(0.12))
        } else {
            p.accent
        }
    } else if active {
        p.selected_inactive
    } else if hovered {
        p.hover
    } else {
        over(p.editor_bg, p.hover.alpha(0.45))
    };
    frame.rect_clipped(rect, RADIUS_ROW, bg, clip);
    let fg = if accent {
        Color::hex(0xFFFFFF)
    } else if active || hovered {
        p.text
    } else {
        p.text_muted
    };
    let size = app.fonts.ui_small;
    let w = frame.measure(Font::ui(size), text);
    let tx = rect.x + ((rect.w - w) / 2.0).max(4.0);
    let label = ellipsize(frame, text, size, (rect.w - 8.0).max(0.0));
    ui_text_small(frame, app, tx, rect, &label, fg, rect.intersect(clip));
    hits.push((rect.intersect(clip), hit));
}

/// 绘制一个带高亮唯一前缀的 JJ change ID（前 `prefix_len` 个字符使用强调色）。
fn draw_change_id(
    app: &App,
    frame: &mut Frame<'_>,
    x: f32,
    row: Rect,
    change: &JjChange,
    clip: Rect,
) -> f32 {
    let p = &*app.palette;
    let (short, prefix_len) = change.short_change_id();
    let (prefix, rest) = short.split_at(prefix_len.min(short.len()));
    let x1 = ui_text_small(frame, app, x, row, prefix, p.accent, clip);
    if !rest.is_empty() {
        ui_text_small(frame, app, x1, row, rest, p.text_dim, clip)
    } else {
        x1
    }
}

/// 绘制侧栏 JJ 工作副本视图，返回有焦点的描述输入框的光标矩形（供输入法候选框定位）。
pub(in crate::view) fn draw_jj_sidebar(app: &mut App, frame: &mut Frame<'_>) -> Option<Rect> {
    let header = app.layout.sidebar_header;
    let sidebar = app.layout.sidebar;
    let p_bg = app.palette.sidebar_bg;

    let mut hits: Vec<(Rect, JjSidebarHit)> = Vec::new();
    let tools = [
        JjSidebarHit::Refresh,
        JjSidebarHit::TogglePanel,
        JjSidebarHit::NewChange,
        JjSidebarHit::Undo,
    ];
    let right_edge = header.right() - 8.0;
    let tools_left = right_edge - tools.len() as f32 * BTN;
    let bar = workspace::sidebar::ContextBar::new(app, frame);
    workspace::sidebar::draw_context_bar(app, frame, &bar, tools_left - 4.0);

    // 侧栏顶部工具按钮。
    {
        let p = &*app.palette;
        let ty = header.y + (header.h - BTN) / 2.0;
        for (i, hit) in tools.into_iter().enumerate() {
            let rect = Rect::new(tools_left + i as f32 * BTN, ty, BTN, BTN);
            let hovered = app.pointer.hover == Hover::JjSidebar(hit);
            let on = hit == JjSidebarHit::TogglePanel && app.jj_panel_shown();
            draw_button(frame, p, rect, header, hovered, on);
            let color = if hovered || on { p.text } else { p.text_muted };
            let c = center(rect);
            match hit {
                JjSidebarHit::Refresh => icons::refresh(frame, c, color, header),
                JjSidebarHit::TogglePanel => icons::jj(frame, c, 0.9, color, header),
                JjSidebarHit::NewChange => icons::plus(frame, c, 10.0, color, header),
                JjSidebarHit::Undo => icons::collapse(frame, c, icons::Direction::Left, color, header),
                _ => {}
            }
            hits.push((rect, hit));
        }
    }

    let body = Rect::new(
        sidebar.x,
        header.bottom(),
        sidebar.w,
        (sidebar.bottom() - header.bottom()).max(0.0),
    );
    if body.h <= 0.0 {
        app.hits.jj_sidebar = hits;
        return None;
    }

    let left = body.x + 10.0;
    let width = (body.w - 20.0).max(0.0);
    let mut y = body.y + 8.0;

    if app.jj.root.is_none() {
        let p = &*app.palette;
        let row = Rect::new(left, y, width, ROW_H);
        ui_text_small(frame, app, left, row, t!("jj-sidebar-no-repo"), p.text_dim, body);
        if app.editor.root().is_some() {
            let btn = Rect::new(left, y + ROW_H + 8.0, width, 26.0);
            draw_pill_button(
                app,
                frame,
                btn,
                t!("jj-sidebar-init-colocate"),
                false,
                app.pointer.hover == Hover::JjSidebar(JjSidebarHit::InitColocate),
                true,
                body,
                &mut hits,
                JjSidebarHit::InitColocate,
            );
        }
        app.hits.jj_sidebar = hits;
        return None;
    }

    // 顶部工作副本摘要行：`@` change_id + 书签/状态徽标。
    if let Some(status) = app.jj.status.clone() {
        let p = &*app.palette;
        let row = Rect::new(left, y, width, 20.0);
        let mut x = ui_text_small(frame, app, left, row, "@ ", p.accent, body);
        x = draw_change_id(app, frame, x, row, &status.working_copy, body) + 6.0;
        let commit = status.working_copy.short_commit_id();
        x = ui_text_small(frame, app, x, row, commit, p.text_dim, body) + 6.0;
        if status.working_copy.conflict {
            x = draw_badge(app, frame, x, row, t!("jj-sidebar-conflict"), p.error, body) + 4.0;
        }
        if status.working_copy.empty {
            x = draw_badge(app, frame, x, row, t!("jj-sidebar-empty"), p.text_dim, body) + 4.0;
        }
        for bm in status.working_copy.bookmarks.iter().take(2) {
            x = draw_badge(app, frame, x, row, bm, p.accent, body) + 4.0;
        }
        let _ = x;
        y += 24.0;
    } else if let Some(err) = app.jj.problem.clone() {
        let p = &*app.palette;
        let row = Rect::new(left, y, width, 20.0);
        let txt = ellipsize(frame, &err, app.fonts.ui_small, width);
        ui_text_small(frame, app, left, row, &txt, p.error, body);
        y += 24.0;
    }

    // 工作副本描述输入框。
    let desc_box = Rect::new(left, y, width, 64.0);
    let desc_focused = app.focus == Focus::JjDescription;
    field_box(app, frame, desc_box, p_bg, desc_focused, false);
    hits.push((desc_box.intersect(body), JjSidebarHit::DescriptionField));
    let text_area = desc_box.inset(6.0, 5.0);
    let mut field = std::mem::take(&mut app.jj.description);
    let wrap = wrap_ui_area(app, frame, text_area.w, &mut field, desc_focused);
    let caret = draw_ui_area(
        app,
        frame,
        text_area,
        &mut field,
        wrap,
        t!("jj-sidebar-description-placeholder"),
        desc_focused,
    );
    app.jj.description = field;
    y = desc_box.bottom() + 6.0;

    // 快捷操作行 1：Describe（主按钮）+ New + Fetch + Push。
    let btn_h = 24.0;
    let half = ((width - GAP) / 2.0).max(20.0);
    let r_desc = Rect::new(left, y, half, btn_h);
    let r_new = Rect::new(r_desc.right() + GAP, y, width - half - GAP, btn_h);
    draw_pill_button(
        app,
        frame,
        r_desc,
        t!("jj-sidebar-describe"),
        false,
        app.pointer.hover == Hover::JjSidebar(JjSidebarHit::SaveDescription),
        true,
        body,
        &mut hits,
        JjSidebarHit::SaveDescription,
    );
    draw_pill_button(
        app,
        frame,
        r_new,
        t!("jj-sidebar-new"),
        false,
        app.pointer.hover == Hover::JjSidebar(JjSidebarHit::NewChange),
        false,
        body,
        &mut hits,
        JjSidebarHit::NewChange,
    );
    y += btn_h + GAP;

    // 快捷操作行 2：Squash + Split(N) + Abandon。
    let third = ((width - 2.0 * GAP) / 3.0).max(20.0);
    let split_count = app.jj.checked_files.len();
    let split_label = if split_count > 0 {
        format!("{} ({split_count})", t!("jj-sidebar-split"))
    } else {
        t!("jj-sidebar-split").to_owned()
    };
    let row2 = [
        (t!("jj-sidebar-squash"), JjSidebarHit::ActionSquash, false),
        (split_label.as_str(), JjSidebarHit::ActionSplit, split_count > 0),
        (t!("jj-sidebar-abandon"), JjSidebarHit::ActionAbandon, false),
    ];
    for (i, (lbl, hit, active)) in row2.into_iter().enumerate() {
        let rx = left + i as f32 * (third + GAP);
        let rw = if i == 2 { (left + width - rx).max(0.0) } else { third };
        draw_pill_button(
            app,
            frame,
            Rect::new(rx, y, rw, btn_h),
            lbl,
            active,
            app.pointer.hover == Hover::JjSidebar(hit),
            false,
            body,
            &mut hits,
            hit,
        );
    }
    y += btn_h + GAP;

    // 快捷操作行 3：Fetch + Push。
    let r_fetch = Rect::new(left, y, half, btn_h);
    let r_push = Rect::new(r_fetch.right() + GAP, y, width - half - GAP, btn_h);
    draw_pill_button(
        app,
        frame,
        r_fetch,
        t!("jj-sidebar-fetch"),
        false,
        app.pointer.hover == Hover::JjSidebar(JjSidebarHit::Fetch),
        false,
        body,
        &mut hits,
        JjSidebarHit::Fetch,
    );
    draw_pill_button(
        app,
        frame,
        r_push,
        t!("jj-sidebar-push"),
        false,
        app.pointer.hover == Hover::JjSidebar(JjSidebarHit::Push),
        false,
        body,
        &mut hits,
        JjSidebarHit::Push,
    );
    y += btn_h + 10.0;

    // 可滚动的改动文件 + 书签区域。
    let list_clip = Rect::new(body.x, y, body.w, (body.bottom() - y).max(0.0));
    if list_clip.h > 0.0 {
        let p = &*app.palette;
        frame.rect(Rect::new(body.x, y - 1.0, body.w, 1.0), p.separator);

        let files: Vec<JjFileChange> = app
            .jj
            .status
            .as_ref()
            .map(|s| s.files.clone())
            .unwrap_or_default();
        let bookmarks = app.jj.bookmarks.clone();
        let root = app.jj.root.clone();

        let total_rows = 1 + files.len().max(1) + 1 + bookmarks.len().max(1);
        let content_h = total_rows as f32 * ROW_H + 16.0;
        let max_scroll = (content_h - list_clip.h).max(0.0);
        app.jj.sidebar_scroll = app.jj.sidebar_scroll.clamp(0.0, max_scroll);
        let mut cy = list_clip.y + 4.0 - app.jj.sidebar_scroll;

        // 改动文件组标题。
        let files_hdr = Rect::new(left, cy, width, ROW_H);
        if files_hdr.bottom() > list_clip.y && files_hdr.y < list_clip.bottom() {
            let hdr_text = format!("{} ({})", t!("jj-sidebar-files"), files.len());
            ui_text_small(frame, app, left, files_hdr, &hdr_text, p.text_muted, list_clip);
        }
        cy += ROW_H;

        if files.is_empty() {
            let row = Rect::new(left, cy, width, ROW_H);
            if row.bottom() > list_clip.y && row.y < list_clip.bottom() {
                ui_text_small(frame, app, left + 4.0, row, t!("jj-sidebar-empty"), p.text_dim, list_clip);
            }
            cy += ROW_H;
        } else {
            for (i, file) in files.iter().enumerate() {
                let row = Rect::new(body.x + 4.0, cy, body.w - 8.0, ROW_H);
                cy += ROW_H;
                if row.bottom() <= list_clip.y || row.y >= list_clip.bottom() {
                    continue;
                }
                let hovered = matches!(
                    app.pointer.hover,
                    Hover::JjSidebar(JjSidebarHit::FileRow(idx) | JjSidebarHit::FileCheck(idx))
                        if idx == i
                );
                if hovered {
                    frame.rect_clipped(row, RADIUS_ROW, p.hover, list_clip);
                }
                // 拆分勾选框。
                let checked = app.jj.checked_files.contains(&file.path);
                let chk = Rect::new(row.x + 6.0, row.y + (row.h - 13.0) / 2.0, 13.0, 13.0);
                frame.rect_clipped(
                    chk,
                    3.0,
                    if checked { p.accent } else { p.separator },
                    list_clip,
                );
                if !checked {
                    frame.rect_clipped(chk.inset(1.0, 1.0), 2.0, p.sidebar_bg, list_clip);
                } else {
                    let (cx, cy_c) = center(chk);
                    frame.stroke(
                        &[
                            Stroke::Line(cx - 3.0, cy_c, cx - 0.8, cy_c + 2.5),
                            Stroke::Line(cx - 0.8, cy_c + 2.5, cx + 3.2, cy_c - 2.5),
                        ],
                        1.4,
                        Color::hex(0xFFFFFF),
                        list_clip,
                    );
                }
                hits.push((chk.intersect(list_clip), JjSidebarHit::FileCheck(i)));

                // 文件路径 + 右侧状态字母。
                let rel = rel_display(root.as_deref(), &file.path);
                let status_x = row.right() - 18.0;
                let text_x = chk.right() + 6.0;
                let avail = (status_x - text_x - 4.0).max(0.0);
                let shown = ellipsize(frame, &rel, app.fonts.ui_small, avail);
                ui_text_small(frame, app, text_x, row, &shown, p.text, list_clip);

                let mut buf = [0u8; 4];
                let letter = file.status.letter().encode_utf8(&mut buf);
                ui_text_small(
                    frame,
                    app,
                    status_x,
                    row,
                    letter,
                    status_color(p, file.status),
                    list_clip,
                );
                let row_hit = Rect::new(chk.right() + 2.0, row.y, (row.right() - chk.right() - 2.0).max(0.0), row.h);
                hits.push((row_hit.intersect(list_clip), JjSidebarHit::FileRow(i)));
            }
        }

        // 书签分组。
        cy += 6.0;
        let bm_hdr = Rect::new(left, cy, width, ROW_H);
        if bm_hdr.bottom() > list_clip.y && bm_hdr.y < list_clip.bottom() {
            let hdr_text = format!("{} ({})", t!("jj-sidebar-bookmarks"), bookmarks.len());
            ui_text_small(frame, app, left, bm_hdr, &hdr_text, p.text_muted, list_clip);
        }
        cy += ROW_H;

        if bookmarks.is_empty() {
            let row = Rect::new(left, cy, width, ROW_H);
            if row.bottom() > list_clip.y && row.y < list_clip.bottom() {
                ui_text_small(frame, app, left + 4.0, row, t!("jj-sidebar-no-bookmarks"), p.text_dim, list_clip);
            }
        } else {
            for (i, bm) in bookmarks.iter().enumerate() {
                let row = Rect::new(body.x + 4.0, cy, body.w - 8.0, ROW_H);
                cy += ROW_H;
                if row.bottom() <= list_clip.y || row.y >= list_clip.bottom() {
                    continue;
                }
                let hovered = matches!(
                    app.pointer.hover,
                    Hover::JjSidebar(
                        JjSidebarHit::BookmarkRow(idx)
                            | JjSidebarHit::BookmarkPush(idx)
                            | JjSidebarHit::BookmarkDelete(idx)
                    ) if idx == i
                );
                if hovered {
                    frame.rect_clipped(row, RADIUS_ROW, p.hover, list_clip);
                }
                let local = bm.remote.is_none();
                let mut right_limit = row.right() - 6.0;
                if hovered && local {
                    let del = Rect::new(right_limit - 18.0, row.y + 3.0, 18.0, 18.0);
                    icons::close(frame, center(del), 6.0, p.text_muted, list_clip);
                    hits.push((del.intersect(list_clip), JjSidebarHit::BookmarkDelete(i)));
                    right_limit = del.x - 2.0;

                    let push = Rect::new(right_limit - 18.0, row.y + 3.0, 18.0, 18.0);
                    icons::collapse(frame, center(push), icons::Direction::Up, p.accent, list_clip);
                    hits.push((push.intersect(list_clip), JjSidebarHit::BookmarkPush(i)));
                    right_limit = push.x - 4.0;
                } else if !bm.change_id.is_empty() {
                    let short = &bm.change_id[..bm.change_id.len().min(6)];
                    let sw = frame.measure(Font::ui(app.fonts.ui_small), short);
                    ui_text_small(frame, app, right_limit - sw, row, short, p.text_dim, list_clip);
                    right_limit -= sw + 6.0;
                }
                let name = bm.display_name();
                let avail = (right_limit - (row.x + 8.0)).max(0.0);
                let shown = ellipsize(frame, &name, app.fonts.ui_small, avail);
                let color = if local { p.text } else { p.text_muted };
                ui_text_small(frame, app, row.x + 8.0, row, &shown, color, list_clip);
                let row_hit = Rect::new(row.x, row.y, (right_limit - row.x).max(0.0), row.h);
                hits.push((row_hit.intersect(list_clip), JjSidebarHit::BookmarkRow(i)));
            }
        }
    }

    app.hits.jj_sidebar = hits;
    caret
}

/// 绘制一个小型状态/书签徽章，返回徽章右边界。
fn draw_badge(
    app: &App,
    frame: &mut Frame<'_>,
    x: f32,
    row: Rect,
    text: &str,
    color: Color,
    clip: Rect,
) -> f32 {
    let size = app.fonts.ui_small;
    let w = frame.measure(Font::ui(size), text) + 10.0;
    let rect = Rect::new(x, row.y + (row.h - 16.0) / 2.0, w, 16.0);
    if rect.x >= clip.right() {
        return x;
    }
    frame.rect_clipped(rect, 4.0, color.alpha(0.16), clip);
    ui_text_small(frame, app, rect.x + 5.0, rect, text, color, clip);
    rect.right()
}

/// 绘制窗口底部可停靠 JJ 面板（变更 DAG 图 + 右侧详情/Evolog/Interdiff + 操作日志）。
pub(in crate::view) fn draw_jj_panel(app: &mut App, frame: &mut Frame<'_>) -> Option<Rect> {
    if !app.jj_panel_shown() {
        app.hits.jj_panel.clear();
        return None;
    }
    let card = app.layout.jj_panel;
    let editor_bg = app.palette.editor_bg;
    frame.surface(card, editor_bg);
    let header = Rect::new(card.x, card.y, card.w, PANEL_HEADER);
    let mut hits: Vec<(Rect, JjPanelHit)> = Vec::new();
    let mut caret: Option<Rect> = None;

    // 1. 顶部标题行：右侧窗口控制与快捷按钮。
    let right_limit = draw_panel_toolbar(app, frame, header, &mut hits);

    // 左侧：图标 + Graph / Op Log 标签页。
    let mut x = header.x + 10.0;
    {
        let p = &*app.palette;
        icons::jj(frame, (x + 6.0, header.y + header.h / 2.0), 0.9, p.accent, header);
        x += 18.0;
    }
    for (tab, label) in [
        (JjPanelTab::Graph, t!("jj-panel-tab-graph")),
        (JjPanelTab::OpLog, t!("jj-panel-tab-oplog")),
    ] {
        let w = frame.measure(Font::ui(app.fonts.ui_small), label) + 16.0;
        let rect = Rect::new(x, header.y + 4.0, w, BTN);
        let hit = JjPanelHit::Tab(tab);
        draw_pill_button(
            app,
            frame,
            rect,
            label,
            app.jj.panel_tab == tab,
            app.pointer.hover == Hover::JjPanel(hit),
            false,
            header,
            &mut hits,
            hit,
        );
        x = rect.right() + GAP;
    }

    // Graph 标签下在标题栏中间绘制 Revset 输入框 + 预设快捷胶囊。
    if app.jj.panel_tab == JjPanelTab::Graph && right_limit - x > 140.0 {
        x += 6.0;
        let revset_w = (right_limit - x).clamp(90.0, 220.0);
        let revset_box = Rect::new(x, header.y + 4.0, revset_w, BTN);
        let focused = app.focus == Focus::JjRevset;
        field_box(app, frame, revset_box, editor_bg, focused, false);
        hits.push((revset_box.intersect(header), JjPanelHit::RevsetField));
        let mut field = std::mem::take(&mut app.jj.revset);
        let c = draw_bar_field(
            app,
            frame,
            revset_box.inset(6.0, 0.0),
            &mut field,
            t!("jj-panel-revset-placeholder"),
            focused,
        );
        app.jj.revset = field;
        if c.is_some() {
            caret = c;
        }
        x = revset_box.right() + 6.0;

        let current_revset = app.jj.revset.text().trim().to_owned();
        for preset in JjRevsetPreset::ALL {
            let lbl = preset.label();
            let pw = frame.measure(Font::ui(app.fonts.ui_small), lbl) + 12.0;
            if x + pw > right_limit - 4.0 {
                break;
            }
            let rect = Rect::new(x, header.y + 5.0, pw, BTN - 2.0);
            let hit = JjPanelHit::Preset(preset);
            let active = current_revset == preset.expr();
            draw_pill_button(
                app,
                frame,
                rect,
                lbl,
                active,
                app.pointer.hover == Hover::JjPanel(hit),
                false,
                header,
                &mut hits,
                hit,
            );
            x = rect.right() + 3.0;
        }
    }

    frame.rect(
        Rect::new(card.x, header.bottom() - 1.0, card.w, 1.0),
        app.palette.separator,
    );

    let content = Rect::new(
        card.x,
        header.bottom(),
        card.w,
        (card.bottom() - header.bottom()).max(0.0),
    );
    if content.h > 0.0 {
        match app.jj.panel_tab {
            JjPanelTab::Graph => {
                if let Some(c) = draw_graph_and_details(app, frame, content, &mut hits) {
                    caret = Some(c);
                }
            }
            JjPanelTab::OpLog => {
                draw_op_log(app, frame, content, &mut hits);
            }
        }
        hits.push((content, JjPanelHit::Body));
    }

    app.hits.jj_panel = hits;
    caret
}

/// 绘制 JJ 面板标题行右侧按钮，返回最左按钮的横坐标。
fn draw_panel_toolbar(
    app: &App,
    frame: &mut Frame<'_>,
    header: Rect,
    hits: &mut Vec<(Rect, JjPanelHit)>,
) -> f32 {
    let p = &*app.palette;
    let y = header.y + (header.h - BTN) / 2.0;
    let items = [
        JjPanelHit::Hide,
        JjPanelHit::Maximize,
        JjPanelHit::Refresh,
        JjPanelHit::Push,
        JjPanelHit::Fetch,
        JjPanelHit::Undo,
        JjPanelHit::NewChange,
    ];
    let mut left_edge = header.right() - 8.0;
    for hit in items {
        let rect = Rect::new(left_edge - BTN, y, BTN, BTN);
        let hovered = app.pointer.hover == Hover::JjPanel(hit);
        draw_button(frame, p, rect, header, hovered, false);
        let color = if hovered { p.text } else { p.text_muted };
        let c = center(rect);
        match hit {
            JjPanelHit::Hide => icons::collapse(frame, c, icons::Direction::Down, color, header),
            JjPanelHit::Maximize if app.jj.panel_full => icons::shrink(frame, c, color, header),
            JjPanelHit::Maximize => icons::expand(frame, c, color, header),
            JjPanelHit::Refresh => icons::refresh(frame, c, color, header),
            JjPanelHit::Push => icons::collapse(frame, c, icons::Direction::Up, color, header),
            JjPanelHit::Fetch => icons::collapse(frame, c, icons::Direction::Down, p.accent, header),
            JjPanelHit::Undo => icons::collapse(frame, c, icons::Direction::Left, color, header),
            JjPanelHit::NewChange => icons::plus(frame, c, 10.0, color, header),
            _ => {}
        }
        hits.push((rect, hit));
        left_edge = rect.x - GAP;
    }
    left_edge
}

/// 绘制 Graph 标签页：左侧 DAG 列表 + 右侧选中变更详情。
fn draw_graph_and_details(
    app: &mut App,
    frame: &mut Frame<'_>,
    area: Rect,
    hits: &mut Vec<(Rect, JjPanelHit)>,
) -> Option<Rect> {
    let split = (area.w * 0.58).clamp(240.0, (area.w - 220.0).max(240.0));
    let left_pane = Rect::new(area.x, area.y, split.min(area.w), area.h);
    let right_pane = Rect::new(
        left_pane.right() + 1.0,
        area.y,
        (area.right() - left_pane.right() - 1.0).max(0.0),
        area.h,
    );

    draw_dag_list(app, frame, left_pane, hits);
    if right_pane.w > 120.0 {
        frame.rect(
            Rect::new(left_pane.right(), area.y, 1.0, area.h),
            app.palette.separator,
        );
        return draw_change_details(app, frame, right_pane, hits);
    }
    None
}

/// 绘制左侧 DAG 变更列表（使用 `winc_core::graph::GraphRow` 绘制车道连线与 JJ 专属节点符号）。
fn draw_dag_list(
    app: &mut App,
    frame: &mut Frame<'_>,
    area: Rect,
    hits: &mut Vec<(Rect, JjPanelHit)>,
) {
    let p = &*app.palette;
    let total = app.jj.log.len();
    let max_scroll = (total as f32 * ROW_H + 8.0 - area.h).max(0.0);
    app.jj.graph_scroll = app.jj.graph_scroll.clamp(0.0, max_scroll);
    if total == 0 {
        let msg = app
            .jj
            .problem
            .as_deref()
            .unwrap_or_else(|| t!("jj-sidebar-empty"));
        let row = Rect::new(area.x + 12.0, area.y + 12.0, (area.w - 24.0).max(0.0), ROW_H);
        ui_text_small(frame, app, row.x, row, msg, p.text_dim, area);
        return;
    }

    let first = (app.jj.graph_scroll / ROW_H).floor().max(0.0) as usize;
    let visible = (area.h / ROW_H).ceil() as usize + 2;
    let end = (first + visible).min(total);
    let selected_id = app.jj.selected.as_deref();
    let compare_base = app.jj.compare_base.as_deref();
    let focused = app.focus == Focus::JjPanel;
    let drag = app
        .jj_drag_state()
        .map(|(src, short, dst)| (src, short.to_owned(), dst));

    for i in first..end {
        let change = &app.jj.log[i];
        let y = area.y + 4.0 + i as f32 * ROW_H - app.jj.graph_scroll;
        let row = Rect::new(area.x + 4.0, y, (area.w - 8.0).max(0.0), ROW_H);
        if row.bottom() <= area.y || row.y >= area.bottom() {
            continue;
        }
        let selected = selected_id == Some(change.commit_id.as_str());
        let hovered = app.pointer.hover == Hover::JjPanel(JjPanelHit::ChangeRow(i));
        let is_drag_src = drag.as_ref().is_some_and(|(s, _, _)| *s == i);
        let is_drag_dst = drag.as_ref().is_some_and(|(_, _, d)| *d == Some(i));
        if is_drag_dst {
            frame.rect_clipped(row, RADIUS_ROW, p.accent.alpha(0.22), area);
            frame.rect_clipped(
                Rect::new(row.x, row.y, 3.0, row.h),
                1.5,
                p.accent,
                area,
            );
        } else if is_drag_src {
            frame.rect_clipped(row, RADIUS_ROW, p.selected_inactive.alpha(0.5), area);
        } else if let Some(bg) = row_color(p, selected, focused, hovered) {
            frame.rect_clipped(row, RADIUS_ROW, bg, area);
        }

        // 绘制 DAG 车道与 JJ 节点。
        let graph_x = row.x + 12.0;
        let lanes_used = app
            .jj
            .graph
            .get(i)
            .map_or(1, |g| g.width.clamp(1, MAX_LANES));
        if let Some(g) = app.jj.graph.get(i) {
            draw_jj_graph_cell(p, frame, g, change, graph_x, y, area);
        }

        // 文本区：change_id + 书签/状态徽章 + 描述首行 + 右侧时间。
        let mut tx = graph_x + lanes_used as f32 * LANE + 6.0;
        tx = draw_change_id(app, frame, tx, row, change, area) + 6.0;

        let time_w = frame.measure(Font::ui(app.fonts.ui_small), &change.local_time);
        let time_x = (row.right() - time_w - 8.0).max(tx + 40.0);
        if time_x < row.right() - 8.0 {
            ui_text_small(frame, app, time_x, row, &change.local_time, p.text_dim, area);
        }

        let badge_limit = (time_x - 8.0).max(tx);
        if compare_base == Some(change.commit_id.as_str()) && tx < badge_limit {
            tx = draw_badge(app, frame, tx, row, "BASE", p.git_modified, area) + 4.0;
        }
        if change.conflict && tx < badge_limit {
            tx = draw_badge(app, frame, tx, row, "!", p.error, area) + 4.0;
        }
        if change.divergent && tx < badge_limit {
            tx = draw_badge(app, frame, tx, row, t!("jj-sidebar-divergent"), p.warning, area) + 4.0;
        }
        for bm in change.bookmarks.iter().take(2) {
            if tx + 40.0 >= badge_limit {
                break;
            }
            tx = draw_badge(app, frame, tx, row, bm, p.accent, area) + 4.0;
        }

        let desc = if change.description_first_line.is_empty() {
            t!("jj-sidebar-no-description")
        } else {
            change.description_first_line.as_str()
        };
        let desc_color = if change.description_first_line.is_empty() {
            p.text_dim
        } else if change.immutable {
            p.text_muted
        } else {
            p.text
        };
        let avail = (time_x - tx - 8.0).max(0.0);
        if avail > 12.0 {
            let shown = ellipsize(frame, desc, app.fonts.ui_small, avail);
            ui_text_small(frame, app, tx, row, &shown, desc_color, area);
        }

        hits.push((row.intersect(area), JjPanelHit::ChangeRow(i)));
    }

    // 拖拽变基提示条：浮动在 DAG 列表顶部。
    if let Some((_, src_short, Some(dst_idx))) = drag
        && let Some(dst) = app.jj.log.get(dst_idx)
    {
        let dst_short = dst.short_change_id().0;
        let banner_text = t!("jj-drag-rebase-hint", src = src_short.as_str(), dest = dst_short);
        let banner = Rect::new(area.x + 8.0, area.y + 4.0, (area.w - 16.0).max(0.0), 22.0);
        frame.rect_clipped(banner, RADIUS_ROW, p.accent, area);
        let shown = ellipsize(frame, &banner_text, app.fonts.ui_small, (banner.w - 12.0).max(0.0));
        ui_text_small(frame, app, banner.x + 6.0, banner, &shown, Color::hex(0xFFFFFF), area);
    }
}

/// 在单行内绘制 JJ 的 DAG 车道连线与节点标志（`@` / `×` / `◆` / `○`）。
fn draw_jj_graph_cell(
    p: &Palette,
    frame: &mut Frame<'_>,
    row: &GraphRow,
    change: &JjChange,
    origin_x: f32,
    y: f32,
    clip: Rect,
) {
    let mid = y + ROW_H / 2.0;
    let lane_x = |lane: usize| origin_x + lane.min(MAX_LANES - 1) as f32 * LANE;
    let lane_colors = [
        p.accent,
        p.git_added,
        p.git_modified,
        p.git_deleted,
        p.warning,
        p.text_muted,
    ];
    let lane_color = |idx: u8| lane_colors[usize::from(idx) % lane_colors.len()];

    for (segments, top, bottom) in [(&row.up, y, mid), (&row.down, mid, y + ROW_H)] {
        for seg in segments {
            let x0 = lane_x(seg.from);
            let x1 = lane_x(seg.to);
            frame.stroke(
                &[Stroke::Line(x0, top, x1, bottom)],
                1.5,
                lane_color(seg.color),
                clip,
            );
        }
    }

    let cx = lane_x(row.lane);
    let color = if change.conflict {
        p.error
    } else if change.working_copy {
        p.accent
    } else {
        lane_color(row.color)
    };

    if change.working_copy {
        // `@`：双圆环突出工作副本。
        frame.rect_clipped(Rect::new(cx - 4.5, mid - 4.5, 9.0, 9.0), 4.5, color, clip);
        frame.rect_clipped(Rect::new(cx - 2.7, mid - 2.7, 5.4, 5.4), 2.7, p.editor_bg, clip);
        frame.rect_clipped(Rect::new(cx - 1.4, mid - 1.4, 2.8, 2.8), 1.4, color, clip);
    } else if change.conflict {
        // `×`：错误红交叉。
        frame.stroke(
            &[
                Stroke::Line(cx - 3.5, mid - 3.5, cx + 3.5, mid + 3.5),
                Stroke::Line(cx - 3.5, mid + 3.5, cx + 3.5, mid - 3.5),
            ],
            1.6,
            color,
            clip,
        );
    } else if change.immutable {
        // `◆`：菱形表示不可变提交。
        frame.stroke(
            &[
                Stroke::Line(cx, mid - 3.8, cx + 3.8, mid),
                Stroke::Line(cx + 3.8, mid, cx, mid + 3.8),
                Stroke::Line(cx, mid + 3.8, cx - 3.8, mid),
                Stroke::Line(cx - 3.8, mid, cx, mid - 3.8),
            ],
            1.5,
            color,
            clip,
        );
    } else {
        // `○`：可变变更圆点（空变更镂空）。
        frame.rect_clipped(Rect::new(cx - 3.3, mid - 3.3, 6.6, 6.6), 3.3, color, clip);
        if change.empty {
            frame.rect_clipped(Rect::new(cx - 1.8, mid - 1.8, 3.6, 3.6), 1.8, p.editor_bg, clip);
        }
    }
}

/// 绘制右侧选中变更详情：操作按钮、书签输入、完整描述以及 Files / Evolog / Interdiff 子标签。
fn draw_change_details(
    app: &mut App,
    frame: &mut Frame<'_>,
    area: Rect,
    hits: &mut Vec<(Rect, JjPanelHit)>,
) -> Option<Rect> {
    let details = app.jj.details.clone()?;
    let left = area.x + 10.0;
    let width = (area.w - 20.0).max(0.0);
    let mut y = area.y + 8.0;
    let editor_bg = app.palette.editor_bg;

    // 标题元数据行：Change ID + Commit ID + Author。
    {
        let p = &*app.palette;
        let row = Rect::new(left, y, width, 18.0);
        let mut x = ui_text_small(frame, app, left, row, t!("jj-details-change"), p.text_dim, area) + 4.0;
        x = draw_change_id(app, frame, x, row, &details.change, area) + 8.0;
        x = ui_text_small(frame, app, x, row, details.change.short_commit_id(), p.text_muted, area) + 8.0;
        let author = ellipsize(
            frame,
            &details.change.author,
            app.fonts.ui_small,
            (left + width - x).max(0.0),
        );
        ui_text_small(frame, app, x, row, &author, p.text_dim, area);
        y += 22.0;
    }

    // 变更操作按钮条（自动换两行避免窄屏截断）。
    let compare_active = app.jj.compare_base.is_some();
    let actions: &[(&str, JjPanelHit)] = &[
        (t!("jj-details-edit"), JjPanelHit::DetailEdit),
        (t!("jj-details-new-child"), JjPanelHit::DetailNewChild),
        (t!("jj-details-squash"), JjPanelHit::DetailSquash),
        (t!("jj-details-rebase-onto-wc"), JjPanelHit::DetailRebaseOntoWc),
        (t!("jj-details-abandon"), JjPanelHit::DetailAbandon),
        if compare_active {
            (t!("jj-details-clear-compare"), JjPanelHit::DetailClearCompare)
        } else {
            (t!("jj-details-compare-base"), JjPanelHit::DetailSetCompareBase)
        },
    ];
    let mut bx = left;
    for &(lbl, hit) in actions {
        let bw = frame.measure(Font::ui(app.fonts.ui_small), lbl) + 12.0;
        if bx + bw > left + width && bx > left {
            bx = left;
            y += 24.0;
        }
        draw_pill_button(
            app,
            frame,
            Rect::new(bx, y, bw, 20.0),
            lbl,
            hit == JjPanelHit::DetailClearCompare,
            app.pointer.hover == Hover::JjPanel(hit),
            false,
            area,
            hits,
            hit,
        );
        bx += bw + GAP;
    }
    y += 26.0;

    // 快速设置书签行。
    let set_w = 56.0;
    let bm_box = Rect::new(left, y, (width - set_w - GAP).max(40.0), 22.0);
    let bm_focused = app.focus == Focus::JjBookmark;
    field_box(app, frame, bm_box, editor_bg, bm_focused, false);
    hits.push((bm_box.intersect(area), JjPanelHit::DetailBookmarkField));
    let mut bm_field = std::mem::take(&mut app.jj.bookmark_input);
    let caret = draw_bar_field(
        app,
        frame,
        bm_box.inset(6.0, 0.0),
        &mut bm_field,
        t!("jj-details-bookmark"),
        bm_focused,
    );
    app.jj.bookmark_input = bm_field;
    draw_pill_button(
        app,
        frame,
        Rect::new(bm_box.right() + GAP, y, set_w, 22.0),
        t!("jj-details-bookmark"),
        false,
        app.pointer.hover == Hover::JjPanel(JjPanelHit::DetailSetBookmark),
        false,
        area,
        hits,
        JjPanelHit::DetailSetBookmark,
    );
    y += 28.0;

    // 完整提交说明（最多展示 2 行）。
    {
        let p = &*app.palette;
        let desc = if details.full_description.trim().is_empty() {
            t!("jj-sidebar-no-description")
        } else {
            details.full_description.as_str()
        };
        for line in desc.lines().take(2) {
            let row = Rect::new(left, y, width, 18.0);
            let shown = ellipsize(frame, line, app.fonts.ui_small, width);
            let color = if details.full_description.trim().is_empty() {
                p.text_dim
            } else {
                p.text
            };
            ui_text_small(frame, app, left, row, &shown, color, area);
            y += 18.0;
        }
        y += 6.0;
    }

    // 子标签栏：Files | Split Hunks | Review | Evolog | Interdiff。
    let rel_paths: Vec<String> = details.files.iter().map(|f| app.jj_rel_path(&f.path)).collect();
    let reviewed_n = app
        .jj
        .review
        .reviewed_count(&details.change.change_id, rel_paths.iter().map(String::as_str));
    let notes_n = app.jj.review.notes_for(&details.change.change_id).len();
    let files_lbl = if details.files.is_empty() {
        format!("{} (0)", t!("jj-details-files"))
    } else {
        format!(
            "{} ({} · {})",
            t!("jj-details-files"),
            details.files.len(),
            t!("jj-review-progress", done = reviewed_n, total = details.files.len())
        )
    };
    let hunks_lbl = t!("jj-details-hunks");
    let review_lbl = format!("{} ({notes_n})", t!("jj-details-review"));
    let evo_lbl = format!("{} ({})", t!("jj-details-evolog"), app.jj.evolog.len());
    let inter_lbl = format!("{} ({})", t!("jj-details-interdiff"), app.jj.interdiff.len());
    let mut tx = left;
    let tabs = [
        (JjDetailsTab::Files, files_lbl.as_str()),
        (JjDetailsTab::Hunks, hunks_lbl),
        (JjDetailsTab::Review, review_lbl.as_str()),
        (JjDetailsTab::Evolog, evo_lbl.as_str()),
        (JjDetailsTab::Interdiff, inter_lbl.as_str()),
    ];
    for (tab, lbl) in tabs {
        if tab == JjDetailsTab::Interdiff && app.jj.compare_base.is_none() {
            continue;
        }
        let tw = frame.measure(Font::ui(app.fonts.ui_small), lbl) + 12.0;
        if tx + tw > left + width && tx > left {
            tx = left;
            y += 24.0;
        }
        let hit = JjPanelHit::DetailsTab(tab);
        draw_pill_button(
            app,
            frame,
            Rect::new(tx, y, tw, 20.0),
            lbl,
            app.jj.details_tab == tab,
            app.pointer.hover == Hover::JjPanel(hit),
            false,
            area,
            hits,
            hit,
        );
        tx += tw + GAP;
    }
    y += 26.0;

    // 子标签内容区。
    let list_clip = Rect::new(area.x, y, area.w, (area.bottom() - y).max(0.0));
    if list_clip.h <= 0.0 {
        return caret;
    }
    let p = &*app.palette;
    frame.rect(Rect::new(area.x, y - 1.0, area.w, 1.0), p.separator);
    let root = app.jj.root.clone();

    match app.jj.details_tab {
        JjDetailsTab::Files => {
            let max_s = (details.files.len() as f32 * ROW_H + 8.0 - list_clip.h).max(0.0);
            app.jj.details_scroll = app.jj.details_scroll.clamp(0.0, max_s);
            draw_reviewable_file_list(app, frame, &details, root.as_deref(), list_clip, hits);
        }
        JjDetailsTab::Hunks => {
            if let Some(c) = draw_hunk_split_tab(app, frame, list_clip, hits) {
                return Some(c);
            }
        }
        JjDetailsTab::Review => {
            if let Some(c) = draw_review_notes_tab(app, frame, &details.change.change_id, list_clip, hits) {
                return Some(c);
            }
        }
        JjDetailsTab::Interdiff => {
            let files = app.jj.interdiff.clone();
            let max_s = (files.len() as f32 * ROW_H + 8.0 - list_clip.h).max(0.0);
            app.jj.details_scroll = app.jj.details_scroll.clamp(0.0, max_s);
            draw_detail_file_list(
                app,
                frame,
                &files,
                root.as_deref(),
                list_clip,
                hits,
                JjPanelHit::InterdiffFileRow,
            );
        }
        JjDetailsTab::Evolog => {
            let entries = app.jj.evolog.clone();
            let max_s = (entries.len() as f32 * ROW_H + 8.0 - list_clip.h).max(0.0);
            app.jj.details_scroll = app.jj.details_scroll.clamp(0.0, max_s);
            let mut cy = list_clip.y + 4.0 - app.jj.details_scroll;
            for (i, entry) in entries.iter().enumerate() {
                let row = Rect::new(list_clip.x + 6.0, cy, (list_clip.w - 12.0).max(0.0), ROW_H);
                cy += ROW_H;
                if row.bottom() <= list_clip.y || row.y >= list_clip.bottom() {
                    continue;
                }
                let hit = JjPanelHit::EvologRow(i);
                if app.pointer.hover == Hover::JjPanel(hit) {
                    frame.rect_clipped(row, RADIUS_ROW, p.hover, list_clip);
                }
                let mut x = ui_text_small(frame, app, row.x + 6.0, row, &entry.commit_id[..entry.commit_id.len().min(8)], p.accent, list_clip) + 8.0;
                x = ui_text_small(frame, app, x, row, &entry.local_time, p.text_dim, list_clip) + 8.0;
                let avail = (row.right() - x - 6.0).max(0.0);
                let shown = ellipsize(frame, &entry.op_description, app.fonts.ui_small, avail);
                ui_text_small(frame, app, x, row, &shown, p.text, list_clip);
                hits.push((row.intersect(list_clip), hit));
            }
        }
    }

    caret
}

/// 绘制带审阅勾选框与「块级拆分」按钮的变更文件列表。
fn draw_reviewable_file_list(
    app: &App,
    frame: &mut Frame<'_>,
    details: &winc_editor::jj::JjRevisionDetails,
    root: Option<&Path>,
    list_clip: Rect,
    hits: &mut Vec<(Rect, JjPanelHit)>,
) {
    let p = &*app.palette;
    let mut cy = list_clip.y + 4.0 - app.jj.details_scroll;
    let mutable = !details.change.immutable;
    let hunk_lbl = t!("jj-details-hunks");
    let hunk_w = frame.measure(Font::ui(app.fonts.ui_small), hunk_lbl) + 10.0;

    for (i, file) in details.files.iter().enumerate() {
        let row = Rect::new(list_clip.x + 6.0, cy, (list_clip.w - 12.0).max(0.0), ROW_H);
        cy += ROW_H;
        if row.bottom() <= list_clip.y || row.y >= list_clip.bottom() {
            continue;
        }
        let hovered = matches!(
            app.pointer.hover,
            Hover::JjPanel(
                JjPanelHit::DetailFileRow(idx)
                    | JjPanelHit::FileReviewToggle(idx)
                    | JjPanelHit::FileOpenHunks(idx)
            ) if idx == i
        );
        if hovered {
            frame.rect_clipped(row, RADIUS_ROW, p.hover, list_clip);
        }

        // 左侧审阅勾选框（按 change_id 持久化）。
        let rel = app.jj_rel_path(&file.path);
        let review = app.jj.review.file_review(&details.change.change_id, &rel);
        let reviewed = review.is_some_and(|r| r.reviewed);
        let stale = review.is_some_and(|r| r.reviewed && r.commit_id != details.change.commit_id);
        let chk = Rect::new(row.x + 4.0, row.y + (row.h - 13.0) / 2.0, 13.0, 13.0);
        frame.rect_clipped(
            chk,
            3.0,
            if reviewed { p.git_added } else { p.separator },
            list_clip,
        );
        if !reviewed {
            frame.rect_clipped(chk.inset(1.0, 1.0), 2.0, p.editor_bg, list_clip);
        } else {
            let (cx, cy_c) = center(chk);
            frame.stroke(
                &[
                    Stroke::Line(cx - 3.0, cy_c, cx - 0.8, cy_c + 2.5),
                    Stroke::Line(cx - 0.8, cy_c + 2.5, cx + 3.2, cy_c - 2.5),
                ],
                1.4,
                Color::hex(0xFFFFFF),
                list_clip,
            );
        }
        hits.push((chk.intersect(list_clip), JjPanelHit::FileReviewToggle(i)));

        // 状态字母。
        let mut buf = [0u8; 4];
        let letter = file.status.letter().encode_utf8(&mut buf);
        ui_text_small(
            frame,
            app,
            chk.right() + 6.0,
            row,
            letter,
            status_color(p, file.status),
            list_clip,
        );

        // 右侧：可变变更显示块级拆分入口，若文件审阅后又演化则提示 stale。
        let mut right_limit = row.right() - 4.0;
        if mutable {
            let h_rect = Rect::new(right_limit - hunk_w, row.y + 3.0, hunk_w, row.h - 6.0);
            draw_pill_button(
                app,
                frame,
                h_rect,
                hunk_lbl,
                false,
                app.pointer.hover == Hover::JjPanel(JjPanelHit::FileOpenHunks(i)),
                false,
                list_clip,
                hits,
                JjPanelHit::FileOpenHunks(i),
            );
            right_limit = h_rect.x - 4.0;
        }
        if stale {
            let stale_lbl = t!("jj-review-stale");
            let sw = frame.measure(Font::ui(app.fonts.ui_small), stale_lbl) + 10.0;
            draw_badge(app, frame, right_limit - sw, row, stale_lbl, p.warning, list_clip);
            right_limit -= sw + 4.0;
        }

        let name_x = chk.right() + 20.0;
        let display = rel_display(root, &file.path);
        let avail = (right_limit - name_x).max(0.0);
        let shown = ellipsize(frame, &display, app.fonts.ui_small, avail);
        let color = if reviewed && !stale { p.text_muted } else { p.text };
        ui_text_small(frame, app, name_x, row, &shown, color, list_clip);
        let row_hit = Rect::new(chk.right() + 2.0, row.y, (right_limit - chk.right() - 2.0).max(0.0), row.h);
        hits.push((row_hit.intersect(list_clip), JjPanelHit::DetailFileRow(i)));
    }
}

/// 绘制块级拆分（Hunk Split）子标签页。
fn draw_hunk_split_tab(
    app: &mut App,
    frame: &mut Frame<'_>,
    area: Rect,
    hits: &mut Vec<(Rect, JjPanelHit)>,
) -> Option<Rect> {
    let left = area.x + 10.0;
    let width = (area.w - 20.0).max(0.0);
    let mut y = area.y + 6.0;
    let editor_bg = app.palette.editor_bg;

    let Some(state) = app.jj.hunk_split.clone() else {
        let row = Rect::new(left, y, width, ROW_H);
        let shown = ellipsize(frame, t!("jj-hunk-select-file-hint"), app.fonts.ui_small, width);
        ui_text_small(frame, app, left, row, &shown, app.palette.text_dim, area);
        return None;
    };

    // 文件标题 + 拆分说明输入 + 拆分 / 并行拆分按钮。
    let rel = app.jj_rel_path(&state.path);
    {
        let hdr = Rect::new(left, y, width, 18.0);
        let txt = format!("{rel} ({}/{})", state.selected.len(), state.hunks.len());
        let shown = ellipsize(frame, &txt, app.fonts.ui_small, width);
        ui_text_small(frame, app, left, hdr, &shown, app.palette.text, area);
        y += 22.0;
    }

    let apply_lbl = t!("jj-hunk-split-apply");
    let par_lbl = t!("jj-hunk-split-parallel");
    let apply_w = frame.measure(Font::ui(app.fonts.ui_small), apply_lbl) + 12.0;
    let par_w = frame.measure(Font::ui(app.fonts.ui_small), par_lbl) + 12.0;
    let msg_w = (width - apply_w - par_w - 2.0 * GAP).max(60.0);
    let msg_box = Rect::new(left, y, msg_w, 22.0);
    let focused = app.focus == Focus::JjSplitMessage;
    field_box(app, frame, msg_box, editor_bg, focused, false);
    hits.push((msg_box.intersect(area), JjPanelHit::HunkMessageField));
    let mut field = std::mem::take(&mut app.jj.split_message);
    let caret = draw_bar_field(
        app,
        frame,
        msg_box.inset(6.0, 0.0),
        &mut field,
        t!("jj-hunk-split-msg-placeholder"),
        focused,
    );
    app.jj.split_message = field;

    let r_apply = Rect::new(msg_box.right() + GAP, y, apply_w, 22.0);
    draw_pill_button(
        app,
        frame,
        r_apply,
        apply_lbl,
        false,
        app.pointer.hover == Hover::JjPanel(JjPanelHit::HunkApply(false)),
        !state.selected.is_empty(),
        area,
        hits,
        JjPanelHit::HunkApply(false),
    );
    let r_par = Rect::new(r_apply.right() + GAP, y, par_w, 22.0);
    draw_pill_button(
        app,
        frame,
        r_par,
        par_lbl,
        false,
        app.pointer.hover == Hover::JjPanel(JjPanelHit::HunkApply(true)),
        false,
        area,
        hits,
        JjPanelHit::HunkApply(true),
    );
    y += 28.0;

    let list_clip = Rect::new(area.x, y, area.w, (area.bottom() - y).max(0.0));
    if list_clip.h <= 0.0 {
        return caret;
    }
    let line_h = 16.0;
    let total_h: f32 = state
        .hunks
        .iter()
        .map(|h| 22.0 + (h.lines.len().min(6) as f32) * line_h + 8.0)
        .sum();
    let max_s = (total_h - list_clip.h).max(0.0);
    app.jj.details_scroll = app.jj.details_scroll.clamp(0.0, max_s);

    let p = &*app.palette;
    let mut cy = list_clip.y + 2.0 - app.jj.details_scroll;
    for hunk in &state.hunks {
        let preview_lines = hunk.lines.len().min(6);
        let card_h = 22.0 + preview_lines as f32 * line_h + 4.0;
        let card = Rect::new(left, cy, width, card_h);
        cy += card_h + 6.0;
        if card.bottom() <= list_clip.y || card.y >= list_clip.bottom() {
            continue;
        }
        let checked = state.selected.contains(&hunk.index);
        let hit = JjPanelHit::HunkToggle(hunk.index);
        let hovered = app.pointer.hover == Hover::JjPanel(hit);
        let bg = if checked {
            p.accent.alpha(0.10)
        } else if hovered {
            p.hover
        } else {
            over(p.editor_bg, p.hover.alpha(0.35))
        };
        frame.rect_clipped(card, RADIUS_ROW, bg, list_clip);

        let hdr = Rect::new(card.x + 6.0, card.y + 2.0, card.w - 12.0, 18.0);
        let chk = Rect::new(hdr.x, hdr.y + 2.5, 13.0, 13.0);
        frame.rect_clipped(
            chk,
            3.0,
            if checked { p.accent } else { p.separator },
            list_clip,
        );
        if !checked {
            frame.rect_clipped(chk.inset(1.0, 1.0), 2.0, p.editor_bg, list_clip);
        } else {
            let (cx, cy_c) = center(chk);
            frame.stroke(
                &[
                    Stroke::Line(cx - 3.0, cy_c, cx - 0.8, cy_c + 2.5),
                    Stroke::Line(cx - 0.8, cy_c + 2.5, cx + 3.2, cy_c - 2.5),
                ],
                1.4,
                Color::hex(0xFFFFFF),
                list_clip,
            );
        }
        ui_text_small(frame, app, chk.right() + 6.0, hdr, &hunk.header, p.accent, list_clip);

        let mut ly = card.y + 22.0;
        for line in hunk.lines.iter().take(preview_lines) {
            let lrow = Rect::new(card.x + 8.0, ly, (card.w - 16.0).max(0.0), line_h);
            let (prefix, text, color) = match line {
                JjHunkLine::Context(t) => (" ", t.as_str(), p.text_dim),
                JjHunkLine::Removed(t) => ("-", t.as_str(), p.git_deleted),
                JjHunkLine::Added(t) => ("+", t.as_str(), p.git_added),
            };
            let full = format!("{prefix}{text}");
            let shown = ellipsize(frame, &full, app.fonts.ui_small, lrow.w);
            ui_text_small(frame, app, lrow.x, lrow, &shown, color, list_clip);
            ly += line_h;
        }
        hits.push((card.intersect(list_clip), hit));
    }

    caret
}

/// 绘制本地评审笔记（Review Notes）子标签页。
fn draw_review_notes_tab(
    app: &mut App,
    frame: &mut Frame<'_>,
    change_id: &str,
    area: Rect,
    hits: &mut Vec<(Rect, JjPanelHit)>,
) -> Option<Rect> {
    let left = area.x + 10.0;
    let width = (area.w - 20.0).max(0.0);
    let mut y = area.y + 6.0;
    let editor_bg = app.palette.editor_bg;

    let add_lbl = t!("jj-review-add-note");
    let add_w = frame.measure(Font::ui(app.fonts.ui_small), add_lbl) + 14.0;
    let input_box = Rect::new(left, y, (width - add_w - GAP).max(60.0), 22.0);
    let focused = app.focus == Focus::JjReviewNote;
    field_box(app, frame, input_box, editor_bg, focused, false);
    hits.push((input_box.intersect(area), JjPanelHit::ReviewNoteField));
    let mut field = std::mem::take(&mut app.jj.review_note);
    let caret = draw_bar_field(
        app,
        frame,
        input_box.inset(6.0, 0.0),
        &mut field,
        t!("jj-review-note-placeholder"),
        focused,
    );
    app.jj.review_note = field;

    draw_pill_button(
        app,
        frame,
        Rect::new(input_box.right() + GAP, y, add_w, 22.0),
        add_lbl,
        false,
        app.pointer.hover == Hover::JjPanel(JjPanelHit::ReviewAddNote),
        true,
        area,
        hits,
        JjPanelHit::ReviewAddNote,
    );
    y += 28.0;

    let list_clip = Rect::new(area.x, y, area.w, (area.bottom() - y).max(0.0));
    if list_clip.h <= 0.0 {
        return caret;
    }
    let notes = app.jj.review.notes_for(change_id).to_vec();
    let p = &*app.palette;
    if notes.is_empty() {
        let row = Rect::new(left, list_clip.y + 4.0, width, ROW_H);
        ui_text_small(frame, app, left, row, t!("jj-review-no-notes"), p.text_dim, list_clip);
        return caret;
    }

    let note_h = 34.0;
    let max_s = (notes.len() as f32 * (note_h + 4.0) - list_clip.h).max(0.0);
    app.jj.details_scroll = app.jj.details_scroll.clamp(0.0, max_s);
    let mut cy = list_clip.y + 2.0 - app.jj.details_scroll;
    for note in &notes {
        let row = Rect::new(left, cy, width, note_h);
        cy += note_h + 4.0;
        if row.bottom() <= list_clip.y || row.y >= list_clip.bottom() {
            continue;
        }
        let hovered = matches!(
            app.pointer.hover,
            Hover::JjPanel(
                JjPanelHit::ReviewNoteJump(id)
                    | JjPanelHit::ReviewNoteResolve(id)
                    | JjPanelHit::ReviewNoteDelete(id)
            ) if id == note.id
        );
        let bg = if hovered {
            p.hover
        } else {
            over(p.editor_bg, p.hover.alpha(0.35))
        };
        frame.rect_clipped(row, RADIUS_ROW, bg, list_clip);

        // 左侧已解决勾选框。
        let chk = Rect::new(row.x + 6.0, row.y + (row.h - 13.0) / 2.0, 13.0, 13.0);
        frame.rect_clipped(
            chk,
            3.0,
            if note.resolved { p.git_added } else { p.separator },
            list_clip,
        );
        if !note.resolved {
            frame.rect_clipped(chk.inset(1.0, 1.0), 2.0, p.editor_bg, list_clip);
        } else {
            let (cx, cy_c) = center(chk);
            frame.stroke(
                &[
                    Stroke::Line(cx - 3.0, cy_c, cx - 0.8, cy_c + 2.5),
                    Stroke::Line(cx - 0.8, cy_c + 2.5, cx + 3.2, cy_c - 2.5),
                ],
                1.4,
                Color::hex(0xFFFFFF),
                list_clip,
            );
        }
        hits.push((chk.intersect(list_clip), JjPanelHit::ReviewNoteResolve(note.id)));

        // 右侧删除按钮。
        let del = Rect::new(row.right() - 22.0, row.y + (row.h - 18.0) / 2.0, 18.0, 18.0);
        icons::close(frame, center(del), 6.0, p.text_muted, list_clip);
        hits.push((del.intersect(list_clip), JjPanelHit::ReviewNoteDelete(note.id)));

        // 中间：第一行锚定位置（`path:line`），第二行笔记正文，点击跳转。
        let tx = chk.right() + 8.0;
        let tw = (del.x - tx - 4.0).max(0.0);
        let anchor = if note.rel_path.is_empty() {
            t!("jj-details-change").to_owned()
        } else if note.line > 0 {
            format!("{}:{}", note.rel_path, note.line)
        } else {
            note.rel_path.clone()
        };
        let top_row = Rect::new(tx, row.y + 2.0, tw, 15.0);
        let bot_row = Rect::new(tx, row.y + 17.0, tw, 15.0);
        let a_shown = ellipsize(frame, &anchor, app.fonts.ui_small, tw);
        let b_shown = ellipsize(frame, &note.body, app.fonts.ui_small, tw);
        ui_text_small(frame, app, tx, top_row, &a_shown, p.accent, list_clip);
        ui_text_small(
            frame,
            app,
            tx,
            bot_row,
            &b_shown,
            if note.resolved { p.text_dim } else { p.text },
            list_clip,
        );
        let jump_rect = Rect::new(tx, row.y, tw, row.h);
        hits.push((jump_rect.intersect(list_clip), JjPanelHit::ReviewNoteJump(note.id)));
    }

    caret
}

fn draw_detail_file_list(
    app: &App,
    frame: &mut Frame<'_>,
    files: &[JjFileChange],
    root: Option<&Path>,
    list_clip: Rect,
    hits: &mut Vec<(Rect, JjPanelHit)>,
    make_hit: fn(usize) -> JjPanelHit,
) {
    let p = &*app.palette;
    let mut cy = list_clip.y + 4.0 - app.jj.details_scroll;
    for (i, file) in files.iter().enumerate() {
        let row = Rect::new(list_clip.x + 6.0, cy, (list_clip.w - 12.0).max(0.0), ROW_H);
        cy += ROW_H;
        if row.bottom() <= list_clip.y || row.y >= list_clip.bottom() {
            continue;
        }
        let hit = make_hit(i);
        if app.pointer.hover == Hover::JjPanel(hit) {
            frame.rect_clipped(row, RADIUS_ROW, p.hover, list_clip);
        }
        let mut buf = [0u8; 4];
        let letter = file.status.letter().encode_utf8(&mut buf);
        ui_text_small(
            frame,
            app,
            row.x + 6.0,
            row,
            letter,
            status_color(p, file.status),
            list_clip,
        );
        let rel = rel_display(root, &file.path);
        let avail = (row.w - 28.0).max(0.0);
        let shown = ellipsize(frame, &rel, app.fonts.ui_small, avail);
        ui_text_small(frame, app, row.x + 22.0, row, &shown, p.text, list_clip);
        hits.push((row.intersect(list_clip), hit));
    }
}

/// 绘制 Op Log 标签页：支持查看每一步 JJ 操作并一键 `jj op restore`。
fn draw_op_log(
    app: &mut App,
    frame: &mut Frame<'_>,
    area: Rect,
    hits: &mut Vec<(Rect, JjPanelHit)>,
) {
    let p = &*app.palette;
    let ops = app.jj.op_log.clone();
    let max_scroll = (ops.len() as f32 * ROW_H + 8.0 - area.h).max(0.0);
    app.jj.oplog_scroll = app.jj.oplog_scroll.clamp(0.0, max_scroll);
    let mut cy = area.y + 4.0 - app.jj.oplog_scroll;

    for (i, op) in ops.iter().enumerate() {
        let row = Rect::new(area.x + 8.0, cy, (area.w - 16.0).max(0.0), ROW_H);
        cy += ROW_H;
        if row.bottom() <= area.y || row.y >= area.bottom() {
            continue;
        }
        let hovered = matches!(
            app.pointer.hover,
            Hover::JjPanel(JjPanelHit::OpRow(idx) | JjPanelHit::OpRestore(idx)) if idx == i
        );
        if hovered {
            frame.rect_clipped(row, RADIUS_ROW, p.hover, area);
        }
        let mut x = row.x + 8.0;
        let mark = if op.current { "@" } else { "○" };
        x = ui_text_small(
            frame,
            app,
            x,
            row,
            mark,
            if op.current { p.accent } else { p.text_dim },
            area,
        ) + 8.0;
        x = ui_text_small(frame, app, x, row, &op.id, p.accent, area) + 10.0;
        x = ui_text_small(frame, app, x, row, &op.local_time, p.text_dim, area) + 10.0;

        let restore_lbl = t!("jj-details-restore-op");
        let rw = frame.measure(Font::ui(app.fonts.ui_small), restore_lbl) + 14.0;
        let restore_rect = Rect::new(row.right() - rw - 4.0, row.y + 2.0, rw, ROW_H - 4.0);
        let desc_avail = (restore_rect.x - x - 8.0).max(0.0);
        let desc = ellipsize(frame, &op.description, app.fonts.ui_small, desc_avail);
        ui_text_small(frame, app, x, row, &desc, p.text, area);

        if !op.current {
            draw_pill_button(
                app,
                frame,
                restore_rect,
                restore_lbl,
                false,
                app.pointer.hover == Hover::JjPanel(JjPanelHit::OpRestore(i)),
                false,
                area,
                hits,
                JjPanelHit::OpRestore(i),
            );
        }
        hits.push((
            Rect::new(row.x, row.y, (restore_rect.x - row.x).max(0.0), row.h).intersect(area),
            JjPanelHit::OpRow(i),
        ));
    }
}
