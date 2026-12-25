use std::path::PathBuf;

use super::parse::*;
use super::*;

#[test]
fn parses_change_and_prefix() {
    let raw = "tqltvwoykoxysrwmwwysptolwqnmrmzn\x1ftq\x1f249e31f7654c97e28297056e0f0333440d450e2a\x1f24\x1fa5cdf299f0261db43cdc6889267b8e8d46c6b1dd\x1fAlice\x1falice@example.com\x1f2026-12-25 06:05\x1ffeat,main\x1fv1.0\x1f1\x1f0\x1f1\x1f0\x1f0\x1fadd jj panel\x1e";
    let list = parse_changes(raw);
    assert_eq!(list.len(), 1);
    let c = &list[0];
    assert_eq!(c.short_change_id(), ("tqltvwoy", 2));
    assert_eq!(c.short_commit_id(), "249e31f7");
    assert_eq!(c.parents, vec!["a5cdf299f0261db43cdc6889267b8e8d46c6b1dd"]);
    assert_eq!(c.bookmarks, vec!["feat", "main"]);
    assert_eq!(c.tags, vec!["v1.0"]);
    assert!(c.working_copy);
    assert!(!c.empty);
    assert!(c.conflict);
    assert!(!c.immutable);
    assert_eq!(c.description_first_line, "add jj panel");
}

#[test]
fn expands_brace_rename_paths() {
    assert_eq!(
        expand_brace_rename("src/{old.rs => new.rs}"),
        ("src/old.rs".into(), "src/new.rs".into())
    );
    assert_eq!(
        expand_brace_rename("{a => b}/file.rs"),
        ("a/file.rs".into(), "b/file.rs".into())
    );
    assert_eq!(
        expand_brace_rename("old.rs => new.rs"),
        ("old.rs".into(), "new.rs".into())
    );
}

#[test]
fn parses_diff_summary_with_rename() {
    let root = PathBuf::from("/repo");
    let raw = "A added.rs\nM mod.rs\nD gone.rs\nR src/{a.rs => b.rs}\n";
    let files = parse_diff_summary(raw, &root);
    assert_eq!(files.len(), 4);
    assert_eq!(files[0].status, JjFileStatus::Added);
    assert_eq!(files[0].path, root.join("added.rs"));
    assert_eq!(files[3].status, JjFileStatus::Renamed);
    assert_eq!(files[3].from, Some(root.join("src/a.rs")));
    assert_eq!(files[3].path, root.join("src/b.rs"));
}

#[test]
fn parses_revision_details_merges_conflicted_files() {
    let root = PathBuf::from("/repo");
    let raw = concat!(
        "kxpokwvo00000000\x1fkx\x1f65b583be00000000\x1f65\x1fparent1 parent2\x1fBob\x1fbob@x.io\x1f2026-12-25 06:05\x1f\x1f\x1f1\x1f1\x1f1\x1f0\x1f0\x1fmerge",
        "\x1cmerge\n\nbody",
        "\x1c",
        "\x1cf.txt"
    );
    let details = parse_revision_details(raw, &root).expect("details");
    assert_eq!(details.full_description, "merge\n\nbody");
    assert_eq!(details.conflicted_files, vec![root.join("f.txt")]);
    assert_eq!(details.files.len(), 1);
    assert_eq!(details.files[0].status, JjFileStatus::Conflicted);
    assert!(details.files[0].conflicted);
}

#[test]
fn parses_op_log_evolog_and_bookmarks() {
    let ops = parse_op_log("a5340a470d37\x1f2026-12-25 06:05\x1f1\x1fnew empty commit\x1e");
    assert_eq!(ops.len(), 1);
    assert!(ops[0].current);
    assert_eq!(ops[0].id, "a5340a470d37");

    let evo = parse_evolog("249e31f7654c\x1f3a9dcf3b3648\x1f2026-12-25 06:05\x1fsnapshot\x1fsecond\x1e");
    assert_eq!(evo.len(), 1);
    assert_eq!(evo[0].commit_id, "249e31f7654c");

    let bms = parse_bookmarks(
        "main\x1f\x1f1\x1f0\x1f0\x1ftqltvwoykoxy\x1f249e31f7654c\x1emain\x1forigin\x1f1\x1f1\x1f0\x1ftqltvwoykoxy\x1f249e31f7654c\x1e",
    );
    assert_eq!(bms.len(), 2);
    assert_eq!(bms[0].display_name(), "main");
    assert_eq!(bms[1].display_name(), "main@origin");
    assert!(bms[1].tracked);
}

#[test]
fn end_to_end_real_jj_workflow() {
    let shell = Shell::default();
    let Ok(jj) = Jj::find_with(&shell, None) else {
        return;
    };
    let dir = crate::test_util::scratch("jj-e2e");
    let init = std::process::Command::new("jj")
        .args(["--no-pager", "git", "init", "--colocate"])
        .current_dir(&dir)
        .output();
    if !init.is_ok_and(|o| o.status.success()) {
        return;
    }

    assert!(is_repository(&dir));
    assert_eq!(find_root(&dir), Some(dir.clone()));

    std::fs::write(dir.join("a.txt"), "hello\n").unwrap();
    jj.describe(&dir, "@", "first change").unwrap();
    let status = jj.status(&dir, true, &Cancel::default()).unwrap();
    assert_eq!(status.full_description, "first change");
    assert_eq!(status.files.len(), 1);
    assert_eq!(status.files[0].status, JjFileStatus::Added);

    jj.new_change(&dir, &[], Some("second change")).unwrap();
    std::fs::write(dir.join("b.txt"), "world\n").unwrap();
    std::fs::write(dir.join("c.txt"), "extra\n").unwrap();
    let status2 = jj.status(&dir, true, &Cancel::default()).unwrap();
    assert_eq!(status2.files.len(), 2);

    // File-level split
    jj.split_files(&dir, "@", "split b", &[dir.join("b.txt")], false)
        .unwrap();
    let log = jj.log(&dir, None, 20, &Cancel::default()).unwrap();
    assert!(log.iter().any(|c| c.description_first_line == "split b"));

    // Bookmark, evolog, op log, file content, interdiff
    jj.bookmark_set(&dir, "feat", "@").unwrap();
    let bms = jj.bookmarks(&dir, &Cancel::default()).unwrap();
    assert!(bms.iter().any(|b| b.name == "feat" && b.remote.is_none()));

    let ops = jj.op_log(&dir, 10, &Cancel::default()).unwrap();
    assert!(!ops.is_empty());

    let evo = jj.evolog(&dir, "@", 10, &Cancel::default()).unwrap();
    assert!(!evo.is_empty());

    let content = jj
        .file_content(&dir, "@", &dir.join("c.txt"), &Cancel::default())
        .unwrap();
    assert_eq!(content.as_deref(), Some(b"extra\n".as_slice()));

    let inter = jj
        .interdiff_files(&dir, "@--", "@", &Cancel::default())
        .unwrap();
    assert!(inter.len() >= 2);

    // Undo
    jj.undo(&dir).unwrap();
}

#[test]
fn hunk_split_reconstructs_and_splits_real_repo() {
    let old = "a\nb\nc\nd\ne\nf\ng\n";
    let new = "A\nb\nc\nd\ne\nf\nG\n";
    let hunks = compute_file_hunks(old, new);
    assert_eq!(hunks.len(), 2);

    let only_first = apply_selected_hunks(old, new, &[0]);
    assert_eq!(only_first, "A\nb\nc\nd\ne\nf\ng\n");
    let only_second = apply_selected_hunks(old, new, &[1]);
    assert_eq!(only_second, "a\nb\nc\nd\ne\nf\nG\n");

    let shell = Shell::default();
    let Ok(jj) = Jj::find_with(&shell, None) else {
        return;
    };
    let dir = crate::test_util::scratch("jj-hunk-split");
    let init = std::process::Command::new("jj")
        .args(["--no-pager", "git", "init", "--colocate"])
        .current_dir(&dir)
        .output();
    if !init.is_ok_and(|o| o.status.success()) {
        return;
    }

    std::fs::write(dir.join("f.txt"), old).unwrap();
    std::fs::write(dir.join("other.txt"), "keep\n").unwrap();
    jj.describe(&dir, "@", "base").unwrap();
    jj.new_change(&dir, &[], Some("two hunks")).unwrap();
    std::fs::write(dir.join("f.txt"), new).unwrap();
    std::fs::write(dir.join("other.txt"), "changed\n").unwrap();
    let _ = jj.status(&dir, true, &Cancel::default()).unwrap();

    jj.split_file_hunks(&dir, "@", &dir.join("f.txt"), &only_first, "first hunk", false)
        .unwrap();

    let parent_f = jj
        .file_content(&dir, "@-", &dir.join("f.txt"), &Cancel::default())
        .unwrap()
        .unwrap();
    assert_eq!(String::from_utf8_lossy(&parent_f), only_first);
    let current_f = jj
        .file_content(&dir, "@", &dir.join("f.txt"), &Cancel::default())
        .unwrap()
        .unwrap();
    assert_eq!(String::from_utf8_lossy(&current_f), new);
    let parent_other = jj
        .file_content(&dir, "@-", &dir.join("other.txt"), &Cancel::default())
        .unwrap()
        .unwrap();
    assert_eq!(String::from_utf8_lossy(&parent_other), "keep\n");
}

#[test]
fn review_store_round_trips_and_tracks_staleness() {
    let dir = crate::test_util::scratch("jj-review");
    std::fs::create_dir_all(dir.join(".jj")).unwrap();

    let mut store = JjReviewStore::default();
    assert!(store.toggle_reviewed("chg1", "src/main.rs", "commit_v1"));
    let id = store.add_note("chg1", "src/main.rs", 42, "check error handling");
    assert_eq!(store.reviewed_count("chg1", ["src/main.rs", "src/lib.rs"]), 1);
    store.save(&dir).unwrap();

    let loaded = JjReviewStore::load(&dir);
    assert_eq!(loaded, store);
    let rev = loaded.file_review("chg1", "src/main.rs").unwrap();
    assert!(rev.reviewed);
    assert_eq!(rev.commit_id, "commit_v1");
    assert_eq!(loaded.notes_for("chg1").len(), 1);
    assert_eq!(loaded.notes_for("chg1")[0].line, 42);

    let mut store2 = loaded;
    assert!(store2.toggle_note_resolved("chg1", id));
    assert!(store2.notes_for("chg1")[0].resolved);
    assert!(store2.delete_note("chg1", id));
    assert!(store2.notes_for("chg1").is_empty());
}
