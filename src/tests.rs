use std::fs;
use std::path::{MAIN_SEPARATOR, Path};
use std::sync::Arc;
use std::sync::atomic::Ordering::Relaxed;
use std::time::{Duration, Instant};

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::{Terminal, backend::TestBackend};
use tempfile::{TempDir, tempdir};

use crate::app::{App, Dialog, Tab};
use crate::job::{Job, Progress};
use crate::operations::{Action, Clipboard, Transfer, child, name};
use crate::scanner::{self, Entry};
use crate::ui;

fn fixture() -> TempDir {
    let dir = tempdir().unwrap();
    fs::create_dir(dir.path().join("folder")).unwrap();
    fs::write(dir.path().join("folder/nested"), b"hello").unwrap();
    fs::write(dir.path().join("alpha.txt"), b"hello").unwrap();
    fs::write(dir.path().join("beta.txt"), b"other text").unwrap();
    fs::write(dir.path().join(".dotfile"), b"hidden").unwrap();
    dir
}

fn wait(app: &mut App) {
    let until = Instant::now() + Duration::from_secs(30);
    while app.busy() {
        assert!(Instant::now() < until, "job timed out");
        app.tick();
        std::thread::sleep(Duration::from_millis(1));
    }
}

fn launch(path: &Path) -> App {
    let mut app = App::new(path.to_path_buf());
    wait(&mut app);
    app
}

fn browse(app: &mut App, key: KeyCode) {
    let index = Arc::clone(&app.scan.as_ref().unwrap().files);
    press(app, key);
    let deadline = Instant::now() + Duration::from_secs(10);
    while app.busy() {
        assert!(Instant::now() < deadline);
        assert!(
            app.scan_job.is_none(),
            "navigation restarted recursive scanning"
        );
        app.tick();
        std::thread::sleep(Duration::from_millis(1));
    }
    assert!(Arc::ptr_eq(&index, &app.scan.as_ref().unwrap().files));
}

#[test]
fn enter_and_backspace_reuse_the_index_and_restore_the_parent_view() {
    let dir = tempdir().unwrap();
    for i in 0..20 {
        fs::create_dir(dir.path().join(format!("project-{i:02}"))).unwrap();
    }
    let project = dir.path().join("project-19");
    fs::create_dir(project.join("archive")).unwrap();
    fs::write(project.join("archive/large"), vec![1; 65536]).unwrap();
    fs::write(project.join("tiny"), b"small").unwrap();
    let mut app = launch(dir.path());
    keys(&mut app, "ss/project-");
    press(&mut app, KeyCode::Enter);
    select(&mut app, "project-19");
    render(&mut app, 80, 11);
    let position = (app.cursor.selected, app.cursor.offset);
    assert!(position.1 > 0);
    let rows = Arc::clone(&app.rows);
    let listing = Arc::clone(app.listing.as_ref().unwrap());
    fs::write(project.join("external"), b"outside snapshot").unwrap();
    for _ in 0..3 {
        browse(&mut app, KeyCode::Enter);
        assert_eq!(name(&app.path), "project-19");
        assert_eq!(app.rows.len(), 2);
        assert_eq!(app.usage(app.file().unwrap()).unwrap().size, 65536);
        assert!(app.filter.is_empty());
        browse(&mut app, KeyCode::Backspace);
        assert!(Arc::ptr_eq(&listing, app.listing.as_ref().unwrap()));
        assert!(Arc::ptr_eq(&rows, &app.rows));
        assert_eq!(app.filter, "project-");
        assert_eq!((app.cursor.selected, app.cursor.offset), position);
    }
    browse(&mut app, KeyCode::Char('['));
    assert_eq!(name(&app.path), "project-19");
    browse(&mut app, KeyCode::Char(']'));
    assert_eq!(app.filter, "project-");
    browse(&mut app, KeyCode::Enter);
    keys(&mut app, "r");
    assert_eq!(app.rows.len(), 3);
}

#[test]
fn cached_folder_scopes_tree_top_files_duplicates_and_symlinks() {
    let dir = fixture();
    let folder = dir.path().join("folder");
    fs::create_dir(folder.join("deep")).unwrap();
    fs::write(folder.join("deep/.hidden"), b"abc").unwrap();
    fs::write(dir.path().join("huge"), vec![1; 65536]).unwrap();
    #[cfg(unix)]
    std::os::unix::fs::symlink(dir.path(), folder.join("link")).unwrap();
    let mut app = launch(dir.path());
    keys(&mut app, "42ej");
    let parent_rows = Arc::clone(&app.tree.rows);
    assert_eq!(name(&app.selected().unwrap().path), "folder");
    browse(&mut app, KeyCode::Right);
    let screen = render(&mut app, 80, 15);
    assert!(
        screen.contains("nested") && screen.contains(&format!("deep{MAIN_SEPARATOR}")),
        "{screen}"
    );
    #[cfg(unix)]
    assert!(screen.contains("link@"));
    let scan = app.scan.as_ref().unwrap();
    assert_eq!(scan.current().unwrap().size, 8);
    assert_eq!(scan.current().unwrap().count, 2);
    keys(&mut app, "2");
    assert_eq!(app.tree.rows.len(), 2);
    assert_eq!(name(&app.selected().unwrap().path), "folder");
    assert!(render(&mut app, 80, 15).contains("2 files"));
    keys(&mut app, "3");
    let scan = app.scan.as_ref().unwrap();
    assert_eq!(scan.top.len(), 2);
    assert!(
        scan.top
            .iter()
            .all(|&i| scan.files[i].path.starts_with(&app.path))
    );
    keys(&mut app, "4");
    assert!(app.duplicates.as_ref().unwrap().groups.is_empty());
    browse(&mut app, KeyCode::Backspace);
    assert_eq!(app.tab, Tab::Tree);
    assert!(Arc::ptr_eq(&app.tree.rows, &parent_rows));
    assert_eq!(name(&app.selected().unwrap().path), "folder");
    assert_eq!(app.duplicates.as_ref().unwrap().groups.len(), 1);
}

#[test]
fn a_running_scan_survives_navigation_into_its_descendants() {
    let dir = fixture();
    let mut app = launch(dir.path());
    select(&mut app, "folder");
    let scan = app.scan.take().unwrap();
    let index = Arc::clone(&scan.files);
    let (release, gate) = std::sync::mpsc::channel();
    app.scan_job = Some(Job::start(move |_| {
        gate.recv_timeout(Duration::from_secs(10)).unwrap();
        Ok(scan)
    }));
    let running = Arc::clone(&app.scan_job.as_ref().unwrap().progress);
    press(&mut app, KeyCode::Enter);
    let deadline = Instant::now() + Duration::from_secs(5);
    while app.listing_job.is_some() {
        assert!(Instant::now() < deadline);
        app.tick();
    }
    assert_eq!(name(&app.path), "folder");
    assert!(!running.cancelled());
    release.send(()).unwrap();
    wait(&mut app);
    let scan = app.scan.as_ref().unwrap();
    assert!(Arc::ptr_eq(&index, &scan.files));
    assert_eq!(scan.current().unwrap().size, 5);
    browse(&mut app, KeyCode::Backspace);
    assert_eq!(app.scan.as_ref().unwrap().current().unwrap().size, 26);
}

#[test]
fn trash_in_cached_child_updates_parent_without_reviving_old_rows() {
    let dir = fixture();
    let mut app = launch(dir.path());
    select(&mut app, "folder");
    browse(&mut app, KeyCode::Enter);
    remove_from_view(&mut app, &["nested"], 1);
    assert_eq!(app.scan.as_ref().unwrap().current().unwrap().size, 0);
    browse(&mut app, KeyCode::Backspace);
    assert_eq!(app.scan.as_ref().unwrap().current().unwrap().size, 21);
    assert_eq!(app.usage(app.file().unwrap()).unwrap().size, 0);
    browse(&mut app, KeyCode::Enter);
    assert!(app.rows.is_empty());
}

#[test]
fn moving_above_start_reuses_the_existing_branch_and_measures_siblings() {
    let dir = fixture();
    let mut app = launch(&dir.path().join("folder"));
    let file = Arc::clone(&app.scan.as_ref().unwrap().files[0]);
    press(&mut app, KeyCode::Backspace);
    wait(&mut app);
    let scan = app.scan.as_ref().unwrap();
    assert!(scan.files.iter().any(|e| Arc::ptr_eq(e, &file)));
    assert_eq!(scan.current().unwrap().size, 26);
    assert_eq!(name(&app.file().unwrap().path), "folder");
    browse(&mut app, KeyCode::Enter);
    assert_eq!(app.scan.as_ref().unwrap().current().unwrap().size, 5);
}

#[test]
fn deep_navigation_outlives_recent_view_cache_without_rescanning() {
    let dir = tempdir().unwrap();
    let mut path = dir.path().to_owned();
    for _ in 0..12 {
        path.push("child");
    }
    fs::create_dir_all(&path).unwrap();
    fs::write(path.join("payload"), vec![1; 32768]).unwrap();
    let mut app = launch(dir.path());
    for _ in 0..12 {
        browse(&mut app, KeyCode::Enter);
        assert_eq!(app.scan.as_ref().unwrap().current().unwrap().size, 32768);
    }
    assert_eq!(name(&app.file().unwrap().path), "payload");
    for _ in 0..12 {
        browse(&mut app, KeyCode::Backspace);
        assert_eq!(name(&app.file().unwrap().path), "child");
        assert_eq!(app.usage(app.file().unwrap()).unwrap().size, 32768);
    }
    assert_eq!(app.path, dir.path().canonicalize().unwrap());
}

fn press(app: &mut App, key: KeyCode) {
    app.key(KeyEvent::new(key, KeyModifiers::NONE), 10);
}

fn select(app: &mut App, filename: &str) {
    let listing = app.listing.as_ref().unwrap();
    let row = app
        .rows
        .iter()
        .position(|&i| name(&listing.entries[i].path) == filename)
        .unwrap();
    press(app, KeyCode::Home);
    for _ in 0..row {
        press(app, KeyCode::Down);
    }
    assert_eq!(name(&app.file().unwrap().path), filename);
}

fn keys(app: &mut App, keys: &str) {
    for ch in keys.chars() {
        press(app, KeyCode::Char(ch));
        wait(app);
    }
}

fn render(app: &mut App, width: u16, height: u16) -> String {
    let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
    terminal.draw(|frame| ui::draw(frame, app)).unwrap();
    terminal
        .backend()
        .buffer()
        .content()
        .chunks(width as usize)
        .map(|line| line.iter().map(|cell| cell.symbol()).collect::<String>())
        .collect::<Vec<_>>()
        .join("\n")
}

#[test]
fn single_file_and_nested_totals_are_reported() {
    let dir = fixture();
    let single = scanner::scan(&dir.path().join("alpha.txt"), &Progress::default()).unwrap();
    assert_eq!(single.files.len(), 1);
    assert_eq!(single.files[0].size, 5);
    assert!(single.dirs.is_empty());
    let progress = Progress::default();
    let scan = scanner::scan(dir.path(), &progress).unwrap();
    assert_eq!(scan.dirs[0].count, 4);
    assert_eq!(scan.dirs[0].size, 26);
    assert_eq!(progress.bytes.load(Relaxed), 26);
    assert_eq!(scan.files[scan.top[0]].size, 10);
}

#[test]
fn refresh_drops_stale_duplicates_and_updates_nested_totals() {
    let dir = fixture();
    let mut app = launch(dir.path());
    keys(&mut app, "4");
    assert_eq!(app.copy, 1);
    assert_eq!(app.duplicates.as_ref().unwrap().savings, 5);
    fs::remove_file(dir.path().join("folder/nested")).unwrap();
    keys(&mut app, "r");
    assert!(app.duplicates.as_ref().unwrap().groups.is_empty());
    let scan = app.scan.as_ref().unwrap();
    assert_eq!(scan.dirs[0].size, 21);
    assert_eq!(scan.dirs[1].size, 0);
    assert_eq!(scan.top.len(), 3);
    fs::remove_dir(dir.path().join("folder")).unwrap();
    keys(&mut app, "2re");
    assert_eq!(app.tree.rows.len(), 1);
}

#[test]
fn selecting_keep_prevents_trash_and_confirmation_defaults_to_cancel() {
    let dir = fixture();
    let mut app = launch(dir.path());
    keys(&mut app, "4d");
    assert!(matches!(
        app.dialog,
        Some(Dialog::Trash { keep: Some(_), .. })
    ));
    press(&mut app, KeyCode::Enter);
    assert!(app.dialog.is_none());
    keys(&mut app, "Kd");
    assert_eq!(app.copy, 0);
    assert!(app.dialog.is_none());
    assert!(app.action.is_none());
}

#[test]
fn root_and_ancestors_are_protected() {
    let parent = tempdir().unwrap();
    let dir = tempfile::tempdir_in(parent.path()).unwrap();
    let mut app = launch(dir.path());
    keys(&mut app, "2d");
    assert!(app.dialog.is_none());
    keys(&mut app, "hd");
    assert_eq!(
        app.selected().unwrap().path,
        dir.path().canonicalize().unwrap()
    );
    assert!(app.dialog.is_none());
    let entry = app.selected().unwrap().clone();
    keys(&mut app, " ");
    assert!(app.marked.is_empty());
    let action = Action::Rename(entry.clone(), entry.path.with_extension("other"));
    assert!(action.run(&entry.path, &Progress::default()).is_err());
    assert!(entry.path.exists());
}

#[test]
fn item_removed_before_confirmation_is_removed_from_views() {
    let dir = fixture();
    let mut app = launch(dir.path());
    select(&mut app, "alpha.txt");
    keys(&mut app, "d");
    fs::remove_file(dir.path().join("alpha.txt")).unwrap();
    keys(&mut app, "y3");
    assert_eq!(app.scan.as_ref().unwrap().files.len(), 3);
    assert_eq!(app.rows.len(), 3);
}

#[test]
fn marks_span_files_tree_and_top_files_without_overlapping_targets() {
    let dir = fixture();
    let root = dir.path();
    fs::create_dir(root.join("folder/deep")).unwrap();
    fs::write(root.join("folder/deep/payload"), vec![1; 65536]).unwrap();
    let mut app = launch(root);
    select(&mut app, "alpha.txt");
    keys(&mut app, " 3");
    assert_eq!(name(&app.selected().unwrap().path), "payload");
    keys(&mut app, " 2eG");
    assert_eq!(name(&app.selected().unwrap().path), "deep");
    keys(&mut app, " ");
    assert_eq!(app.marked.len(), 2);
    assert_eq!(app.selection.as_ref().unwrap().logical, 65541);
    assert!(render(&mut app, 80, 14).contains("●"));
    keys(&mut app, "d");
    let review = render(&mut app, 80, 14);
    assert!(
        review.contains(&format!("folder{MAIN_SEPARATOR}deep{MAIN_SEPARATOR}"))
            && review.contains("alpha.txt"),
        "{review}"
    );
    press(&mut app, KeyCode::Esc);
    keys(&mut app, "k ");
    assert_eq!(app.marked.len(), 2);
    assert_eq!(app.selection.as_ref().unwrap().logical, 65546);
    keys(&mut app, "3g ");
    assert_eq!(app.marked.len(), 2);
    press(&mut app, KeyCode::Delete);
    assert!(matches!(app.dialog, Some(Dialog::TrashMarked)));
    let review = render(&mut app, 80, 14);
    assert!(review.contains(&format!("folder{MAIN_SEPARATOR}")) && review.contains("alpha.txt"));
    press(&mut app, KeyCode::Esc);
    press(&mut app, KeyCode::Esc);
    assert!(app.marked.is_empty());
}

#[test]
fn shift_arrows_extend_without_toggling_previous_marks() {
    let dir = fixture();
    let mut app = launch(dir.path());
    for key in [KeyCode::Down, KeyCode::Down, KeyCode::Up] {
        app.key(KeyEvent::new(key, KeyModifiers::SHIFT), 10);
    }
    wait(&mut app);
    assert_eq!(app.marked.len(), 3);
    assert_eq!(app.cursor.selected, 1);
    keys(&mut app, "d");
    assert!(render(&mut app, 80, 14).contains("Trash 3 marked?"));
    press(&mut app, KeyCode::Enter);
    assert!(app.action.is_none());
}

// Exercise the post-Trash worker using a test recovery directory on this
// volume. Keep the system Trash untouched and catch any automatic disk scans.
fn remove_from_view(app: &mut App, paths: &[&str], completed: usize) {
    let recovery = tempdir().unwrap();
    let targets: Vec<_> = paths
        .iter()
        .map(|p| Entry::read(app.path.join(p)).unwrap())
        .collect();
    app.test_trash(targets, recovery.path().to_owned(), completed);
    let until = Instant::now() + Duration::from_secs(10);
    while app.busy() {
        assert!(Instant::now() < until);
        assert!(app.listing_job.is_none() && app.scan_job.is_none() && app.dup_job.is_none());
        app.tick();
        std::thread::sleep(Duration::from_millis(1));
    }
}

#[test]
fn nested_trash_keeps_expansion_scroll_and_siblings_until_manual_refresh() {
    let dir = tempdir().unwrap();
    let root = dir.path();
    for i in 0..15 {
        fs::create_dir_all(root.join(format!("project{i}/cache"))).unwrap();
        fs::write(root.join(format!("project{i}/cache/file")), vec![1; 8192]).unwrap();
    }
    let mut app = launch(root);
    keys(&mut app, "2e");
    for _ in 0..16 {
        press(&mut app, KeyCode::Down);
    }
    render(&mut app, 80, 11);
    let row = app.tree.cursor.selected;
    let offset = app.tree.cursor.offset;
    assert!(offset > 0);
    let selected = app.selected().unwrap().path.clone();
    let parent = selected.parent().unwrap().to_owned();
    let scan = app.scan.as_ref().unwrap();
    let next = scan.dirs[app.tree.rows[row + 1]].entry.path.clone();
    // This unrelated change would appear if Trash re-read the directory.
    fs::create_dir(root.join("appears-after-refresh")).unwrap();
    let relative = selected
        .strip_prefix(&app.path)
        .unwrap()
        .to_str()
        .unwrap()
        .to_string();
    remove_from_view(&mut app, &[&relative], 1);
    assert_eq!(app.tab, Tab::Tree);
    assert_eq!(app.tree.cursor.selected, row);
    assert_eq!(app.tree.cursor.offset, offset);
    assert_eq!(app.selected().unwrap().path, next);
    assert_eq!(app.tree.rows.len(), 30);
    assert!(app.tree.expanded.iter().all(|&b| b));
    assert_eq!(app.rows.len(), 15);
    let scan = app.scan.as_ref().unwrap();
    assert_eq!(scan.dirs[0].count, 14);
    assert_eq!(scan.dirs[0].size, 14 * 8192);
    assert_eq!(scan.folders[&parent].size, 0);
    assert!(scan.files.iter().all(|f| !f.path.starts_with(&selected)));
    scan.dirs
        .iter()
        .find(|d| d.entry.path == parent)
        .unwrap()
        .entry
        .check_current()
        .unwrap();
    keys(&mut app, "r");
    assert_eq!(app.rows.len(), 16);
}

#[test]
fn partial_batch_keeps_failed_items_filter_and_cached_duplicate_groups() {
    let dir = fixture();
    let root = dir.path();
    fs::write(root.join("extra.txt"), b"hello").unwrap();
    fs::write(root.join("untouched.txt"), b"other text").unwrap();
    let mut app = launch(root);
    keys(&mut app, "41/txt");
    press(&mut app, KeyCode::Enter);
    select(&mut app, "beta.txt");
    remove_from_view(&mut app, &["alpha.txt", "beta.txt"], 1);
    assert_eq!(app.filter, "txt");
    assert_eq!(app.rows.len(), 3);
    assert_eq!(name(&app.file().unwrap().path), "beta.txt");
    assert_eq!(app.scan.as_ref().unwrap().top.len(), 5);
    let dups = app.duplicates.as_ref().unwrap();
    assert_eq!(dups.savings, 15);
    assert_eq!(dups.groups.len(), 2);
    keys(&mut app, "4");
    remove_from_view(&mut app, &["beta.txt", "folder"], 2);
    assert!(app.duplicates.as_ref().unwrap().groups.is_empty());
    assert_eq!(app.scan.as_ref().unwrap().files.len(), 3);
    assert_eq!(app.tree.rows.len(), 1);
    assert_eq!(app.rows.len(), 2);
    assert!(render(&mut app, 80, 14).contains("No duplicate files"));
}

#[test]
fn missing_root_is_an_error_and_can_be_retried() {
    let dir = tempdir().unwrap();
    let root = dir.path().join("missing");
    let mut app = launch(&root);
    assert!(app.listing.is_none());
    assert!(render(&mut app, 80, 24).contains("Cannot read"));
    fs::create_dir(root).unwrap();
    keys(&mut app, "r");
    assert!(render(&mut app, 60, 12).contains("Empty folder"));
}

#[test]
fn hard_links_are_not_extra_copies_and_symlinks_are_not_traversed() {
    let dir = fixture();
    fs::hard_link(dir.path().join("alpha.txt"), dir.path().join("alias")).unwrap();
    #[cfg(unix)]
    std::os::unix::fs::symlink(dir.path(), dir.path().join("loop")).unwrap();
    let scan = scanner::scan(dir.path(), &Progress::default()).unwrap();
    assert_eq!(scan.dirs.len(), 2);
    let progress = Progress::default();
    let dups = scanner::duplicates(&scan, &progress).unwrap();
    assert_eq!(dups.savings, 5);
    assert_eq!(progress.total.load(Relaxed), progress.items.load(Relaxed));
}

#[test]
fn missing_or_different_kept_copy_aborts_cleanup() {
    let dir = fixture();
    let source = Entry::read(dir.path().join("alpha.txt")).unwrap();
    let keep = Entry::read(dir.path().join("folder/nested")).unwrap();
    let p = Progress::default();
    scanner::verify_copy(&source, &keep, &p).unwrap();
    fs::write(&keep.path, b"other").unwrap();
    let changed = Entry::read(keep.path.clone()).unwrap();
    assert!(scanner::verify_copy(&source, &changed, &p).is_err());
    fs::remove_file(&keep.path).unwrap();
    let action = Action::Trash {
        entry: source.clone(),
        keep: Some(keep),
    };
    assert!(action.run(dir.path(), &p).is_err());
    assert!(source.path.exists());
}

#[test]
fn failed_hash_is_reported_as_incomplete() {
    let dir = fixture();
    let scan = scanner::scan(dir.path(), &Progress::default()).unwrap();
    fs::remove_file(dir.path().join("alpha.txt")).unwrap();
    let result = scanner::duplicates(&scan, &Progress::default()).unwrap();
    assert_eq!(result.issues.count, 1);
    assert!(result.issues.examples[0].contains("alpha.txt"));
}

#[test]
fn no_overwrite_or_recursive_copy() {
    let dir = fixture();
    let p = Progress::default();
    let entry = Entry::read(dir.path().join("alpha.txt")).unwrap();
    let existing = dir.path().join("beta.txt");
    let rename = Action::Rename(entry.clone(), existing.clone());
    assert!(rename.run(dir.path(), &p).is_err());
    assert_eq!(fs::read(existing).unwrap(), b"other text");
    let clip = Clipboard::new(Transfer::Copy, vec![entry]);
    assert!(
        Action::Paste(clip, dir.path().into())
            .run(dir.path(), &p)
            .is_err()
    );
    let folder = dir.path().join("folder");
    let clip = Clipboard::new(Transfer::Copy, vec![Entry::read(folder.clone()).unwrap()]);
    assert!(
        Action::Paste(clip, folder.clone())
            .run(dir.path(), &p)
            .is_err()
    );
    assert!(!folder.join("folder").exists());
    for name in ["", "..", ".", "../escape", "a/b", "/root", "a/"] {
        assert!(child(dir.path(), name).is_err());
    }
}

#[test]
fn mark_filter_copy_move_and_history_work_together() {
    let dir = fixture();
    let mut app = launch(dir.path());
    keys(&mut app, "/TXT");
    press(&mut app, KeyCode::Enter);
    assert_eq!(app.rows.len(), 2);
    keys(&mut app, "  y");
    press(&mut app, KeyCode::Esc);
    wait(&mut app);
    select(&mut app, "folder");
    keys(&mut app, "lp");
    assert_eq!(
        fs::read(dir.path().join("folder/beta.txt")).unwrap(),
        b"other text"
    );
    keys(&mut app, "[]");
    assert_eq!(name(&app.path), "folder");
    select(&mut app, "nested");
    keys(&mut app, "xhp");
    assert!(dir.path().join("nested").exists());
    assert!(!dir.path().join("folder/nested").exists());
    assert!(app.clipboard.is_none());
}

#[test]
fn new_folder_and_rename_refocus_after_sort() {
    let dir = fixture();
    let mut app = launch(dir.path());
    keys(&mut app, "nInbox");
    press(&mut app, KeyCode::Enter);
    wait(&mut app);
    assert_eq!(name(&app.selected().unwrap().path), "Inbox");
    keys(&mut app, "R");
    app.paste_text(" 2026");
    press(&mut app, KeyCode::Enter);
    wait(&mut app);
    keys(&mut app, "s.");
    assert_eq!(name(&app.selected().unwrap().path), "Inbox 2026");
    assert!(dir.path().join("Inbox 2026").is_dir());
    assert_eq!(app.rows.len(), 4);
}

#[test]
fn pasted_commands_cannot_confirm_trash() {
    let dir = fixture();
    let mut app = launch(dir.path());
    select(&mut app, "alpha.txt");
    keys(&mut app, "d");
    app.paste_text("y");
    assert!(matches!(app.dialog, Some(Dialog::Trash { .. })));
    assert!(app.action.is_none());
}

#[test]
fn cancelling_detaches_old_result_and_navigation_stays_available() {
    let dir = fixture();
    let mut app = launch(dir.path());
    app.scan_job = Some(Job::start(|p| {
        while !p.cancelled() {
            std::thread::sleep(Duration::from_millis(1));
        }
        Err(std::io::Error::other("stale worker"))
    }));
    let progress = Arc::clone(&app.scan_job.as_ref().unwrap().progress);
    press(&mut app, KeyCode::Char('2'));
    assert!(render(&mut app, 80, 24).contains("Esc Cancel"));
    press(&mut app, KeyCode::Char('1'));
    press(&mut app, KeyCode::Down);
    assert_eq!(app.cursor.selected, 1);
    press(&mut app, KeyCode::Esc);
    assert!(progress.cancelled());
    keys(&mut app, "2r");
    assert!(app.scan.is_some());
    assert!(app.stopped.is_none());
    keys(&mut app, "q");
    assert!(app.quit);
}

#[test]
fn unicode_names_and_dialogs_fit_common_terminal_sizes() {
    let dir = fixture();
    fs::write(
        dir.path().join("長い名前のファイル-🗂️-project-notes.txt"),
        b"hello",
    )
    .unwrap();
    let mut app = launch(dir.path());
    for (width, height) in [(32, 7), (60, 12), (80, 24), (120, 36)] {
        for key in ["1", "2", "3", "4"] {
            keys(&mut app, key);
            let screen = render(&mut app, width, height);
            assert!(screen.contains("Help") && screen.contains("Quit"));
            if app.tab == Tab::Duplicates {
                keys(&mut app, "d");
                let confirm = render(&mut app, width, height);
                assert!(confirm.contains("Esc Cancel") && confirm.contains("y Trash"));
                press(&mut app, KeyCode::Esc);
            }
        }
        keys(&mut app, "?");
        let help = render(&mut app, width, height);
        assert!(help.contains("Keyboard shortcuts"));
        assert!(!help.contains("Press y/n"));
        press(&mut app, KeyCode::Esc);
    }
    keys(&mut app, "1");
    assert!(render(&mut app, 80, 24).contains("notes.txt"));
}

#[test]
fn refresh_after_cancelling_in_files_restarts_duplicate_check() {
    let dir = fixture();
    let mut app = launch(dir.path());
    keys(&mut app, "4");
    app.duplicates = None;
    app.dup_job = Some(Job::start(|p| {
        while !p.cancelled() {
            std::thread::sleep(Duration::from_millis(1));
        }
        Err(std::io::Error::other("stale worker"))
    }));
    press(&mut app, KeyCode::Char('1'));
    press(&mut app, KeyCode::Esc);
    keys(&mut app, "r");
    assert_eq!(app.tab, Tab::Files);
    assert_eq!(app.duplicates.as_ref().unwrap().groups.len(), 1);
}

#[test]
fn cancelled_transfer_never_publishes_the_target() {
    let dir = fixture();
    let p = Progress::default();
    let clip = Clipboard::new(
        Transfer::Copy,
        vec![Entry::read(dir.path().join("alpha.txt")).unwrap()],
    );
    p.cancel();
    assert!(
        Action::Paste(clip, dir.path().join("folder"))
            .run(dir.path(), &p)
            .is_err()
    );
    assert!(!dir.path().join("folder/alpha.txt").exists());
    assert!(dir.path().join("alpha.txt").exists());
}

#[test]
#[cfg(unix)]
fn folder_copy_preserves_links_without_following_them() {
    let dir = fixture();
    let folder = dir.path().join("folder");
    std::os::unix::fs::symlink("..", folder.join("parent")).unwrap();
    let clip = Clipboard::new(Transfer::Copy, vec![Entry::read(folder).unwrap()]);
    let destination = dir.path().join("copies");
    fs::create_dir(&destination).unwrap();
    Action::Paste(clip, destination.clone())
        .run(dir.path(), &Progress::default())
        .unwrap();
    assert_eq!(
        fs::read_link(destination.join("folder/parent")).unwrap(),
        Path::new("..")
    );
    assert_eq!(
        fs::read(destination.join("folder/nested")).unwrap(),
        b"hello"
    );
}

#[test]
fn invalid_folder_names_show_an_error_without_losing_input() {
    let dir = fixture();
    let mut app = launch(dir.path());
    keys(&mut app, "n../bad");
    press(&mut app, KeyCode::Enter);
    let screen = render(&mut app, 60, 12);
    assert!(screen.contains("../bad"));
    assert!(screen.contains("Enter one name"));
}

#[test]
#[ignore = "set WIMS_BENCH_DIR to a large existing folder"]
fn benchmark_filter_input() {
    let path = std::env::var_os("WIMS_BENCH_DIR").unwrap();
    let mut app = launch(Path::new(&path));
    let mut input = vec![];
    let mut completion = vec![];
    keys(&mut app, "/");
    for ch in "library-12345".chars() {
        let start = Instant::now();
        press(&mut app, KeyCode::Char(ch));
        input.push(start.elapsed());
        wait(&mut app);
        completion.push(start.elapsed());
    }
    input.sort();
    completion.sort();
    eprintln!(
        "{} entries, {} matches. Input median {:?}, max {:?}, results median {:?}",
        app.listing.as_ref().unwrap().entries.len(),
        app.rows.len(),
        input[input.len() / 2],
        input.last().unwrap(),
        completion[completion.len() / 2]
    );
}

#[test]
fn rapid_filter_input_keeps_only_the_last_request() {
    let dir = fixture();
    let mut app = launch(dir.path());
    keys(&mut app, "/");
    for ch in "alpha".chars() {
        press(&mut app, KeyCode::Char(ch));
    }
    press(&mut app, KeyCode::Enter);
    press(&mut app, KeyCode::Char('2'));
    assert_eq!(app.tab, Tab::Tree);
    wait(&mut app);
    keys(&mut app, "1");
    assert_eq!(app.rows.len(), 1);
    assert_eq!(name(&app.file().unwrap().path), "alpha.txt");
    keys(&mut app, "/");
    app.paste_text("no matches");
    press(&mut app, KeyCode::Esc);
    wait(&mut app);
    assert_eq!(app.filter, "alpha");
    assert_eq!(app.rows.len(), 1);
}

#[test]
fn marked_totals_and_filtering_do_not_revisit_hidden_items_on_draw() {
    let dir = fixture();
    let mut app = launch(dir.path());
    select(&mut app, "alpha.txt");
    keys(&mut app, " ");
    select(&mut app, "beta.txt");
    keys(&mut app, " ");
    assert_eq!(app.selection.as_ref().unwrap().logical, 15);
    select(&mut app, "beta.txt");
    keys(&mut app, " ");
    assert_eq!(app.selection.as_ref().unwrap().logical, 5);
    keys(&mut app, ".");
    assert!(app.selection.is_none());
    assert!(app.marked.is_empty());
}

#[test]
fn selection_counts_only_allocations_whose_last_link_is_marked() {
    let dir = tempdir().unwrap();
    let root = dir.path();
    fs::create_dir_all(root.join("a/deep")).unwrap();
    fs::create_dir(root.join("b")).unwrap();
    let original = root.join("a/deep/data");
    fs::write(&original, vec![1u8; 65536]).unwrap();
    for path in ["a/another", "b/data", "loose"] {
        fs::hard_link(&original, root.join(path)).unwrap();
    }
    let internal = root.join("a/private");
    fs::write(&internal, vec![2u8; 16384]).unwrap();
    fs::hard_link(&internal, root.join("a/deep/private")).unwrap();
    let own = Entry::read(internal).unwrap().allocated.unwrap();
    let shared = Entry::read(original).unwrap().allocated.unwrap();
    let mut app = launch(root);
    for item in ["a", "b"] {
        select(&mut app, item);
        keys(&mut app, " ");
        let selection = app.selection.as_ref().unwrap();
        assert_eq!(selection.bytes, own);
        assert!(selection.shared);
    }
    select(&mut app, "loose");
    keys(&mut app, " ");
    let selection = app.selection.as_ref().unwrap();
    assert_eq!(selection.bytes, own + shared);
    assert!(!selection.shared);
    select(&mut app, "b");
    keys(&mut app, " s");
    assert_eq!(app.selection.as_ref().unwrap().bytes, own);
    assert!(render(&mut app, 80, 14).contains("Shared data excluded"));
}

#[test]
fn marked_estimate_uses_allocated_bytes_even_in_logical_sort() {
    let dir = tempdir().unwrap();
    let sparse = dir.path().join("sparse");
    fs::File::create(&sparse)
        .unwrap()
        .set_len(64 * 1024 * 1024)
        .unwrap();
    let data = dir.path().join("files");
    fs::create_dir(&data).unwrap();
    fs::write(data.join("regular"), vec![7; 16384]).unwrap();
    let expected = Entry::read(sparse).unwrap().allocated.unwrap()
        + Entry::read(data.join("regular"))
            .unwrap()
            .allocated
            .unwrap();
    let mut app = launch(dir.path());
    keys(&mut app, "s  ");
    let selection = app.selection.as_ref().unwrap();
    assert_eq!(selection.bytes, expected);
    assert_eq!(selection.folders, 1);
    let label = format!(
        "≈{} freed after emptying Trash",
        scanner::format_size(expected)
    );
    assert!(render(&mut app, 80, 14).contains(&label));
    press(&mut app, KeyCode::Delete);
    assert!(render(&mut app, 80, 14).contains(&label));
    press(&mut app, KeyCode::Esc);
    assert_eq!(app.marked.len(), 2);
}

#[test]
fn folder_marks_recalculate_after_scan_and_flag_missing_data() {
    let dir = fixture();
    let mut app = launch(dir.path());
    select(&mut app, "folder");
    let scan = app.scan.take().unwrap();
    let expected = scan.dirs[1].allocated.unwrap();
    keys(&mut app, " ");
    assert!(app.selection.as_ref().unwrap().incomplete);
    assert!(render(&mut app, 80, 14).contains("Estimate incomplete"));
    app.scan_job = Some(Job::start(move |_| Ok(scan)));
    wait(&mut app);
    let selection = app.selection.as_ref().unwrap();
    assert!(!selection.incomplete);
    assert_eq!(selection.bytes, expected);
    assert_eq!(selection.logical, 5);
    press(&mut app, KeyCode::Esc);
    assert!(app.marked.is_empty() && app.selection.is_none());
}

#[test]
fn marked_trash_review_includes_filtered_marks_and_defaults_to_cancel() {
    let dir = fixture();
    let mut app = launch(dir.path());
    select(&mut app, "folder");
    keys(&mut app, " ");
    select(&mut app, "alpha.txt");
    keys(&mut app, " /beta");
    press(&mut app, KeyCode::Enter);
    assert_eq!(name(&app.file().unwrap().path), "beta.txt");
    keys(&mut app, "d");
    assert!(matches!(app.dialog, Some(Dialog::TrashMarked)));
    let dialog = render(&mut app, 80, 16);
    for label in [
        "Trash 2 marked?",
        &format!("folder{MAIN_SEPARATOR}"),
        "alpha.txt",
        "Filter won't limit Trash",
        "Includes folder contents",
        "y Trash all",
    ] {
        assert!(dialog.contains(label), "{dialog}");
    }
    app.paste_text("y");
    assert!(app.action.is_none());
    press(&mut app, KeyCode::Enter);
    assert!(app.dialog.is_none() && app.action.is_none());
    assert_eq!(app.marked.len(), 2);
    keys(&mut app, "dn");
    assert!(app.dialog.is_none() && app.action.is_none());
    assert!(dir.path().join("folder/nested").is_file());
    assert!(dir.path().join("alpha.txt").is_file());
    keys(&mut app, "d");
    fs::remove_file(dir.path().join("alpha.txt")).unwrap();
    keys(&mut app, "y");
    assert!(app.notice.as_ref().unwrap().error);
    assert!(dir.path().join("folder/nested").is_file());
    assert!(dir.path().join("beta.txt").is_file());
    assert!(app.marked.is_empty());
}

#[test]
fn marked_review_scrolls_in_the_smallest_terminal() {
    let dir = tempdir().unwrap();
    for i in 0..15 {
        fs::write(dir.path().join(format!("item-{i:02}")), b"test").unwrap();
    }
    let mut app = launch(dir.path());
    for _ in 0..15 {
        press(&mut app, KeyCode::Char(' '));
    }
    wait(&mut app);
    assert!(render(&mut app, 32, 7).contains("d Trash"));
    keys(&mut app, "d");
    let first = render(&mut app, 32, 7);
    assert!(
        first.contains("Trash 15 marked?") && first.contains("1  item-"),
        "{first}"
    );
    press(&mut app, KeyCode::PageDown);
    press(&mut app, KeyCode::PageDown);
    let last = render(&mut app, 32, 7);
    assert!(last.contains("15  item-"), "{last}");
    press(&mut app, KeyCode::Esc);
    assert_eq!(app.marked.len(), 15);
}

#[test]
fn on_disk_column_matches_file_allocation_and_deduplicates_sibling_links() {
    let dir = tempdir().unwrap();
    let a = dir.path().join("a");
    let b = dir.path().join("b");
    fs::create_dir(&a).unwrap();
    fs::create_dir(&b).unwrap();
    let path = a.join("file");
    fs::write(&path, vec![42u8; 8192]).unwrap();
    fs::hard_link(&path, b.join("alias")).unwrap();
    fs::hard_link(&path, a.join("alias")).unwrap();
    let entry = Entry::read(path).unwrap();
    assert!(entry.allocated.is_some());
    let mut app = launch(dir.path());
    keys(&mut app, "2");
    let scan = app.scan.as_ref().unwrap();
    assert_eq!(scan.dirs[0].size, 3 * 8192);
    assert!(scan.dirs.iter().all(|d| d.allocated == entry.allocated));
    assert!(render(&mut app, 80, 24).contains("On disk"));
    keys(&mut app, "3i");
    assert!(render(&mut app, 60, 12).contains("On disk"));
}

#[test]
#[cfg(unix)]
fn sparse_file_uses_reported_blocks_and_keeps_logical_length() {
    use std::os::unix::fs::MetadataExt;
    let dir = tempdir().unwrap();
    let path = dir.path().join("sparse");
    let file = fs::File::create(&path).unwrap();
    file.set_len(16 * 1024 * 1024).unwrap();
    let entry = Entry::read(path).unwrap();
    assert_eq!(entry.size, 16 * 1024 * 1024);
    assert_eq!(
        entry.allocated,
        Some(file.metadata().unwrap().blocks() * 512)
    );
}

#[test]
fn move_batch_retains_only_unfinished_clipboard_entries_on_failure() {
    let dir = fixture();
    fs::write(dir.path().join("folder/beta.txt"), b"existing").unwrap();
    let mut app = launch(dir.path());
    select(&mut app, "alpha.txt");
    keys(&mut app, " ");
    select(&mut app, "beta.txt");
    keys(&mut app, " x");
    select(&mut app, "folder");
    keys(&mut app, "lp");
    assert_eq!(
        fs::read(dir.path().join("folder/alpha.txt")).unwrap(),
        b"hello"
    );
    assert_eq!(
        fs::read(dir.path().join("folder/beta.txt")).unwrap(),
        b"existing"
    );
    let left = app.clipboard.as_ref().unwrap().remaining();
    assert_eq!(left.len(), 1);
    assert_eq!(name(&left[0].path), "beta.txt");
    assert!(app.notice.as_ref().unwrap().error);
}

#[test]
#[ignore = "set WIMS_SECOND_VOLUME to a directory on a second volume"]
fn real_cross_volume_prompt_defaults_to_cancel() {
    let src = fixture();
    let dst = tempfile::tempdir_in(std::env::var_os("WIMS_SECOND_VOLUME").unwrap()).unwrap();
    let mut app = launch(src.path());
    select(&mut app, "alpha.txt");
    keys(&mut app, "xL");
    app.paste_text(&dst.path().display().to_string());
    press(&mut app, KeyCode::Enter);
    wait(&mut app);
    keys(&mut app, "p");
    assert!(matches!(app.dialog, Some(Dialog::AcrossVolumes(_))));
    assert!(render(&mut app, 60, 12).contains("trash each original"));
    press(&mut app, KeyCode::Enter);
    wait(&mut app);
    assert!(src.path().join("alpha.txt").exists());
    assert!(!dst.path().join("alpha.txt").exists());
    assert!(app.clipboard.is_some());
}

#[test]
fn filter_keystrokes_during_loading_do_not_trigger_commands() {
    let dir = fixture();
    let mut app = App::new(dir.path().to_owned());
    press(&mut app, KeyCode::Char('/'));
    for ch in "rq4".chars() {
        press(&mut app, KeyCode::Char(ch));
    }
    press(&mut app, KeyCode::Enter);
    wait(&mut app);
    assert!(!app.quit);
    assert_eq!(app.tab, Tab::Files);
    assert_eq!(app.filter, "rq4");
    assert!(app.rows.is_empty());
}

#[test]
fn tree_expansion_does_not_block_the_input_loop() {
    let dir = fixture();
    fs::create_dir(dir.path().join("folder/deeper")).unwrap();
    let mut app = launch(dir.path());
    keys(&mut app, "2");
    press(&mut app, KeyCode::Char('e'));
    assert!(app.tree_job.is_some());
    press(&mut app, KeyCode::Char('1'));
    assert_eq!(app.tab, Tab::Files);
    wait(&mut app);
    assert_eq!(app.tree.rows.len(), 3);
}

#[test]
fn cleanup_view_ranks_files_and_recursive_folders_together() {
    let dir = fixture();
    let folder = dir.path().join("folder");
    fs::create_dir(folder.join("deep")).unwrap();
    fs::write(folder.join("deep/.hidden"), vec![1u8; 20]).unwrap();
    fs::create_dir(dir.path().join("empty")).unwrap();
    let mut app = launch(dir.path());
    assert_eq!(app.sort, scanner::Sort::Allocated);
    let screen = render(&mut app, 80, 24);
    assert!(screen.contains("On disk ↓") && screen.contains("Disk share"));
    keys(&mut app, "s");
    let listing = app.listing.as_ref().unwrap();
    assert_eq!(app.sort, scanner::Sort::Size);
    let order: Vec<_> = app
        .rows
        .iter()
        .map(|&i| name(&listing.entries[i].path))
        .collect();
    assert_eq!(
        order,
        ["folder", "beta.txt", ".dotfile", "alpha.txt", "empty"]
    );
    assert_eq!(app.usage(app.file().unwrap()).unwrap().size, 25);
    let screen = render(&mut app, 80, 24);
    let line = screen
        .lines()
        .find(|line| line.contains(&format!("folder{MAIN_SEPARATOR}")))
        .unwrap();
    assert!(line.contains("25 B") && line.contains("54%"), "{line}");
    assert!(screen.contains("46 B total"));
    assert!(screen.contains("Size ↓"));
    keys(&mut app, "i");
    let info = render(&mut app, 60, 14);
    assert!(info.contains("25 B") && info.contains("2 files"));
    press(&mut app, KeyCode::Esc);
    keys(&mut app, "d");
    assert!(render(&mut app, 80, 14).contains("25 B"));
    press(&mut app, KeyCode::Esc);
    keys(&mut app, "  ");
    assert_eq!(app.selection.as_ref().unwrap().logical, 35);
    keys(&mut app, "s");
    assert_eq!(app.selection.as_ref().unwrap().logical, 35);
    keys(&mut app, "S");
    assert_eq!(app.cursor.selected, 0);
    assert_eq!(app.sort, scanner::Sort::Allocated);
}

#[test]
fn size_sort_uses_cached_results_until_refresh() {
    let dir = fixture();
    let mut app = launch(dir.path());
    keys(&mut app, "s");
    assert_eq!(name(&app.file().unwrap().path), "beta.txt");
    let index = Arc::clone(&app.scan.as_ref().unwrap().files);
    fs::write(dir.path().join("folder/added"), vec![1; 1024]).unwrap();
    keys(&mut app, "sss");
    assert_eq!(app.sort, scanner::Sort::Allocated);
    assert!(render(&mut app, 80, 24).contains("On disk ↓"));
    keys(&mut app, "s");
    assert!(Arc::ptr_eq(&app.scan.as_ref().unwrap().files, &index));
    assert_eq!(name(&app.file().unwrap().path), "beta.txt");
    keys(&mut app, "r");
    assert_eq!(name(&app.file().unwrap().path), "folder");
    assert_eq!(app.usage(app.file().unwrap()).unwrap().size, 1029);
}

#[test]
fn unreadable_or_disappearing_folder_has_incomplete_totals() {
    let dir = fixture();
    let listing = scanner::list(dir.path(), &Progress::default()).unwrap();
    let folder = listing.path.join("folder");
    fs::remove_file(folder.join("nested")).unwrap();
    fs::remove_dir(&folder).unwrap();
    let scan = scanner::measure(&listing, &Progress::default()).unwrap();
    assert!(scan.folders[&folder].partial);
    assert!(scan.dirs[0].partial);
    assert_eq!(scan.issues.count, 1);
}

#[test]
fn default_disk_ranking_distinguishes_sparse_files_from_allocated_data() {
    let dir = tempdir().unwrap();
    let data = dir.path().join("data");
    fs::create_dir(&data).unwrap();
    fs::write(data.join("bytes"), vec![1u8; 65536]).unwrap();
    let large = dir.path().join("sparse");
    fs::File::create(&large)
        .unwrap()
        .set_len(64 * 1024 * 1024)
        .unwrap();
    let mut app = launch(dir.path());
    let sparse = Entry::read(large).unwrap().allocated;
    let folder = app.scan.as_ref().unwrap().folders[&data.canonicalize().unwrap()].allocated;
    if sparse < folder {
        assert_eq!(name(&app.file().unwrap().path), "data");
    }
    let narrow = render(&mut app, 48, 12);
    assert!(narrow.contains("On disk ↓"));
    assert!(narrow.contains(" logical"));
    keys(&mut app, "s");
    assert_eq!(name(&app.file().unwrap().path), "sparse");
    assert!(render(&mut app, 48, 12).contains(" on disk"));
    keys(&mut app, "S");
    assert_eq!(app.sort, scanner::Sort::Allocated);
    if sparse < folder {
        assert_eq!(name(&app.file().unwrap().path), "data");
    }

    let images = dir.path().join("images");
    fs::create_dir(&images).unwrap();
    fs::rename(dir.path().join("sparse"), images.join("sparse")).unwrap();
    keys(&mut app, "r2");
    let tree = render(&mut app, 80, 24);
    assert!(tree.contains("On disk ↓") && tree.contains("Disk share"));
    if sparse < folder {
        assert!(tree.find("data").unwrap() < tree.find("images").unwrap());
    }
    keys(&mut app, "3");
    assert!(render(&mut app, 48, 12).contains("On disk ↓"));
    if sparse < folder {
        assert_eq!(name(&app.selected().unwrap().path), "bytes");
    }
}
