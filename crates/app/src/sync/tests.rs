use std::cell::RefCell;
use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use openexplorer_gdrive::Drive;
use openexplorer_remote::{Pool, Server};
use rune::TextEdit;

use super::compare::{
    Folder, ScanCtx, case_folds, compare_maps, compute_local_md5, drive_link, ignores_case,
    join_rel, same_content, scan_both_inner, scan_server_dir_limited, walk_limited,
};
use super::execute::{
    BIN_AT_ONCE, DISK_AT_ONCE, Known, Run, Way, drive_side, run_plan_moving,
    write_local,
};
#[cfg(any(windows, all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android"))))]
use super::execute::BIN_REQUESTS;
use super::model::{glob, glob_match, pattern_matches_dir, pattern_matches_file};
use super::*;
use crate::State;

#[allow(clippy::too_many_arguments)]
fn scan_both(
    left: &SyncLocation,
    right: &SyncLocation,
    filter: &SyncFilter,
    show_hidden: bool,
    pool: &Pool,
    servers_list: &[Server],
    drives: &HashMap<String, Arc<Drive>>,
    cancel: &AtomicBool,
    tell: &dyn Fn(usize),
) -> Result<(Scanned, Scanned), String> {
    let (seen, hit) = (AtomicUsize::new(0), AtomicBool::new(false));
    let ctx = ScanCtx { filter, show_hidden, depth_limit: MAX_DEPTH, pool, servers: servers_list, drives, cancel, seen: &seen, hit_max_depth: &hit };
    scan_both_inner(left, right, &ctx, tell)
}

#[allow(clippy::too_many_arguments)]
fn scan_location(
    root: &SyncLocation,
    filter: &SyncFilter,
    show_hidden: bool,
    pool: &Pool,
    servers_list: &[Server],
    drives: &HashMap<String, Arc<Drive>>,
    cancel: &AtomicBool,
    seen: &AtomicUsize,
) -> Result<Scanned, String> {
    scan_location_limited(root, filter, show_hidden, None, pool, servers_list, drives, cancel, seen).map(|(s, _)| s)
}

fn walk<A: Send>(
    root: A,
    readers: usize,
    cancel: &AtomicBool,
    read: impl Fn(&Folder<A>, &mut Vec<(String, ScannedItem)>, &mut Vec<Folder<A>>) -> Result<(), String> + Sync,
) -> Result<Scanned, String> {
    let hit = AtomicBool::new(false);
    walk_limited(root, readers, MAX_DEPTH, cancel, &hit, read)
}

#[allow(clippy::too_many_arguments)]
fn scan_server_dir(
    conn: &mut dyn openexplorer_remote::Conn,
    remote_dir: &str,
    prefix: &str,
    depth: usize,
    filter: &SyncFilter,
    show_hidden: bool,
    cancel: &AtomicBool,
    seen: &AtomicUsize,
    out: &mut BTreeMap<String, ScannedItem>,
) -> Result<(), String> {
    let (pool, drives, hit) = (Pool::default(), HashMap::new(), AtomicBool::new(false));
    let ctx = ScanCtx { filter, show_hidden, depth_limit: MAX_DEPTH, pool: &pool, servers: &[], drives: &drives, cancel, seen, hit_max_depth: &hit };
    scan_server_dir_limited(conn, remote_dir, prefix, depth, &ctx, out)
}

fn run_plan(run: &Run, planned: Vec<CompareRow>, told: &mut dyn FnMut(Vec<(usize, RowStatus)>, usize)) -> (usize, usize, bool) {
    run_plan_moving(run, planned, false, told)
}

fn local_run<'a>(pool: &'a Pool, drives: &'a HashMap<String, Arc<Drive>>, cancel: &'a AtomicBool, known: &'a Known) -> Run<'a> {
    Run {
        pairs: &[],
        skip_recycle_bin: true,
        segmented: false,
        pool,
        servers: &[],
        drives,
        cancel,
        known,
        at_once: AtOnce { uploads: 1, downloads: 1, disk: DISK_AT_ONCE, bin: BIN_AT_ONCE },
    }
}

#[test]
fn glob_and_pattern_matching() {
    let f = SyncFilter {
        exclude_patterns: "*.ini\n*/thumbs.db\n/subfolder/*.txt\nnode_modules".into(),
        ..Default::default()
    };
    let now = SystemTime::now();

    assert!(!f.allows_file("desktop.ini", Some(10), Some(now), now));
    assert!(!f.allows_file("a/b/config.INI", Some(10), Some(now), now));
    assert!(!f.allows_file("photos/thumbs.db", Some(10), Some(now), now));
    assert!(f.allows_file("thumbs.db", Some(10), Some(now), now)); // `*/thumbs.db` requires a parent segment
    assert!(!f.allows_file("subfolder/notes.txt", Some(10), Some(now), now));
    assert!(f.allows_file("other/subfolder/notes.txt", Some(10), Some(now), now)); // anchored `/subfolder/*.txt`
    assert!(!f.allows_file("app/node_modules/pkg/index.js", Some(10), Some(now), now));
    assert!(f.is_dir_excluded("app/node_modules"));
    assert!(f.allows_file("readme.md", Some(100), Some(now), now));
}

/// Plain ASCII is matched in place; it must say what the copy made lowercase says, and names
/// with accents still match whatever their case.
#[test]
fn a_pattern_matches_the_same_in_place() {
    let lowered = |p: &str, t: &str| {
        let (p, t): (Vec<char>, Vec<char>) = (p.to_lowercase().chars().collect(), t.to_lowercase().chars().collect());
        glob(&p, &t, '?', '*', char::eq)
    };
    let patterns = ["", "*", "?", "*.INI", "a*b*c", "*a", "a*", "??.txt", "Thumbs.db", "*.*", "a?c*", "**", "*?*", "node_modules", "A*B"];
    let names = ["", "a", "ab", "abc", "ABC", "desktop.ini", "Desktop.INI", "aXbXc", "aa.txt", "thumbs.DB", "a.b.c", "node_modules", "*", "a*b", "ab?"];
    for p in patterns {
        for n in names {
            assert_eq!(glob_match(p, n), lowered(p, n), "{p:?} on {n:?}");
        }
    }
    assert!(glob_match("*.ini", "Desktop.INI") && !glob_match("*.ini", "desktop.in"));
    assert!(glob_match("relatório*", "RELATÓRIO final.docx") && glob_match("*ção.TXT", "Edição.txt"));
    assert!(!glob_match("relatório*", "relatorio final.docx"));
    assert!(pattern_matches_dir(r"fotos\2024", "Fotos/2024") && pattern_matches_file(r"\cache\*.log", "cache/a.log"));
}

#[test]
fn include_only_filter() {
    let f = SyncFilter { include_patterns: "*.rs\n*.toml".into(), ..Default::default() };
    let now = SystemTime::now();

    assert!(f.allows_file("src/main.rs", Some(10), Some(now), now));
    assert!(f.allows_file("Cargo.toml", Some(10), Some(now), now));
    assert!(!f.allows_file("notes.txt", Some(10), Some(now), now));
}

#[test]
fn size_and_date_filters() {
    let now = SystemTime::now();
    let f = SyncFilter {
        exclude_smaller: SizeRule { enabled: true, amount: 10, unit: SizeUnit::KB },
        exclude_larger: SizeRule { enabled: true, amount: 1, unit: SizeUnit::MB },
        exclude_older: DateRule { enabled: true, mode: DateFilterMode::Period, amount: 7, unit: DateUnit::Days, date: String::new() },
        exclude_newer: DateRule { enabled: true, mode: DateFilterMode::Period, amount: 1, unit: DateUnit::Hours, date: String::new() },
        ..Default::default()
    };

    let two_days_ago = now - Duration::from_secs(2 * 86_400);
    let ten_days_ago = now - Duration::from_secs(10 * 86_400);
    let five_mins_ago = now - Duration::from_secs(300);

    assert!(f.allows_file("ok.bin", Some(50 * 1024), Some(two_days_ago), now));
    assert!(!f.allows_file("tiny.bin", Some(100), Some(two_days_ago), now));
    assert!(!f.allows_file("huge.bin", Some(2 * 1024 * 1024), Some(two_days_ago), now));
    assert!(!f.allows_file("old.bin", Some(50 * 1024), Some(ten_days_ago), now));
    assert!(!f.allows_file("fresh.bin", Some(50 * 1024), Some(five_mins_ago), now));
}

#[test]
fn local_mirror_and_filters_end_to_end() {
    let stamp = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos();
    let root = std::env::temp_dir().join(format!("oe-sync-test-{stamp}"));
    let left = root.join("left");
    let right = root.join("right");
    std::fs::create_dir_all(left.join("sub")).unwrap();
    std::fs::create_dir_all(left.join("ignored_dir")).unwrap();
    std::fs::create_dir_all(&right).unwrap();

    std::fs::write(left.join("a.txt"), b"hello").unwrap();
    std::fs::write(left.join("skip.ini"), b"ignored").unwrap();
    std::fs::write(left.join("sub/b.txt"), b"nested").unwrap();
    std::fs::write(left.join("ignored_dir/x.txt"), b"secret").unwrap();
    std::fs::write(right.join("extra.txt"), b"delete-me").unwrap();

    let opts = SyncOptions {
        mode: SyncMode::Mirror,
        filter: SyncFilter {
            exclude_patterns: "*.ini\nignored_dir".into(),
            skip_filtered_dirs: true,
            ..Default::default()
        },
        ..Default::default()
    };

    let cancel = AtomicBool::new(false);
    let pool = Pool::default();
    let drives = HashMap::new();
    let left_loc = SyncLocation::Local(left.clone());
    let right_loc = SyncLocation::Local(right.clone());

    let (lmap, rmap) = scan_both(&left_loc, &right_loc, &opts.filter, true, &pool, &[], &drives, &cancel, &|_| {}).unwrap();

    // skipped dir should not be scanned at all
    assert!(!lmap.contains_key("ignored_dir/x.txt"));

    let (rows, filtered_out) = compare_maps(0, &left_loc, &right_loc, lmap, rmap, folds(&left_loc, &right_loc, &opts), &opts, SystemTime::now(), &cancel, &|_, _| {});
    assert_eq!(filtered_out, 1); // skip.ini

    let by_path: HashMap<&str, SyncAction> = rows.iter().map(|r| (r.rel_path.as_str(), r.action)).collect();
    assert_eq!(by_path.get("a.txt"), Some(&SyncAction::CopyRight));
    assert_eq!(by_path.get("sub/b.txt"), Some(&SyncAction::CopyRight));
    assert_eq!(by_path.get("extra.txt"), Some(&SyncAction::DeleteRight));
    // What the filter leaves out is a row to show, with nothing to do; the folder left
    // unread is no row at all. What has an action is in the queue, the rest idle.
    let state: HashMap<&str, (&RowStatus, bool)> = rows.iter().map(|r| (r.rel_path.as_str(), (&r.status, r.enabled))).collect();
    assert_eq!((by_path.get("skip.ini"), state.get("skip.ini")), (Some(&SyncAction::None), Some(&(&RowStatus::Filtered, false))));
    assert!(!by_path.contains_key("ignored_dir") && !by_path.contains_key("ignored_dir/x.txt"));
    assert_eq!(state.get("a.txt"), Some(&(&RowStatus::Pending, true)));
    assert!(rows.iter().all(|r| (r.status == RowStatus::Pending) == (r.action != SyncAction::None)));
    // The filters: in the queue are the three with an action, filtered the one left out.
    let mut sync = SyncState::load();
    sync.set_rows(rows.clone());
    let shown = |sync: &mut SyncState, status| {
        sync.status_filter = status;
        sync.shown().rows.iter().map(|&i| sync.rows[i as usize].rel_path.clone()).collect::<Vec<_>>()
    };
    // The left side's first, then what only the right has.
    assert_eq!(shown(&mut sync, StatusFilter::Pending), ["a.txt", "sub", "sub/b.txt", "extra.txt"]);
    assert_eq!(shown(&mut sync, StatusFilter::Filtered), ["skip.ini"]);
    assert_eq!(shown(&mut sync, StatusFilter::All).len(), rows.len());
    let counts = sync.counts();
    assert_eq!((counts.copy_right, counts.delete, counts.same), (3, 1, 0), "the filtered file is no part of the totals");

    // Execute the sync
    let known = Known::default();
    let run = local_run(&pool, &drives, &cancel, &known);
    for row in &rows {
        if row.enabled && row.action != SyncAction::None {
            run.execute_row(row, &left_loc, &right_loc).unwrap();
        }
    }

    assert_eq!(std::fs::read(right.join("a.txt")).unwrap(), b"hello");
    assert_eq!(std::fs::read(right.join("sub/b.txt")).unwrap(), b"nested");
    assert!(!right.join("extra.txt").exists());
    assert!(!right.join("skip.ini").exists());
    assert!(!right.join("ignored_dir").exists());

    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn root_only_skips_subfolders() {
    let stamp = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos();
    let root = std::env::temp_dir().join(format!("oe-sync-rootonly-{stamp}"));
    let left = root.join("left");
    std::fs::create_dir_all(left.join("sub")).unwrap();
    std::fs::write(left.join("top.txt"), b"top").unwrap();
    std::fs::write(left.join("sub/deep.txt"), b"deep").unwrap();

    let filter = SyncFilter { root_only: true, ..Default::default() };
    let cancel = AtomicBool::new(false);
    let pool = Pool::default();
    let drives = HashMap::new();
    let seen = AtomicUsize::new(0);
    let lmap = scan_location(&SyncLocation::Local(left), &filter, true, &pool, &[], &drives, &cancel, &seen).unwrap();
    assert_eq!(seen.load(Ordering::Relaxed), 2);
    assert!(lmap.contains_key("top.txt"));
    assert!(!lmap.contains_key("sub"));
    assert!(!lmap.contains_key("sub/deep.txt"));

    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn hash_comparison_treats_identical_content_as_same() {
    let stamp = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos();
    let root = std::env::temp_dir().join(format!("oe-sync-hash-{stamp}"));
    let left = root.join("left");
    let right = root.join("right");
    std::fs::create_dir_all(&left).unwrap();
    std::fs::create_dir_all(&right).unwrap();

    // The same content with another date, and other content of the same size.
    std::fs::write(left.join("same.txt"), b"identical-content").unwrap();
    std::fs::write(right.join("same.txt"), b"identical-content").unwrap();
    std::fs::write(left.join("other.txt"), b"identical-content").unwrap();
    std::fs::write(right.join("other.txt"), b"different-content").unwrap();

    let left_loc = SyncLocation::Local(left);
    let right_loc = SyncLocation::Local(right);
    let t1 = SystemTime::now();
    let t2 = t1 - Duration::from_secs(60);
    let side = |name: &str, modified| ScannedItem {
        is_dir: false,
        link: false,
        meta: SideMeta { id: name.into(), size: Some(17), modified: Some(modified), md5: None, drive_file: None },
    };
    let sides = |modified| BTreeMap::from([("other.txt".to_string(), side("other.txt", modified)), ("same.txt".to_string(), side("same.txt", modified))]);
    let cancel = AtomicBool::new(false);
    let actions = |compare_hash: bool| {
        let opts = SyncOptions { compare_hash, ..SyncOptions::default() };
        let (rows, _) = compare_maps(0, &left_loc, &right_loc, sides(t1), sides(t2), (false, false), &opts, t1, &cancel, &|_, _| {});
        rows.into_iter().map(|r| (r.rel_path, r.action, r.enabled)).collect::<Vec<_>>()
    };

    assert_eq!(actions(false), [("other.txt".into(), SyncAction::CopyRight, true), ("same.txt".into(), SyncAction::CopyRight, true)]);
    assert_eq!(actions(true), [("other.txt".into(), SyncAction::CopyRight, true), ("same.txt".into(), SyncAction::None, false)]);

    // Against a side that gives an MD5 (a cloud), the file on the computer is hashed.
    let mut bufs = (vec![0u8; 64], vec![0u8; 64]);
    let local = SideMeta { id: "same.txt".into(), size: Some(17), modified: Some(t1), md5: None, drive_file: None };
    let hash = compute_local_md5(&local_join_rel(match &left_loc { SyncLocation::Local(p) => p, _ => unreachable!() }, "same.txt"), &mut bufs.0, &cancel);
    let cloud = SyncLocation::Drive { email: "a@b".into(), shared_drive_id: None, shared_drive_name: None, path: Vec::new() };
    let there = |md5: Option<String>| SideMeta { id: "x".into(), size: Some(17), modified: Some(t2), md5, drive_file: None };
    assert!(same_content(&left_loc, &cloud, "same.txt", &local, &there(hash.map(|h| h.to_uppercase())), &mut bufs, &cancel));
    assert!(!same_content(&left_loc, &cloud, "same.txt", &local, &there(Some("00".into())), &mut bufs, &cancel));
    assert!(!same_content(&left_loc, &cloud, "same.txt", &local, &there(None), &mut bufs, &cancel));

    let _ = std::fs::remove_dir_all(&root);
}

/// A search shows the rows whose path holds what was typed, whatever the case, for a few
/// rows as for many (which are gone through in parts at once), under the filters too.
#[test]
fn a_search_shows_what_looking_at_each_path_would() {
    let names = ["Relatório Final.docx", "relatorio.txt", "FOTOS/Praia 01.JPG", "fotos/praia 02.jpg", "a/ab/aab/b", "ÁRVORE/Ação.TXT", "x"];
    let actions = [SyncAction::None, SyncAction::CopyRight, SyncAction::DeleteRight];
    let rows = |n: usize| -> Vec<CompareRow> {
        (0..n)
            .map(|i| CompareRow {
                id: i,
                pair_index: 0,
                rel_path: format!("pasta {}/{}", i % 97, names[i % names.len()]),
                is_dir: false,
                left: None,
                right: None,
                action: actions[i % 3],
                enabled: i % 3 != 0,
                status: if i % 5 == 0 { RowStatus::Done } else { RowStatus::Pending },
            })
            .collect()
    };
    for n in [0, 1, 6, 1_000, 120_001] {
        let mut sync = SyncState::load();
        sync.set_rows(rows(n));
        for (action, status) in [(ActionFilter::All, StatusFilter::All), (ActionFilter::CopyRight, StatusFilter::All), (ActionFilter::All, StatusFilter::Done), (ActionFilter::DeleteRight, StatusFilter::Pending)] {
            (sync.action_filter, sync.status_filter) = (action, status);
            for typed in ["", "a", "A", "  praia 0 ", "RELAT", "relatório", "ção.txt", "árvore/a", "pasta 9", "pasta 96/x", "ab", "aab/b", "/", "zzz", "final.docx\0", ".jpg"] {
                sync.search = TextEdit::new(typed);
                let wanted = typed.trim().trim_end_matches('\0').to_lowercase();
                let each: Vec<u32> = sync
                    .rows
                    .iter()
                    .filter(|r| action.matches(r.action) && status.matches(&r.status) && r.rel_path.to_lowercase().contains(&wanted))
                    .map(|r| r.id as u32)
                    .collect();
                assert_eq!(sync.shown().rows[..], each[..], "{typed:?} in {n} rows, {action:?} {status:?}");
            }
        }
    }
}

/// A run asks for each folder once, and not at all for those the comparison saw.
#[test]
fn a_run_asks_for_each_folder_once() {
    let folder = |id: &str| Some(SideMeta { id: id.into(), size: None, modified: None, md5: None, drive_file: None });
    let row = |pair_index, rel: &str, right| CompareRow {
        id: 0,
        pair_index,
        rel_path: rel.into(),
        is_dir: true,
        left: folder(rel),
        right,
        action: SyncAction::None,
        enabled: false,
        status: RowStatus::Pending,
    };
    let drive = SyncLocation::Drive { email: "a@b".into(), shared_drive_id: None, shared_drive_name: None, path: vec![("top".into(), "Top".into())] };
    let server = SyncLocation::Server { server_id: "s1".into(), server_name: "S".into(), path: Vec::new() };
    let here = || Some(SyncLocation::Local("x".into()));
    let pairs = [FolderPair { id: 1, left: here(), right: Some(drive.clone()) }, FolderPair { id: 2, left: here(), right: Some(server) }];
    let rows = [row(0, "a", folder("id-a")), row(0, "new", None), row(1, "docs", folder("/home/docs")), row(1, "docs/old", folder("/home/docs/old"))];
    let known = Known::from_comparison(&rows, &pairs);

    // Drive: a folder's id comes from the comparison, or is asked for once.
    let (side, root) = drive_side(&drive).unwrap();
    assert_eq!(root, "top");
    let asked = RefCell::new(Vec::new());
    let mut find = |parent: &str, name: &str| {
        asked.borrow_mut().push(format!("{parent}/{name}"));
        Ok(format!("id-{name}"))
    };
    for (rel, id) in [("", "top"), ("a", "id-a"), ("a/b/c", "id-c"), ("a/b/c", "id-c"), ("a/b/d", "id-d"), ("new", "id-new")] {
        assert_eq!(known.folder(&side, root, rel, &mut find).unwrap(), id, "{rel}");
    }
    assert_eq!(*asked.borrow(), ["id-a/b", "id-b/c", "id-b/d", "top/new"]);
    // Another account's folders are not these, and an error is not kept.
    assert_eq!(known.folder("x@y\ntop", root, "a", &mut find).unwrap(), "id-a");
    assert_eq!(asked.borrow().last().unwrap(), "top/a");
    assert!(known.folder(&side, root, "bad", &mut |_, _| Err("no".into())).is_err());
    assert_eq!(known.folder(&side, root, "bad", &mut find).unwrap(), "id-bad");

    // A server: only the folders the comparison didn't see are made, once, from the top.
    let made = RefCell::new(Vec::new());
    let mut make = |path: &str| made.borrow_mut().push(path.to_string());
    assert!(known.has_server_folders("s1", "/home", "docs/old"));
    assert!(!known.has_server_folders("s1", "/home", "docs/2026/jan"));
    known.server_folders("s1", "/home", "docs/old", &mut make);
    known.server_folders("s1", "/home", "docs/2026/jan", &mut make);
    known.server_folders("s1", "/home", "docs/2026/fev", &mut make);
    known.server_folders("s2", "/home", "docs", &mut make);
    assert_eq!(*made.borrow(), ["/home/docs/2026", "/home/docs/2026/jan", "/home/docs/2026/fev", "/home/docs"]);
    assert!(known.has_server_folders("s1", "/home", "docs/2026/jan"));
}

/// Files going at the same time that miss the same folder make it once: on Google Drive two
/// makes would leave two folders of one name, and on a server a file would be sent into a
/// folder that isn't there yet.
#[test]
fn folders_missed_by_several_files_at_once_are_made_once() {
    let known = Known::default();
    let made = Mutex::new(Vec::new());
    let sent_too_soon = AtomicUsize::new(0);
    std::thread::scope(|sc| {
        for worker in 0..8 {
            let (known, made, sent_too_soon) = (&known, &made, &sent_too_soon);
            sc.spawn(move || {
                for file in 0..40 {
                    let dir = format!("a/b{}/c{}", file % 4, file % 10);
                    // Drive: finding or making a folder takes a while, as a request does.
                    let id = known
                        .folder("side", "root", &dir, &mut |parent, name| {
                            std::thread::sleep(Duration::from_millis(1));
                            made.lock().unwrap().push(format!("drive {parent}/{name}"));
                            Ok(format!("{parent}/{name}"))
                        })
                        .unwrap();
                    assert_eq!(id, format!("root/{}", dir), "worker {worker}");
                    // A server: the folder is there by the time the file is sent into it.
                    known.server_folders("s1", "/home", &dir, &mut |path| {
                        std::thread::sleep(Duration::from_millis(1));
                        made.lock().unwrap().push(format!("server {path}"));
                    });
                    if !made.lock().unwrap().contains(&format!("server /home/{dir}")) {
                        sent_too_soon.fetch_add(1, Ordering::Relaxed);
                    }
                }
            });
        }
    });
    assert_eq!(sent_too_soon.load(Ordering::Relaxed), 0, "a file was sent into a folder not made yet");
    let mut made = made.into_inner().unwrap();
    let all = made.len();
    made.sort();
    made.dedup();
    // "a", its four "b" and the twenty "c" there are, on each of the two.
    assert_eq!((made.len(), all), (2 * (1 + 4 + 20), 2 * (1 + 4 + 20)), "each folder is made once");
}

/// A run between two folders of the computer copies several files at a time: every file
/// arrives, every row ends with one status, a file that fails doesn't stop the others, and
/// folders are made before and deleted after.
#[test]
fn a_run_copies_several_files_at_a_time() {
    let stamp = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos();
    let root = std::env::temp_dir().join(format!("oe-sync-run-{stamp}"));
    let (left, right) = (root.join("left"), root.join("right"));
    for d in 0..6 {
        std::fs::create_dir_all(left.join(format!("d{d}/deep"))).unwrap();
        for f in 0..50 {
            std::fs::write(left.join(format!("d{d}/deep/f{f}.txt")), format!("{d}-{f}")).unwrap();
        }
    }
    // On the right only: to be deleted, the files before their folders.
    std::fs::create_dir_all(right.join("old/older")).unwrap();
    std::fs::write(right.join("old/older/gone.txt"), b"x").unwrap();
    std::fs::write(right.join("old/gone too.txt"), b"x").unwrap();

    let (left_loc, right_loc) = (SyncLocation::Local(left.clone()), SyncLocation::Local(right.clone()));
    let (pool, drives, cancel) = (Pool::default(), HashMap::new(), AtomicBool::new(false));
    let opts = SyncOptions::default();
    let compared = || {
        let (l, r) = scan_both(&left_loc, &right_loc, &opts.filter, true, &pool, &[], &drives, &cancel, &|_| {}).unwrap();
        let (mut rows, _) = compare_maps(0, &left_loc, &right_loc, l, r, folds(&left_loc, &right_loc, &opts), &opts, SystemTime::now(), &cancel, &|_, _| {});
        rows.iter_mut().enumerate().for_each(|(i, r)| r.id = i);
        rows
    };
    let mut rows = compared();
    let planned: Vec<CompareRow> = rows.iter().filter(|r| r.enabled && r.action != SyncAction::None).cloned().collect();
    assert_eq!(planned.len(), 12 + 300 + 4, "12 folders and 300 files to copy, 2 files and 2 folders to delete");
    // One of the files is gone by the time it is to be copied.
    std::fs::remove_file(left.join("d3/deep/f7.txt")).unwrap();

    let pairs = [FolderPair { id: 1, left: Some(left_loc.clone()), right: Some(right_loc.clone()) }];
    let known = Known::default();
    let at_once = AtOnce { uploads: 1, downloads: 1, disk: 4, bin: BIN_AT_ONCE };
    let run = Run { pairs: &pairs, skip_recycle_bin: true, segmented: false, pool: &pool, servers: &[], drives: &drives, cancel: &cancel, known: &known, at_once };
    let mut told: Vec<(usize, RowStatus)> = Vec::new();
    let mut counts = Vec::new();
    let (ok, failed, cancelled) = run_plan(&run, planned.clone(), &mut |changes, done| {
        told.extend(changes);
        counts.push(done);
    });
    assert_eq!((ok, failed, cancelled), (315, 1, false));
    assert!(counts.windows(2).all(|w| w[0] <= w[1]) && counts.last() == Some(&316), "the count goes up to the end: {counts:?}");

    // Each row started once and ended once, started before it ended.
    for row in &planned {
        let its: Vec<&RowStatus> = told.iter().filter(|(id, _)| *id == row.id).map(|(_, s)| s).collect();
        assert_eq!(its.len(), 2, "{}: {its:?}", row.rel_path);
        assert_eq!(its[0], &RowStatus::Running, "{}", row.rel_path);
        let failed = row.rel_path == "d3/deep/f7.txt";
        assert_eq!(matches!(its[1], RowStatus::Failed(_)), failed, "{}: {:?}", row.rel_path, its[1]);
        assert!(failed || its[1] == &RowStatus::Done);
    }
    // Folders are made before any file is copied, files are deleted before their folders,
    // and everything is copied before anything is deleted.
    let place = |path: &str, status: &RowStatus| {
        let id = planned.iter().find(|r| r.rel_path == path).unwrap_or_else(|| panic!("no row {path}")).id;
        told.iter().position(|(i, s)| *i == id && s == status).unwrap_or_else(|| panic!("{path} never {status:?}"))
    };
    let first_file = told.iter().position(|(id, _)| planned.iter().any(|r| r.id == *id && !r.is_dir && r.action == SyncAction::CopyRight)).unwrap();
    let last_file = told.iter().rposition(|(id, _)| planned.iter().any(|r| r.id == *id && !r.is_dir && r.action == SyncAction::CopyRight)).unwrap();
    assert!(place("d5/deep", &RowStatus::Done) < first_file && place("d0", &RowStatus::Done) < place("d0/deep", &RowStatus::Running));
    assert!(last_file < place("old/gone too.txt", &RowStatus::Running));
    assert!(place("old/older/gone.txt", &RowStatus::Done) < place("old/older", &RowStatus::Running));
    assert!(place("old/older", &RowStatus::Done) < place("old", &RowStatus::Running));

    // The right side is the left one, and comparing again finds nothing to do but the file
    // that failed (gone from the left, so nothing at all).
    assert_eq!(std::fs::read(right.join("d2/deep/f49.txt")).unwrap(), b"2-49");
    assert!(!right.join("old").exists() && !right.join("d3/deep/f7.txt").exists());
    rows = compared();
    let left_over: Vec<&str> = rows.iter().filter(|r| r.action != SyncAction::None).map(|r| r.rel_path.as_str()).collect();
    assert!(left_over.is_empty(), "comparing again: {left_over:?}");

    // Cancelled before it starts, a run does nothing and says so.
    cancel.store(true, Ordering::Relaxed);
    std::fs::write(left.join("late.txt"), b"late").unwrap();
    let late = compared().into_iter().filter(|r| r.action != SyncAction::None).collect::<Vec<_>>();
    let mut said = 0;
    assert_eq!(run_plan(&run, late, &mut |changes, _| said += changes.len()), (0, 0, true));
    assert!(said == 0 && !right.join("late.txt").exists());

    let _ = std::fs::remove_dir_all(&root);
}

/// A file's date is kept by hand where the system's copy doesn't keep it (everywhere but
/// Windows, where the call isn't built), and only a file known to have lost its date on a
/// server is counted.
#[test]
fn a_copy_keeps_the_date_and_only_known_losses_count() {
    let path = std::env::temp_dir().join(format!("oe-sync-date-{}", std::process::id()));
    std::fs::write(&path, b"x").unwrap();
    let old = UNIX_EPOCH + Duration::from_secs(1_577_934_245);
    crate::ops::keep_date(&path, None);
    assert!(std::fs::metadata(&path).unwrap().modified().unwrap() > old + Duration::from_secs(86_400));
    crate::ops::keep_date(&path, Some(old));
    assert_eq!(std::fs::metadata(&path).unwrap().modified().unwrap(), old);
    let _ = std::fs::remove_file(&path);

    let known = Known::default();
    for dated in [Some(true), None, Some(false), None, Some(false)] {
        known.sent(dated);
    }
    assert_eq!(known.undated.load(Ordering::Relaxed), 2);
}

/// A file that comes down from a server replaces the old one whole, keeping its permissions
/// (an executable stays one) and writing through a link, which stays a link; a download that
/// fails leaves the old file as it was and no part file.
#[test]
fn a_file_from_a_server_keeps_the_old_ones_permissions_and_links() {
    let dir = std::env::temp_dir().join(format!("oe-sync-write-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let old = UNIX_EPOCH + Duration::from_secs(1_577_934_245);
    let fill = |body: &'static [u8]| move |f: &mut std::fs::File| std::io::Write::write_all(f, body).map_err(|e| e.to_string());
    std::fs::write(dir.join("run.sh"), "old").unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(dir.join("run.sh"), std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    write_local(&dir.join("run.sh"), Some(old), fill(b"new")).unwrap();
    assert_eq!(std::fs::read(dir.join("run.sh")).unwrap(), b"new");
    assert_eq!(std::fs::metadata(dir.join("run.sh")).unwrap().modified().unwrap(), old);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(std::fs::metadata(dir.join("run.sh")).unwrap().permissions().mode() & 0o777, 0o755);
        std::fs::write(dir.join("target.txt"), "old").unwrap();
        std::os::unix::fs::symlink(dir.join("target.txt"), dir.join("link.txt")).unwrap();
        write_local(&dir.join("link.txt"), None, fill(b"through")).unwrap();
        assert!(std::fs::symlink_metadata(dir.join("link.txt")).unwrap().file_type().is_symlink());
        assert_eq!(std::fs::read(dir.join("target.txt")).unwrap(), b"through");
    }
    assert!(write_local(&dir.join("run.sh"), None, |_| Err("lost".into())).is_err());
    assert_eq!(std::fs::read(dir.join("run.sh")).unwrap(), b"new");
    assert!(std::fs::read_dir(&dir).unwrap().all(|e| !e.unwrap().file_name().to_string_lossy().ends_with(".openexplorer-part")));
    let _ = std::fs::remove_dir_all(&dir);
}

/// Cancelar stops a big file's copy between two folders of the computer, as it does the
/// app's own copies: the old file stays whole and no part file is left.
#[test]
fn cancel_stops_a_big_local_sync_copy() {
    let dir = std::env::temp_dir().join(format!("oe-sync-cancel-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let (left, right) = (dir.join("left"), dir.join("right"));
    std::fs::create_dir_all(&left).unwrap();
    std::fs::create_dir_all(&right).unwrap();
    std::fs::write(left.join("big.bin"), vec![7u8; 2 * crate::ops::PART_FROM as usize]).unwrap();
    std::fs::write(right.join("big.bin"), "old").unwrap();
    let cancel = AtomicBool::new(true);
    let (l, r) = (SyncLocation::Local(left), SyncLocation::Local(right.clone()));
    let (pool, drives, known) = (Pool::default(), HashMap::new(), Known::default());
    let got = local_run(&pool, &drives, &cancel, &known).copy_item(&l, &r, "big.bin", false, None, None);
    assert!(got.is_err(), "{got:?}");
    assert_eq!(std::fs::read(right.join("big.bin")).unwrap(), b"old");
    assert_eq!(std::fs::read_dir(&right).unwrap().count(), 1, "no part file left");
    let _ = std::fs::remove_dir_all(&dir);
}

/// `rclone serve` on a temporary folder, stopped and removed when dropped.
struct Served(std::process::Child, PathBuf);
impl Drop for Served {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
        let _ = std::fs::remove_dir_all(&self.1);
    }
}

/// A folder of the computer and a server synchronized both ways, then compared again: what
/// is left to do, and how many files the server dated itself. Against `rclone serve`, so
/// ignored: `cargo test --release -p openexplorer -- --ignored a_server_synchronized`.
fn after_a_run_with(protocol: openexplorer_remote::Protocol, kind: &str, port: u16) -> (Vec<(String, SyncAction)>, usize) {
    let dir = std::env::temp_dir().join(format!("oe-sync-{kind}-{port}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let (left, there) = (dir.join("left"), dir.join("served"));
    let old = |days: u64| UNIX_EPOCH + Duration::from_secs(1_600_000_000 + days * 86_400 + 7);
    let put = |path: PathBuf, body: &[u8], modified: SystemTime| {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, body).unwrap();
        std::fs::File::options().write(true).open(&path).unwrap().set_modified(modified).unwrap();
    };
    for i in 0..6 {
        put(left.join(format!("Docs/Year {}/report {i}.txt", 2020 + i % 2)), format!("report {i}").as_bytes(), old(i));
    }
    put(left.join("top.bin"), &[5u8; 200_000], old(40));
    // Only on the server, to come down with its date.
    put(there.join("Photos/beach.jpg"), &[8u8; 50_000], old(90));
    put(there.join("notes.txt"), b"from the server", old(91));

    let mut args = vec!["serve".to_string(), kind.into(), there.display().to_string(), "--addr".into(), format!("127.0.0.1:{port}"), "--user".into(), "ana".into(), "--pass".into(), "a pass".into()];
    if kind == "ftp" {
        args.extend(["--passive-port".into(), format!("{}-{}", port + 1, port + 40)]);
    }
    let child = std::process::Command::new("rclone").args(&args).stdout(std::process::Stdio::null()).stderr(std::process::Stdio::null()).spawn().expect("rclone on the PATH");
    let _served = Served(child, dir.clone());
    let started = std::time::Instant::now();
    while std::net::TcpStream::connect(("127.0.0.1", port)).is_err() {
        assert!(started.elapsed() < Duration::from_secs(20), "rclone serve {kind} didn't start");
        std::thread::sleep(Duration::from_millis(100));
    }

    let mut server = Server { id: format!("sync-{port}"), name: "test".into(), protocol, brand: None, host: "127.0.0.1".into(), port, user: "ana".into(), root: String::new(), key: None, host_key: None, cert: None, connections: 4, implicit: false, base_id: String::new(), base_path: Vec::new(), base: None };
    openexplorer_remote::probe(&mut server, Some("a pass")).unwrap_or_else(|e| panic!("{kind}: {e}"));
    // The run logs in with the password of the credential store, which a test doesn't
    // write to: the connections it will use are opened here and left in the pool.
    let pool = Pool::default();
    let open: Vec<_> = (0..3).map(|_| pool.take(&server, || Some("a pass".into())).unwrap()).collect();
    open.into_iter().for_each(|lease| lease.done());

    let servers = [server.clone()];
    let (left_loc, right_loc) = (SyncLocation::Local(left.clone()), SyncLocation::Server { server_id: server.id.clone(), server_name: server.name.clone(), path: Vec::new() });
    let (drives, cancel) = (HashMap::new(), AtomicBool::new(false));
    let opts = SyncOptions { mode: SyncMode::Bidirectional, ..SyncOptions::default() };
    let compared = || {
        let (l, r) = scan_both(&left_loc, &right_loc, &opts.filter, true, &pool, &servers, &drives, &cancel, &|_| {}).unwrap_or_else(|e| panic!("{kind}: {e}"));
        let (mut rows, _) = compare_maps(0, &left_loc, &right_loc, l, r, folds(&left_loc, &right_loc, &opts), &opts, SystemTime::now(), &cancel, &|_, _| {});
        rows.iter_mut().enumerate().for_each(|(i, r)| r.id = i);
        rows
    };
    let rows = compared();
    let planned: Vec<CompareRow> = rows.iter().filter(|r| r.enabled && r.action != SyncAction::None).cloned().collect();
    // 3 folders and 7 files to send, 1 folder and 2 files to fetch.
    assert_eq!(planned.iter().filter(|r| r.action == SyncAction::CopyRight).count(), 10, "{kind}: {planned:?}");
    assert_eq!(planned.iter().filter(|r| r.action == SyncAction::CopyLeft).count(), 3, "{kind}: {planned:?}");

    let pairs = [FolderPair { id: 1, left: Some(left_loc.clone()), right: Some(right_loc.clone()) }];
    let known = Known::from_comparison(&rows, &pairs);
    let run = Run { pairs: &pairs, skip_recycle_bin: true, segmented: false, pool: &pool, servers: &servers, drives: &drives, cancel: &cancel, known: &known, at_once: AtOnce { uploads: 2, downloads: 2, disk: 2, bin: BIN_AT_ONCE } };
    let mut failures = Vec::new();
    let (ok, failed, _) = run_plan(&run, planned, &mut |changes, _| failures.extend(changes.into_iter().filter(|(_, s)| matches!(s, RowStatus::Failed(_)))));
    assert_eq!((ok, failed), (13, 0), "{kind}: {failures:?}");

    // Everything arrived, and what came down has the date the server listed.
    assert_eq!(std::fs::read(there.join("Docs/Year 2021/report 3.txt")).unwrap(), b"report 3", "{kind}");
    assert_eq!(std::fs::read(left.join("notes.txt")).unwrap(), b"from the server", "{kind}");
    let came = std::fs::metadata(left.join("Photos/beach.jpg")).unwrap().modified().unwrap();
    assert!(came.duration_since(old(90)).is_ok_and(|d| d < Duration::from_secs(60)), "{kind}: beach.jpg came dated {came:?}");

    let left_over = compared().into_iter().filter(|r| r.action != SyncAction::None).map(|r| (r.rel_path, r.action)).collect();
    (left_over, known.undated.load(Ordering::Relaxed))
}

/// SFTP keeps a file's date (SETSTAT): after a run, the comparison finds nothing to do.
#[test]
#[ignore = "needs rclone"]
fn a_server_synchronized_by_sftp_compares_as_the_same() {
    assert_eq!(after_a_run_with(openexplorer_remote::Protocol::Sftp, "sftp", 22310), (Vec::new(), 0));
}

/// WebDAV keeps it where the server takes `X-OC-Mtime`, as rclone's, ownCloud and Nextcloud do.
#[test]
#[ignore = "needs rclone"]
fn a_server_synchronized_by_webdav_compares_as_the_same() {
    assert_eq!(after_a_run_with(openexplorer_remote::Protocol::Dav, "webdav", 28110), (Vec::new(), 0));
}

/// An FTP server with no MFMT (rclone's) dates what it is sent itself: the run says how
/// many files, and the comparison then finds each newer on the server. What came down from
/// it compares as the same.
#[test]
#[ignore = "needs rclone"]
fn an_ftp_server_without_mfmt_is_said_to_date_the_files_itself() {
    let (left_over, undated) = after_a_run_with(openexplorer_remote::Protocol::Ftp, "ftp", 21310);
    assert_eq!(undated, 7);
    assert_eq!(left_over.len(), 7, "{left_over:?}");
    assert!(left_over.iter().all(|(path, action)| *action == SyncAction::CopyLeft && (path.starts_with("Docs/") || path == "top.bin")), "{left_over:?}");
}

/// A folder of the test's own under the temp folder, named as nothing else is, and what it
/// sent to the system's Recycle Bin taken out of it again when dropped: only the entries
/// that came from this folder, whatever else the Recycle Bin holds.
#[cfg(any(windows, all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android"))))]
struct Binned(PathBuf, String);
#[cfg(any(windows, all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android"))))]
impl Binned {
    fn new(what: &str) -> Binned {
        let name = format!("oe-sync-bin-{what}-{}-{}", std::process::id(), SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos());
        let dir = std::env::temp_dir().join(&name);
        std::fs::create_dir_all(&dir).unwrap();
        Binned(dir, name)
    }
    /// The names of this folder's files that are in the Recycle Bin now, sorted.
    fn in_the_bin(&self) -> Vec<String> {
        let mut names: Vec<String> = self.entries().iter().map(|i| i.name.to_string_lossy().into_owned()).collect();
        names.sort();
        names
    }
    fn entries(&self) -> Vec<trash::TrashItem> {
        trash::os_limited::list().unwrap_or_default().into_iter().filter(|i| i.original_parent.to_string_lossy().contains(&self.1)).collect()
    }
}
#[cfg(any(windows, all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android"))))]
impl Drop for Binned {
    fn drop(&mut self) {
        let _ = trash::os_limited::purge_all(self.entries());
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// Files a run deletes from a folder of the computer go to the Recycle Bin several in a
/// request, each as an entry of its own that can be restored; one that can't be deleted
/// fails by itself, one that is gone already is done, and folders go after their files.
/// Through the system's own Recycle Bin: the files are the test's, and leave it at the end.
#[cfg(any(windows, all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android"))))]
#[test]
fn files_deleted_go_to_the_recycle_bin_several_in_a_request() {
    let bin = Binned::new("run");
    let (left, right) = (bin.0.join("left"), bin.0.join("right"));
    std::fs::create_dir_all(&left).unwrap();
    // 60 files in two folders and at the top: more than two requests' worth.
    let mut names = Vec::new();
    for i in 0..60 {
        let rel = match i % 3 {
            0 => format!("top {i:02}.txt"),
            1 => format!("Old/a {i:02}.txt"),
            _ => format!("Old/Older/b {i:02}.txt"),
        };
        let path = local_join_rel(&right, &rel);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, b"x").unwrap();
        names.push(rel);
    }
    let (left_loc, right_loc) = (SyncLocation::Local(left), SyncLocation::Local(right.clone()));
    let (pool, drives, cancel, opts) = (Pool::default(), HashMap::new(), AtomicBool::new(false), SyncOptions::default());
    let (l, r) = scan_both(&left_loc, &right_loc, &opts.filter, true, &pool, &[], &drives, &cancel, &|_| {}).unwrap();
    let (mut rows, _) = compare_maps(0, &left_loc, &right_loc, l, r, folds(&left_loc, &right_loc, &opts), &opts, SystemTime::now(), &cancel, &|_, _| {});
    rows.iter_mut().enumerate().for_each(|(i, r)| r.id = i);
    assert!(rows.len() == 62 && rows.iter().all(|r| r.action == SyncAction::DeleteRight));

    // One is gone before the run gets to it, and one can't be deleted: held open with no
    // sharing, which only Windows refuses a delete for.
    std::fs::remove_file(right.join("top 00.txt")).unwrap();
    #[cfg(windows)]
    let held = {
        use std::os::windows::fs::OpenOptionsExt;
        std::fs::File::options().read(true).share_mode(0).open(right.join("top 03.txt")).unwrap()
    };

    let pairs = [FolderPair { id: 1, left: Some(left_loc.clone()), right: Some(right_loc.clone()) }];
    let known = Known::default();
    let run = Run { pairs: &pairs, skip_recycle_bin: false, segmented: false, pool: &pool, servers: &[], drives: &drives, cancel: &cancel, known: &known, at_once: AtOnce { uploads: 1, downloads: 1, disk: 4, bin: BIN_AT_ONCE } };
    assert_eq!(run.bin_of(&rows[5]), Some(right.as_path()));
    let mut told: Vec<(usize, RowStatus)> = Vec::new();
    let (ok, failed, cancelled) = run_plan(&run, rows.clone(), &mut |changes, _| told.extend(changes));
    let locked = if cfg!(windows) { 1 } else { 0 };
    assert_eq!((ok, failed, cancelled), (62 - locked, locked, false), "{:?}", told.iter().filter(|(_, s)| matches!(s, RowStatus::Failed(_))).collect::<Vec<_>>());
    #[cfg(windows)]
    drop(held);

    // Each row started once and ended once; only the file held open failed.
    for row in &rows {
        let its: Vec<&RowStatus> = told.iter().filter(|(id, _)| *id == row.id).map(|(_, s)| s).collect();
        assert_eq!((its.len(), its[0]), (2, &RowStatus::Running), "{}: {its:?}", row.rel_path);
        assert_eq!(matches!(its[1], RowStatus::Failed(_)), cfg!(windows) && row.rel_path == "top 03.txt", "{}: {:?}", row.rel_path, its[1]);
    }
    // The folders went after every file in them.
    let ended = |path: &str| told.iter().rposition(|(id, _)| rows.iter().any(|r| r.id == *id && r.rel_path == path)).unwrap();
    let last_file = names.iter().filter(|n| n.starts_with("Old/")).map(|n| ended(n)).max().unwrap();
    assert!(last_file < ended("Old/Older") && ended("Old/Older") < ended("Old"));

    // Nothing is left but the file that was held, and each file deleted is an entry of the
    // Recycle Bin by its own name: 58 of them (60 less the one gone before and the one
    // held), besides the folders.
    let left_there: Vec<String> = std::fs::read_dir(&right).unwrap().map(|e| e.unwrap().file_name().to_string_lossy().into_owned()).collect();
    assert_eq!(left_there, if cfg!(windows) { vec!["top 03.txt".to_string()] } else { Vec::<String>::new() });
    let binned = bin.in_the_bin();
    let files: Vec<&String> = binned.iter().filter(|n| n.ends_with(".txt")).collect();
    assert_eq!(files.len(), 60 - 1 - locked, "{binned:?}");
    assert!(files.iter().any(|n| *n == "b 59.txt") && !files.iter().any(|n| *n == "top 00.txt"));

    // With the Recycle Bin skipped in Opções, no file is asked of it.
    let skipping = Run { skip_recycle_bin: true, ..run };
    assert_eq!(skipping.bin_of(&rows[5]), None);
}

/// A run that deletes folders of the right side under `root`, with the Recycle Bin or
/// without it. One that ends with something in it stays, with what it holds, and ends as
/// skipped; one that ends empty goes. What a folder is left holding: a file whose row was
/// switched off, one the filter leaves out, a folder the filter left unread, a file that
/// came after the comparison, and (on Windows, which refuses it) one that couldn't be deleted.
fn folders_with_something_left(root: &Path, skip_recycle_bin: bool) {
    let (left, right) = (root.join("left"), root.join("right"));
    std::fs::create_dir_all(&left).unwrap();
    let put = |rel: &str| {
        let path = local_join_rel(&right, rel);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, b"x").unwrap();
    };
    for rel in ["A/a.txt", "B/b.txt", "B/kept.txt", "C/c.txt", "C/skip.ini", "D/d.txt", "D/Cache/x.bin", "E/Inner/e.txt", "F/f.txt", "G/g.txt", "H/Deep/h.txt", "H/Deep/skip.ini"] {
        put(rel);
    }
    let (left_loc, right_loc) = (SyncLocation::Local(left), SyncLocation::Local(right.clone()));
    let (pool, drives, cancel) = (Pool::default(), HashMap::new(), AtomicBool::new(false));
    let mut opts = SyncOptions::default();
    opts.filter.exclude_patterns = "*.ini\nCache".into();
    opts.filter.skip_filtered_dirs = true;
    let (l, r) = scan_both(&left_loc, &right_loc, &opts.filter, true, &pool, &[], &drives, &cancel, &|_| {}).unwrap();
    let (mut rows, _) = compare_maps(0, &left_loc, &right_loc, l, r, folds(&left_loc, &right_loc, &opts), &opts, SystemTime::now(), &cancel, &|_, _| {});
    rows.iter_mut().enumerate().for_each(|(i, r)| r.id = i);
    let row = |path: &str| rows.iter().find(|r| r.rel_path == path).unwrap_or_else(|| panic!("no row for {path}"));
    assert_eq!((row("C/skip.ini").action, &row("C/skip.ini").status), (SyncAction::None, &RowStatus::Filtered));
    assert!(rows.iter().all(|r| r.rel_path != "D/Cache/x.bin"), "the folder left out is not read");
    for folder in ["A", "B", "C", "D", "E", "E/Inner", "F", "G", "H", "H/Deep"] {
        assert_eq!(row(folder).action, SyncAction::DeleteRight, "{folder}");
    }
    // B/kept.txt is switched off in the table: no part of what runs.
    let planned: Vec<CompareRow> = rows.iter().filter(|r| r.enabled && r.action != SyncAction::None && r.rel_path != "B/kept.txt").cloned().collect();
    let count = planned.len();

    put("F/new.txt");
    #[cfg(windows)]
    let held = {
        use std::os::windows::fs::OpenOptionsExt;
        std::fs::File::options().read(true).share_mode(0).open(local_join_rel(&right, "G/g.txt")).unwrap()
    };

    let pairs = [FolderPair { id: 1, left: Some(left_loc.clone()), right: Some(right_loc.clone()) }];
    let known = Known::default();
    let run = Run { pairs: &pairs, skip_recycle_bin, segmented: false, pool: &pool, servers: &[], drives: &drives, cancel: &cancel, known: &known, at_once: AtOnce { uploads: 1, downloads: 1, disk: 4, bin: BIN_AT_ONCE } };
    let mut ended: HashMap<usize, RowStatus> = HashMap::new();
    let (ok, failed, cancelled) = run_plan(&run, planned, &mut |changes, _| ended.extend(changes));
    #[cfg(windows)]
    drop(held);

    let locked = cfg!(windows);
    for (folder, stays) in [("A", false), ("B", true), ("C", true), ("D", true), ("E", false), ("E/Inner", false), ("F", true), ("G", locked), ("H", true), ("H/Deep", true)] {
        assert_eq!(ended.get(&row(folder).id), Some(&if stays { RowStatus::Skipped } else { RowStatus::Done }), "{folder}");
        assert_eq!(local_join_rel(&right, folder).exists(), stays, "{folder}");
    }
    for file in ["B/kept.txt", "C/skip.ini", "D/Cache/x.bin", "F/new.txt", "H/Deep/skip.ini"] {
        assert!(local_join_rel(&right, file).exists(), "{file} is gone");
    }
    for file in ["B/b.txt", "C/c.txt", "D/d.txt", "F/f.txt", "H/Deep/h.txt"] {
        assert!(!local_join_rel(&right, file).exists(), "{file} is still there");
    }
    // The folders that stayed are counted apart: neither done nor failed.
    let kept = 6 + locked as usize;
    assert_eq!(known.kept.load(Ordering::Relaxed), kept);
    assert_eq!((ok, failed, cancelled), (count - kept - locked as usize, locked as usize, false));
}

/// Deleted for good (the Recycle Bin skipped in Opções), where what a folder took with it
/// could not come back.
#[test]
fn a_folder_to_delete_stays_while_something_is_left_in_it() {
    let root = std::env::temp_dir().join(format!("oe-sync-kept-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    folders_with_something_left(&root, true);
    // On Windows the removal failed once at the file that had been held open, right after
    // it was let go (why isn't known): tried again for a while.
    for _ in 0..40 {
        if std::fs::remove_dir_all(&root).is_ok() {
            break;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    assert!(!root.exists(), "{} was left behind", root.display());
}

/// And through the system's Recycle Bin, which takes a folder with all it holds: nothing
/// of what stayed is in it. The files are the test's, and leave it at the end.
#[cfg(any(windows, all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android"))))]
#[test]
fn a_folder_sent_to_the_recycle_bin_stays_while_something_is_left_in_it() {
    let bin = Binned::new("kept");
    folders_with_something_left(&bin.0, false);
    let binned = bin.in_the_bin();
    for name in ["kept.txt", "skip.ini", "x.bin", "new.txt", "B", "C", "D", "F", "H", "Deep", "Cache"] {
        assert!(!binned.iter().any(|n| n == name), "{name} is in the Recycle Bin: {binned:?}");
    }
    for name in ["A", "E", "Inner", "a.txt", "e.txt"] {
        assert!(binned.iter().any(|n| n == name), "{name} is not in the Recycle Bin: {binned:?}");
    }
}

/// The same on a server, where a folder's removal takes all it holds (WebDAV's DELETE) or
/// the app's own removal walks it (FTP, SFTP): a folder holding a file whose row was
/// switched off stays with it, and the ones that end empty go. Against `rclone serve`.
fn a_server_folder_with_something_left(protocol: openexplorer_remote::Protocol, kind: &str, port: u16) {
    let dir = std::env::temp_dir().join(format!("oe-sync-kept-{kind}-{port}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let (left, there) = (dir.join("left"), dir.join("served"));
    std::fs::create_dir_all(&left).unwrap();
    for rel in ["A/a.txt", "B/b.txt", "B/kept.txt", "E/Inner/e.txt"] {
        let path = local_join_rel(&there, rel);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, b"x").unwrap();
    }
    let mut args = vec!["serve".to_string(), kind.into(), there.display().to_string(), "--addr".into(), format!("127.0.0.1:{port}"), "--user".into(), "ana".into(), "--pass".into(), "a pass".into()];
    if kind == "ftp" {
        args.extend(["--passive-port".into(), format!("{}-{}", port + 1, port + 40)]);
    }
    let child = std::process::Command::new("rclone").args(&args).stdout(std::process::Stdio::null()).stderr(std::process::Stdio::null()).spawn().expect("rclone on the PATH");
    let _served = Served(child, dir.clone());
    let started = std::time::Instant::now();
    while std::net::TcpStream::connect(("127.0.0.1", port)).is_err() {
        assert!(started.elapsed() < Duration::from_secs(20), "rclone serve {kind} didn't start");
        std::thread::sleep(Duration::from_millis(100));
    }
    let mut server = Server { id: format!("kept-{port}"), name: "test".into(), protocol, brand: None, host: "127.0.0.1".into(), port, user: "ana".into(), root: String::new(), key: None, host_key: None, cert: None, connections: 4, implicit: false, base_id: String::new(), base_path: Vec::new(), base: None };
    openexplorer_remote::probe(&mut server, Some("a pass")).unwrap_or_else(|e| panic!("{kind}: {e}"));
    let pool = Pool::default();
    let open: Vec<_> = (0..2).map(|_| pool.take(&server, || Some("a pass".into())).unwrap()).collect();
    open.into_iter().for_each(|lease| lease.done());

    let servers = [server.clone()];
    let (left_loc, right_loc) = (SyncLocation::Local(left), SyncLocation::Server { server_id: server.id.clone(), server_name: server.name.clone(), path: Vec::new() });
    let (drives, cancel, opts) = (HashMap::new(), AtomicBool::new(false), SyncOptions::default());
    let (l, r) = scan_both(&left_loc, &right_loc, &opts.filter, true, &pool, &servers, &drives, &cancel, &|_| {}).unwrap_or_else(|e| panic!("{kind}: {e}"));
    let (mut rows, _) = compare_maps(0, &left_loc, &right_loc, l, r, folds(&left_loc, &right_loc, &opts), &opts, SystemTime::now(), &cancel, &|_, _| {});
    rows.iter_mut().enumerate().for_each(|(i, r)| r.id = i);
    assert!(rows.len() == 8 && rows.iter().all(|r| r.action == SyncAction::DeleteRight), "{kind}: {rows:?}");
    let planned: Vec<CompareRow> = rows.iter().filter(|r| r.rel_path != "B/kept.txt").cloned().collect();

    let pairs = [FolderPair { id: 1, left: Some(left_loc.clone()), right: Some(right_loc.clone()) }];
    let known = Known::from_comparison(&rows, &pairs);
    let run = Run { pairs: &pairs, skip_recycle_bin: true, segmented: false, pool: &pool, servers: &servers, drives: &drives, cancel: &cancel, known: &known, at_once: AtOnce { uploads: 2, downloads: 2, disk: 2, bin: BIN_AT_ONCE } };
    let mut ended: HashMap<usize, RowStatus> = HashMap::new();
    let (ok, failed, _) = run_plan(&run, planned, &mut |changes, _| ended.extend(changes));
    assert_eq!((ok, failed, known.kept.load(Ordering::Relaxed)), (6, 0, 1), "{kind}: {ended:?}");
    let b = rows.iter().find(|r| r.rel_path == "B").unwrap().id;
    assert_eq!(ended.get(&b), Some(&RowStatus::Skipped), "{kind}");
    assert!(there.join("B/kept.txt").exists() && !there.join("B/b.txt").exists(), "{kind}");
    assert!(!there.join("A").exists() && !there.join("E").exists(), "{kind}");
}

#[test]
#[ignore = "needs rclone"]
fn a_server_folder_to_delete_stays_while_something_is_left_in_it() {
    a_server_folder_with_something_left(openexplorer_remote::Protocol::Dav, "webdav", 28130);
    a_server_folder_with_something_left(openexplorer_remote::Protocol::Sftp, "sftp", 22330);
    a_server_folder_with_something_left(openexplorer_remote::Protocol::Ftp, "ftp", 21330);
}

/// A link from `link` to the folder `to`: a junction on Windows, which needs no privilege
/// (a symbolic link does), a symbolic link elsewhere.
fn link_folder(link: &Path, to: &Path) {
    // Each part by the system's own separator, which `mklink` wants.
    let to: PathBuf = to.components().collect();
    #[cfg(windows)]
    let made = std::process::Command::new("cmd").args(["/c", "mklink", "/J"]).arg(link).arg(to).output().is_ok_and(|o| o.status.success());
    #[cfg(unix)]
    let made = std::os::unix::fs::symlink(to, link).is_ok();
    assert!(made && std::fs::read_dir(link).is_ok(), "no link at {}", link.display());
}

/// A mirror onto a side with links to a folder that is somewhere else. Nothing goes
/// through a link, and nothing at or under its path is copied or deleted on either side:
/// - a link only on the right stays, and so does what it points to;
/// - a link on the left where the right has a folder of that name: the right's files are
///   not taken for files missing from the left, and stay;
/// - a folder to delete that holds a link stays, with the link.
///
/// Under `root`, with the Recycle Bin or without it.
fn links_left_alone(root: &Path, skip_recycle_bin: bool) {
    let (left, right, outside) = (root.join("left"), root.join("right"), root.join("outside"));
    let put = |path: PathBuf| {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, b"x").unwrap();
    };
    for rel in ["outside/precious.txt", "outside/deep/more.txt", "left/same.txt", "right/same.txt", "right/gone.txt", "right/Docs/real.txt", "right/Docs/Sub/too.txt", "right/Old/old.txt", "left/Clash"] {
        put(local_join_rel(root, rel));
    }
    // A plain file on the left by the name of a link on the right.
    link_folder(&right.join("Clash"), &outside);
    link_folder(&right.join("Link"), &outside);
    link_folder(&left.join("Docs"), &outside);
    link_folder(&right.join("Old").join("Kept"), &outside);

    let (left_loc, right_loc) = (SyncLocation::Local(left), SyncLocation::Local(right.clone()));
    let (pool, drives, cancel, opts) = (Pool::default(), HashMap::new(), AtomicBool::new(false), SyncOptions::default());
    let (l, r) = scan_both(&left_loc, &right_loc, &opts.filter, true, &pool, &[], &drives, &cancel, &|_| {}).unwrap();
    // What a link points to is not read.
    assert!(l.keys().chain(r.keys()).all(|path| !path.contains("precious") && !path.contains("more.txt")), "{:?} {:?}", l.keys(), r.keys());
    assert!(r["Link"].link && l["Docs"].link && r["Old/Kept"].link && !r["Docs"].link && !r["Old"].link);
    let (mut rows, _) = compare_maps(0, &left_loc, &right_loc, l, r, folds(&left_loc, &right_loc, &opts), &opts, SystemTime::now(), &cancel, &|_, _| {});
    rows.iter_mut().enumerate().for_each(|(i, r)| r.id = i);
    let action = |path: &str| rows.iter().find(|r| r.rel_path == path).map(|r| (r.action, r.status.clone())).unwrap_or_else(|| panic!("no row for {path}"));
    for path in ["Link", "Docs", "Docs/real.txt", "Docs/Sub", "Docs/Sub/too.txt", "Old/Kept", "Clash"] {
        assert_eq!(action(path), (SyncAction::None, RowStatus::Filtered), "{path}");
    }
    for path in ["gone.txt", "Old", "Old/old.txt"] {
        assert_eq!(action(path).0, SyncAction::DeleteRight, "{path}");
    }

    let planned: Vec<CompareRow> = rows.iter().filter(|r| r.enabled && r.action != SyncAction::None).cloned().collect();
    let pairs = [FolderPair { id: 1, left: Some(left_loc.clone()), right: Some(right_loc.clone()) }];
    let known = Known::default();
    let run = Run { pairs: &pairs, skip_recycle_bin, segmented: false, pool: &pool, servers: &[], drives: &drives, cancel: &cancel, known: &known, at_once: AtOnce { uploads: 1, downloads: 1, disk: 4, bin: BIN_AT_ONCE } };
    let (ok, failed, _) = run_plan(&run, planned, &mut |_, _| {});
    assert!(std::fs::metadata(local_join_rel(root, "left/Clash")).unwrap().is_file());
    // gone.txt and Old/old.txt went; Old stayed, for the link in it.
    assert_eq!((ok, failed, known.kept.load(Ordering::Relaxed)), (2, 0, 1));
    for gone in ["gone.txt", "Old/old.txt"] {
        assert!(!local_join_rel(&right, gone).exists(), "{gone} is still there");
    }
    for there in ["outside/precious.txt", "outside/deep/more.txt", "right/Docs/real.txt", "right/Docs/Sub/too.txt", "right/Link/precious.txt", "right/Old/Kept/precious.txt", "left/Docs/precious.txt", "right/Clash/precious.txt"] {
        assert!(local_join_rel(root, there).exists(), "{there} is gone");
    }
}

#[test]
fn a_link_to_a_folder_is_left_alone_with_what_it_points_to() {
    let root = std::env::temp_dir().join(format!("oe-sync-links-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    links_left_alone(&root, true);
    let _ = std::fs::remove_dir_all(&root);
}

/// And through the system's Recycle Bin, which would take a link's folder with it: only
/// the two files deleted are in it.
#[cfg(any(windows, all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android"))))]
#[test]
fn a_link_to_a_folder_is_left_alone_by_the_recycle_bin_too() {
    let bin = Binned::new("links");
    links_left_alone(&bin.0, false);
    assert_eq!(bin.in_the_bin(), ["gone.txt", "old.txt"]);
}

/// A server in memory: the folders and files at each path, and which folders are links.
struct Linked(BTreeMap<&'static str, Vec<(&'static str, bool, bool)>>);
impl openexplorer_remote::Conn for Linked {
    fn list(&mut self, dir: &str) -> openexplorer_remote::Result<Vec<openexplorer_remote::Item>> {
        let items = self.0.get(dir).ok_or_else(|| format!("{dir} was not to be read"))?;
        Ok(items.iter().map(|&(name, is_dir, link)| openexplorer_remote::Item { name: name.into(), is_dir, size: Some(1), modified: None, link }).collect())
    }
    /// A folder whose name says so is a link the listing above said nothing of.
    fn list_unless_link(&mut self, dir: &str) -> openexplorer_remote::Result<Option<Vec<openexplorer_remote::Item>>> {
        if dir.ends_with("untold") { Ok(None) } else { self.list(dir).map(Some) }
    }
    fn stat(&mut self, _: &str) -> openexplorer_remote::Result<Option<openexplorer_remote::Item>> {
        Ok(None)
    }
    fn mkdir(&mut self, _: &str) -> openexplorer_remote::Result<()> {
        Err("no".into())
    }
    fn rename(&mut self, _: &str, _: &str) -> openexplorer_remote::Result<()> {
        Err("no".into())
    }
    fn remove_file(&mut self, _: &str) -> openexplorer_remote::Result<()> {
        Err("no".into())
    }
    fn remove_dir(&mut self, _: &str) -> openexplorer_remote::Result<()> {
        Err("no".into())
    }
    fn download(&mut self, _: &str, _: &mut dyn std::io::Write, _: openexplorer_remote::Progress) -> openexplorer_remote::Result<()> {
        Err("no".into())
    }
    fn upload(&mut self, _: &str, _: &mut dyn std::io::Read, _: u64, _: openexplorer_remote::Progress) -> openexplorer_remote::Result<()> {
        Err("no".into())
    }
    fn home(&mut self) -> openexplorer_remote::Result<String> {
        Ok("/".into())
    }
    fn is_link(&mut self, _: &str) -> openexplorer_remote::Result<bool> {
        Ok(false)
    }
    fn alive(&mut self) -> bool {
        true
    }
}

/// A link to a folder on a server lists as a folder. It is a row and is not gone through:
/// the fake fails a listing of it, or of what it points to.
#[test]
fn a_server_link_to_a_folder_is_not_gone_through() {
    let mut conn = Linked(BTreeMap::from([
        ("/", vec![("Docs", true, true), ("real", true, false), ("top.txt", false, false), ("file-link", false, true)]),
        ("/real", vec![("a.txt", false, false), ("Up", true, true), ("untold", true, false)]),
    ]));
    let (cancel, seen, mut out) = (AtomicBool::new(false), AtomicUsize::new(0), BTreeMap::new());
    // Even with its name left out by the filter, and such folders not read.
    let filter = SyncFilter { exclude_patterns: "Docs".into(), skip_filtered_dirs: true, ..SyncFilter::default() };
    scan_server_dir(&mut conn, "/", "", 0, &filter, true, &cancel, &seen, &mut out).unwrap();
    let found: Vec<(&str, bool, bool)> = out.iter().map(|(path, item)| (path.as_str(), item.is_dir, item.link)).collect();
    assert_eq!(found, [("Docs", true, true), ("file-link", false, false), ("real", true, false), ("real/Up", true, true), ("real/a.txt", false, false), ("real/untold", true, true), ("top.txt", false, false)]);
    assert!(drive_link(true, Some("target")) && !drive_link(true, None) && !drive_link(false, Some("target")));
}

/// What a comparison makes of files on both sides, each with its size and how many days
/// ago it was changed, by the rules of `mode` and the filter.
fn compared(mode: SyncMode, filter: SyncFilter, left: &[(&str, u64, u64)], right: &[(&str, u64, u64)]) -> Vec<(String, SyncAction, RowStatus)> {
    let now = UNIX_EPOCH + Duration::from_secs(1_800_000_000);
    let side = |files: &[(&str, u64, u64)]| -> Scanned {
        files
            .iter()
            .map(|&(path, size, days)| {
                let meta = SideMeta { id: path.into(), size: Some(size), modified: Some(now - Duration::from_secs(days * 86_400)), md5: None, drive_file: None };
                (path.to_string(), ScannedItem { is_dir: false, link: false, meta })
            })
            .collect()
    };
    let loc = SyncLocation::Local(PathBuf::from("nowhere"));
    let opts = SyncOptions { mode, filter, ..SyncOptions::default() };
    let (rows, _) = compare_maps(0, &loc, &loc, side(left), side(right), (false, false), &opts, now, &AtomicBool::new(false), &|_, _| {});
    rows.into_iter().map(|r| (r.rel_path, r.action, r.status)).collect()
}

/// With files over a size left out, a file over it is neither copied nor replaced: a copy
/// over it would lose it as a deletion would. Whichever side it is on, and whichever is
/// the newer.
#[test]
fn a_file_the_size_filter_leaves_out_is_neither_copied_nor_replaced() {
    const MB: u64 = 1024 * 1024;
    let filter = || SyncFilter { exclude_larger: SizeRule { enabled: true, amount: 50, unit: SizeUnit::MB }, ..SyncFilter::default() };
    let left_over = |row: &(String, SyncAction, RowStatus)| (row.1, row.2.clone()) == (SyncAction::None, RowStatus::Filtered);
    for mode in [SyncMode::Bidirectional, SyncMode::Mirror] {
        // The big one newer on the right, newer on the left, and the small one newer.
        for (left, right) in [((MB, 9), (100 * MB, 1)), ((100 * MB, 1), (MB, 9)), ((MB, 1), (100 * MB, 9)), ((100 * MB, 9), (MB, 1))] {
            let rows = compared(mode, filter(), &[("a.bin", left.0, left.1)], &[("a.bin", right.0, right.1)]);
            assert!(left_over(&rows[0]), "{mode:?} {left:?} {right:?}: {rows:?}");
        }
        // Two files under the size still go the way the rules say; one over it on one
        // side alone is left where it is.
        let rows = compared(mode, filter(), &[("small.bin", MB, 1), ("big-left.bin", 100 * MB, 1)], &[("small.bin", 2 * MB, 9)]);
        assert_eq!(rows.iter().find(|r| r.0 == "small.bin").unwrap().1, SyncAction::CopyRight, "{mode:?}");
        assert!(left_over(rows.iter().find(|r| r.0 == "big-left.bin").unwrap()), "{mode:?}");
    }
}

/// With files older than a week left out, the file that would be copied decides: one
/// changed since replaces an old copy, and an old file replaces nothing.
#[test]
fn the_date_filter_goes_by_the_file_that_is_copied() {
    let filter = || SyncFilter { exclude_older: DateRule { enabled: true, mode: DateFilterMode::Period, amount: 7, unit: DateUnit::Days, date: String::new() }, ..SyncFilter::default() };
    let one = |mode, left: (u64, u64), right: (u64, u64)| {
        let rows = compared(mode, filter(), &[("a.txt", left.0, left.1)], &[("a.txt", right.0, right.1)]);
        (rows[0].1, rows[0].2.clone())
    };
    // Both ways: the new one is copied over the old one, from either side.
    assert_eq!(one(SyncMode::Bidirectional, (10, 1), (20, 30)).0, SyncAction::CopyRight);
    assert_eq!(one(SyncMode::Bidirectional, (10, 30), (20, 1)).0, SyncAction::CopyLeft);
    // A mirror sends the left over the right: not when the left is the old one.
    assert_eq!(one(SyncMode::Mirror, (10, 1), (20, 30)).0, SyncAction::CopyRight);
    assert_eq!(one(SyncMode::Mirror, (10, 30), (20, 1)), (SyncAction::None, RowStatus::Filtered));
    // Both old: left out.
    assert_eq!(one(SyncMode::Bidirectional, (10, 30), (20, 40)), (SyncAction::None, RowStatus::Filtered));
}

/// A pair whose sides are one folder, or one inside the other, is not compared.
#[test]
fn sides_that_are_one_folder_or_one_inside_the_other_overlap() {
    let root = std::env::temp_dir().join(format!("oe-sync-overlap-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(root.join("data/sub")).unwrap();
    std::fs::create_dir_all(root.join("database")).unwrap();
    let local = |rel: &str| SyncLocation::Local(root.join(rel));
    assert!(local("data").overlaps(&local("data/sub")) && local("data/sub").overlaps(&local("data")) && local("data").overlaps(&local("data")));
    // By another way of writing it, and by a link.
    assert!(local("data").overlaps(&local("data/sub/../sub")));
    link_folder(&root.join("alias"), &root.join("data/sub"));
    assert!(local("data").overlaps(&local("alias")));
    // A name that starts the same is another folder, and so is one beside it.
    assert!(!local("data").overlaps(&local("database")) && !local("data/sub").overlaps(&local("database")));
    // Folders that aren't there yet go by how they are written.
    assert!(local("new").overlaps(&local("new/inside")) && !local("new").overlaps(&local("newer")));
    // One that isn't there inside one that is, which is read by its real path.
    assert!(local("data").overlaps(&local("data/new/deeper")) && local("alias/new").overlaps(&local("data")) && !local("database/new").overlaps(&local("data")));
    let _ = std::fs::remove_dir_all(&root);

    let drive = |email: &str, shared: Option<&str>, ids: &[&str]| SyncLocation::Drive {
        email: email.into(),
        shared_drive_id: shared.map(str::to_string),
        shared_drive_name: None,
        path: ids.iter().map(|id| (id.to_string(), format!("name of {id}"))).collect(),
    };
    assert!(drive("a@b", None, &["x"]).overlaps(&drive("a@b", None, &["x", "y"])) && drive("a@b", None, &[]).overlaps(&drive("a@b", None, &["x"])));
    assert!(!drive("a@b", None, &["x"]).overlaps(&drive("a@b", None, &["z", "y"])) && !drive("a@b", None, &["x"]).overlaps(&drive("c@d", None, &["x"])));
    assert!(!drive("a@b", None, &["x"]).overlaps(&drive("a@b", Some("shared"), &["x"])));
    let server = |id: &str, path: &[&str]| SyncLocation::Server { server_id: id.into(), server_name: id.into(), path: path.iter().map(|p| p.to_string()).collect() };
    assert!(server("s", &["home"]).overlaps(&server("s", &["home", "docs"])) && server("s", &["home"]).overlaps(&server("s", &["home"])));
    assert!(!server("s", &["home"]).overlaps(&server("t", &["home"])) && !server("s", &["home", "a"]).overlaps(&server("s", &["home", "b"])));
    assert!(!server("s", &[]).overlaps(&drive("a@b", None, &[])) && !local("data").overlaps(&server("s", &[])));
}

/// An encrypted folder's side is where it's kept: paired with the folder that holds it, or
/// one above or below, the pair overlaps; with a folder beside it, or another server's, not.
#[test]
fn an_encrypted_folder_overlaps_the_folder_holding_it() {
    let nas = Server { id: "nas".into(), protocol: openexplorer_remote::Protocol::Sftp, ..Server::mega("ana") };
    let cofre = crate::encrypted::folder_on(&nas, vec!["Docs".into(), "Cofre".into()], "Cofre".into());
    let list = [nas, cofre.clone()];
    let side = |id: &str, path: &[&str]| SyncLocation::Server { server_id: id.into(), server_name: id.into(), path: path.iter().map(|p| p.to_string()).collect() };
    assert!(side(&cofre.id, &[]).overlaps_in(&side("nas", &["Docs"]), &list));
    assert!(side("nas", &["Docs", "Cofre", "Sub"]).overlaps_in(&side(&cofre.id, &[]), &list));
    assert!(side(&cofre.id, &["Sub"]).overlaps_in(&side("nas", &["Docs", "Cofre", "Sub", "x"]), &list));
    assert!(side(&cofre.id, &["Sub"]).overlaps_in(&side(&cofre.id, &[]), &list));
    assert!(!side(&cofre.id, &[]).overlaps_in(&side("nas", &["Docs", "Other"]), &list));
    assert!(!side(&cofre.id, &[]).overlaps_in(&side("other", &["Docs"]), &list));
}

/// What sending files to the system's Recycle Bin costs one at a time and several in one
/// request: 100 empty files each way. They are the test's own and leave the Recycle Bin at
/// the end. Run it with `cargo test --release -p openexplorer -- --ignored --nocapture recycle_cost`.
#[cfg(any(windows, all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android"))))]
#[test]
#[ignore = "benchmark"]
fn recycle_cost() {
    let bin = Binned::new("cost");
    let make = |round: usize| -> Vec<PathBuf> {
        (0..100)
            .map(|i| {
                let path = bin.0.join(format!("round {round} file {i:03}.txt"));
                std::fs::write(&path, b"").unwrap();
                path
            })
            .collect()
    };
    let mut line = String::new();
    for (round, at_a_time) in [1usize, 10, 25, 50, 100, 1, 50].into_iter().enumerate() {
        let files = make(round);
        let started = std::time::Instant::now();
        for chunk in files.chunks(at_a_time) {
            trash::delete_all(chunk).unwrap();
        }
        line += &format!("  {at_a_time} at a time {:.2} s", started.elapsed().as_secs_f64());
        assert!(files.iter().all(|f| !f.exists()));
    }
    println!("100 files to the Recycle Bin:{line}");
    // Requests at the same time, each of 25 files.
    let mut line = String::new();
    for (round, threads) in [2usize, 4, 1, 4].into_iter().enumerate() {
        let files = make(10 + round);
        let started = std::time::Instant::now();
        let next = AtomicUsize::new(0);
        let chunks: Vec<&[PathBuf]> = files.chunks(25).collect();
        std::thread::scope(|sc| {
            for _ in 0..threads {
                sc.spawn(|| {
                    while let Some(chunk) = chunks.get(next.fetch_add(1, Ordering::Relaxed)) {
                        trash::delete_all(*chunk).unwrap();
                    }
                });
            }
        });
        line += &format!("  {threads} requests at once {:.2} s", started.elapsed().as_secs_f64());
        assert!(files.iter().all(|f| !f.exists()));
    }
    println!("100 files in requests of 25:{line}");

    // A run that deletes 200 files of the right side: one at a time, as it was, and as a
    // run does it now.
    let (left, right) = (bin.0.join("left"), bin.0.join("right"));
    std::fs::create_dir_all(&left).unwrap();
    let (left_loc, right_loc) = (SyncLocation::Local(left), SyncLocation::Local(right.clone()));
    let (pool, drives, cancel, opts) = (Pool::default(), HashMap::new(), AtomicBool::new(false), SyncOptions::default());
    let pairs = [FolderPair { id: 1, left: Some(left_loc.clone()), right: Some(right_loc.clone()) }];
    let mut line = String::new();
    for (round, (disk, several)) in [(1usize, 1usize), (DISK_AT_ONCE, BIN_AT_ONCE), (1, BIN_AT_ONCE), (1, 1), (DISK_AT_ONCE, BIN_AT_ONCE), (1, BIN_AT_ONCE)].into_iter().enumerate() {
        std::fs::create_dir_all(&right).unwrap();
        for i in 0..200 {
            std::fs::write(right.join(format!("run {round} file {i:03}.txt")), b"").unwrap();
        }
        let (l, r) = scan_both(&left_loc, &right_loc, &opts.filter, true, &pool, &[], &drives, &cancel, &|_| {}).unwrap();
        let (mut rows, _) = compare_maps(0, &left_loc, &right_loc, l, r, folds(&left_loc, &right_loc, &opts), &opts, SystemTime::now(), &cancel, &|_, _| {});
        rows.iter_mut().enumerate().for_each(|(i, r)| r.id = i);
        assert!(rows.len() == 200 && rows.iter().all(|r| r.action == SyncAction::DeleteRight));
        let known = Known::default();
        let run = Run { pairs: &pairs, skip_recycle_bin: false, segmented: false, pool: &pool, servers: &[], drives: &drives, cancel: &cancel, known: &known, at_once: AtOnce { uploads: 1, downloads: 1, disk, bin: several } };
        let started = std::time::Instant::now();
        let ended = run_plan(&run, rows, &mut |_, _| {});
        line += &format!("  {several} in a request, {} at once {:.2} s", disk.clamp(1, BIN_REQUESTS), started.elapsed().as_secs_f64());
        assert_eq!(ended, (200, 0, false));
    }
    println!("a run deleting 200 files:{line}");
    assert_eq!(bin.in_the_bin().len(), 2300);
}

/// What a run between two folders of the computer costs with 1, 2, 4 and 8 files at a time:
/// 20,000 files of 4 KB in 200 folders, then 40 files of 16 MB. The trees are made under
/// the temp folder (`oe-sync-run-bench`) and removed at the end. Run it with
/// `cargo test --release -p openexplorer -- --ignored --nocapture run_cost`.
#[test]
#[ignore = "benchmark"]
fn run_cost() {
    let root = std::env::temp_dir().join("oe-sync-run-bench");
    let _ = std::fs::remove_dir_all(&root);
    let (pool, drives, cancel, opts) = (Pool::default(), HashMap::new(), AtomicBool::new(false), SyncOptions::default());
    for (label, folders, files, size) in [("20,000 files of 4 KB", 200, 100, 4 << 10), ("40 files of 16 MB", 4, 10, 16 << 20)] {
        let (left, right) = (root.join(label).join("left"), root.join(label).join("right"));
        let body = vec![7u8; size];
        for d in 0..folders {
            std::fs::create_dir_all(left.join(format!("folder {d:03}"))).unwrap();
            for f in 0..files {
                std::fs::write(left.join(format!("folder {d:03}/file {f:03}.bin")), &body).unwrap();
            }
        }
        let (left_loc, right_loc) = (SyncLocation::Local(left), SyncLocation::Local(right.clone()));
        let pairs = [FolderPair { id: 1, left: Some(left_loc.clone()), right: Some(right_loc.clone()) }];
        let mut line = format!("{label}:");
        for disk in [1, 2, 4, 8, 1, 4] {
            let _ = std::fs::remove_dir_all(&right);
            std::fs::create_dir_all(&right).unwrap();
            let (l, r) = scan_both(&left_loc, &right_loc, &opts.filter, true, &pool, &[], &drives, &cancel, &|_| {}).unwrap();
            let (mut rows, _) = compare_maps(0, &left_loc, &right_loc, l, r, folds(&left_loc, &right_loc, &opts), &opts, SystemTime::now(), &cancel, &|_, _| {});
            rows.iter_mut().enumerate().for_each(|(i, r)| r.id = i);
            let known = Known::default();
            let run = Run { pairs: &pairs, skip_recycle_bin: true, segmented: false, pool: &pool, servers: &[], drives: &drives, cancel: &cancel, known: &known, at_once: AtOnce { uploads: 1, downloads: 1, disk, bin: BIN_AT_ONCE } };
            let (started, mut told) = (std::time::Instant::now(), 0);
            let (ok, failed, _) = run_plan(&run, rows, &mut |_, _| told += 1);
            assert_eq!((ok, failed), (folders + folders * files, 0));
            line += &format!("  {disk} at a time {:.2} s ({told} tellings)", started.elapsed().as_secs_f64());
        }
        println!("{line}");
    }
    let _ = std::fs::remove_dir_all(&root);
}

/// How many files go at once follows the way they go, and a server keeps one connection
/// for the panes.
#[test]
fn how_many_go_at_once_follows_the_way_and_the_server() {
    let disk = |p: &str| SyncLocation::Local(PathBuf::from(p));
    let drive = SyncLocation::Drive { email: "a@b".into(), shared_drive_id: None, shared_drive_name: None, path: Vec::new() };
    let on = |id: &str| SyncLocation::Server { server_id: id.into(), server_name: id.into(), path: Vec::new() };
    assert_eq!(Way::of(&disk("a"), &disk("b")), Way::Disk);
    assert_eq!((Way::of(&disk("a"), &drive), Way::of(&disk("a"), &on("s")), Way::of(&drive, &on("s"))), (Way::Up, Way::Up, Way::Up));
    assert_eq!((Way::of(&drive, &disk("a")), Way::of(&on("s"), &disk("a"))), (Way::Down, Way::Down));

    let server = |id: &str, connections| Server { id: id.into(), name: id.into(), protocol: openexplorer_remote::Protocol::Sftp, brand: None, host: "h".into(), port: 22, user: String::new(), root: "/".into(), key: None, host_key: None, cert: None, connections, implicit: false, base_id: String::new(), base_path: Vec::new(), base: None };
    let servers = [server("wide", 8), server("narrow", 2), server("single", 1)];
    let pairs = [
        FolderPair { id: 1, left: Some(disk("a")), right: Some(drive.clone()) },
        FolderPair { id: 2, left: Some(disk("a")), right: Some(on("wide")) },
        FolderPair { id: 3, left: Some(disk("a")), right: Some(on("narrow")) },
        FolderPair { id: 4, left: Some(disk("a")), right: Some(on("single")) },
    ];
    let (pool, drives, cancel, known) = (Pool::default(), HashMap::new(), AtomicBool::new(false), Known::default());
    let run = Run { pairs: &pairs, skip_recycle_bin: true, segmented: false, pool: &pool, servers: &servers, drives: &drives, cancel: &cancel, known: &known, at_once: AtOnce { uploads: 5, downloads: 3, disk: 4, bin: BIN_AT_ONCE } };
    let rows = |pair_index: usize, n: usize| -> Vec<CompareRow> {
        (0..n).map(|i| CompareRow { id: i, pair_index, rel_path: format!("f{i}"), is_dir: false, left: None, right: None, action: SyncAction::CopyRight, enabled: true, status: RowStatus::Pending }).collect()
    };
    let workers = |way, rows: &[CompareRow]| run.workers(way, &rows.iter().collect::<Vec<_>>());
    assert_eq!((workers(Way::Up, &rows(0, 100)), workers(Way::Down, &rows(0, 100)), workers(Way::Disk, &rows(0, 100))), (5, 3, 4));
    assert_eq!(workers(Way::Up, &rows(0, 2)), 2, "no more than there are files");
    assert_eq!((workers(Way::Up, &rows(1, 100)), workers(Way::Up, &rows(2, 100)), workers(Way::Up, &rows(3, 100))), (5, 1, 1));
    // Rows of several servers together keep to the narrowest.
    let mixed: Vec<CompareRow> = rows(1, 50).into_iter().chain(rows(2, 50)).collect();
    assert_eq!(workers(Way::Up, &mixed), 1);
}

/// A tree is read whole whatever the number of readers, and the first error is the answer.
#[test]
fn a_tree_is_read_by_several_readers() {
    // Folder n holds a file and, while n < 400, folders 2n+1 and 2n+2.
    let read = |fail: Option<usize>| {
        move |folder: &Folder<usize>, items: &mut Vec<(String, ScannedItem)>, inside: &mut Vec<Folder<usize>>| {
            if fail == Some(folder.at) {
                return Err(format!("folder {}", folder.at));
            }
            let meta = || SideMeta { id: String::new(), size: Some(folder.at as u64), modified: None, md5: None, drive_file: None };
            items.push((join_rel(&folder.rel, "file"), ScannedItem { is_dir: false, link: false, meta: meta() }));
            for n in [2 * folder.at + 1, 2 * folder.at + 2].into_iter().filter(|_| folder.at < 400) {
                let rel = join_rel(&folder.rel, &n.to_string());
                items.push((rel.clone(), ScannedItem { is_dir: true, link: false, meta: meta() }));
                inside.push(Folder { at: n, rel, depth: folder.depth + 1 });
            }
            Ok(())
        }
    };
    let cancel = AtomicBool::new(false);
    let one = walk(0usize, 1, &cancel, read(None)).unwrap();
    // The 400 folders with folders inside make 800 more; each of the 801 holds a file.
    assert_eq!(one.len(), 800 + 801);
    assert_eq!(one["1/3/7/file"].meta.size, Some(7));
    for readers in [2, 8, 32] {
        let many = walk(0usize, readers, &cancel, read(None)).unwrap();
        assert!(many.keys().eq(one.keys()), "{readers} readers");
        assert_eq!(walk(0usize, readers, &cancel, read(Some(200))).err().as_deref(), Some("folder 200"));
    }
    // Nothing is read once cancelled.
    cancel.store(true, Ordering::Relaxed);
    assert!(walk(0usize, 4, &cancel, read(None)).unwrap().is_empty());
}

/// Two sides merge by path, whichever has each: only the left, only the right, or both. The
/// rows list the left side's first (what a mirror copies), then what only the right has
/// (what it deletes), as Air Explorer lists them; each part in path order.
#[test]
fn sides_merge_in_path_order() {
    let now = SystemTime::now();
    let file = || ScannedItem { is_dir: false, link: false, meta: SideMeta { id: String::new(), size: Some(1), modified: Some(now), md5: None, drive_file: None } };
    let side = |names: &[&str]| names.iter().map(|n| (n.to_string(), file())).collect::<BTreeMap<_, _>>();
    let (loc, cancel) = (SyncLocation::Local(PathBuf::from("x")), AtomicBool::new(false));
    let (rows, _) = compare_maps(3, &loc, &loc, side(&["a", "b/1", "d"]), side(&["b/1", "c", "e"]), (false, false), &SyncOptions::default(), now, &cancel, &|_, _| {});
    let got: Vec<_> = rows.iter().map(|r| (r.rel_path.as_str(), r.left.is_some(), r.right.is_some(), r.action)).collect();
    assert_eq!(
        got,
        [
            ("a", true, false, SyncAction::CopyRight),
            ("b/1", true, true, SyncAction::None),
            ("d", true, false, SyncAction::CopyRight),
            ("c", false, true, SyncAction::DeleteRight),
            ("e", false, true, SyncAction::DeleteRight),
        ]
    );
    assert!(rows.iter().all(|r| r.pair_index == 3));
}

/// What [`compare_maps`] is told of case for two sides compared with `opts`, as
/// [`start_compare`] works it out.
fn folds(left: &SyncLocation, right: &SyncLocation, opts: &SyncOptions) -> (bool, bool) {
    case_folds((ignores_case(left, &[]), ignores_case(right, &[])), &opts.effective_rules())
}

/// What a comparison by the rules of `mode` makes of two sides, each a list of paths with
/// how many days ago each was changed: a path ending in `/` is a folder, in `@` a link to a
/// folder. `ignores` says whether the left and the right side ignore case.
fn by_case(mode: SyncMode, ignores: (bool, bool), left: &[(&str, u64)], right: &[(&str, u64)]) -> Vec<(String, SyncAction, RowStatus)> {
    let now = UNIX_EPOCH + Duration::from_secs(1_800_000_000);
    let side = |items: &[(&str, u64)]| -> Scanned {
        items
            .iter()
            .map(|&(path, days)| {
                let (path, is_dir, link) = match (path.strip_suffix('/'), path.strip_suffix('@')) {
                    (Some(dir), _) => (dir, true, false),
                    (_, Some(link)) => (link, true, true),
                    _ => (path, false, false),
                };
                let meta = SideMeta { id: path.into(), size: (!is_dir).then_some(1), modified: Some(now - Duration::from_secs(days * 86_400)), md5: None, drive_file: None };
                (path.to_string(), ScannedItem { is_dir, link, meta })
            })
            .collect()
    };
    let loc = SyncLocation::Local(PathBuf::from("nowhere"));
    let opts = SyncOptions { mode, ..SyncOptions::default() };
    let folds = case_folds(ignores, &opts.effective_rules());
    let (rows, _) = compare_maps(0, &loc, &loc, side(left), side(right), folds, &opts, now, &AtomicBool::new(false), &|_, _| {});
    rows.into_iter().map(|r| (r.rel_path, r.action, r.status)).collect()
}

fn rows_of(expected: &[(&str, SyncAction, RowStatus)]) -> Vec<(String, SyncAction, RowStatus)> {
    expected.iter().map(|(path, action, status)| (path.to_string(), *action, status.clone())).collect()
}

/// Where a side ignores case, `Docs/a.txt` on one side and `docs/a.txt` on the other (or
/// `Case.txt` and `case.txt`) are one file: one row, never a copy and a deletion of the same
/// file, which lost it. The row is spelled as the side that tells case apart spells it, or
/// as the right side when both ignore case. (A mirror onto a side that tells case apart
/// pairs names as written: see the test after this one.)
#[test]
fn names_that_differ_only_in_case_are_one_item_where_a_side_ignores_case() {
    let left = [("Docs/", 1), ("Docs/a.txt", 1), ("Case.txt", 1)];
    let right = [("docs/", 1), ("docs/a.txt", 1), ("case.txt", 1)];
    let (none, idle) = (SyncAction::None, RowStatus::Idle);
    let as_left = rows_of(&[("Case.txt", none, idle.clone()), ("Docs", none, idle.clone()), ("Docs/a.txt", none, idle.clone())]);
    let as_right = rows_of(&[("case.txt", none, idle.clone()), ("docs", none, idle.clone()), ("docs/a.txt", none, idle.clone())]);
    assert_eq!(by_case(SyncMode::Mirror, (false, true), &left, &right), as_left);
    assert_eq!(by_case(SyncMode::Bidirectional, (true, false), &left, &right), as_right);
    assert_eq!(by_case(SyncMode::Mirror, (true, true), &left, &right), as_right);
}

/// A NAS or a Windows computer takes `Nota.txt` for `nota.txt`: a mirror onto its shared folder
/// told otherwise would copy the one and then delete it as the other.
#[test]
fn a_shared_folder_ignores_case() {
    let ignores = |protocol| {
        let sv = Server { id: "nas".into(), protocol, ..Server::mega("ana") };
        ignores_case(&SyncLocation::Server { server_id: "nas".into(), server_name: "NAS".into(), path: Vec::new() }, &[sv])
    };
    assert!(ignores(openexplorer_remote::Protocol::Smb));
    assert!(!ignores(openexplorer_remote::Protocol::Sftp));
}

/// Names pair by case only where the rules can write to or delete from a side that ignores
/// it. A mirror from a side that ignores case onto one that doesn't is exact, as before: a
/// name changed only in case on the left (`docs` to `Docs`) reaches the right.
#[test]
fn a_name_changed_only_in_case_reaches_a_side_that_tells_case_apart() {
    let left = [("Docs/", 1), ("Docs/a.txt", 1), ("Case.txt", 1)];
    let right = [("docs/", 1), ("docs/a.txt", 1), ("case.txt", 1)];
    let pending = RowStatus::Pending;
    let (copy, delete) = (SyncAction::CopyRight, SyncAction::DeleteRight);
    assert_eq!(
        by_case(SyncMode::Mirror, (true, false), &left, &right),
        rows_of(&[
            ("Case.txt", copy, pending.clone()),
            ("Docs", copy, pending.clone()),
            ("Docs/a.txt", copy, pending.clone()),
            ("case.txt", delete, pending.clone()),
            ("docs", delete, pending.clone()),
            ("docs/a.txt", delete, pending.clone()),
        ])
    );
    // Which rules write to which side.
    let rules = |mode: SyncMode| mode.preset_rules().unwrap();
    for mode in [SyncMode::Mirror, SyncMode::MirrorUpdate, SyncMode::Update] {
        assert_eq!(case_folds((true, false), &rules(mode)), (false, false), "{mode:?}");
        assert_eq!(case_folds((false, true), &rules(mode)), (false, true), "{mode:?}");
    }
    assert_eq!(case_folds((true, false), &rules(SyncMode::Bidirectional)), (true, false));
    let only = |left_only, right_only, left_newer, right_newer| SyncRules { left_only, right_only, left_newer, right_newer };
    let (none_l, none_r, none_n) = (LeftOnlyAction::DoNothing, RightOnlyAction::DoNothing, NewerAction::DoNothing);
    for (rules, left_written) in [
        (only(LeftOnlyAction::DeleteLeft, none_r, none_n, none_n), true),
        (only(none_l, RightOnlyAction::CopyToLeft, none_n, none_n), true),
        (only(none_l, none_r, NewerAction::CopyToLeft, none_n), true),
        (only(none_l, none_r, none_n, NewerAction::CopyToLeft), true),
        (only(none_l, RightOnlyAction::DeleteRight, NewerAction::CopyToRight, NewerAction::CopyToRight), false),
    ] {
        assert_eq!(case_folds((true, false), &rules), (left_written, false), "{rules:?}");
        assert_eq!(case_folds((false, true), &rules), (false, !left_written), "{rules:?}");
    }
}

/// A newer file on the right spelled otherwise is not replaced by an older one from the left
/// where newer files on the right are kept (Espelhar e atualizar, Atualizar).
#[test]
fn a_newer_file_spelled_otherwise_is_kept() {
    let left = [("Docs/", 5), ("Docs/a.txt", 5), ("Case.txt", 5)];
    let right = [("docs/", 1), ("docs/a.txt", 1), ("case.txt", 1)];
    let (none, idle) = (SyncAction::None, RowStatus::Idle);
    let kept = rows_of(&[("Case.txt", none, idle.clone()), ("Docs", none, idle.clone()), ("Docs/a.txt", none, idle.clone())]);
    for mode in [SyncMode::MirrorUpdate, SyncMode::Update] {
        assert_eq!(by_case(mode, (false, true), &left, &right), kept, "{mode:?}");
    }
}

/// A link to a folder spelled otherwise than a folder on the other side covers that folder
/// and all under it, whichever side the link is on: nothing is copied through it, and what
/// is under the real folder is not deleted for missing from the link's side.
#[test]
fn a_link_spelled_otherwise_covers_its_twin() {
    let (none, filtered) = (SyncAction::None, RowStatus::Filtered);
    // On the right, where a copy into it would land in the folder it points to.
    let left = [("Docs/", 1), ("Docs/a.txt", 1)];
    let right = [("docs@", 1)];
    assert_eq!(by_case(SyncMode::Mirror, (true, true), &left, &right), rows_of(&[("docs", none, filtered.clone()), ("docs/a.txt", none, filtered.clone())]));
    assert_eq!(by_case(SyncMode::Mirror, (false, true), &left, &right), rows_of(&[("Docs", none, filtered.clone()), ("Docs/a.txt", none, filtered.clone())]));
    // On the left, where the right's real folder would be emptied.
    let left = [("Docs@", 1)];
    let right = [("docs/", 1), ("docs/real.txt", 1), ("docs/Sub/", 1), ("docs/Sub/too.txt", 1)];
    let all_left_alone = rows_of(&[("docs", none, filtered.clone()), ("docs/real.txt", none, filtered.clone()), ("docs/Sub", none, filtered.clone()), ("docs/Sub/too.txt", none, filtered.clone())]);
    assert_eq!(by_case(SyncMode::Mirror, (true, true), &left, &right), all_left_alone);
    assert_eq!(by_case(SyncMode::Bidirectional, (true, false), &left, &right), all_left_alone);
}

/// Both ways: each file of one name goes the way its dates say, once, and what one side has
/// alone goes to the other into the folder of the same name, as that side spells it.
#[test]
fn both_ways_pair_names_that_differ_only_in_case() {
    let (none, idle, pending) = (SyncAction::None, RowStatus::Idle, RowStatus::Pending);
    let left = [("Docs/", 1), ("Docs/a.txt", 5), ("Docs/new.txt", 1), ("Case.txt", 1)];
    let right = [("docs/", 1), ("docs/a.txt", 1), ("docs/other.txt", 1), ("case.txt", 5)];
    assert_eq!(
        by_case(SyncMode::Bidirectional, (true, false), &left, &right),
        rows_of(&[
            ("case.txt", SyncAction::CopyRight, pending.clone()),
            ("docs", none, idle),
            ("docs/a.txt", SyncAction::CopyLeft, pending.clone()),
            ("docs/new.txt", SyncAction::CopyRight, pending.clone()),
            ("docs/other.txt", SyncAction::CopyLeft, pending.clone()),
        ])
    );
}

/// Two items of one name but for case on a side that tells case apart (`a.txt` and `A.txt`)
/// are one on a side that ignores it, where either would take the other's place. A file
/// spelled exactly as the other side's pairs with it and goes the way its dates say; the
/// others are left alone. Folders are all left alone, with all under them.
#[test]
fn two_names_that_differ_only_in_case_on_one_side_are_left_alone() {
    let (none, idle, pending, filtered) = (SyncAction::None, RowStatus::Idle, RowStatus::Pending, RowStatus::Filtered);
    // From the side that tells case apart onto one that doesn't.
    let left = [("a.txt", 1), ("A.txt", 1), ("Dir/", 1), ("Dir/x.txt", 1), ("Dir/f.txt", 1), ("dir/", 1), ("dir/y.txt", 1), ("dir/f.txt", 1), ("b.txt", 1)];
    let right = [("a.txt", 5), ("b.txt", 1), ("dir/", 1), ("dir/f.txt", 5)];
    assert_eq!(
        by_case(SyncMode::Mirror, (false, true), &left, &right),
        rows_of(&[
            ("A.txt", none, filtered.clone()),
            ("a.txt", SyncAction::CopyRight, pending.clone()),
            ("b.txt", none, idle),
            ("Dir", none, filtered.clone()),
            ("dir", none, filtered.clone()),
            ("Dir/f.txt", none, filtered.clone()),
            ("dir/f.txt", none, filtered.clone()),
            ("Dir/x.txt", none, filtered.clone()),
            ("dir/y.txt", none, filtered.clone()),
            ("dir", none, filtered.clone()),
            ("dir/f.txt", none, filtered.clone()),
        ])
    );
    // No twin spelled as the other side's file, or no file there: all are left alone.
    let left = [("a.txt", 1), ("A.txt", 1)];
    let all_alone = rows_of(&[("A.txt", none, filtered.clone()), ("a.txt", none, filtered.clone()), ("A.TXT", none, filtered.clone())]);
    assert_eq!(by_case(SyncMode::Mirror, (false, true), &left, &[("A.TXT", 5)]), all_alone);
    assert_eq!(by_case(SyncMode::Mirror, (false, true), &left, &[]), rows_of(&[("A.txt", none, filtered.clone()), ("a.txt", none, filtered.clone())]));
    // Both ways with the twins on the right: the twin spelled as the left's file pairs.
    let right = [("a.txt", 1), ("A.txt", 1)];
    assert_eq!(
        by_case(SyncMode::Bidirectional, (true, false), &[("a.txt", 5)], &right),
        rows_of(&[("a.txt", SyncAction::CopyLeft, pending.clone()), ("A.txt", none, filtered.clone())])
    );
    // A mirror onto the side with the twins pairs names as written: the extra one goes.
    assert_eq!(
        by_case(SyncMode::Mirror, (true, false), &[("a.txt", 1)], &[("a.txt", 5), ("A.txt", 5)]),
        rows_of(&[("a.txt", SyncAction::CopyRight, pending.clone()), ("A.txt", SyncAction::DeleteRight, pending)])
    );
}

/// What only the side that ignores case has goes to the other side into its folders as that
/// side spells them, down to what is in a folder made there: `Docs/Sub/new.txt` against
/// `docs/sub` is `docs/sub/new.txt`, never a second `Docs` next to `docs`.
#[test]
fn what_one_side_alone_has_goes_into_the_folder_as_the_other_spells_it() {
    let (none, idle, pending) = (SyncAction::None, RowStatus::Idle, RowStatus::Pending);
    let left = [("Docs/", 1), ("Docs/Sub/", 1), ("Docs/Sub/new.txt", 1), ("Docs/New/", 1), ("Docs/New/deep.txt", 1)];
    let right = [("docs/", 1), ("docs/sub/", 1)];
    assert_eq!(
        by_case(SyncMode::Bidirectional, (true, false), &left, &right),
        rows_of(&[
            ("docs", none, idle.clone()),
            ("docs/New", SyncAction::CopyRight, pending.clone()),
            ("docs/New/deep.txt", SyncAction::CopyRight, pending.clone()),
            ("docs/sub", none, idle),
            ("docs/sub/new.txt", SyncAction::CopyRight, pending),
        ])
    );
}

/// Where both sides tell case apart (Linux and an SFTP server, Drive and Drive), names that
/// differ in case are other items, as they always were.
#[test]
fn where_both_sides_tell_case_apart_names_pair_as_written() {
    let pending = RowStatus::Pending;
    let left = [("A.txt", 1), ("a.txt", 1), ("Docs/a.txt", 1), ("Case.txt", 1)];
    let right = [("docs/a.txt", 1), ("case.txt", 1)];
    assert_eq!(
        by_case(SyncMode::Mirror, (false, false), &left, &right),
        rows_of(&[
            ("A.txt", SyncAction::CopyRight, pending.clone()),
            ("Case.txt", SyncAction::CopyRight, pending.clone()),
            ("Docs/a.txt", SyncAction::CopyRight, pending.clone()),
            ("a.txt", SyncAction::CopyRight, pending.clone()),
            ("case.txt", SyncAction::DeleteRight, pending.clone()),
            ("docs/a.txt", SyncAction::DeleteRight, pending),
        ])
    );
}

/// On the disk of Windows, through the engine: a mirror from `Docs/a.txt` and `Case.txt`
/// onto `docs/a.txt` and `case.txt` leaves the files there with the left's content, and one
/// that keeps newer files on the right leaves the right's newer ones as they are.
#[cfg(windows)]
#[test]
fn a_mirror_onto_names_spelled_otherwise_keeps_the_files() {
    /// Removes the folder when the test ends, failed or not.
    struct Removed(PathBuf);
    impl Drop for Removed {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }
    let root = std::env::temp_dir().join(format!("oe-sync-case-{}", std::process::id()));
    let _removed = Removed(root.clone());
    let (left, right) = (root.join("left"), root.join("right"));
    let hour = Duration::from_secs(3600);
    for (mode, right_newer) in [(SyncMode::Mirror, false), (SyncMode::MirrorUpdate, true)] {
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(left.join("Docs")).unwrap();
        std::fs::create_dir_all(right.join("docs")).unwrap();
        let now = SystemTime::now();
        let (left_at, right_at) = if right_newer { (now - hour, now) } else { (now, now - hour) };
        for (path, body, at) in [("left/Docs/a.txt", "left", left_at), ("left/Case.txt", "left", left_at), ("right/docs/a.txt", "right", right_at), ("right/case.txt", "right", right_at)] {
            let path = local_join_rel(&root, path);
            std::fs::write(&path, body).unwrap();
            crate::ops::keep_date(&path, Some(at));
        }

        let (left_loc, right_loc) = (SyncLocation::Local(left.clone()), SyncLocation::Local(right.clone()));
        let (pool, drives, cancel) = (Pool::default(), HashMap::new(), AtomicBool::new(false));
        let opts = SyncOptions { mode, ..SyncOptions::default() };
        let (l, r) = scan_both(&left_loc, &right_loc, &opts.filter, true, &pool, &[], &drives, &cancel, &|_| {}).unwrap();
        let (mut rows, _) = compare_maps(0, &left_loc, &right_loc, l, r, folds(&left_loc, &right_loc, &opts), &opts, SystemTime::now(), &cancel, &|_, _| {});
        rows.iter_mut().enumerate().for_each(|(i, r)| r.id = i);
        let planned: Vec<CompareRow> = rows.iter().filter(|r| r.enabled && r.action != SyncAction::None).cloned().collect();
        let pairs = [FolderPair { id: 1, left: Some(left_loc.clone()), right: Some(right_loc.clone()) }];
        let known = Known::default();
        let run = Run { pairs: &pairs, skip_recycle_bin: true, segmented: false, pool: &pool, servers: &[], drives: &drives, cancel: &cancel, known: &known, at_once: AtOnce { uploads: 1, downloads: 1, disk: 4, bin: BIN_AT_ONCE } };
        let (_, failed, _) = run_plan(&run, planned, &mut |_, _| {});
        assert_eq!(failed, 0, "{mode:?}");
        let expected = if right_newer { "right" } else { "left" };
        for path in ["docs/a.txt", "case.txt"] {
            let there = std::fs::read_to_string(local_join_rel(&right, path)).unwrap_or_else(|e| panic!("{mode:?}: {path}: {e}"));
            assert_eq!(there, expected, "{mode:?}: {path}");
        }
    }
}

/// What comparing two folders on the computer costs: 100,000 files of 1 KB a side in
/// 1,000 folders, read and compared with no filter, with name filters, and by content.
/// The tree is made once under the temp folder (`oe-sync-bench`) and kept for the next run.
/// Run it with `cargo test --release -p openexplorer -- --ignored --nocapture compare_cost`.
#[test]
#[ignore = "benchmark"]
fn compare_cost() {
    let root = std::env::temp_dir().join("oe-sync-bench");
    let (left, right) = (root.join("left"), root.join("right"));
    if !root.join("ready").exists() {
        let started = std::time::Instant::now();
        let body = [7u8; 1024];
        for side in [&left, &right] {
            for d in 0..1000 {
                let dir = side.join(format!("pasta {:02}", d / 50)).join(format!("sub {d:04}"));
                std::fs::create_dir_all(&dir).unwrap();
                for f in 0..100 {
                    std::fs::write(dir.join(format!("arquivo {f:03}.bin")), body).unwrap();
                }
            }
        }
        std::fs::write(root.join("ready"), b"").unwrap();
        println!("tree made in {:.1} s", started.elapsed().as_secs_f64());
    }
    let cancel = AtomicBool::new(false);
    let pool = Pool::default();
    let drives = HashMap::new();
    let (left_loc, right_loc) = (SyncLocation::Local(left), SyncLocation::Local(right));

    let plain = SyncOptions::default();
    let names = SyncFilter { exclude_patterns: "*.tmp\nthumbs.db\nnode_modules\n/cache/*.log".into(), ..SyncFilter::default() };
    let named = SyncOptions { filter: names, ..SyncOptions::default() };
    let hashed = SyncOptions { compare_hash: true, ..SyncOptions::default() };
    for (label, opts) in [("no filter", &plain), ("4 name filters", &named), ("by content", &hashed)] {
        let mut best = [f64::MAX; 3];
        let mut rows_n = 0;
        for _ in 0..3 {
            let t0 = std::time::Instant::now();
            let (lmap, rmap) = scan_both(&left_loc, &right_loc, &opts.filter, true, &pool, &[], &drives, &cancel, &|_| {}).unwrap();
            let t1 = std::time::Instant::now();
            let (rows, _) = compare_maps(0, &left_loc, &right_loc, lmap, rmap, folds(&left_loc, &right_loc, opts), opts, SystemTime::now(), &cancel, &|_, _| {});
            let t2 = std::time::Instant::now();
            rows_n = rows.len();
            let (read, compared) = ((t1 - t0).as_secs_f64(), (t2 - t1).as_secs_f64());
            if read + compared < best[2] {
                best = [read, compared, read + compared];
            }
        }
        println!("{label}: {rows_n} rows, read {:.2} s, compare {:.2} s, total {:.2} s (best of 3)", best[0], best[1], best[2]);
    }
    // Reading one side after the other, as before the two were read at once.
    let mut best = f64::MAX;
    for _ in 0..3 {
        let (started, seen) = (std::time::Instant::now(), AtomicUsize::new(0));
        for loc in [&left_loc, &right_loc] {
            scan_location(loc, &plain.filter, true, &pool, &[], &drives, &cancel, &seen).unwrap();
        }
        best = best.min(started.elapsed().as_secs_f64());
    }
    println!("read, one side after the other: {best:.2} s (best of 3)");
    println!("a row takes {} bytes before its strings", std::mem::size_of::<CompareRow>());
}

#[test]
fn custom_and_bidirectional_rules() {
    let mut opts = SyncOptions { mode: SyncMode::Bidirectional, ..Default::default() };
    let rules = opts.effective_rules();
    assert_eq!(rules.left_only, LeftOnlyAction::CopyToRight);
    assert_eq!(rules.right_only, RightOnlyAction::CopyToLeft);
    assert_eq!(rules.left_newer, NewerAction::CopyToRight);
    assert_eq!(rules.right_newer, NewerAction::CopyToLeft);

    opts.mode = SyncMode::Custom;
    opts.rules = SyncRules {
        left_only: LeftOnlyAction::DeleteLeft,
        right_only: RightOnlyAction::DoNothing,
        left_newer: NewerAction::DoNothing,
        right_newer: NewerAction::CopyToLeft,
    };
    assert_eq!(opts.effective_rules(), opts.rules);
}
/// A path typed or pasted in a pair's folder field becomes that side once taken (Enter, or
/// leaving the field): quotes from Explorer's Copiar como caminho and all. One that isn't a
/// folder stays in the field, marked, says why, and keeps Comparar from running; an
/// emptied field empties the side, and one left as it was changes nothing.
#[test]
fn a_path_typed_in_a_folder_field_becomes_the_side() {
    let root = std::env::temp_dir().join("openexplorer-sync-typed");
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(root.join("Fotos")).unwrap();
    let mut s = crate::init();
    let pair = s.sync.pairs[0].id;
    let typed = |s: &mut State, side: Side, text: &str| {
        *side_edit(s, pair, side) = TextEdit::new(text);
        side_focus(s, pair, side, false);
    };
    typed(&mut s, Side::Left, &format!("\"{}\"", root.join("Fotos").display()));
    assert_eq!(s.sync.pairs[0].left, Some(SyncLocation::Local(root.join("Fotos"))));
    assert!(s.sync.side_edits.is_empty() && !side_invalid(&s, pair, Side::Left));
    // Not a folder: kept, marked, said; Comparar waits for it.
    let missing = root.join("Não existe");
    typed(&mut s, Side::Right, &missing.display().to_string());
    assert_eq!(s.sync.pairs[0].right, None);
    assert!(side_invalid(&s, pair, Side::Right));
    assert!(s.status.contains("Não existe"), "{}", s.status);
    s.sync.pairs[0].right = Some(SyncLocation::Local(root.clone()));
    start_compare(&mut s);
    assert_eq!(s.sync.phase, SyncPhase::Idle, "a typed path that isn't a folder is fixed first");
    assert!(side_invalid(&s, pair, Side::Right));
    // Left as it was: nothing changes; emptied: the side goes.
    typed(&mut s, Side::Right, &root.display().to_string());
    assert_eq!((s.sync.pairs[0].right.clone(), s.sync.side_edits.len()), (Some(SyncLocation::Local(root.clone())), 0));
    typed(&mut s, Side::Left, "  ");
    assert_eq!(s.sync.pairs[0].left, None);
    // A cloud's place is chosen with Procurar.
    typed(&mut s, Side::Left, "https://example.com/pasta");
    assert!(side_invalid(&s, pair, Side::Left) && s.status.contains("Procurar"), "{}", s.status);
    let _ = std::fs::remove_dir_all(&root);
}

/// The foot's figures: the items and the bytes to copy, and how much of each a run did.
#[test]
fn the_foot_counts_items_and_bytes_to_copy() {
    let now = SystemTime::now();
    let meta = |size| SideMeta { id: String::new(), size: Some(size), modified: Some(now), md5: None, drive_file: None };
    let row = |id, path: &str, action, left: Option<u64>, right: Option<u64>| CompareRow {
        id,
        pair_index: 0,
        rel_path: path.into(),
        is_dir: false,
        left: left.map(meta),
        right: right.map(meta),
        action,
        enabled: true,
        status: RowStatus::of(action),
    };
    let mut sync = SyncState::load();
    sync.set_rows(vec![
        row(0, "a", SyncAction::CopyRight, Some(100), None),
        row(1, "b", SyncAction::CopyLeft, None, Some(30)),
        row(2, "c", SyncAction::DeleteRight, None, Some(5000)),
        row(3, "d", SyncAction::None, Some(7), Some(7)),
    ]);
    let counts = sync.counts();
    assert_eq!((counts.planned(), counts.copy_bytes), (3, 130), "a deletion carries no bytes");
    sync.toggle(0);
    assert_eq!((sync.counts().planned(), sync.counts().copy_bytes), (2, 30));
    sync.toggle(0);
    sync.set_status(0, RowStatus::Running);
    sync.set_status(0, RowStatus::Done);
    sync.set_status(0, RowStatus::Done);
    sync.set_status(2, RowStatus::Done);
    assert_eq!(sync.bytes_done, 100, "each copy counts once, when it's done");
    // A row done switched off (or on again) is work left: the progress leaves it.
    sync.done_count = 2;
    sync.toggle(0);
    assert_eq!((sync.done_count, sync.bytes_done), (1, 0));
    sync.toggle(0);
    assert_eq!((sync.done_count, sync.bytes_done, sync.rows[0].status.clone()), (1, 0, RowStatus::Pending));
    sync.clear_rows();
    assert_eq!((sync.bytes_done, sync.counts().copy_bytes), (0, 0));
}

/// A tree of files on the left of a fresh pair, nothing on the right, compared with the rules
/// a scheduled move uses (what only the left has goes right; nothing else), and run.
fn moved_tree(name: &str, files: &[&str], moving: bool, before_run: impl FnOnce(&Path) -> Option<std::fs::File>) -> (PathBuf, RunEnd, Vec<CompareRow>) {
    let stamp = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos();
    let root = std::env::temp_dir().join(format!("oe-sync-{name}-{stamp}"));
    let (left, right) = (root.join("left"), root.join("right"));
    std::fs::create_dir_all(&right).unwrap();
    for rel in files {
        let path = local_join_rel(&left, rel);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, rel.as_bytes()).unwrap();
    }
    let pairs = [FolderPair { id: 1, left: Some(SyncLocation::Local(left.clone())), right: Some(SyncLocation::Local(right)) }];
    let rules = SyncRules { left_only: LeftOnlyAction::CopyToRight, right_only: RightOnlyAction::DoNothing, left_newer: NewerAction::DoNothing, right_newer: NewerAction::DoNothing };
    let options = SyncOptions { mode: SyncMode::Custom, rules, ..SyncOptions::default() };
    let (setup, cancel) = (local_setup(), AtomicBool::new(false));
    let rows = compare(&setup, &pairs, &options, &cancel, &|_| {}).unwrap().0;
    let held = before_run(&left);
    let end = run(&setup, &pairs, &rows, moving, &cancel, &mut |_, _| {});
    drop(held);
    (root, end, rows)
}

/// Every file and folder under `dir`, by path from it.
fn tree_of(dir: &Path) -> Vec<String> {
    let mut out = Vec::new();
    let mut todo = vec![dir.to_path_buf()];
    while let Some(at) = todo.pop() {
        for e in std::fs::read_dir(&at).unwrap() {
            let path = e.unwrap().path();
            out.push(path.strip_prefix(dir).unwrap().to_string_lossy().replace('\\', "/"));
            if path.is_dir() {
                todo.push(path);
            }
        }
    }
    out.sort();
    out
}

const MOVED_TREE: [&str; 4] = ["a.txt", "sub/b.txt", "sub/deep/c.txt", "other/d.txt"];

/// A move takes every file to the right and then the folders they were in from the left,
/// which is left there, empty.
#[test]
fn a_move_leaves_the_left_empty_and_the_right_full() {
    let (root, end, _) = moved_tree("move", &MOVED_TREE, true, |_| None);
    assert_eq!((end.ok, end.failed, end.move_failed, end.cancelled), (7, 0, 0, false), "4 files and 3 folders");
    assert_eq!(tree_of(&root.join("right")), ["a.txt", "other", "other/d.txt", "sub", "sub/b.txt", "sub/deep", "sub/deep/c.txt"]);
    assert_eq!(std::fs::read(root.join("right/sub/deep/c.txt")).unwrap(), b"sub/deep/c.txt");
    assert!(root.join("left").is_dir(), "the left side's own folder stays");
    assert_eq!(tree_of(&root.join("left")), Vec::<String>::new());
    let _ = std::fs::remove_dir_all(&root);
}

/// Without `moving`, the same run copies and deletes nothing.
#[test]
fn a_run_that_is_no_move_deletes_nothing() {
    let (root, end, _) = moved_tree("copy", &MOVED_TREE, false, |_| None);
    assert_eq!((end.ok, end.failed, end.move_failed), (7, 0, 0));
    assert_eq!(tree_of(&root.join("left")), tree_of(&root.join("right")));
    assert_eq!(tree_of(&root.join("left")).len(), 7);
    let _ = std::fs::remove_dir_all(&root);
}

/// A file a move fails to copy (locked by another program, so it can't be read) stays on the
/// left, and so does its folder; the rest moves, and an emptied folder above it goes.
#[cfg(windows)]
#[test]
fn a_move_keeps_the_file_it_failed_to_copy() {
    let files = ["sub/deep/locked.txt", "sub/deep/c.txt", "sub/b.txt", "other/d.txt"];
    let (root, end, rows) = moved_tree("move-locked", &files, true, |left| {
        let held = std::fs::File::options().read(true).write(true).open(left.join("sub/deep/locked.txt")).unwrap();
        held.lock().unwrap();
        Some(held)
    });
    assert_eq!((end.ok, end.failed, end.move_failed), (6, 1, 0), "3 files and 3 folders moved, 1 file not");
    let locked = rows.iter().find(|r| r.rel_path == "sub/deep/locked.txt").unwrap().id;
    assert!(end.rows.iter().any(|(id, status)| *id == locked && matches!(status, RowStatus::Failed(_))));
    assert_eq!(tree_of(&root.join("left")), ["sub", "sub/deep", "sub/deep/locked.txt"]);
    assert_eq!(std::fs::read(root.join("left/sub/deep/locked.txt")).unwrap(), b"sub/deep/locked.txt");
    assert_eq!(tree_of(&root.join("right")), ["other", "other/d.txt", "sub", "sub/b.txt", "sub/deep", "sub/deep/c.txt"]);
    let _ = std::fs::remove_dir_all(&root);
}

/// A [`Setup`] for folders of the computer alone, as a scheduled task would take it.
fn local_setup() -> Setup {
    Setup {
        show_hidden: true,
        skip_recycle_bin: true,
        segmented: false,
        at_once: AtOnce { uploads: 1, downloads: 1, disk: DISK_AT_ONCE, bin: BIN_AT_ONCE },
        pool: Arc::default(),
        servers: Vec::new(),
        accounts: HashMap::new(),
        drives: HashMap::new(),
    }
}

/// A comparison and a run go on the thread that calls them, with what a [`Setup`] holds and
/// no window: what a scheduled task does.
#[test]
fn a_comparison_and_a_run_go_on_the_calling_thread() {
    let stamp = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos();
    let root = std::env::temp_dir().join(format!("oe-sync-headless-{stamp}"));
    let (left, right) = (root.join("left"), root.join("right"));
    std::fs::create_dir_all(left.join("sub")).unwrap();
    std::fs::create_dir_all(&right).unwrap();
    std::fs::write(left.join("a.txt"), b"a").unwrap();
    std::fs::write(left.join("sub/b.txt"), b"b").unwrap();
    std::fs::write(left.join("skip.ini"), b"x").unwrap();
    std::fs::write(right.join("extra.txt"), b"x").unwrap();
    // A pair with a side not set is passed over.
    let pairs = [
        FolderPair { id: 1, left: Some(SyncLocation::Local(left.clone())), right: None },
        FolderPair { id: 2, left: Some(SyncLocation::Local(left.clone())), right: Some(SyncLocation::Local(right.clone())) },
    ];
    let mut options = SyncOptions { mode: SyncMode::Update, ..SyncOptions::default() };
    options.filter.exclude_patterns = "*.ini".into();
    let (setup, cancel) = (local_setup(), AtomicBool::new(false));
    let said = RefCell::new(Vec::new());
    let rows = compare(&setup, &pairs, &options, &cancel, &|text| said.borrow_mut().push(text)).unwrap().0;
    assert!(!said.borrow().is_empty());
    let actions: Vec<(&str, SyncAction, usize, usize)> = rows.iter().map(|r| (r.rel_path.as_str(), r.action, r.pair_index, r.id)).collect();
    assert_eq!(
        actions,
        [("a.txt", SyncAction::CopyRight, 1, 0), ("skip.ini", SyncAction::None, 1, 1), ("sub", SyncAction::CopyRight, 1, 2), ("sub/b.txt", SyncAction::CopyRight, 1, 3), ("extra.txt", SyncAction::None, 1, 4)]
    );

    let mut told = 0;
    let end = run(&setup, &pairs, &rows, false, &cancel, &mut |changes, _| told += changes.len());
    assert_eq!((end.ok, end.failed, end.cancelled, end.undated, end.kept), (3, 0, false, 0, 0));
    let mut ended = end.rows.clone();
    ended.sort_by_key(|(id, _)| *id);
    assert_eq!(ended, [(0, RowStatus::Done), (2, RowStatus::Done), (3, RowStatus::Done)]);
    assert_eq!(told, 6, "each row started and ended");
    assert_eq!(std::fs::read(right.join("sub/b.txt")).unwrap(), b"b");
    assert!(!right.join("skip.ini").exists() && right.join("extra.txt").exists());
    // Nothing left to do, and nothing to run.
    let again = compare(&setup, &pairs, &options, &cancel, &|_| {}).unwrap().0;
    assert!(again.iter().all(|r| r.action == SyncAction::None));
    assert!(run(&setup, &pairs, &again, false, &cancel, &mut |_, _| {}).rows.is_empty());

    // Cancelled, a comparison is an error, never rows that say less than is there.
    cancel.store(true, Ordering::Relaxed);
    assert!(compare(&setup, &pairs, &options, &cancel, &|_| {}).is_err());
    let _ = std::fs::remove_dir_all(&root);
}

/// A side whose folder isn't there is an error, not a side with nothing in it, which a
/// mirror would then empty the other side to match. A folder there with nothing in it is not.
#[test]
fn a_comparison_with_a_side_that_is_not_there_fails() {
    let stamp = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos();
    let root = std::env::temp_dir().join(format!("oe-sync-missing-{stamp}"));
    let (left, right) = (root.join("left"), root.join("right"));
    std::fs::create_dir_all(&right).unwrap();
    std::fs::write(right.join("keep.txt"), b"x").unwrap();
    let pairs = [FolderPair { id: 1, left: Some(SyncLocation::Local(left.clone())), right: Some(SyncLocation::Local(right.clone())) }];
    let (setup, cancel) = (local_setup(), AtomicBool::new(false));
    let missing = compare(&setup, &pairs, &SyncOptions::default(), &cancel, &|_| {}).unwrap_err();
    assert!(missing.contains(&left.display().to_string()), "{missing}");

    std::fs::create_dir_all(&left).unwrap();
    let rows = compare(&setup, &pairs, &SyncOptions::default(), &cancel, &|_| {}).unwrap().0;
    assert_eq!(rows.iter().map(|r| (r.rel_path.as_str(), r.action)).collect::<Vec<_>>(), [("keep.txt", SyncAction::DeleteRight)]);
    let _ = std::fs::remove_dir_all(&root);
}

/// A copy between folders of the computer that replaces a file and fails half way (the file
/// copied is locked by another program, so reading it fails) leaves the file it was to
/// replace as it was, and no part file. Locks on Windows are kept to; elsewhere no copy
/// minds them.
#[cfg(windows)]
#[test]
fn a_failed_replacement_keeps_the_old_file() {
    let stamp = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos();
    let root = std::env::temp_dir().join(format!("oe-sync-replace-{stamp}"));
    let (left, right) = (root.join("left"), root.join("right"));
    std::fs::create_dir_all(&left).unwrap();
    std::fs::create_dir_all(&right).unwrap();
    std::fs::write(left.join("a.txt"), vec![7u8; 1 << 20]).unwrap();
    std::fs::write(right.join("a.txt"), b"old").unwrap();
    let held = std::fs::File::options().read(true).write(true).open(left.join("a.txt")).unwrap();
    held.lock().unwrap();
    let (pool, drives, cancel, known) = (Pool::default(), HashMap::new(), AtomicBool::new(false), Known::default());
    let (left_loc, right_loc) = (SyncLocation::Local(left.clone()), SyncLocation::Local(right.clone()));
    let meta = SideMeta { id: String::new(), size: Some(3), modified: None, md5: None, drive_file: None };
    let copied = local_run(&pool, &drives, &cancel, &known).copy_item(&left_loc, &right_loc, "a.txt", false, Some(&meta), Some(&meta));
    drop(held);
    assert!(copied.is_err());
    assert_eq!(std::fs::read(right.join("a.txt")).unwrap(), b"old");
    assert_eq!(std::fs::read_dir(&right).unwrap().count(), 1, "a part file is left");
    let _ = std::fs::remove_dir_all(&root);
}

/// A copy between folders of the computer that replaces a file goes through a part file:
/// one that can't then be named as the file (a folder by that name took the file's place
/// since the comparison) fails, and leaves no part file behind.
#[test]
fn a_failed_copy_between_folders_leaves_no_part_file() {
    let stamp = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos();
    let root = std::env::temp_dir().join(format!("oe-sync-blocked-{stamp}"));
    let (left, right) = (root.join("left"), root.join("right"));
    std::fs::create_dir_all(&left).unwrap();
    std::fs::create_dir_all(right.join("a.txt")).unwrap();
    std::fs::write(left.join("a.txt"), b"a").unwrap();
    let (pool, drives, cancel, known) = (Pool::default(), HashMap::new(), AtomicBool::new(false), Known::default());
    let (left_loc, right_loc) = (SyncLocation::Local(left.clone()), SyncLocation::Local(right.clone()));
    let meta = SideMeta { id: String::new(), size: Some(1), modified: None, md5: None, drive_file: None };
    let copied = local_run(&pool, &drives, &cancel, &known).copy_item(&left_loc, &right_loc, "a.txt", false, Some(&meta), Some(&meta));
    assert!(copied.is_err());
    assert!(right.join("a.txt").is_dir());
    let there: Vec<_> = std::fs::read_dir(&right).unwrap().map(|e| e.unwrap().file_name()).collect();
    assert_eq!(there, ["a.txt"]);
    let _ = std::fs::remove_dir_all(&root);
}

/// Sync server downloads (`Server -> Local` via `write_local` and relay `Server -> temp`) pass
/// `self.segmented` through to `Conn::download_file` with a file handle opened read+write so
/// providers can read back written bytes to verify hashes.
#[test]
fn server_downloads_pass_segmented_and_read_write_file() {
    use std::io::{Read, Seek, SeekFrom, Write};

    struct RecordDownload {
        body: &'static [u8],
        seen: Vec<(String, bool, Vec<u8>)>,
    }
    impl openexplorer_remote::Conn for RecordDownload {
        fn list(&mut self, _: &str) -> openexplorer_remote::Result<Vec<openexplorer_remote::Item>> {
            Ok(Vec::new())
        }
        fn stat(&mut self, _: &str) -> openexplorer_remote::Result<Option<openexplorer_remote::Item>> {
            Ok(None)
        }
        fn mkdir(&mut self, _: &str) -> openexplorer_remote::Result<()> {
            Ok(())
        }
        fn rename(&mut self, _: &str, _: &str) -> openexplorer_remote::Result<()> {
            Ok(())
        }
        fn remove_file(&mut self, _: &str) -> openexplorer_remote::Result<()> {
            Ok(())
        }
        fn remove_dir(&mut self, _: &str) -> openexplorer_remote::Result<()> {
            Ok(())
        }
        fn download(&mut self, _: &str, _: &mut dyn std::io::Write, _: openexplorer_remote::Progress) -> openexplorer_remote::Result<()> {
            Err("unexpected fallback to download".into())
        }
        fn download_file(&mut self, path: &str, mut file: &std::fs::File, segmented: bool, progress: openexplorer_remote::Progress) -> openexplorer_remote::Result<()> {
            file.write_all(self.body).map_err(|e| e.to_string())?;
            file.seek(SeekFrom::Start(0)).map_err(|e| e.to_string())?;
            let mut back = Vec::new();
            file.read_to_end(&mut back).map_err(|e| e.to_string())?;
            assert!(progress(self.body.len() as u64));
            self.seen.push((path.into(), segmented, back));
            Ok(())
        }
        fn upload(&mut self, _: &str, _: &mut dyn std::io::Read, _: u64, _: openexplorer_remote::Progress) -> openexplorer_remote::Result<()> {
            Ok(())
        }
        fn home(&mut self) -> openexplorer_remote::Result<String> {
            Ok("/".into())
        }
        fn is_link(&mut self, _: &str) -> openexplorer_remote::Result<bool> {
            Ok(false)
        }
        fn alive(&mut self) -> bool {
            true
        }
    }

    let stamp = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos();
    let root = std::env::temp_dir().join(format!("oe-sync-segmented-{stamp}"));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).unwrap();
    let old = UNIX_EPOCH + Duration::from_secs(1_577_934_245);
    let (pool, drives, cancel, known) = (Pool::default(), HashMap::new(), AtomicBool::new(false), Known::default());
    let mut conn = RecordDownload { body: b"sync-verified", seen: Vec::new() };

    for segmented in [true, false] {
        let mut run = local_run(&pool, &drives, &cancel, &known);
        run.segmented = segmented;
        let tag = if segmented { "on" } else { "off" };
        let dst = root.join(format!("local-{tag}.bin"));
        let tmp = root.join(format!("relay-{tag}.tmp"));
        run.fetch_server_file(&mut conn, &format!("/local-{tag}.bin"), &dst, Some(old)).unwrap();
        run.fetch_server_temp(&mut conn, &format!("/relay-{tag}.bin"), &tmp, Some(old)).unwrap();
        assert_eq!(std::fs::read(&dst).unwrap(), b"sync-verified");
        assert_eq!(std::fs::read(&tmp).unwrap(), b"sync-verified");
        assert_eq!(std::fs::metadata(&dst).unwrap().modified().unwrap(), old);
        assert_eq!(std::fs::metadata(&tmp).unwrap().modified().unwrap(), old);
    }

    assert_eq!(
        conn.seen,
        vec![
            ("/local-on.bin".into(), true, b"sync-verified".to_vec()),
            ("/relay-on.bin".into(), true, b"sync-verified".to_vec()),
            ("/local-off.bin".into(), false, b"sync-verified".to_vec()),
            ("/relay-off.bin".into(), false, b"sync-verified".to_vec()),
        ]
    );
    assert!(std::fs::read_dir(&root).unwrap().all(|e| !e.unwrap().file_name().to_string_lossy().ends_with(".openexplorer-part")));
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn same_bytes_handles_short_exact_chunk_and_tail_differences() {
    let stamp = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos();
    let root = std::env::temp_dir().join(format!("oe-sync-same-bytes-{stamp}"));
    let _ = std::fs::remove_dir_all(&root);
    let (left, right) = (root.join("left"), root.join("right"));
    std::fs::create_dir_all(&left).unwrap();
    std::fs::create_dir_all(&right).unwrap();
    let (left_loc, right_loc) = (SyncLocation::Local(left.clone()), SyncLocation::Local(right.clone()));
    let meta = SideMeta { id: String::new(), size: None, modified: None, md5: None, drive_file: None };
    let cancel = AtomicBool::new(false);
    let chunk = 256 << 10;
    let mut bufs = (vec![0u8; chunk], vec![0u8; chunk]);

    let mut check = |name: &str, a: &[u8], b: &[u8], want: bool| {
        std::fs::write(left.join(name), a).unwrap();
        std::fs::write(right.join(name), b).unwrap();
        assert_eq!(same_content(&left_loc, &right_loc, name, &meta, &meta, &mut bufs, &cancel), want, "{name}");
    };

    check("empty.bin", b"", b"", true);
    let one_k: Vec<u8> = (0..1024).map(|i| (i * 13) as u8).collect();
    let mut one_k_diff = one_k.clone();
    *one_k_diff.last_mut().unwrap() ^= 1;
    check("one_k_same.bin", &one_k, &one_k, true);
    check("one_k_diff.bin", &one_k, &one_k_diff, false);

    let exact: Vec<u8> = (0..chunk).map(|i| (i * 7) as u8).collect();
    let mut plus_one_a = exact.clone();
    plus_one_a.push(1);
    let mut plus_one_b = exact.clone();
    plus_one_b.push(2);
    check("exact_same.bin", &exact, &exact, true);
    check("exact_plus_one_diff.bin", &plus_one_a, &plus_one_b, false);
    check("exact_vs_plus_one.bin", &exact, &plus_one_a, false);

    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn local_copy_item_cancels_immediately_without_polling() {
    let stamp = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos();
    let root = std::env::temp_dir().join(format!("oe-sync-cancel-copy-{stamp}"));
    let _ = std::fs::remove_dir_all(&root);
    let (left, right) = (root.join("left"), root.join("right"));
    std::fs::create_dir_all(&left).unwrap();
    std::fs::create_dir_all(&right).unwrap();
    std::fs::write(left.join("f.bin"), b"new-content").unwrap();
    std::fs::write(right.join("f.bin"), b"old-content").unwrap();

    let (pool, drives, cancel, known) = (Pool::default(), HashMap::new(), AtomicBool::new(true), Known::default());
    let run = local_run(&pool, &drives, &cancel, &known);
    let (left_loc, right_loc) = (SyncLocation::Local(left), SyncLocation::Local(right.clone()));
    let existing = SideMeta { id: "f.bin".into(), size: Some(11), modified: None, md5: None, drive_file: None };
    let res = run.copy_item(&left_loc, &right_loc, "f.bin", false, Some(&existing), Some(&existing));
    assert!(res.is_err(), "cancelled overwrite must fail immediately");
    assert_eq!(std::fs::read(right.join("f.bin")).unwrap(), b"old-content", "existing destination must stay intact");
    assert!(std::fs::read_dir(&right).unwrap().all(|e| !e.unwrap().file_name().to_string_lossy().ends_with(".openexplorer-part")));

    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn resolve_local_known_size_handles_regular_none_and_symlink() {
    let stamp = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos();
    let root = std::env::temp_dir().join(format!("oe-sync-symlink-size-{stamp}"));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).unwrap();
    let target = root.join("target.bin");
    std::fs::write(&target, vec![0x42u8; 4096]).unwrap();

    let regular = SideMeta { id: "target.bin".into(), size: Some(4096), modified: None, md5: None, drive_file: None };
    assert_eq!(execute::resolve_local_known_size(&target, None), None);

    #[cfg(windows)]
    {
        assert_eq!(execute::resolve_local_known_size(&target, Some(&regular)), Some(4096));
        let link = root.join("link.bin");
        match std::os::windows::fs::symlink_file(&target, &link) {
            Ok(()) => {
                let link_meta = SideMeta { id: "link.bin".into(), size: Some(0), modified: None, md5: None, drive_file: None };
                assert_eq!(execute::resolve_local_known_size(&link, Some(&link_meta)), Some(4096));
            }
            Err(e) if e.kind() == std::io::ErrorKind::PermissionDenied => {}
            Err(e) => panic!("unexpected symlink_file error: {e}"),
        }
    }

    #[cfg(unix)]
    {
        assert_eq!(execute::resolve_local_known_size(&target, Some(&regular)), None);
        let link = root.join("link.bin");
        std::os::unix::fs::symlink(&target, &link).unwrap();
        let link_meta = SideMeta { id: "link.bin".into(), size: Some(target.to_string_lossy().len() as u64), modified: None, md5: None, drive_file: None };
        assert_eq!(execute::resolve_local_known_size(&link, Some(&link_meta)), None);
    }

    let _ = std::fs::remove_dir_all(&root);
}
