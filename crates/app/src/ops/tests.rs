use super::*;

#[test]
fn the_reason_drops_what_was_being_done() {
    assert_eq!(
        reason("Enviar \"WhatsApp Image 2026-11-18 at 11.49.49.jpeg\": HTTP 403: The user's Drive storage quota has been exceeded."),
        "HTTP 403: The user's Drive storage quota has been exceeded."
    );
    assert_eq!(reason("Não consegui criar a pasta \"C:\\x\": Acesso negado. (os error 5)"), "Acesso negado. (os error 5)");
    assert_eq!(reason("Copiar \"a\": Enviar \"b\": HTTP 500"), "HTTP 500");
    assert_eq!(reason("HTTP 404: File not found"), "HTTP 404: File not found");
    assert_eq!(reason("Enviar \"a\"b\": HTTP 500"), "Enviar \"a\"b\": HTTP 500");
}

fn scratch(tag: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("openexplorer-ops-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
}

#[test]
fn totals_count_what_is_inside_folders_and_md5_matches() {
    let d = scratch("totals");
    std::fs::create_dir_all(d.join("a/b")).unwrap();
    std::fs::write(d.join("a/um.txt"), "12345").unwrap();
    std::fs::write(d.join("a/b/dois.txt"), "abc").unwrap();
    let t = totals(&[d.join("a")], &|| false);
    assert_eq!(t, Totals { bytes: 8, files: 2, dirs: 1 });
    std::fs::write(d.join("solto.txt"), "xy").unwrap();
    assert_eq!(totals(&[d.join("a"), d.join("solto.txt")], &|| false), Totals { bytes: 10, files: 3, dirs: 2 });
    // The MD5 of "abc".
    assert_eq!(md5_file(&d.join("a/b/dois.txt"), &|| false).unwrap(), "900150983cd24fb0d6963f7d28e17f72");
    let _ = std::fs::remove_dir_all(d);
}

#[test]
fn drive_names_become_names_windows_takes() {
    assert_eq!(windows_name("Reunião: pauta?.docx"), "Reunião_ pauta_.docx");
    assert_eq!(windows_name(r"a/b\c"), "a／b_c");
    assert_eq!(windows_name("fim. . "), "fim");
    assert_eq!(windows_name("con.txt"), "con_.txt");
    assert_eq!(windows_name("COM1"), "COM1_");
    assert_eq!(windows_name("Console.txt"), "Console.txt");
    assert_eq!(windows_name("..."), "_");
    let d = scratch("unique");
    std::fs::write(d.join("a.txt"), "").unwrap();
    let taken = d.join("a - Cópia.txt");
    assert_eq!(unique_where(&d, "a.txt", &|p| p == taken), d.join("a - Cópia (2).txt"));
    let _ = std::fs::remove_dir_all(d);
}

#[test]
fn names_windows_refuses_are_caught() {
    assert!(invalid_name("Relatório 2026.pdf").is_none());
    assert!(invalid_name("   ").is_some());
    assert!(invalid_name("a:b").is_some());
    assert!(invalid_name("..").is_some());
}

#[test]
fn copies_get_a_free_name_and_folders_copy_whole() {
    let d = scratch("copy");
    std::fs::write(d.join("nota.txt"), "x").unwrap();
    let prog = Progress::new(None);
    assert_eq!(copy_into(&d.join("nota.txt"), &d, &prog).unwrap(), d.join("nota - Cópia.txt"));
    assert_eq!(copy_into(&d.join("nota.txt"), &d, &prog).unwrap(), d.join("nota - Cópia (2).txt"));
    assert_eq!(prog.bytes.load(Ordering::Relaxed), 2);
    std::fs::create_dir_all(d.join("pasta/sub")).unwrap();
    std::fs::write(d.join("pasta/sub/a.txt"), "y").unwrap();
    let out = scratch("copy-out");
    assert_eq!(measure(&d.join("pasta"), &|| false), 1);
    assert_eq!(measure(&d.join("nota.txt"), &|| false), 1);
    let copied = copy_into(&d.join("pasta"), &out, &prog).unwrap();
    assert_eq!(std::fs::read_to_string(copied.join("sub/a.txt")).unwrap(), "y");
    assert!(copy_into(&d.join("pasta"), &d.join("pasta/sub"), &prog).is_err());
    // Cancelar stops it, and the half-copied item doesn't stay behind.
    prog.cancel();
    assert_eq!(copy_into(&d.join("pasta"), &out, &prog).unwrap_err(), CANCELLED);
    assert!(!out.join("pasta - Cópia").exists());
    let _ = std::fs::remove_dir_all(d);
    let _ = std::fs::remove_dir_all(out);
}

/// Cancelar stops a big file's copy mid-way and takes its half away. Not on macOS: on one
/// APFS volume the copy is a clone, over at once, with no chunk to stop between.
#[test]
#[cfg(not(target_os = "macos"))]
fn cancel_stops_a_big_copy_mid_file() {
    let d = scratch("cancel-mid");
    let size = 2 * PART_FROM;
    std::fs::write(d.join("big.bin"), vec![7u8; size as usize]).unwrap();
    let out = d.join("out");
    std::fs::create_dir(&out).unwrap();
    // Cancelar is pressed when the first bytes are reported.
    let me: Arc<std::sync::OnceLock<Arc<Progress>>> = Arc::default();
    let seen = me.clone();
    let prog = Arc::new(Progress::new(Some(Arc::new(move || {
        // Cancelar wakes too: only the first wake with bytes presses it.
        if let Some(p) = seen.get().filter(|p| !p.cancelled() && p.bytes.load(Ordering::Relaxed) > 0) {
            p.cancel();
        }
    }))));
    let _ = me.set(prog.clone());
    // A wake comes at most every tenth of a second from when the progress was made.
    std::thread::sleep(std::time::Duration::from_millis(150));
    let err = copy_file(&d.join("big.bin"), &out.join("big.bin"), &prog).unwrap_err();
    assert_eq!(err.kind(), std::io::ErrorKind::Interrupted);
    assert!(prog.bytes.load(Ordering::Relaxed) < size, "stopped before the end");
    assert_eq!(std::fs::read_dir(&out).unwrap().count(), 0, "nothing left behind");
    let _ = std::fs::remove_dir_all(d);
}

/// A big file being copied keeps a part name until it's whole: the app or the command line
/// closed mid-way leaves no short file under the real name, which a later copy would skip
/// as already there. The copy keeps the original's date everywhere, a read-only one's too.
#[test]
fn a_copy_takes_its_name_only_when_whole_and_keeps_the_date() {
    use std::time::{Duration, SystemTime};
    let d = scratch("whole");
    let bytes = (0..PART_FROM as u32 + 1).map(|i| (i % 251) as u8).collect::<Vec<u8>>();
    std::fs::write(d.join("big.bin"), &bytes).unwrap();
    let old = SystemTime::UNIX_EPOCH + Duration::from_secs(1_577_934_245);
    std::fs::File::options().write(true).open(d.join("big.bin")).unwrap().set_modified(old).unwrap();
    let mut read_only = std::fs::metadata(d.join("big.bin")).unwrap().permissions();
    read_only.set_readonly(true);
    std::fs::set_permissions(d.join("big.bin"), read_only).unwrap();
    let out = d.join("out");
    std::fs::create_dir(&out).unwrap();

    // What the destination folder holds each time the copy reports bytes.
    let seen = Arc::new(Mutex::new(Vec::new()));
    let (look, log) = (out.clone(), seen.clone());
    let wake = move || {
        let names = std::fs::read_dir(&look).unwrap().map(|e| e.unwrap().file_name().to_string_lossy().into_owned()).collect::<Vec<_>>();
        log.lock().unwrap().push(names);
    };
    let prog = Progress::new(Some(Arc::new(wake)));
    // A wake comes at most every tenth of a second from when the progress was made.
    std::thread::sleep(Duration::from_millis(150));
    copy_file(&d.join("big.bin"), &out.join("big.bin"), &prog).unwrap();

    let seen = seen.lock().unwrap().clone();
    assert!(!seen.is_empty(), "the copy reported its bytes");
    for names in &seen {
        assert!(names.len() == 1 && names[0].starts_with("big.bin.") && names[0].ends_with(".openexplorer-part"), "mid-copy: {names:?}");
    }
    assert_eq!(std::fs::read(out.join("big.bin")).unwrap(), bytes);
    assert_eq!(std::fs::read_dir(&out).unwrap().count(), 1, "no part file left");
    assert_eq!(std::fs::metadata(out.join("big.bin")).unwrap().modified().unwrap(), old);

    // A file that took the name meanwhile stays, and so does no part file.
    assert_eq!(copy_file(&d.join("big.bin"), &out.join("big.bin"), &Progress::new(None)).unwrap_err().kind(), std::io::ErrorKind::AlreadyExists);
    assert_eq!(std::fs::read_dir(&out).unwrap().count(), 1);
    let _ = std::fs::remove_dir_all(d);
}

/// A small file has no name in the folder either until it's whole.
#[test]
#[cfg(target_os = "linux")]
fn a_small_copy_takes_its_name_only_when_whole() {
    let d = scratch("whole-small");
    std::fs::write(d.join("a.bin"), vec![7u8; 1 << 20]).unwrap();
    let out = d.join("out");
    std::fs::create_dir(&out).unwrap();
    let named = Arc::new(Mutex::new(Vec::new()));
    let (look, log) = (out.join("a.bin"), named.clone());
    let prog = Progress::new(Some(Arc::new(move || log.lock().unwrap().push(look.exists()))));
    // A wake comes at most every tenth of a second from when the progress was made.
    std::thread::sleep(std::time::Duration::from_millis(150));
    copy_file(&d.join("a.bin"), &out.join("a.bin"), &prog).unwrap();
    assert_eq!(*named.lock().unwrap(), [false], "named only once whole");
    assert_eq!(std::fs::read(out.join("a.bin")).unwrap(), std::fs::read(d.join("a.bin")).unwrap());
    std::fs::write(out.join("a.bin"), "theirs").unwrap();
    assert_eq!(copy_file(&d.join("a.bin"), &out.join("a.bin"), &Progress::new(None)).unwrap_err().kind(), std::io::ErrorKind::AlreadyExists);
    assert_eq!(std::fs::read_to_string(out.join("a.bin")).unwrap(), "theirs");
    assert_eq!(std::fs::read_dir(&out).unwrap().count(), 1, "nothing left behind");
    let _ = std::fs::remove_dir_all(d);
}

/// A big file with a name near the disks' 255-character limit still copies: its part file's
/// name is cut short. And a part file never takes a name another file took meanwhile.
#[test]
fn a_big_copy_with_a_long_name_goes_and_never_replaces() {
    let d = scratch("longname");
    let name = format!("{}.bin", "a".repeat(240));
    std::fs::write(d.join("src.bin"), vec![7u8; PART_FROM as usize]).unwrap();
    let out = d.join("out");
    std::fs::create_dir(&out).unwrap();
    copy_file(&d.join("src.bin"), &out.join(&name), &Progress::new(None)).unwrap();
    assert_eq!(std::fs::metadata(out.join(&name)).unwrap().len(), PART_FROM);
    assert_eq!(std::fs::read_dir(&out).unwrap().count(), 1, "no part file left");

    let part = d.join("x.part");
    std::fs::write(&part, "new").unwrap();
    std::fs::write(d.join("x"), "theirs").unwrap();
    assert_eq!(take_free_name(&part, &d.join("x")).unwrap_err().kind(), std::io::ErrorKind::AlreadyExists);
    assert_eq!(std::fs::read_to_string(d.join("x")).unwrap(), "theirs");
    let _ = std::fs::remove_dir_all(d);
}

/// A file whose name fits Windows' 260 characters copies even when its part file's longer
/// name doesn't (a replacement always goes through one), and so does one past the limit.
#[cfg(windows)]
#[test]
fn a_copy_near_the_path_limit_still_goes() {
    let d = scratch("long");
    std::fs::write(d.join("a.txt"), "x").unwrap();
    for total in [250, 300] {
        let mut dir = d.join(format!("{total}"));
        while dir.as_os_str().len() < total - 12 {
            dir.push("pasta-longa");
        }
        std::fs::create_dir_all(&dir).unwrap();
        let to = dir.join("a.txt");
        copy_file_to(&d.join("a.txt"), &to, true, &Progress::new(None)).unwrap_or_else(|e| panic!("{} characters: {e}", to.as_os_str().len()));
        assert_eq!(std::fs::read_to_string(&to).unwrap(), "x");
    }
    let _ = std::fs::remove_dir_all(d);
}

#[test]
fn renames_and_moves_keep_names_and_refuse_clashes() {
    let d = scratch("move");
    std::fs::write(d.join("a.txt"), "1").unwrap();
    std::fs::write(d.join("b.txt"), "2").unwrap();
    assert!(rename(&d.join("a.txt"), "b.txt").is_err());
    let a = rename(&d.join("a.txt"), "A.txt").unwrap();
    std::fs::create_dir(d.join("dest")).unwrap();
    let moved = move_into(&a, &d.join("dest"), &Progress::new(None)).unwrap();
    assert_eq!(std::fs::read_to_string(moved).unwrap(), "1");
    assert!(new_folder(&d, "dest").is_err());
    assert!(new_folder(&d, "Nova pasta").unwrap().is_dir());
    let _ = std::fs::remove_dir_all(d);
}

/// Several at once only on a disk that doesn't spin and whose bus is known to take it.
#[test]
fn files_at_once_follow_the_disk() {
    for bus in [None, Some(17), Some(11), Some(7)] {
        assert_eq!(threads_for(Some(true), bus, 16), 1, "a disk that spins, bus {bus:?}");
        assert_eq!(threads_for(None, bus, 16), 1, "not known whether it spins, bus {bus:?}");
    }
    for (cores, n) in [(2, 4), (8, 8), (16, 16), (32, 16)] {
        assert_eq!(threads_for(Some(false), Some(17), cores), n, "NVMe, {cores} cores");
    }
    for bus in [11, 3, 14, 15] {
        for (cores, n) in [(2, 4), (16, 8)] {
            assert_eq!(threads_for(Some(false), Some(bus), cores), n, "bus {bus}, {cores} cores");
        }
    }
    for bus in [Some(7), Some(8), Some(16), None] {
        assert_eq!(threads_for(Some(false), bus, 16), 1, "bus {bus:?}");
    }
}

/// What this machine's temporary folder answers, for the report: `--nocapture` prints it.
#[test]
fn files_at_once_on_this_machine() {
    let d = std::env::temp_dir();
    let probe = d.join("probe");
    let n = copy_threads(false, std::slice::from_ref(&probe), &d);
    println!("copy_threads for {}: {n}", d.display());
    assert!((1..=16).contains(&n));
    // A move within one volume always stays single-threaded (renames).
    assert_eq!(copy_threads(true, std::slice::from_ref(&probe), &d), 1);
}

/// Probing a destination path that does not exist yet (single-level, nested, or relative)
/// resolves through its nearest existing ancestor instead of falling back to 1 thread.
#[test]
fn copy_threads_resolves_nonexistent_destination_via_ancestor() {
    let d = scratch("nonexistent-dst");
    let probe = d.join("probe");
    let base = copy_threads_capped(false, std::slice::from_ref(&probe), &d, None);
    let new_one = d.join("new-dir");
    let new_nested = d.join("new-dir/deep/sub");
    assert!(!new_one.exists());
    assert_eq!(copy_threads_capped(false, std::slice::from_ref(&probe), &new_one, None), base);
    assert_eq!(copy_threads_capped(false, std::slice::from_ref(&probe), &new_nested, None), base);
    assert_eq!(copy_threads_capped(true, std::slice::from_ref(&probe), &new_nested, None), 1, "same-volume move stays 1");
    // Relative single-component destination resolves via `.`.
    let rel_src = PathBuf::from("oe-nonexistent-src-probe");
    let rel_dst = Path::new("oe-nonexistent-dst-probe");
    assert_eq!(
        copy_threads_capped(false, std::slice::from_ref(&rel_src), rel_dst, None),
        copy_threads_capped(false, &[PathBuf::from("./probe")], Path::new("."), None),
    );
    let _ = std::fs::remove_dir_all(d);
}

/// A tree of every kind (nested and empty folders, an empty file, many small ones, one
/// through a part file) copies whole with four files at once.
#[test]
fn a_folder_copies_whole_with_several_files_at_once() {
    use std::time::{Duration, SystemTime};
    let d = scratch("at-once");
    let src = d.join("src");
    std::fs::create_dir_all(src.join("a/b/c")).unwrap();
    std::fs::create_dir_all(src.join("vazia")).unwrap();
    std::fs::write(src.join("a/vazio.txt"), "").unwrap();
    for i in 0..200 {
        let dir = ["", "a", "a/b", "a/b/c"][i % 4];
        std::fs::write(src.join(dir).join(format!("f{i}.txt")), format!("arquivo {i} ").repeat(i + 1)).unwrap();
    }
    let big = (0..PART_FROM as u32 + 1).map(|i| (i % 253) as u8).collect::<Vec<u8>>();
    std::fs::write(src.join("a/b/grande.bin"), &big).unwrap();
    let old = SystemTime::UNIX_EPOCH + Duration::from_secs(1_577_934_245);
    std::fs::File::options().write(true).open(src.join("a/b/grande.bin")).unwrap().set_modified(old).unwrap();

    let to = d.join("copia");
    let prog = Progress::new(None);
    copy_tree_at_once(&src, &to, &prog, 4).unwrap();

    // Every file and folder there, the same bytes, and nothing else.
    fn all(root: &Path, at: &Path, out: &mut Vec<(PathBuf, Option<Vec<u8>>)>) {
        for item in std::fs::read_dir(at).unwrap() {
            let path = item.unwrap().path();
            let rel = path.strip_prefix(root).unwrap().to_path_buf();
            if path.is_dir() {
                out.push((rel, None));
                all(root, &path, out);
            } else {
                out.push((rel, Some(std::fs::read(&path).unwrap())));
            }
        }
    }
    let (mut want, mut got) = (Vec::new(), Vec::new());
    all(&src, &src, &mut want);
    all(&to, &to, &mut got);
    want.sort();
    got.sort();
    assert_eq!(want.len(), 200 + 2 + 4, "200 small files, the empty and the big one, four folders");
    assert!(got.iter().all(|(p, _)| !p.to_string_lossy().ends_with(".openexplorer-part")), "no part file left");
    assert!(got == want, "the copy holds what the original does");
    assert!(to.join("vazia").is_dir());
    assert_eq!(std::fs::metadata(to.join("a/b/grande.bin")).unwrap().modified().unwrap(), old);
    assert_eq!(prog.bytes.load(Ordering::Relaxed), measure(&src, &|| false));
    let _ = std::fs::remove_dir_all(d);
}

/// A file that can't be copied fails the copy, the others stopped, and the error is the
/// file's, not a Cancelar. Windows: the file is held open by another, sharing nothing.
/// Elsewhere: a socket, which no one can open as a file.
#[test]
fn a_file_that_cant_be_copied_fails_a_copy_at_once() {
    // A short name: a socket's path must fit 104 bytes on macOS.
    let d = scratch("sock");
    let src = d.join("s");
    // The stuck file alone in its folder, the others in one below: taken from each folder
    // in turn, it goes first or second, whatever order the disk lists names in.
    std::fs::create_dir_all(src.join("a")).unwrap();
    for i in 0..200 {
        std::fs::write(src.join("a").join(format!("f{i:03}.txt")), "x").unwrap();
    }
    let stuck = src.join("f.txt");
    std::fs::write(&stuck, "x").unwrap();
    #[cfg(windows)]
    let held = {
        use std::os::windows::fs::OpenOptionsExt;
        std::fs::OpenOptions::new().read(true).share_mode(0).open(&stuck).unwrap()
    };
    #[cfg(unix)]
    let held = {
        std::fs::remove_file(&stuck).unwrap();
        std::os::unix::net::UnixListener::bind(&stuck).unwrap()
    };
    let err = copy_tree_at_once(&src, &d.join("t"), &Progress::new(None), 4).unwrap_err();
    assert_ne!(err.kind(), std::io::ErrorKind::Interrupted, "{err}");
    // The others end the file they hold and take no more.
    let arrived = std::fs::read_dir(d.join("t").join("a")).unwrap().count();
    assert!(arrived < 100, "{arrived} of 200 files copied after the error");
    drop(held);
    let _ = std::fs::remove_dir_all(d);
}

/// Cancelar stops a copy going several files at once, and the half-made folder goes. Not on
/// macOS: there a copy on one APFS volume is a clone, over at once, with no bytes reported.
#[test]
#[cfg(not(target_os = "macos"))]
fn cancel_stops_a_copy_at_once() {
    let d = scratch("at-once-cancel");
    let src = d.join("s");
    std::fs::create_dir(&src).unwrap();
    for i in 0..400 {
        std::fs::write(src.join(format!("f{i:03}.txt")), vec![b'x'; 64 << 10]).unwrap();
    }
    // Cancelar is pressed when the first bytes are reported.
    let me: Arc<std::sync::OnceLock<Arc<Progress>>> = Arc::default();
    let seen = me.clone();
    let prog = Arc::new(Progress::new(Some(Arc::new(move || {
        if let Some(p) = seen.get().filter(|p| !p.cancelled() && p.bytes.load(Ordering::Relaxed) > 0) {
            p.cancel();
        }
    }))));
    let _ = me.set(prog.clone());
    // A wake comes at most every tenth of a second from when the progress was made.
    std::thread::sleep(std::time::Duration::from_millis(150));
    let to = d.join("t");
    let err = copy_tree_at_once(&src, &to, &prog, 4).unwrap_err();
    assert_eq!(err.kind(), std::io::ErrorKind::Interrupted);
    assert!(prog.bytes.load(Ordering::Relaxed) < 400 * (64 << 10), "stopped before the end");
    assert_eq!(failed(err, &to, true, "x"), CANCELLED);
    assert!(!to.exists(), "the half-made folder goes");
    let _ = std::fs::remove_dir_all(d);
}

/// Rows whose name is free go together, folders too; names taken in the destination or by
/// another row, items already there and a folder holding the destination go after, in
/// selection order.
#[test]
fn rows_that_can_go_at_once_are_picked_apart() {
    let d = scratch("split");
    let (a, b, dst) = (d.join("a"), d.join("b"), d.join("dst"));
    for dir in [&a, &b, &dst] {
        std::fs::create_dir(dir).unwrap();
    }
    std::fs::create_dir(a.join("pasta")).unwrap();
    for f in ["um.txt", "dois.txt", "tres.txt", "ja.txt", "mesmo.txt", "Caso.txt"] {
        std::fs::write(a.join(f), "x").unwrap();
    }
    std::fs::write(b.join("mesmo.txt"), "y").unwrap();
    std::fs::write(b.join("caso.txt"), "y").unwrap();
    std::fs::write(dst.join("ja.txt"), "z").unwrap();
    std::fs::write(dst.join("aqui.txt"), "z").unwrap();
    let sources = vec![
        a.join("um.txt"),     // 0: goes at once
        a.join("pasta"),      // 1: a folder, goes at once
        a.join("ja.txt"),     // 2: taken in dst
        a.join("mesmo.txt"),  // 3: same name as 5
        a.join("dois.txt"),   // 4: goes at once
        b.join("mesmo.txt"),  // 5: same name as 3
        dst.join("aqui.txt"), // 6: already in dst
        a.join("Caso.txt"),   // 7: same name as 8 where case doesn't count
        b.join("caso.txt"),   // 8
        a.join("tres.txt"),   // 9: goes at once
        d.clone(),            // 10: holds dst
    ];
    let (together, in_turn) = split_rows(&sources, &dst);
    assert_eq!(together, if IGNORES_CASE { vec![0, 1, 4, 9] } else { vec![0, 1, 4, 7, 8, 9] });
    assert_eq!(in_turn, if IGNORES_CASE { vec![2, 3, 5, 6, 7, 8, 10] } else { vec![2, 3, 5, 6, 10] });
    let _ = std::fs::remove_dir_all(d);
}

/// Dangling symlinks in the destination, nested ancestor/descendant selections (e.g. search
/// results), and case-differing ancestor paths all stay out of the shared pool; sibling
/// prefixes (`a` vs `ab`) still join it.
#[test]
fn split_rows_guards_dangling_links_nested_sources_and_case_ancestors() {
    let d = scratch("split-safety");
    let (a, ab, dst) = (d.join("a"), d.join("ab"), d.join("dst"));
    std::fs::create_dir_all(a.join("sub")).unwrap();
    std::fs::create_dir_all(&ab).unwrap();
    std::fs::create_dir_all(&dst).unwrap();
    std::fs::write(a.join("sub/inside.txt"), "1").unwrap();
    std::fs::write(ab.join("sibling.txt"), "2").unwrap();
    std::fs::write(a.join("dangling.txt"), "3").unwrap();
    // Create a dangling symlink (or NTFS junction on Windows without symlink privileges).
    let broken = dst.join("dangling.txt");
    #[cfg(windows)]
    if std::os::windows::fs::symlink_file(d.join("missing"), &broken).is_err() {
        let target = d.join("dangling-target");
        std::fs::create_dir_all(&target).unwrap();
        let status = std::process::Command::new("cmd")
            .args(["/C", "mklink", "/J"])
            .arg(&broken)
            .arg(&target)
            .output()
            .expect("mklink /J");
        assert!(status.status.success(), "mklink /J failed: {:?}", status);
        std::fs::remove_dir(&target).unwrap();
    }
    #[cfg(unix)]
    std::os::unix::fs::symlink(d.join("missing"), &broken).unwrap();
    assert!(std::fs::symlink_metadata(&broken).is_ok() && !broken.exists(), "link must be dangling");

    // 0: folder `a`, 1: descendant `a/sub/inside.txt` -> both nested -> in_turn.
    // 2: `ab/sibling.txt` (prefix `a` is NOT an ancestor of `ab`) -> together.
    // 3: `a/dangling.txt` -> occupied by dangling link in dst -> in_turn.
    let sources = vec![a.clone(), a.join("sub/inside.txt"), ab.join("sibling.txt"), a.join("dangling.txt")];
    let (together, in_turn) = split_rows(&sources, &dst);
    assert_eq!(together, [2]);
    assert_eq!(in_turn, [0, 1, 3]);

    // Case-differing ancestor check: `Dir` into `dir/sub` must stay out of `together` and be
    // refused by `transfer_local` where letter case is ignored.
    let upper = d.join("CaseDir");
    let lower_sub = d.join("casedir").join("sub");
    std::fs::create_dir_all(upper.join("sub")).unwrap();
    if IGNORES_CASE {
        let (t2, it2) = split_rows(std::slice::from_ref(&upper), &lower_sub);
        assert!(t2.is_empty(), "case-differing ancestor must not enter together: {t2:?}");
        assert_eq!(it2, [0]);
        let err = transfer_local(&upper, &lower_sub, false, &Progress::new(None), None).unwrap_err();
        assert!(err.contains("CaseDir"), "expected folder-into-itself refusal: {err}");
    }
    // Prefix boundary: `a` is NOT an ancestor of `ab`.
    assert!(!path_within(&ab, &a));
    assert!(path_within(&a.join("sub/inside.txt"), &a));
    let _ = std::fs::remove_dir_all(d);
}

/// Cancelling a loose-file row never deletes an unrelated directory that appeared at `to`.
#[test]
fn cancelled_file_copy_never_deletes_unrelated_directory_at_target() {
    let d = scratch("cancel-toctou");
    let (src, dst) = (d.join("src"), d.join("dst"));
    std::fs::create_dir_all(&src).unwrap();
    std::fs::create_dir_all(dst.join("note.txt")).unwrap();
    std::fs::write(dst.join("note.txt").join("keep.txt"), "important").unwrap();
    let file = src.join("note.txt");
    std::fs::write(&file, "new").unwrap();

    let prog = Progress::new(None);
    prog.cancel();
    let res = fresh(&[file], &[&prog], &dst, false);
    assert_eq!(res[0], Err(CANCELLED.into()));
    assert_eq!(std::fs::read_to_string(dst.join("note.txt").join("keep.txt")).unwrap(), "important", "unrelated dir must stay");

    // Also check `failed(..., remove_dir = false, ...)` directly.
    let msg = failed(std::io::ErrorKind::Interrupted.into(), &dst.join("note.txt"), false, "x");
    assert_eq!(msg, CANCELLED);
    assert!(dst.join("note.txt").join("keep.txt").is_file(), "remove_dir=false must not delete target dir");
    let _ = std::fs::remove_dir_all(d);
}

/// When one file in a folder fails, sibling in-flight copies abort cleanly without
/// overwriting the original error with `Interrupted`, without marking the row cancelled,
/// and without leaving `.openexplorer-part` files behind.
#[test]
fn sibling_error_aborts_in_flight_copy_and_preserves_original_error() {
    let d = scratch("siberr");
    let src = d.join("s");
    std::fs::create_dir_all(src.join("big")).unwrap();
    // A large file (>= PART_FROM, goes through a part file) in `big/` plus an unreadable
    // sibling at the top level so both run together across destination folders.
    std::fs::write(src.join("big").join("huge.bin"), vec![5u8; (PART_FROM + 4096) as usize]).unwrap();
    let stuck = src.join("stuck.txt");
    std::fs::write(&stuck, "x").unwrap();
    #[cfg(windows)]
    let held = {
        use std::os::windows::fs::OpenOptionsExt;
        std::fs::OpenOptions::new().read(true).share_mode(0).open(&stuck).unwrap()
    };
    #[cfg(unix)]
    let held = {
        std::fs::remove_file(&stuck).unwrap();
        std::os::unix::net::UnixListener::bind(&stuck).unwrap()
    };
    let prog = Progress::new(None);
    let to = d.join("t");
    let err = copy_tree_at_once(&src, &to, &prog, 4).unwrap_err();
    assert_ne!(err.kind(), std::io::ErrorKind::Interrupted, "must keep original error, not Interrupted: {err}");
    assert!(!prog.cancelled(), "sibling failure must not mark progress cancelled");
    let parts: Vec<_> = std::fs::read_dir(to.join("big"))
        .unwrap()
        .filter_map(Result::ok)
        .filter(|e| e.file_name().to_string_lossy().ends_with(".openexplorer-part"))
        .collect();
    assert!(parts.is_empty(), "aborted big file must leave no part file behind: {parts:?}");
    drop(held);
    let _ = std::fs::remove_dir_all(d);
}

/// Cancelling a pooled Move mid-copy keeps its source whole and removes its half-made
/// destination folder, while sibling rows still move whole.
#[test]
#[cfg(not(target_os = "macos"))]
fn mid_copy_cancel_of_pooled_move_keeps_source_and_cleans_dest() {
    let d = scratch("move-mid-cancel");
    let (src, dst) = (d.join("src"), d.join("dst"));
    std::fs::create_dir_all(src.join("cancel_me")).unwrap();
    std::fs::create_dir_all(src.join("keep_going")).unwrap();
    std::fs::create_dir_all(&dst).unwrap();
    for i in 0..300 {
        std::fs::write(src.join("cancel_me").join(format!("c{i:03}.bin")), vec![b'a'; 64 << 10]).unwrap();
    }
    for i in 0..10 {
        std::fs::write(src.join("keep_going").join(format!("k{i:02}.txt")), format!("keep {i}")).unwrap();
    }
    let p_cancel = Arc::new(Progress::new(None));
    let p_ok = Progress::new(None);
    // Cancel row 0 as soon as it reports bytes, without depending on the 100 ms wake throttle.
    let done_watching = Arc::new(AtomicBool::new(false));
    let watch_p = p_cancel.clone();
    let watch_done = done_watching.clone();
    let watcher = std::thread::spawn(move || {
        while !watch_done.load(Ordering::Relaxed) {
            if watch_p.bytes.load(Ordering::Relaxed) > 0 {
                watch_p.cancel();
                break;
            }
            std::thread::yield_now();
        }
    });

    let sources = vec![src.join("cancel_me"), src.join("keep_going")];
    let got = fresh(&sources, &[&*p_cancel, &p_ok], &dst, true);
    done_watching.store(true, Ordering::Relaxed);
    watcher.join().unwrap();
    assert!(p_cancel.cancelled(), "row 0 cancelled after copying bytes");
    assert!(p_cancel.bytes.load(Ordering::Relaxed) > 0, "bytes were copied before cancel");
    assert_eq!(got[0], Err(CANCELLED.into()));
    assert!(!dst.join("cancel_me").exists(), "half-copied destination folder must be removed");
    assert_eq!(std::fs::read_dir(src.join("cancel_me")).unwrap().count(), 300, "cancelled move source must stay whole");
    assert_eq!(
        got[1],
        Ok(TransferOutcome::Moved { from: src.join("keep_going"), to: dst.join("keep_going"), replaced: false })
    );
    assert!(!src.join("keep_going").exists(), "sibling row moved cleanly");
    assert_eq!(std::fs::read_dir(dst.join("keep_going")).unwrap().count(), 10);
    let _ = std::fs::remove_dir_all(d);
}

/// When `gather` fails partway through creating a folder tree during a pooled Move, the row
/// fails and its source stays completely intact.
#[test]
fn gather_failure_mid_tree_on_move_keeps_source_intact() {
    let d = scratch("gather-fail");
    let (src, dst) = (d.join("src"), d.join("dst"));
    let folder = src.join("tree");
    std::fs::create_dir_all(folder.join("sub")).unwrap();
    std::fs::write(folder.join("sub/a.txt"), "keep").unwrap();
    std::fs::create_dir_all(&dst).unwrap();
    // Pre-create `dst/tree` so `gather`'s `create_dir` fails with AlreadyExists.
    std::fs::create_dir(dst.join("tree")).unwrap();

    let p = Progress::new(None);
    let got = fresh(std::slice::from_ref(&folder), &[&p], &dst, true);
    let err = got[0].as_ref().unwrap_err();
    assert_ne!(err, CANCELLED, "gather error must not report cancelled: {err}");
    assert!(err.starts_with(&tr!("ops.couldnt_move_name", name = "tree")), "{err}");
    assert_eq!(std::fs::read_to_string(folder.join("sub/a.txt")).unwrap(), "keep", "source must stay intact");
    assert!(dst.join("tree").is_dir(), "pre-existing destination folder must stay intact");
    let _ = std::fs::remove_dir_all(d);
}

/// Windows `volume_path` resolves deep paths past 260 characters to the same normalized
/// volume root as short paths, and `copy_threads_for_folders` honours `cap`.
#[cfg(windows)]
#[test]
fn volume_path_handles_long_paths_and_cap_limits_threads() {
    let d = scratch("longvol");
    let mut deep = d.clone();
    while deep.as_os_str().len() < 280 {
        deep.push("pasta-bem-longa");
    }
    std::fs::create_dir_all(&deep).unwrap();
    let short_vol = volume_path(&d).expect("short volume_path");
    let deep_vol = volume_path(&deep).expect("deep volume_path past 260 chars");
    assert_eq!(deep_vol, short_vol, "long path must match short path's normalized volume");
    assert!(!deep_vol.starts_with(r"\\?\"), "normalized volume must strip \\\\?\\: {deep_vol}");

    assert_eq!(copy_threads_for_folders(false, &[d.as_path()], &d, Some(1)), 1);
    let auto = copy_threads_for_folders(false, &[d.as_path()], &d, None);
    assert_eq!(copy_threads_for_folders(false, &[d.as_path()], &d, Some(2)), auto.min(2));
    let _ = std::fs::remove_dir_all(d);
}

/// A selection made in `src` for [`transfer_fresh`]: a folder of 30 files, one of 30 nested
/// three deep, an empty one, and 20 loose files.
fn selection(src: &Path) -> Vec<PathBuf> {
    std::fs::create_dir_all(src.join("plana")).unwrap();
    std::fs::create_dir_all(src.join("funda/a/b")).unwrap();
    std::fs::create_dir_all(src.join("vazia")).unwrap();
    for i in 0..30 {
        std::fs::write(src.join("plana").join(format!("p{i}.txt")), format!("plana {i} ").repeat(i + 1)).unwrap();
        let dir = ["funda", "funda/a", "funda/a/b"][i % 3];
        std::fs::write(src.join(dir).join(format!("f{i}.txt")), format!("funda {i} ").repeat(i + 1)).unwrap();
    }
    let mut rows = vec![src.join("plana"), src.join("funda"), src.join("vazia")];
    for i in 0..20 {
        let file = src.join(format!("solto{i:02}.txt"));
        std::fs::write(&file, format!("solto {i} ").repeat(i * 7 + 1)).unwrap();
        rows.push(file);
    }
    rows
}

/// Every file and folder at `root`, by its path inside it, with a file's bytes; a file alone
/// when `root` is one.
fn tree_of(root: &Path) -> Vec<(PathBuf, Option<Vec<u8>>)> {
    fn walk(root: &Path, at: &Path, out: &mut Vec<(PathBuf, Option<Vec<u8>>)>) {
        for item in std::fs::read_dir(at).unwrap() {
            let path = item.unwrap().path();
            let rel = path.strip_prefix(root).unwrap().to_path_buf();
            if path.is_dir() {
                out.push((rel, None));
                walk(root, &path, out);
            } else {
                out.push((rel, Some(std::fs::read(&path).unwrap())));
            }
        }
    }
    let mut out = Vec::new();
    if root.is_dir() {
        walk(root, root, &mut out);
    } else {
        out.push((PathBuf::new(), Some(std::fs::read(root).unwrap())));
    }
    out.sort();
    out
}

/// [`transfer_fresh`] of `sources` into `dst`, four files at once: each row's outcome, in
/// row order, checked to come once per row.
fn fresh(sources: &[PathBuf], progs: &[&Progress], dst: &Path, move_item: bool) -> Vec<Result<TransferOutcome, String>> {
    let rows: Vec<(&Path, &Progress)> = sources.iter().map(PathBuf::as_path).zip(progs.iter().copied()).collect();
    let got: Mutex<Vec<(usize, Result<TransferOutcome, String>)>> = Mutex::default();
    transfer_fresh(&rows, dst, move_item, 4, &|i, r| got.lock().unwrap().push((i, r)));
    let mut got = got.into_inner().unwrap();
    got.sort_by_key(|(i, _)| *i);
    assert_eq!(got.iter().map(|(i, _)| *i).collect::<Vec<_>>(), (0..sources.len()).collect::<Vec<_>>(), "each row ends once");
    got.into_iter().map(|(_, r)| r).collect()
}

/// Folders (nested, empty) and loose files copy whole together, four files at once: each row
/// begun, its bytes counted, and nothing else in the destination.
#[test]
fn a_selection_copies_whole_in_one_pool() {
    let d = scratch("fresh-copy");
    let (src, dst) = (d.join("src"), d.join("dst"));
    std::fs::create_dir_all(&dst).unwrap();
    let sources = selection(&src);
    let progs: Vec<Progress> = sources.iter().map(|_| Progress::new(None)).collect();
    let got = fresh(&sources, &progs.iter().collect::<Vec<_>>(), &dst, false);
    for (i, src) in sources.iter().enumerate() {
        let made = dst.join(src.file_name().unwrap());
        assert_eq!(got[i], Ok(TransferOutcome::Copied { made: made.clone(), replaced: false }), "row {i}");
        assert!(tree_of(&made) == tree_of(src), "row {i} arrived whole");
        assert_eq!(progs[i].stage(), Stage::Running, "row {i} begun");
        assert_eq!(progs[i].bytes.load(Ordering::Relaxed), measure(src, &|| false), "row {i}'s bytes");
    }
    assert_eq!(std::fs::read_dir(&dst).unwrap().count(), sources.len(), "nothing else, no part file");
    let _ = std::fs::remove_dir_all(d);
}

/// The same selection moved: each row arrives whole and its source goes.
#[test]
fn a_selection_moves_whole_in_one_pool() {
    let d = scratch("fresh-move");
    let (src, dst) = (d.join("src"), d.join("dst"));
    std::fs::create_dir_all(&dst).unwrap();
    let sources = selection(&src);
    let want: Vec<_> = sources.iter().map(|s| tree_of(s)).collect();
    let progs: Vec<Progress> = sources.iter().map(|_| Progress::new(None)).collect();
    let got = fresh(&sources, &progs.iter().collect::<Vec<_>>(), &dst, true);
    for (i, src) in sources.iter().enumerate() {
        let to = dst.join(src.file_name().unwrap());
        assert_eq!(got[i], Ok(TransferOutcome::Moved { from: src.clone(), to: to.clone(), replaced: false }), "row {i}");
        assert!(tree_of(&to) == want[i], "row {i} arrived whole");
    }
    assert_eq!(std::fs::read_dir(&src).unwrap().count(), 0, "every source gone");
    let _ = std::fs::remove_dir_all(d);
}

/// A move where one folder holds a file that can't be copied (see
/// `a_file_that_cant_be_copied_fails_a_copy_at_once`): that row fails with the file's error
/// and its source stays whole; every other row moves.
#[test]
fn a_move_in_one_pool_keeps_the_source_of_a_row_that_failed() {
    // A short name: a socket's path must fit 104 bytes on macOS.
    let d = scratch("fsock");
    let (src, dst) = (d.join("s"), d.join("t"));
    std::fs::create_dir_all(&dst).unwrap();
    let mut sources = selection(&src);
    let stuck_dir = src.join("p");
    std::fs::create_dir(&stuck_dir).unwrap();
    for i in 0..10 {
        std::fs::write(stuck_dir.join(format!("g{i}.txt")), format!("g {i}")).unwrap();
    }
    let stuck = stuck_dir.join("f.txt");
    std::fs::write(&stuck, "x").unwrap();
    #[cfg(windows)]
    let held = {
        use std::os::windows::fs::OpenOptionsExt;
        std::fs::OpenOptions::new().read(true).share_mode(0).open(&stuck).unwrap()
    };
    #[cfg(unix)]
    let held = {
        std::fs::remove_file(&stuck).unwrap();
        std::os::unix::net::UnixListener::bind(&stuck).unwrap()
    };
    sources.push(stuck_dir.clone());
    let want: Vec<_> = sources[..sources.len() - 1].iter().map(|s| tree_of(s)).collect();
    let progs: Vec<Progress> = sources.iter().map(|_| Progress::new(None)).collect();
    let got = fresh(&sources, &progs.iter().collect::<Vec<_>>(), &dst, true);
    let last = sources.len() - 1;
    let err = got[last].as_ref().unwrap_err();
    assert_ne!(err, CANCELLED);
    assert!(err.starts_with(&tr!("ops.couldnt_move_name", name = "p")), "{err}");
    assert!(std::fs::symlink_metadata(&stuck).is_ok(), "the stuck file stays");
    for i in 0..10 {
        assert_eq!(std::fs::read_to_string(stuck_dir.join(format!("g{i}.txt"))).unwrap(), format!("g {i}"), "its source stays whole");
    }
    for (i, src) in sources[..last].iter().enumerate() {
        let to = dst.join(src.file_name().unwrap());
        assert_eq!(got[i], Ok(TransferOutcome::Moved { from: src.clone(), to: to.clone(), replaced: false }), "row {i}");
        assert!(tree_of(&to) == want[i], "row {i} arrived whole");
    }
    drop(held);
    let _ = std::fs::remove_dir_all(d);
}

/// A row cancelled before the call never makes its folder; one cancelled in the pool, as it
/// begins (its folders made, no file yet), ends cancelled with its folder gone. The others
/// copy whole.
#[test]
fn cancelled_rows_in_one_pool_leave_nothing() {
    let d = scratch("fresh-cancel");
    let (src, dst) = (d.join("src"), d.join("dst"));
    std::fs::create_dir_all(&dst).unwrap();
    let sources = selection(&src);
    // Row 0 cancels itself when it begins: a wake comes at once on `begin`.
    let me: Arc<std::sync::OnceLock<Arc<Progress>>> = Arc::default();
    let seen = me.clone();
    let quits = Arc::new(Progress::new(Some(Arc::new(move || {
        if let Some(p) = seen.get().filter(|p| !p.cancelled()) {
            p.cancel();
        }
    }))));
    let _ = me.set(quits.clone());
    let rest: Vec<Progress> = sources[1..].iter().map(|_| Progress::new(None)).collect();
    rest[0].cancel();
    let progs: Vec<&Progress> = std::iter::once(&*quits).chain(&rest).collect();
    let got = fresh(&sources, &progs, &dst, false);
    assert!(quits.cancelled(), "row 0 began and cancelled itself");
    for i in [0, 1] {
        assert_eq!(got[i], Err(CANCELLED.into()), "row {i}");
        assert!(!dst.join(sources[i].file_name().unwrap()).exists(), "row {i}'s folder isn't there");
    }
    for (i, src) in sources.iter().enumerate().skip(2) {
        let made = dst.join(src.file_name().unwrap());
        assert_eq!(got[i], Ok(TransferOutcome::Copied { made: made.clone(), replaced: false }), "row {i}");
        assert!(tree_of(&made) == tree_of(src), "row {i} arrived whole");
    }
    let _ = std::fs::remove_dir_all(d);
}

/// A pooled copy of many rows sharing a [`WakeGate`] throttles UI wakes across the batch
/// instead of waking once per row start and end, and lock-free `running_for` reports elapsed
/// time once begun.
#[test]
fn pooled_copy_throttles_wakes_and_tracks_running_for_lock_free() {
    use std::sync::atomic::AtomicUsize;
    let d = scratch("pool-wakes");
    let (src, dst) = (d.join("src"), d.join("dst"));
    std::fs::create_dir_all(&src).unwrap();
    std::fs::create_dir_all(&dst).unwrap();
    let mut sources = Vec::new();
    for i in 0..100 {
        let f = src.join(format!("w{i:03}.txt"));
        std::fs::write(&f, format!("wake {i}")).unwrap();
        sources.push(f);
    }
    let wakes = Arc::new(AtomicUsize::new(0));
    let wakes_c = wakes.clone();
    let wake: Arc<dyn Fn() + Send + Sync> = Arc::new(move || {
        wakes_c.fetch_add(1, Ordering::Relaxed);
    });
    let gate = Arc::new(WakeGate::default());
    let progs: Vec<Progress> = (0..sources.len()).map(|_| Progress::with_gate(Some(wake.clone()), Some(gate.clone()))).collect();
    assert!(progs[0].running_for().is_none(), "not started yet");
    let rows: Vec<(&Path, &Progress)> = sources.iter().map(PathBuf::as_path).zip(progs.iter()).collect();
    transfer_fresh(&rows, &dst, false, 4, &|i, res| {
        progs[i].end_pooled(res.map(|_| ()));
    });
    progs[0].wake_now();
    assert!(progs.iter().all(|p| p.stage() == Stage::Done));
    assert!(progs[0].running_for().is_some_and(|s| s >= 0.0));
    let n_wakes = wakes.load(Ordering::Relaxed);
    assert!((2..40).contains(&n_wakes), "100 pooled rows must not fire 200 unthrottled wakes, got {n_wakes}");
    let _ = std::fs::remove_dir_all(d);
}

#[test]
fn schedule_orders_largest_first_and_interleaves_uneven_folders() {
    let prog = Progress::new(None);
    // Single folder (mixed sizes): largest files must start first (LPT).
    let mixed: Vec<FileTask> = [4096u64, 64 << 20, 512, 16 << 20, 1 << 20]
        .into_iter()
        .enumerate()
        .map(|(i, sz)| FileTask { src: PathBuf::from(format!("s/{i}")), to: PathBuf::from(format!("d/{i}")), known_size: Some(sz), overwrite: false })
        .collect();
    let rows = [(&prog, mixed)];
    let order = schedule_files(&rows);
    let sizes: Vec<u64> = order.iter().map(|(_, t)| t.known_size.unwrap()).collect();
    assert_eq!(sizes, vec![64 << 20, 16 << 20, 1 << 20, 4096, 512], "LPT descending order");

    // Uneven folders: 1 folder of 500 files + 50 folders of 10 files (1,000 total).
    let mut uneven_rows: Vec<(&Progress, Vec<FileTask>)> = Vec::new();
    let big: Vec<FileTask> = (0..500)
        .map(|i| FileTask { src: PathBuf::from(format!("s/d000/f{i}")), to: PathBuf::from(format!("d/d000/f{i}")), known_size: Some(4096), overwrite: false })
        .collect();
    uneven_rows.push((&prog, big));
    for d in 1..=50 {
        let small: Vec<FileTask> = (0..10)
            .map(|i| FileTask { src: PathBuf::from(format!("s/d{d:03}/f{i}")), to: PathBuf::from(format!("d/d{d:03}/f{i}")), known_size: Some(4096), overwrite: false })
            .collect();
        uneven_rows.push((&prog, small));
    }
    let order = schedule_files(&uneven_rows);
    assert_eq!(order.len(), 1000);
    // No long burst of consecutive files in `d000` (must alternate smoothly, never stranding
    // 490 files of `d000` at the tail).
    let (mut run, mut max_run) = (0usize, 0usize);
    for &(r, _) in &order {
        if r == 0 {
            run += 1;
            max_run = max_run.max(run);
        } else {
            run = 0;
        }
    }
    assert!(max_run <= 2, "d000 must stay interleaved throughout, got max consecutive run {max_run}");
    // Both halves finish together: last 20 items still mix `d000` and small folders.
    let tail_big = order[980..].iter().filter(|&&(r, _)| r == 0).count();
    assert!((8..=12).contains(&tail_big), "tail should remain balanced, got {tail_big}/20 from d000");
}

#[test]
fn dest_names_bounded_gates_small_and_large_destinations() {
    let d = scratch("bounded-names");
    let (src, dst) = (d.join("src"), d.join("dst"));
    std::fs::create_dir_all(&src).unwrap();
    std::fs::create_dir_all(&dst).unwrap();

    // Fewer than 16 probes never scans `dst`.
    assert!(dest_names_bounded(&dst, 15).is_none());
    // >= 16 probes on an empty destination succeeds in one pass.
    assert_eq!(dest_names_bounded(&dst, 16).unwrap().len(), 0);

    // Destination exceeding `probe_count * 4` entries bails out to per-item `path_occupied`.
    for i in 0..70 {
        std::fs::write(dst.join(format!("e{i:03}.txt")), "x").unwrap();
    }
    assert!(dest_names_bounded(&dst, 16).is_none(), "70 entries > 16*4 must bail out");
    // Yet `split_rows` still classifies clashes accurately after bailout.
    let mut sources = Vec::new();
    for i in 0..20 {
        let p = src.join(format!("s{i:02}.txt"));
        std::fs::write(&p, "y").unwrap();
        sources.push(p);
    }
    let clash = src.join("e005.txt");
    std::fs::write(&clash, "y").unwrap();
    sources.push(clash);
    let (together, in_turn) = split_rows(&sources, &dst);
    assert_eq!(together.len(), 20);
    assert_eq!(in_turn, vec![20]);
    let _ = std::fs::remove_dir_all(d);
}

#[test]
fn gather_sets_known_size_for_regular_files_and_none_for_symlinks() {
    let d = scratch("gather-size");
    let (src, to) = (d.join("src"), d.join("dst"));
    std::fs::create_dir_all(&src).unwrap();
    std::fs::write(src.join("reg.bin"), vec![1u8; 1234]).unwrap();
    let target = d.join("target.bin");
    std::fs::write(&target, vec![2u8; 5678]).unwrap();
    let link = src.join("link.bin");
    let linked = {
        #[cfg(windows)]
        {
            std::os::windows::fs::symlink_file(&target, &link).is_ok()
        }
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(&target, &link).is_ok()
        }
    };
    let mut files = Vec::new();
    let mut total = 0u64;
    let mut made_dir = false;
    gather(&src, &to, &Progress::new(None), &mut files, &mut total, &mut made_dir, 2).unwrap();
    assert!(made_dir);
    let reg = files.iter().find(|f| f.src.ends_with("reg.bin")).unwrap();
    assert_eq!(reg.known_size, Some(1234));
    if linked {
        let sym = files.iter().find(|f| f.src.ends_with("link.bin")).unwrap();
        assert_eq!(sym.known_size, None, "symlinks must keep known_size=None so PART_FROM checks the target");
        assert_eq!(total, 1234 + 5678);
    } else {
        assert_eq!(total, 1234);
    }
    let _ = std::fs::remove_dir_all(d);
}

#[test]
fn parallel_gather_handles_nested_trees_and_cancel() {
    let d = scratch("par-gather");
    let src = d.join("src");
    for a in 0..8 {
        for b in 0..4 {
            let dir = src.join(format!("a{a}/b{b}"));
            std::fs::create_dir_all(&dir).unwrap();
            for f in 0..5 {
                std::fs::write(dir.join(format!("f{f}.txt")), vec![b'x'; 100]).unwrap();
            }
        }
    }
    let to = d.join("dst");
    let mut files = Vec::new();
    let mut total = 0u64;
    let mut made_dir = false;
    gather(&src, &to, &Progress::new(None), &mut files, &mut total, &mut made_dir, 4).unwrap();
    assert!(made_dir);
    assert_eq!(files.len(), 8 * 4 * 5);
    assert_eq!(total, (8 * 4 * 5 * 100) as u64);
    assert!(to.join("a7/b3").is_dir());

    // Pre-cancelled progress aborts immediately without creating `to2`.
    let prog = Progress::new(None);
    prog.cancel();
    let to2 = d.join("dst2");
    let mut files2 = Vec::new();
    let mut total2 = 0u64;
    let mut made2 = false;
    let err = gather(&src, &to2, &prog, &mut files2, &mut total2, &mut made2, 4).unwrap_err();
    assert_eq!(err.kind(), std::io::ErrorKind::Interrupted);
    assert!(!made2);
    assert!(!to2.exists());
    let _ = std::fs::remove_dir_all(d);
}

#[test]
fn parallel_merge_copies_fresh_and_resolves_conflicts_replace_skip_keep_both() {
    use crate::conflict::{Choice, Resolver};
    let d = scratch("par-merge-copy");
    let (src, dst) = (d.join("src"), d.join("dst"));
    std::fs::create_dir_all(src.join("existing_sub")).unwrap();
    std::fs::create_dir_all(src.join("fresh_sub/deep")).unwrap();
    std::fs::create_dir_all(dst.join("existing_sub")).unwrap();

    // 40 fresh files at root + existing_sub + fresh_sub, plus 10 conflicting files.
    for i in 0..20 {
        std::fs::write(src.join(format!("new_{i:02}.txt")), format!("new {i}")).unwrap();
        std::fs::write(src.join(format!("existing_sub/sub_{i:02}.txt")), format!("sub {i}")).unwrap();
        std::fs::write(src.join(format!("fresh_sub/deep/f_{i:02}.txt")), format!("deep {i}")).unwrap();
    }
    for i in 0..10 {
        std::fs::write(src.join(format!("clash_{i:02}.txt")), format!("src {i}")).unwrap();
        std::fs::write(dst.join(format!("clash_{i:02}.txt")), format!("dst {i}")).unwrap();
    }
    std::fs::write(dst.join("untouched.txt"), "keep").unwrap();

    // Replace: overwrites clashes via part files while copying all fresh files & subdirs.
    let mut kept = false;
    merge_local_dir_parallel(&src, &dst, false, &Progress::new(None), Some(&Resolver::fixed(Choice::Replace)), 4, &mut kept).unwrap();
    assert!(!kept);
    assert_eq!(std::fs::read_to_string(dst.join("untouched.txt")).unwrap(), "keep");
    for i in 0..20 {
        assert_eq!(std::fs::read_to_string(dst.join(format!("new_{i:02}.txt"))).unwrap(), format!("new {i}"));
        assert_eq!(std::fs::read_to_string(dst.join(format!("existing_sub/sub_{i:02}.txt"))).unwrap(), format!("sub {i}"));
        assert_eq!(std::fs::read_to_string(dst.join(format!("fresh_sub/deep/f_{i:02}.txt"))).unwrap(), format!("deep {i}"));
    }
    for i in 0..10 {
        assert_eq!(std::fs::read_to_string(dst.join(format!("clash_{i:02}.txt"))).unwrap(), format!("src {i}"));
    }

    // Skip: keeps existing destination content and marks `kept = true`.
    let dst_skip = d.join("dst-skip");
    std::fs::create_dir_all(dst_skip.join("existing_sub")).unwrap();
    std::fs::write(dst_skip.join("clash_00.txt"), "old-skip").unwrap();
    let mut kept_skip = false;
    merge_local_dir_parallel(&src, &dst_skip, false, &Progress::new(None), Some(&Resolver::fixed(Choice::Skip)), 4, &mut kept_skip).unwrap();
    assert!(kept_skip);
    assert_eq!(std::fs::read_to_string(dst_skip.join("clash_00.txt")).unwrap(), "old-skip");
    assert_eq!(std::fs::read_to_string(dst_skip.join("new_00.txt")).unwrap(), "new 0");

    // KeepBoth: numbers clashes without overwriting existing files.
    let dst_kb = d.join("dst-kb");
    std::fs::create_dir_all(dst_kb.join("existing_sub")).unwrap();
    std::fs::write(dst_kb.join("clash_00.txt"), "old-kb").unwrap();
    let mut kept_kb = false;
    merge_local_dir_parallel(&src, &dst_kb, false, &Progress::new(None), Some(&Resolver::fixed(Choice::KeepBoth)), 4, &mut kept_kb).unwrap();
    assert!(!kept_kb);
    assert_eq!(std::fs::read_to_string(dst_kb.join("clash_00.txt")).unwrap(), "old-kb");
    assert_eq!(std::fs::read_to_string(dst_kb.join("clash_00 (2).txt")).unwrap(), "src 0");
    let _ = std::fs::remove_dir_all(d);
}

#[test]
fn parallel_merge_move_keeps_source_on_skip_and_error_and_cleans_empty_dirs() {
    use crate::conflict::{Choice, Resolver};
    let d = scratch("par-merge-move");
    let (src, dst) = (d.join("src"), d.join("dst"));
    std::fs::create_dir_all(src.join("sub")).unwrap();
    std::fs::create_dir_all(src.join("fresh")).unwrap();
    std::fs::create_dir_all(dst.join("sub")).unwrap();
    std::fs::write(src.join("sub/go.txt"), "go").unwrap();
    std::fs::write(src.join("sub/skip.txt"), "src-skip").unwrap();
    std::fs::write(dst.join("sub/skip.txt"), "dst-skip").unwrap();
    std::fs::write(src.join("fresh/a.txt"), "a").unwrap();

    let mut kept = false;
    merge_local_dir_parallel(&src, &dst, true, &Progress::new(None), Some(&Resolver::fixed(Choice::Skip)), 4, &mut kept).unwrap();
    assert!(kept);
    assert_eq!(std::fs::read_to_string(dst.join("sub/go.txt")).unwrap(), "go");
    assert_eq!(std::fs::read_to_string(dst.join("fresh/a.txt")).unwrap(), "a");
    assert!(!src.join("sub/go.txt").exists(), "moved fresh file removed from source");
    assert!(!src.join("fresh").exists(), "moved fresh subdir removed from source");
    assert!(src.join("sub/skip.txt").exists(), "skipped file kept at source");

    // Error during parallel copy must keep ALL source files intact on Move.
    let (src2, dst2) = (d.join("s2"), d.join("t2"));
    std::fs::create_dir_all(&src2).unwrap();
    std::fs::create_dir_all(&dst2).unwrap();
    std::fs::write(src2.join("ok.txt"), "ok").unwrap();
    let stuck = src2.join("stuck.txt");
    std::fs::write(&stuck, "x").unwrap();
    #[cfg(windows)]
    let held = {
        use std::os::windows::fs::OpenOptionsExt;
        std::fs::OpenOptions::new().read(true).share_mode(0).open(&stuck).unwrap()
    };
    #[cfg(unix)]
    let held = {
        std::fs::remove_file(&stuck).unwrap();
        std::os::unix::net::UnixListener::bind(&stuck).unwrap()
    };
    let mut kept2 = false;
    let err = merge_local_dir_parallel(&src2, &dst2, true, &Progress::new(None), Some(&Resolver::fixed(Choice::Replace)), 4, &mut kept2).unwrap_err();
    assert_ne!(err, CANCELLED);
    assert!(src2.join("ok.txt").exists(), "failed parallel merge move must not delete sibling sources");
    drop(held);
    let _ = std::fs::remove_dir_all(d);
}

#[test]
fn parallel_merge_cancel_cleans_fresh_dirs_and_keeps_existing_destination() {
    use crate::conflict::{Choice, Resolver};
    let d = scratch("par-merge-cancel");
    let (src, dst) = (d.join("src"), d.join("dst"));
    std::fs::create_dir_all(src.join("new_dir")).unwrap();
    std::fs::create_dir_all(&dst).unwrap();
    std::fs::write(dst.join("existing.txt"), "keep-me").unwrap();
    std::fs::write(src.join("existing.txt"), "overwrite-me").unwrap();
    for i in 0..20 {
        std::fs::write(src.join(format!("new_dir/f{i:02}.txt")), vec![b'z'; 4096]).unwrap();
    }
    let prog = Progress::new(None);
    prog.cancel();
    let mut kept = false;
    let err = merge_local_dir_parallel(&src, &dst, true, &prog, Some(&Resolver::fixed(Choice::Replace)), 4, &mut kept).unwrap_err();
    assert_eq!(err, CANCELLED);
    assert_eq!(std::fs::read_to_string(dst.join("existing.txt")).unwrap(), "keep-me");
    assert!(!dst.join("new_dir").exists(), "cancelled merge must not leave fresh subdirs behind");
    assert!(src.join("new_dir/f00.txt").exists(), "cancelled merge move keeps source intact");
    let _ = std::fs::remove_dir_all(d);
}

#[test]
fn pooled_multi_folder_merge_shares_pool_and_honours_policy() {
    use crate::conflict::{Choice, Resolver};
    let d = scratch("pooled-merge");
    let (src, dst) = (d.join("src"), d.join("dst"));
    std::fs::create_dir_all(&src).unwrap();
    std::fs::create_dir_all(&dst).unwrap();
    let mut sources = Vec::new();
    for dir_i in 0..10 {
        let name = format!("d{dir_i:02}");
        let s = src.join(&name);
        let t = dst.join(&name);
        std::fs::create_dir_all(&s).unwrap();
        std::fs::create_dir_all(&t).unwrap();
        for f in 0..10 {
            std::fs::write(s.join(format!("f{f:02}.txt")), format!("src-{dir_i}-{f}")).unwrap();
        }
        std::fs::write(t.join("f00.txt"), format!("old-{dir_i}")).unwrap();
        sources.push(s);
    }
    // Also include one loose conflicting file that must stay in `rest`.
    std::fs::write(src.join("file.txt"), "src-file").unwrap();
    std::fs::write(dst.join("file.txt"), "dst-file").unwrap();
    sources.push(src.join("file.txt"));

    let (together, in_turn) = split_rows(&sources, &dst);
    assert!(together.is_empty());
    let (merges, rest) = split_merge_rows(&sources, &in_turn, &dst);
    assert_eq!(merges, (0..10).collect::<Vec<_>>());
    assert_eq!(rest, vec![10]);

    let progs: Vec<Progress> = merges.iter().map(|_| Progress::new(None)).collect();
    let rows: Vec<(&Path, &Progress)> = merges.iter().zip(&progs).map(|(&i, p)| (sources[i].as_path(), p)).collect();
    let outcomes: Mutex<Vec<(usize, Result<TransferOutcome, String>)>> = Mutex::default();
    transfer_merged(&rows, &dst, false, Some(&Resolver::fixed(Choice::Skip)), 4, &|k, r| {
        outcomes.lock().unwrap().push((k, r));
    });
    let outcomes = outcomes.into_inner().unwrap();
    assert_eq!(outcomes.len(), 10);
    assert!(outcomes.iter().all(|(_, r)| matches!(r, Ok(TransferOutcome::Merged))));
    for dir_i in 0..10 {
        let t = dst.join(format!("d{dir_i:02}"));
        assert_eq!(std::fs::read_to_string(t.join("f00.txt")).unwrap(), format!("old-{dir_i}"), "skipped file kept");
        for f in 1..10 {
            assert_eq!(std::fs::read_to_string(t.join(format!("f{f:02}.txt"))).unwrap(), format!("src-{dir_i}-{f}"));
        }
    }
    let _ = std::fs::remove_dir_all(d);
}

#[test]
fn transfer_local_honours_replace_skip_keep_both_and_newer() {
    use crate::conflict::{Choice, Resolver};
    use std::time::{Duration, SystemTime};

    let root = scratch("conflict");
    let src = root.join("src");
    let dst = root.join("dst");
    std::fs::create_dir_all(src.join("pasta")).unwrap();
    std::fs::create_dir_all(dst.join("pasta")).unwrap();

    let older = SystemTime::UNIX_EPOCH + Duration::from_secs(1_700_000_000);
    let newer = older + Duration::from_secs(60);
    let set_time = |p: &Path, t: SystemTime| {
        let f = std::fs::OpenOptions::new().write(true).open(p).unwrap();
        f.set_modified(t).unwrap();
    };

    // Replace overwrites destination content.
    std::fs::write(src.join("r.txt"), "novo").unwrap();
    std::fs::write(dst.join("r.txt"), "velho").unwrap();
    let out = transfer_local(&src.join("r.txt"), &dst, false, &Progress::new(None), Some(&Resolver::fixed(Choice::Replace))).unwrap();
    assert_eq!(out, TransferOutcome::Copied { made: dst.join("r.txt"), replaced: true });
    assert_eq!(std::fs::read_to_string(dst.join("r.txt")).unwrap(), "novo");

    // Skip keeps destination intact and marks Progress as Skipped.
    std::fs::write(src.join("s.txt"), "novo").unwrap();
    std::fs::write(dst.join("s.txt"), "velho").unwrap();
    let prog = Progress::new(None);
    let out = transfer_local(&src.join("s.txt"), &dst, true, &prog, Some(&Resolver::fixed(Choice::Skip))).unwrap();
    assert_eq!(out, TransferOutcome::Skipped);
    assert_eq!(prog.stage(), Stage::Skipped);
    assert_eq!(std::fs::read_to_string(dst.join("s.txt")).unwrap(), "velho");
    assert!(src.join("s.txt").exists(), "skipped move must keep source");

    // KeepBoth creates numbered copy without touching existing destination.
    std::fs::write(src.join("k.txt"), "novo").unwrap();
    std::fs::write(dst.join("k.txt"), "velho").unwrap();
    let out = transfer_local(&src.join("k.txt"), &dst, false, &Progress::new(None), Some(&Resolver::fixed(Choice::KeepBoth))).unwrap();
    assert_eq!(out, TransferOutcome::Copied { made: dst.join("k (2).txt"), replaced: false });
    assert_eq!(std::fs::read_to_string(dst.join("k.txt")).unwrap(), "velho");
    assert_eq!(std::fs::read_to_string(dst.join("k (2).txt")).unwrap(), "novo");

    // ReplaceNewer replaces only when source is newer.
    std::fs::write(src.join("n1.txt"), "mais-novo").unwrap();
    std::fs::write(dst.join("n1.txt"), "antigo").unwrap();
    set_time(&src.join("n1.txt"), newer);
    set_time(&dst.join("n1.txt"), older);
    let out = transfer_local(&src.join("n1.txt"), &dst, false, &Progress::new(None), Some(&Resolver::fixed(Choice::ReplaceNewer))).unwrap();
    assert_eq!(out, TransferOutcome::Copied { made: dst.join("n1.txt"), replaced: true });
    assert_eq!(std::fs::read_to_string(dst.join("n1.txt")).unwrap(), "mais-novo");

    std::fs::write(src.join("n2.txt"), "antigo-src").unwrap();
    std::fs::write(dst.join("n2.txt"), "mais-novo-dst").unwrap();
    set_time(&src.join("n2.txt"), older);
    set_time(&dst.join("n2.txt"), newer);
    let out = transfer_local(&src.join("n2.txt"), &dst, false, &Progress::new(None), Some(&Resolver::fixed(Choice::ReplaceNewer))).unwrap();
    assert_eq!(out, TransferOutcome::Skipped);
    assert_eq!(std::fs::read_to_string(dst.join("n2.txt")).unwrap(), "mais-novo-dst");

    // Folder merge keeps existing untouched files and resolves inner collisions.
    std::fs::write(dst.join("pasta/fica.txt"), "intacto").unwrap();
    std::fs::write(dst.join("pasta/colide.txt"), "destino").unwrap();
    std::fs::write(src.join("pasta/colide.txt"), "origem").unwrap();
    std::fs::write(src.join("pasta/novo.txt"), "novo").unwrap();
    let out = transfer_local(&src.join("pasta"), &dst, false, &Progress::new(None), Some(&Resolver::fixed(Choice::Skip))).unwrap();
    assert_eq!(out, TransferOutcome::Merged);
    assert_eq!(std::fs::read_to_string(dst.join("pasta/fica.txt")).unwrap(), "intacto");
    assert_eq!(std::fs::read_to_string(dst.join("pasta/colide.txt")).unwrap(), "destino");
    assert_eq!(std::fs::read_to_string(dst.join("pasta/novo.txt")).unwrap(), "novo");

    // Same-folder copy auto-renames without prompting.
    let out = transfer_local(&dst.join("r.txt"), &dst, false, &Progress::new(None), Some(&Resolver::fixed(Choice::Skip))).unwrap();
    assert_eq!(out, TransferOutcome::Copied { made: dst.join("r - Cópia.txt"), replaced: false });

    let _ = std::fs::remove_dir_all(root);
}

#[cfg(target_os = "macos")]
#[test]
fn trash_context_uses_ns_file_manager_on_macos() {
    use trash::macos::{DeleteMethod, TrashContextExtMacos};
    assert!(matches!(trash_context().delete_method(), DeleteMethod::NsFileManager));
}

#[test]
fn new_file_creates_atomically_and_rejects_reserved_or_existing() {
    let d = scratch("new-file");
    let created = new_file(&d, "notas.txt").unwrap();
    assert_eq!(created, d.join("notas.txt"));
    assert_eq!(std::fs::metadata(&created).unwrap().len(), 0);
    // Dotfiles like `.gitignore` are valid file names.
    assert!(new_file(&d, ".gitignore").unwrap().is_file());
    // Existing file is never overwritten or truncated.
    std::fs::write(&created, "keep-me").unwrap();
    assert!(new_file(&d, "notas.txt").is_err());
    assert_eq!(std::fs::read_to_string(&created).unwrap(), "keep-me");
    // Invalid characters, trailing dots/spaces, and Windows reserved device names are refused.
    for bad in ["", "   ", ".", "..", "a/b", r"a\b", "a:b", "foo.", "foo ", "CON", "con.txt", "LPT1", "com9.log", "NUL"] {
        assert!(new_file(&d, bad).is_err(), "expected {bad:?} to be rejected");
    }
    assert!(new_file(&d, "Console.txt").is_ok());
    let _ = std::fs::remove_dir_all(d);
}

#[test]
fn terminal_command_builders_skip_cmd_on_unc_and_respect_platforms() {
    let local = Path::new(if cfg!(windows) { r"C:\Users\Ana" } else { "/tmp/ana" });
    let win_local = windows_terminal_commands(local);
    assert_eq!(win_local[0].program, "wt.exe");
    assert_eq!(win_local[0].args, vec![std::ffi::OsString::from("-d"), local.as_os_str().to_os_string()]);
    assert!(win_local.iter().any(|c| c.program == "cmd.exe"));
    assert!(win_local.iter().all(|c| c.program == "wt.exe" || c.current_dir.as_deref() == Some(local)));

    // `std::path::Path` only parses `\\server\share\...` UNC prefixes on Windows.
    if cfg!(windows) {
        let unc = Path::new(r"\\wsl.localhost\Ubuntu\home");
        let win_unc = windows_terminal_commands(unc);
        assert_eq!(win_unc[0].program, "wt.exe");
        assert!(win_unc.iter().any(|c| c.program == "pwsh.exe"));
        assert!(!win_unc.iter().any(|c| c.program == "cmd.exe"), "cmd.exe must be skipped on UNC paths");
    }

    let mac = macos_terminal_commands(local);
    assert_eq!(mac.len(), 1);
    assert_eq!(mac[0].program, "open");
    assert_eq!(mac[0].args, vec![std::ffi::OsString::from("-a"), std::ffi::OsString::from("Terminal"), local.as_os_str().to_os_string()]);

    let linux = linux_terminal_commands(local, Some("wezterm"));
    assert_eq!(linux[0].program, "wezterm");
    assert_eq!(linux[0].current_dir.as_deref(), Some(local));
    assert!(linux.iter().any(|c| c.program == "x-terminal-emulator"));
    assert!(linux.iter().any(|c| c.program == "xterm"));
}

#[test]
fn reveal_command_builders_format_platform_args_without_quotes() {
    let item = Path::new(if cfg!(windows) { r"C:\My Docs\report final.pdf" } else { "/tmp/My Docs/report final.pdf" });
    let win = windows_reveal_command(item);
    assert_eq!(win.program, "explorer.exe");
    assert_eq!(win.args.len(), 1);
    let win_arg = win.args[0].to_string_lossy();
    assert!(win_arg.starts_with("/select,"));
    assert!(!win_arg.contains('"'), "must not embed literal quotes in /select arg: {win_arg}");
    assert!(win_arg.ends_with("report final.pdf"));

    let root = Path::new(if cfg!(windows) { r"C:\" } else { "/" });
    let win_root = windows_reveal_command(root);
    assert_eq!(win_root.args, vec![root.as_os_str().to_os_string()]);

    let mac = macos_reveal_command(item);
    assert_eq!(mac.program, "open");
    assert_eq!(mac.args, vec![std::ffi::OsString::from("-R"), item.as_os_str().to_os_string()]);

    let dbus = linux_reveal_command(Path::new("/tmp/My Docs/report final.pdf"));
    assert_eq!(dbus.program, "dbus-send");
    assert!(dbus.args.iter().any(|a| a == "org.freedesktop.FileManager1.ShowItems"));
    assert!(dbus.args.iter().any(|a| a == "array:string:file:///tmp/My%20Docs/report%20final.pdf"));
}

#[cfg(not(windows))]
#[test]
fn an_opener_that_fails_is_told_and_no_opener_is_left_behind() {
    let run = |script: &str| {
        let child = std::process::Command::new("sh").args(["-c", script]).spawn().unwrap();
        let pid = child.id().to_string();
        let (tell, told) = std::sync::mpsc::channel();
        watch_opener(child, move || tell.send(()).unwrap());
        // The sender goes with the thread, so this answers once the opener was waited for.
        let failed = told.recv_timeout(std::time::Duration::from_secs(20));
        assert_ne!(failed, Err(std::sync::mpsc::RecvTimeoutError::Timeout), "{script}: never waited for");
        let left = std::process::Command::new("ps").args(["-p", &pid]).output().unwrap().status.success();
        assert!(!left, "{script}: process {pid} is still there");
        failed.is_ok()
    };
    assert!(run("exit 3"));
    assert!(!run("exit 0"));
    assert!(!run("sleep 5.5; exit 1"));
}

#[cfg(all(unix, not(target_os = "macos")))]
#[test]
fn a_slow_file_manager_doesnt_hold_the_caller() {
    let d = scratch("slow-reveal");
    let (go, answered) = (d.join("go"), d.join("answered"));
    let ask = CommandSpec {
        program: "sh".into(),
        args: vec![
            "-c".into(),
            "for _ in $(seq 200); do [ -e \"$0\" ] && break; sleep 0.05; done; touch \"$1\"".into(),
            go.clone().into(),
            answered.clone().into(),
        ],
        current_dir: None,
        new_console: false,
    };
    ask_to_reveal(ask, d.clone());
    assert!(!answered.exists(), "waited for the answer");
    std::fs::write(&go, b"").unwrap();
    let until = Instant::now() + std::time::Duration::from_secs(20);
    while !answered.exists() && Instant::now() < until {
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    assert!(answered.exists(), "never asked");
    let _ = std::fs::remove_dir_all(d);
}

#[test]
fn copy_with_offline_retry_rewinds_bytes_removes_part_and_retries_across_pause() {
    let dir = scratch("copy-retry-pause");
    let part = dir.join("dest.bin.openexplorer-part");
    let prog = Progress::new(None);
    prog.begin();
    prog.add_bytes(100);
    let mut attempts = 0usize;
    let res = copy::copy_with_offline_retry(&prog, None, &part, |added| {
        attempts += 1;
        if attempts == 1 {
            std::fs::write(&part, b"partial").unwrap();
            prog.add_bytes(50);
            *added += 50;
            // Simulate a sibling thread in a multi-file copy adding bytes concurrently.
            prog.add_bytes(777);
            assert!(prog.pause_offline());
            assert!(prog.resume_offline());
            Err(std::io::Error::new(std::io::ErrorKind::BrokenPipe, "network dropped"))
        } else {
            assert!(!part.exists(), "stale part file must be removed after reconnect before retry");
            assert_eq!(prog.bytes.load(std::sync::atomic::Ordering::Relaxed), 877, "only this attempt's 50 bytes must rewind, preserving sibling's 777");
            prog.add_bytes(200);
            *added += 200;
            Ok(())
        }
    });
    assert!(res.is_ok());
    assert_eq!(attempts, 2);
    assert_eq!(prog.bytes.load(std::sync::atomic::Ordering::Relaxed), 1077);

    // AlreadyExists must NOT retry even across a pause transition.
    let mut ae_attempts = 0usize;
    let ae = copy::copy_with_offline_retry(&prog, None, &part, |_| {
        ae_attempts += 1;
        assert!(prog.pause_offline());
        assert!(prog.resume_offline());
        Err(std::io::Error::from(std::io::ErrorKind::AlreadyExists))
    });
    assert_eq!(ae.unwrap_err().kind(), std::io::ErrorKind::AlreadyExists);
    assert_eq!(ae_attempts, 1);

    let _ = std::fs::remove_dir_all(dir);
}
