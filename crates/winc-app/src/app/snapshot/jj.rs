//! Jujutsu (`jj`) 与 Git 共存的集成测试：验证 colocated 仓库同时发现 Git 与 JJ、
//! 侧栏视图与底部面板共存渲染、DAG/OpLog 切换、描述更新、新建/撤销变更以及原生并排 Diff 打开。

use std::process::Command;

use winc_keymap::Action;
use winc_layout::SidebarView;

use super::*;
use crate::app::jj::{JjPanelHit, JjPanelTab, JjSidebarHit};

fn make_colocated_repo(name: &str) -> Option<PathBuf> {
    if !Command::new("jj")
        .arg("--version")
        .output()
        .is_ok_and(|o| o.status.success())
    {
        return None;
    }
    let dir = sample_folder(name);
    let ok = Command::new("jj")
        .args(["--no-pager", "git", "init", "--colocate"])
        .current_dir(&dir)
        .output()
        .is_ok_and(|o| o.status.success());
    if !ok {
        return None;
    }
    let _ = Command::new("jj")
        .args(["--no-pager", "describe", "-m", "initial commit"])
        .current_dir(&dir)
        .output();
    Some(dir)
}

#[test]
fn jj_coexists_with_git_sidebar_and_panel() {
    let Some(dir) = make_colocated_repo("jj-coexist") else {
        return;
    };
    let mut app = blank_app(false);
    app.config.git_enabled = Some(true);
    app.config.jj_enabled = Some(true);
    app.open_path(&dir);
    app.poll_git();
    app.poll_jj();

    // Colocated 仓库同时激活 Git 与 JJ。
    assert!(app.git.root.is_some());
    assert!(app.jj.root.is_some());
    assert!(
        app.jj.status.is_some(),
        "jj status missing, problem = {:?}",
        app.jj.problem
    );
    assert!(!app.jj.log.is_empty());

    // 侧栏同时提供 Git 提交视图与 JJ 工作副本视图。
    let views: Vec<SidebarView> = app.sidebar_tabs().map(|(_, v)| v).collect();
    assert!(views.contains(&SidebarView::Commit));
    assert!(views.contains(&SidebarView::Jj));

    // 切换到 JJ 侧栏视图并离屏渲染。
    assert!(app.run_action(Action::ShowJj));
    assert_eq!(app.panels.sidebar.view, SidebarView::Jj);
    paint(&mut app);
    assert!(!app.hits.jj_sidebar.is_empty());

    // 打开底部 JJ DAG 面板并离屏渲染。
    assert!(app.run_action(Action::JjShowPanel));
    assert!(app.jj_panel_shown());
    paint(&mut app);
    assert!(!app.hits.jj_panel.is_empty());

    // 切换到 Op Log 标签页并离屏渲染。
    app.press_jj_panel(JjPanelHit::Tab(JjPanelTab::OpLog));
    assert_eq!(app.jj.panel_tab, JjPanelTab::OpLog);
    paint(&mut app);

    // 切回 Graph、点击工作副本文件打开原生并排 Diff。
    app.press_jj_panel(JjPanelHit::Tab(JjPanelTab::Graph));
    app.press_jj_sidebar(JjSidebarHit::FileRow(0));
    app.poll_jj();
    assert!(
        app.editor.active().is_some_and(|d| d.diff.is_some()),
        "clicking a JJ changed file should open a native DiffView tab"
    );

    // 验证写操作：修改描述、新建变更、撤销。
    app.jj.description.set_text("updated from winc");
    app.jj_save_description();
    app.poll_jj();
    assert_eq!(
        app.jj.status.as_ref().map(|s| s.full_description.as_str()),
        Some("updated from winc")
    );

    let before_count = app.jj.log.len();
    app.jj_new_change(None);
    app.poll_jj();
    assert!(app.jj.log.len() >= before_count);

    app.jj_undo();
    app.poll_jj();
}

#[test]
fn jj_hunk_split_review_notes_and_drag_rebase() {
    use crate::app::jj::JjDetailsTab;

    let Some(dir) = make_colocated_repo("jj-jayjay-advanced") else {
        return;
    };
    // 准备一个含两个独立 hunk 的子变更，便于验证块级拆分、评审笔记和拖拽变基。
    std::fs::write(dir.join("a.txt"), "l1\nl2\nl3\nl4\nl5\nl6\nl7\n").unwrap();
    let _ = Command::new("jj")
        .args(["--no-pager", "describe", "-m", "base lines"])
        .current_dir(&dir)
        .output();
    let _ = Command::new("jj")
        .args(["--no-pager", "new", "-m", "two hunks change"])
        .current_dir(&dir)
        .output();
    std::fs::write(dir.join("a.txt"), "L1\nl2\nl3\nl4\nl5\nl6\nL7\n").unwrap();

    let mut app = blank_app(false);
    app.config.git_enabled = Some(true);
    app.config.jj_enabled = Some(true);
    app.open_path(&dir);
    app.poll_jj();

    assert!(app.run_action(Action::JjShowPanel));
    paint(&mut app);

    // 1. 评审标记 + 行锚定评审笔记（含持久化、跳转与删除）。
    let change_id = app
        .jj
        .details
        .as_ref()
        .expect("details")
        .change
        .change_id
        .clone();
    app.press_jj_panel(JjPanelHit::FileReviewToggle(0));
    assert!(app.jj.review.file_review(&change_id, "a.txt").is_some_and(|r| r.reviewed));
    assert!(dir.join(".jj").join("winc-review.json").is_file());

    app.press_jj_panel(JjPanelHit::DetailsTab(JjDetailsTab::Review));
    app.jj.review_note.set_text("a.txt:3 verify middle line");
    app.press_jj_panel(JjPanelHit::ReviewAddNote);
    paint(&mut app);

    let notes = app.jj.review.notes_for(&change_id);
    assert_eq!(notes.len(), 1);
    let note_id = notes[0].id;
    assert_eq!(notes[0].rel_path, "a.txt");
    assert_eq!(notes[0].line, 3);
    assert_eq!(notes[0].body, "verify middle line");

    app.press_jj_panel(JjPanelHit::ReviewNoteJump(note_id));
    assert_eq!(
        app.editor.active().and_then(|d| d.path.as_deref()),
        Some(dir.join("a.txt").as_path())
    );
    app.press_jj_panel(JjPanelHit::ReviewNoteResolve(note_id));
    assert!(app.jj.review.notes_for(&change_id)[0].resolved);
    app.press_jj_panel(JjPanelHit::ReviewNoteDelete(note_id));
    assert!(app.jj.review.notes_for(&change_id).is_empty());

    // 2. Hunk 级拆分：打开 a.txt 的块视图，默认选中第 0 块并拆分。
    app.press_jj_panel(JjPanelHit::DetailsTab(JjDetailsTab::Files));
    app.press_jj_panel(JjPanelHit::FileOpenHunks(0));
    app.poll_jj();
    assert_eq!(app.jj.details_tab, JjDetailsTab::Hunks);
    let hunk_count = app.jj.hunk_split.as_ref().map_or(0, |s| s.hunks.len());
    assert_eq!(hunk_count, 2);
    paint(&mut app);

    app.jj.split_message.set_text("only hunk 1");
    app.press_jj_panel(JjPanelHit::HunkApply(false));
    app.poll_jj();
    assert!(
        app.jj.log.iter().any(|c| c.description_first_line == "only hunk 1"),
        "hunk split should create a new change with the selected hunk"
    );

    // 3. DAG 拖拽变基渲染与执行。
    if app.jj.log.len() >= 2 {
        app.pointer.drag = crate::app::Drag::JjChange {
            index: 0,
            start_y: 0.0,
            moving: true,
            target: Some(1),
        };
        paint(&mut app);
        app.pointer.drag = crate::app::Drag::None;
    }
}

/// 设置窗口中单独的 JJ 选项卡（`SettingsPage::Jj`）以及模块页中的 JJ 开关。
#[test]
fn jj_settings_page_and_module_toggle() {
    use winc_layout::{Setting, SettingsPage};

    let mut app = blank_app(false);
    app.open_settings();
    app.settings_show_page(SettingsPage::Jj);
    paint(&mut app);

    let layout = app.settings_layout();
    assert_eq!(layout.page, SettingsPage::Jj);
    assert!(layout.pages.iter().any(|(p, _)| *p == SettingsPage::Jj));
    assert!(layout.row(Setting::JjPath).is_some());
    assert!(layout.row(Setting::JjRevset).is_some());

    // 编辑 jj.path 与 jj.revset 并验证配置写回与重置。
    app.set_jj_path(Some("/opt/homebrew/bin/jj".to_owned()));
    app.set_jj_revset(Some("mutable()".to_owned()));
    assert_eq!(app.config.jj_path.as_deref(), Some("/opt/homebrew/bin/jj"));
    assert_eq!(app.config.jj_revset.as_deref(), Some("mutable()"));
    paint(&mut app);

    app.settings_reset(Setting::JjRevset);
    assert_eq!(app.config.jj_revset, None);

    // 模块页中关闭 JJ 模块后，JJ 选项卡随之隐藏，再开启后恢复。
    app.settings_show_page(SettingsPage::Modules);
    app.settings_toggle(Setting::JjModule);
    assert!(!app.jj_enabled());
    assert!(!app.settings_modules().jj);
    paint(&mut app);

    app.settings_toggle(Setting::JjModule);
    assert!(app.jj_enabled());
    assert!(app.settings_modules().jj);
    paint(&mut app);
}
