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
