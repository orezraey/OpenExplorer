use std::collections::{HashMap, HashSet};
use std::io::Write;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use openexplorer_i18n::{t, tn, tr};
use serde::Serialize;

use crate::actions;
use crate::model::{Location, format_size_exact};
use crate::sync::{self, FolderPair, RowStatus, SyncAction, SyncFilter, SyncLocation, SyncMode, SyncOptions, SyncPhase};
use crate::{State, servers};

use super::list::{ListingTarget, resolve_listing_target};
use super::resolve::{check_dest_relation, drive_for, ensure_folder, existing_folder_loc, validate_dest};
use super::transfer::{bytes_per_second, format_elapsed, format_speed};
use super::{INTERRUPTED, STOPPABLE};

fn resolve_sync_folder(s: &mut State, raw: &str) -> Result<SyncLocation, String> {
    match resolve_listing_target(s, raw)? {
        ListingTarget::File { .. } => Err(tr!("cli.check_path_is_file", path = raw)),
        ListingTarget::Dir(loc) => SyncLocation::from_location(&loc).ok_or_else(|| tr!("cli.unsupported_location", path = raw)),
    }
}

/// Compares two folder trees through the app's Sync compare engine and classifies rows by
/// existence and file size (not modification time). Returns the number of differences found.
pub(super) fn cmd_check(s: &mut State, source: &str, dest: &str, one_way: bool, err: &mut dyn Write) -> Result<usize, String> {
    let left = resolve_sync_folder(s, source)?;
    let right = resolve_sync_folder(s, dest)?;

    s.status_alert.clear();
    s.status.clear();
    s.sync.side_edits.clear();
    s.sync.pairs = vec![FolderPair { id: 1, left: Some(left), right: Some(right) }];
    s.sync.options = SyncOptions::default();

    sync::start_compare(s);
    let mut tx = rune::Tx::default();
    let started = Instant::now();
    while s.sync.phase != SyncPhase::Idle {
        crate::poll(s, started.elapsed().as_secs_f64(), &mut tx);
        if s.sync.phase != SyncPhase::Idle {
            std::thread::sleep(Duration::from_millis(10));
        }
    }
    if !s.status_alert.is_empty() {
        return Err(s.status_alert.clone());
    }
    if s.sync.hit_max_depth {
        let _ = writeln!(err, "{}", tr!("cli.notice_max_depth", max = sync::MAX_DEPTH));
    }

    let mut diffs = 0usize;
    let mut matched = 0usize;
    for row in &s.sync.rows {
        if row.status == RowStatus::Filtered {
            continue;
        }
        if row.is_dir {
            // Normal folder rows are not compared as files, but a file-vs-folder collision on the
            // same relative path still reports a difference.
            if let (Some(l), Some(r)) = (&row.left, &row.right)
                && l.size != r.size
            {
                let src_sz = l.size.map_or_else(|| "-".to_string(), |v| v.to_string());
                let dst_sz = r.size.map_or_else(|| "-".to_string(), |v| v.to_string());
                let _ = writeln!(err, "{}", tr!("cli.check_size_differs", path = row.rel_path, src = src_sz, dest = dst_sz));
                diffs += 1;
            }
            continue;
        }
        match (&row.left, &row.right) {
            (Some(_), None) => {
                let _ = writeln!(err, "{}", tr!("cli.check_missing_dest", path = row.rel_path));
                diffs += 1;
            }
            (None, Some(_)) => {
                if !one_way {
                    let _ = writeln!(err, "{}", tr!("cli.check_missing_src", path = row.rel_path));
                    diffs += 1;
                }
            }
            (Some(l), Some(r)) => {
                if l.size != r.size {
                    let src_sz = l.size.map_or_else(|| "-".to_string(), |v| v.to_string());
                    let dst_sz = r.size.map_or_else(|| "-".to_string(), |v| v.to_string());
                    let _ = writeln!(err, "{}", tr!("cli.check_size_differs", path = row.rel_path, src = src_sz, dest = dst_sz));
                    diffs += 1;
                } else {
                    matched += 1;
                }
            }
            (None, None) => {}
        }
    }

    let _ = writeln!(
        err,
        "{}",
        tr!(
            "cli.check_summary",
            diffs = tn!("cli.check_differences", diffs),
            matched = tn!("cli.check_matching", matched)
        )
    );
    Ok(diffs)
}

#[derive(Clone, Copy)]
pub(super) struct SyncOpts {
    pub(super) dry_run: bool,
    pub(super) update: bool,
    pub(super) permanent: bool,
    pub(super) json: bool,
}

/// What a `sync` did, for the totals and `--json`. Counts are of files and folders.
#[derive(Default)]
struct SyncTotals {
    bytes: u64,
    elapsed: Duration,
    copied: usize,
    replaced: usize,
    deleted: usize,
    /// Destination files newer than the source, left as they are (`--update`).
    kept: usize,
    /// Destination items whose name differs from the source's only in letter case, not deleted
    /// (see [`case_twins`]).
    case_kept: usize,
    errors: usize,
}

/// `sync --json`: field names, never translated text, so it reads the same in every language.
#[derive(Serialize)]
struct SyncStatsJson {
    bytes: u64,
    seconds: f64,
    bytes_per_second: u64,
    copied: usize,
    replaced: usize,
    deleted: usize,
    kept: usize,
    case_kept: usize,
    errors: usize,
}

fn emit_sync_totals(out: &mut dyn Write, err: &mut dyn Write, json: bool, update: bool, st: &SyncTotals) {
    let secs = st.elapsed.as_secs_f64();
    let bps = bytes_per_second(st.bytes, st.elapsed);
    if json {
        let payload = SyncStatsJson {
            bytes: st.bytes,
            seconds: secs,
            bytes_per_second: bps,
            copied: st.copied,
            replaced: st.replaced,
            deleted: st.deleted,
            kept: st.kept,
            case_kept: st.case_kept,
            errors: st.errors,
        };
        if let Ok(encoded) = serde_json::to_string(&payload) {
            let _ = writeln!(out, "{encoded}");
        }
        return;
    }
    let speed = format_speed(st.bytes, st.elapsed);
    let _ = writeln!(err, "{}", tr!("cli.stats_transferred", size = format_size_exact(st.bytes), speed));
    let line = if update {
        tr!("cli.stats_sync_counts_update", copied = st.copied, replaced = st.replaced, deleted = st.deleted, kept = st.kept, errors = st.errors)
    } else {
        tr!("cli.stats_sync_counts", copied = st.copied, replaced = st.replaced, deleted = st.deleted, errors = st.errors)
    };
    let _ = writeln!(err, "{line}");
    if st.case_kept > 0 {
        let _ = writeln!(err, "{}", tn!("cli.stats_sync_case_kept", st.case_kept));
    }
    let _ = writeln!(err, "{}", tr!("cli.stats_elapsed", elapsed = format_elapsed(st.elapsed)));
}

/// The last line of a `sync --dry-run`: what would be copied, replaced and deleted, and with
/// `--update` what stays for being newer at the destination.
fn sync_dry_run_summary(copied: usize, replaced: usize, deleted: usize, kept: usize, bytes: u64, update: bool) -> String {
    let size = format_size_exact(bytes);
    if update {
        tr!("cli.dry_run_sync_summary_update", copied, replaced, deleted, kept, size)
    } else {
        tr!("cli.dry_run_sync_summary", copied, replaced, deleted, size)
    }
}

/// What `sync` changes in the engine's plan for paths that differ only in letter case. The
/// engine pairs such names where it knows a side ignores case (Windows and macOS disks,
/// OneDrive, Dropbox, Telegram, SMB), and then this finds nothing. It takes every other server for
/// one that tells case apart, but an FTP, SFTP or WebDAV server on Windows doesn't: there
/// `Docs/a.txt` (only the source's) and `docs/a.txt` (only the destination's) would be a copy
/// and a deletion of the same item, and a link spelled otherwise would not be seen as one.
#[derive(Default)]
struct CaseTwins {
    /// The destination's items kept for a source path spelled otherwise (their twin), as
    /// `(destination row, source row)`: each is said, and counted as `case_kept`.
    kept: Vec<(usize, usize)>,
    /// The rows switched off, never run: the kept items' deletions, twin copies with nothing to
    /// do, and whatever is at or under a link on the other side.
    off: Vec<usize>,
    /// The copies that replace their twin: replacements, not copies.
    replaces: HashSet<usize>,
    /// Twin files `--update` keeps for being newer at the destination.
    newer_kept: usize,
}

/// Pairs what the engine took for two items where the destination ignores letter case, as it
/// pairs one name spelled alike on both sides:
/// - a destination item and a source path only the source has: one item. Its deletion is
///   switched off. Two folders have nothing to do; two files are decided by date and size
///   under the run's rules (a replacement, nothing, or kept by `--update`). A file against a
///   folder keeps its copy, which fails onto the other kind, so nothing is deleted after it.
/// - a link on one side: nothing at or under the other side's path is copied or deleted, as
///   under a link spelled alike (said by the link's notice).
///
/// On the computer the disk decides, as `dest_has_name` lets it: the source's spelling finds
/// the destination's item only where case is ignored. On a server names compare as
/// `names_match` does. Google Drive keeps names apart by case, and nothing changes there.
fn case_twins(dest: &Location, rows: &[sync::CompareRow], rules: &sync::SyncRules) -> CaseTwins {
    let mut twins = CaseTwins::default();
    let local_root = match dest {
        Location::Local(root) => Some(root),
        Location::Server { .. } => None,
        _ => return twins,
    };
    let same_item = |src_spelling: &str| local_root.is_none_or(|root| std::fs::symlink_metadata(sync::local_join_rel(root, src_spelling)).is_ok());
    // A link is a filtered row with no filtered row above it (under it is what the other side
    // holds there).
    let filtered: HashSet<&str> = rows.iter().filter(|r| r.status == RowStatus::Filtered).map(|r| r.rel_path.as_str()).collect();
    let is_link = |r: &sync::CompareRow| {
        r.status == RowStatus::Filtered && !r.rel_path.match_indices('/').any(|(at, _)| filtered.contains(&r.rel_path[..at]))
    };
    let mut src_links: HashMap<String, &str> = HashMap::new();
    let mut dest_links: HashSet<String> = HashSet::new();
    let mut src_only: HashMap<String, usize> = HashMap::new();
    for r in rows {
        let folded = r.rel_path.to_lowercase();
        match (&r.left, &r.right) {
            (Some(_), None) if is_link(r) => {
                src_links.insert(folded, r.rel_path.as_str());
            }
            (None, Some(_)) if is_link(r) => {
                dest_links.insert(folded);
            }
            (Some(_), None) if r.status != RowStatus::Filtered => {
                src_only.insert(folded, r.id);
            }
            _ => {}
        }
    }
    let planned = |r: &sync::CompareRow| r.enabled && r.action != SyncAction::None;
    for r in rows.iter().filter(|r| planned(r)) {
        let segs: Vec<&str> = r.rel_path.split('/').collect();
        let folded: Vec<String> = segs.iter().map(|seg| seg.to_lowercase()).collect();
        match r.action {
            // Into a destination link spelled otherwise: it would write where the link points.
            SyncAction::CopyRight => {
                if (1..=segs.len()).any(|k| dest_links.contains(&folded[..k].join("/")) && same_item(&segs[..k].join("/"))) {
                    twins.off.push(r.id);
                }
            }
            SyncAction::DeleteRight => {
                // At or under what is a link at the source: the source read nothing there.
                if (1..=segs.len()).any(|k| src_links.get(&folded[..k].join("/")).is_some_and(|link| same_item(link))) {
                    twins.off.push(r.id);
                    continue;
                }
                let Some(&twin_id) = src_only.get(&folded.join("/")) else { continue };
                let twin = &rows[twin_id];
                if !same_item(&twin.rel_path) {
                    continue;
                }
                twins.kept.push((r.id, twin_id));
                twins.off.push(r.id);
                if twin.is_dir != r.is_dir || !planned(twin) || twin.action != SyncAction::CopyRight {
                    continue;
                }
                let (Some(l), Some(dm)) = (&twin.left, &r.right) else { continue };
                if twin.is_dir {
                    twins.off.push(twin_id);
                } else if sync::decide_by_time(l, dm, rules) == SyncAction::CopyRight {
                    twins.replaces.insert(twin_id);
                } else {
                    twins.off.push(twin_id);
                    if let (Some(lm), Some(rm)) = (l.modified, dm.modified)
                        && rm > lm + sync::TIME_TOLERANCE
                    {
                        twins.newer_kept += 1;
                    }
                }
            }
            _ => {}
        }
    }
    // Switched off once each: a second switch would put it back on.
    twins.off.sort_unstable();
    twins.off.dedup();
    let off = &twins.off;
    twins.replaces.retain(|id| off.binary_search(id).is_err());
    twins
}

/// `sync --dry-run` to a destination that isn't there yet: the source alone is read, with the
/// engine's own reading (links not followed, hidden items as shown, [`sync::MAX_DEPTH`]), and
/// everything in it would be copied. Nothing is created anywhere.
fn sync_dry_run_to_absent_dest(s: &mut State, src: &SyncLocation, update: bool, out: &mut dyn Write, err: &mut dyn Write) -> Result<bool, String> {
    let mut drives = HashMap::new();
    if let SyncLocation::Drive { email, .. } = src {
        drives.insert(email.clone(), drive_for(s, email)?);
    }
    let cancel = AtomicBool::new(false);
    let seen = AtomicUsize::new(0);
    let (scanned, hit_max_depth) =
        sync::scan_location_limited(src, &SyncFilter::default(), s.settings.show_hidden, None, &s.servers.pool, &s.servers.list, &drives, &cancel, &seen)?;
    if hit_max_depth {
        let _ = writeln!(err, "{}", tr!("cli.notice_max_depth", max = sync::MAX_DEPTH));
    }
    let (mut copied, mut bytes) = (0usize, 0u64);
    for (rel, item) in &scanned {
        if item.link {
            let _ = writeln!(err, "{}", tr!("cli.notice_skipped_link", path = rel));
            continue;
        }
        copied += 1;
        let path = if item.is_dir {
            format!("{rel}/")
        } else {
            bytes += item.meta.size.unwrap_or(0);
            rel.clone()
        };
        let _ = writeln!(out, "{}", tr!("cli.dry_run_sync_copy", path));
    }
    if copied == 0 {
        let _ = writeln!(out, "{}", t!("cli.sync_nothing_to_do"));
    } else {
        let _ = writeln!(out, "{}", sync_dry_run_summary(copied, 0, 0, 0, bytes, update));
    }
    Ok(true)
}

/// Polls the app as its window would until the Sync engine's comparison or run is over.
fn wait_sync_idle(s: &mut State) {
    let mut tx = rune::Tx::default();
    let started = Instant::now();
    STOPPABLE.store(true, Ordering::SeqCst);
    while s.sync.phase != SyncPhase::Idle {
        crate::poll(s, started.elapsed().as_secs_f64(), &mut tx);
        if INTERRUPTED.load(Ordering::SeqCst) {
            sync::cancel_current(s);
        }
        if s.sync.phase != SyncPhase::Idle {
            std::thread::sleep(Duration::from_millis(10));
        }
    }
    STOPPABLE.store(false, Ordering::SeqCst);
}

/// Whether deleting `rel_path` under the destination `dest` is for good, by the rule the app's
/// Delete and the Sync engine follow there (see [`actions::deletes_for_good`]). On a server it
/// is asked of the item's own folder: MEGA deletes for good in its Rubbish Bin only.
fn sync_deletes_for_good(s: &State, dest: &Location, rel_path: &str) -> bool {
    match dest {
        Location::Server { server, path, .. } => {
            let mut segs = path.clone();
            if let Some((parent, _)) = rel_path.rsplit_once('/') {
                segs.extend(parent.split('/').map(str::to_string));
            }
            actions::deletes_for_good(s, &servers::folder(server, segs))
        }
        _ => actions::deletes_for_good(s, dest),
    }
}

/// Makes `dest` identical to `source`, one way, through the app's Sync engine: one pair, mode
/// Mirror (MirrorUpdate with `--update`, which keeps destination files newer than the source).
/// The source is never changed. Copies and replacements run first, with the deletions switched
/// off; the deletions run only when every copy arrived. Returns whether all that was planned
/// succeeded.
pub(super) fn cmd_sync(s: &mut State, source: &str, dest: &str, opts: SyncOpts, out: &mut dyn Write, err: &mut dyn Write) -> Result<bool, String> {
    let src_loc = match resolve_listing_target(s, source)? {
        ListingTarget::Dir(loc) => loc,
        ListingTarget::File { .. } => return Err(tr!("cli.sync_source_is_file", path = source)),
    };
    let left = SyncLocation::from_location(&src_loc).ok_or_else(|| tr!("cli.unsupported_location", path = source))?;

    // Overlaps are refused before anything is created or compared: dest the same as src or
    // inside it, as copy and move refuse, and src inside dest, which a mirror would empty.
    validate_dest(s, &src_loc, true, dest)?;
    let existing = existing_folder_loc(s, dest)?;
    if let Some(dest_loc) = &existing {
        check_dest_relation(dest_loc, true, &src_loc).map_err(|_| t!("cli.source_inside_dest").to_string())?;
    }
    let dest_loc = match existing {
        Some(loc) => loc,
        None if opts.dry_run => return sync_dry_run_to_absent_dest(s, &left, opts.update, out, err),
        None => {
            let loc = ensure_folder(s, dest)?;
            check_dest_relation(&src_loc, true, &loc)?;
            loc
        }
    };
    let right = SyncLocation::from_location(&dest_loc).ok_or_else(|| tr!("cli.unsupported_location", path = dest))?;

    // Compare: the engine reads both trees and plans, changing nothing (and refuses overlapping
    // sides once more). Nothing here goes to saved syncs or settings.
    s.status_alert.clear();
    s.status.clear();
    s.sync.side_edits.clear();
    s.sync.active_saved_id = None;
    s.sync.pairs = vec![FolderPair { id: 1, left: Some(left), right: Some(right) }];
    let mode = if opts.update { SyncMode::MirrorUpdate } else { SyncMode::Mirror };
    s.sync.options = SyncOptions { mode, ..SyncOptions::default() };
    sync::start_compare(s);
    wait_sync_idle(s);
    if INTERRUPTED.load(Ordering::SeqCst) {
        // A comparison cut short lists only part of the differences: nothing to act on.
        return Ok(false);
    }
    if !s.status_alert.is_empty() {
        return Err(s.status_alert.clone());
    }
    if s.sync.hit_max_depth {
        let _ = writeln!(err, "{}", tr!("cli.notice_max_depth", max = sync::MAX_DEPTH));
    }

    // A link on either side is a filtered row, with what the other side has under it: left
    // alone, never followed. Said once, for the link itself.
    let filtered: HashSet<&str> = s.sync.rows.iter().filter(|r| r.status == RowStatus::Filtered).map(|r| r.rel_path.as_str()).collect();
    for row in s.sync.rows.iter().filter(|r| r.status == RowStatus::Filtered) {
        let under_another = row.rel_path.match_indices('/').any(|(at, _)| filtered.contains(&row.rel_path[..at]));
        if !under_another {
            let _ = writeln!(err, "{}", tr!("cli.notice_skipped_link", path = row.rel_path));
        }
    }

    let shown = |r: &sync::CompareRow| if r.is_dir { format!("{}/", r.rel_path) } else { r.rel_path.clone() };

    // Where the destination ignores letter case, a name spelled otherwise than at the source
    // is the same item: deleting it would lose what was just copied onto it, replacing it
    // could overwrite what `--update` keeps, and a link spelled otherwise would be written
    // through. Those rows are switched off and never run; see [`case_twins`].
    let twins = case_twins(&dest_loc, &s.sync.rows, &s.sync.options.effective_rules());
    for &(id, twin_id) in &twins.kept {
        let (row, twin) = (&s.sync.rows[id], &s.sync.rows[twin_id]);
        let (path, source) = (shown(row), shown(twin));
        // A file and a folder are not compared: the source's copy fails onto the other kind
        // and is said as an error, and then nothing is deleted.
        let notice = if row.is_dir == twin.is_dir {
            tr!("cli.notice_case_kept", path, source)
        } else {
            tr!("cli.notice_case_kept_other_kind", path, source)
        };
        let _ = writeln!(err, "{notice}");
    }
    for &id in &twins.off {
        s.sync.toggle(id);
    }

    let planned = |r: &&sync::CompareRow| r.enabled && r.action != SyncAction::None;
    let copy_ids: Vec<usize> = s.sync.rows.iter().filter(planned).filter(|r| r.action == SyncAction::CopyRight).map(|r| r.id).collect();
    let delete_ids: Vec<usize> = s.sync.rows.iter().filter(planned).filter(|r| r.action == SyncAction::DeleteRight).map(|r| r.id).collect();
    let replaces = |id: usize, row: &sync::CompareRow| row.right.is_some() || twins.replaces.contains(&id);

    let kept_newer = s
        .sync
        .rows
        .iter()
        .filter(|r| opts.update && !r.is_dir && r.action == SyncAction::None && r.status == RowStatus::Idle)
        .filter(|r| match (r.left.as_ref().and_then(|m| m.modified), r.right.as_ref().and_then(|m| m.modified)) {
            (Some(lm), Some(rm)) => rm > lm + sync::TIME_TOLERANCE,
            _ => false,
        })
        .count();
    let kept = kept_newer + twins.newer_kept;
    let case_kept = twins.kept.len();
    let for_good: Vec<bool> = delete_ids.iter().map(|&id| sync_deletes_for_good(s, &dest_loc, &s.sync.rows[id].rel_path)).collect();
    let permanent_count = for_good.iter().filter(|&&p| p).count();
    if permanent_count > 0 && !opts.permanent {
        return Err(tn!("cli.sync_permanent_refused", permanent_count));
    }

    if opts.dry_run {
        if copy_ids.is_empty() && delete_ids.is_empty() && kept == 0 {
            let _ = writeln!(out, "{}", t!("cli.sync_nothing_to_do"));
            return Ok(true);
        }
        let (mut copied, mut replaced, mut bytes) = (0usize, 0usize, 0u64);
        for &id in &copy_ids {
            let row = &s.sync.rows[id];
            bytes += row.copied_bytes();
            if replaces(id, row) {
                replaced += 1;
                let _ = writeln!(out, "{}", tr!("cli.dry_run_sync_replace", path = shown(row)));
            } else {
                copied += 1;
                let _ = writeln!(out, "{}", tr!("cli.dry_run_sync_copy", path = shown(row)));
            }
        }
        let local = matches!(dest_loc, Location::Local(_));
        for (&id, &gone_for_good) in delete_ids.iter().zip(&for_good) {
            let path = shown(&s.sync.rows[id]);
            let line = if gone_for_good {
                tr!("cli.dry_run_delete_permanent", path)
            } else if local {
                tr!("cli.dry_run_delete_recycle_bin", path)
            } else {
                tr!("cli.dry_run_delete_trash", path)
            };
            let _ = writeln!(out, "{line}");
        }
        let _ = writeln!(out, "{}", sync_dry_run_summary(copied, replaced, delete_ids.len(), kept, bytes, opts.update));
        if case_kept > 0 {
            let _ = writeln!(out, "{}", tn!("cli.stats_sync_case_kept", case_kept));
        }
        return Ok(true);
    }

    if copy_ids.is_empty() && delete_ids.is_empty() {
        // Only what `--update` keeps differs: said with the counts, not as nothing to do.
        if kept == 0 {
            let _ = writeln!(err, "{}", t!("cli.sync_nothing_to_do"));
        }
        if opts.json || kept > 0 {
            emit_sync_totals(out, err, opts.json, opts.update, &SyncTotals { kept, case_kept, ..SyncTotals::default() });
        }
        return Ok(true);
    }

    let _keep_awake = crate::power::acquire_system_keep_awake();
    let started = Instant::now();
    // Copies and replacements first, the deletions switched off until every copy is in.
    s.status_alert.clear();
    if !copy_ids.is_empty() {
        for &id in &delete_ids {
            s.sync.toggle(id);
        }
        sync::start_sync(s);
        wait_sync_idle(s);
    }
    // Ctrl+C during the copies stops the deletions too, said by `run` as stopped.
    let stopped = INTERRUPTED.load(Ordering::SeqCst);
    let copies_ok = !stopped && copy_ids.iter().all(|&id| s.sync.rows[id].status == RowStatus::Done);
    if !delete_ids.is_empty() {
        if copies_ok {
            if !copy_ids.is_empty() {
                for &id in &delete_ids {
                    s.sync.toggle(id);
                }
            }
            sync::start_sync(s);
            wait_sync_idle(s);
        } else if !stopped {
            let _ = writeln!(err, "{}", tn!("cli.sync_deletes_skipped", delete_ids.len()));
        }
    }
    let elapsed = started.elapsed();

    let mut totals = SyncTotals { elapsed, kept, case_kept, ..SyncTotals::default() };
    // The deletions left switched off because a copy failed are said above, not errors.
    let ran = if copies_ok { delete_ids.as_slice() } else { &[] };
    for &id in copy_ids.iter().chain(ran) {
        let row = &s.sync.rows[id];
        match (&row.status, row.action) {
            (RowStatus::Done, SyncAction::CopyRight) => {
                totals.bytes += row.copied_bytes();
                if replaces(id, row) {
                    totals.replaced += 1;
                } else {
                    totals.copied += 1;
                }
            }
            (RowStatus::Done, _) => totals.deleted += 1,
            (RowStatus::Failed(e), _) => {
                totals.errors += 1;
                let _ = writeln!(err, "{}", tr!("cli.item_error", name = shown(row), error = e));
            }
            // A folder to delete that still held something the run didn't delete stays.
            (RowStatus::Skipped, SyncAction::DeleteRight) => {
                totals.errors += 1;
                let _ = writeln!(err, "{}", tr!("cli.sync_folder_kept", path = shown(row)));
            }
            // Planned and never run: not done, so not a success.
            _ => totals.errors += 1,
        }
    }
    emit_sync_totals(out, err, opts.json, opts.update, &totals);
    Ok(totals.errors == 0)
}
