use std::path::Path;

use openexplorer_remote::Brand;
use rune::TextEdit;

use crate::conflict::{self, Resolver};
use crate::ops::{Progress, Stage};
use crate::transfers::{self, Op};

use super::*;

/// A transfer's row names a server's file with the system's separator: `\` only on Windows.
#[test]
fn a_transfer_row_names_a_server_file_with_the_system_separator() {
    let server = Server { id: "nas".into(), name: "NAS".into(), protocol: Protocol::Dav, brand: None, host: "127.0.0.1".into(), port: 8080, user: String::new(), root: "/".into(), key: None, host_key: None, cert: None, connections: 4, implicit: false, base_id: String::new(), base_path: Vec::new(), base: None };
    let loc = Location::Server { server: Box::new(server), path: vec!["Fotos".into()], find: None };
    let text = end(&loc, Some("praia.jpg")).text;
    let sep = if cfg!(windows) { "\\" } else { "/" };
    assert!(text.starts_with(&format!("NAS{sep}Fotos{sep}praia.jpg [")), "{text}");
    assert_eq!(child_place("NAS", "Fotos"), format!("NAS{sep}Fotos"));
}

/// A connection whose transfers report the counts given, in turn: a count that goes back
/// is what a service sending a part again reports (OneDrive's upload session past 4 MiB).
pub(crate) struct Resends(pub Vec<u64>);

impl Resends {
    fn report(&self, progress: remote::Progress) -> remote::Result<()> {
        for &n in &self.0 {
            if !progress(n) {
                return Err(CANCELLED.into());
            }
        }
        Ok(())
    }
}

impl Conn for Resends {
    fn list(&mut self, _: &str) -> remote::Result<Vec<Item>> {
        Ok(Vec::new())
    }
    fn stat(&mut self, _: &str) -> remote::Result<Option<Item>> {
        Ok(None)
    }
    fn mkdir(&mut self, _: &str) -> remote::Result<()> {
        Ok(())
    }
    fn rename(&mut self, _: &str, _: &str) -> remote::Result<()> {
        Ok(())
    }
    fn remove_file(&mut self, _: &str) -> remote::Result<()> {
        Ok(())
    }
    fn remove_dir(&mut self, _: &str) -> remote::Result<()> {
        Ok(())
    }
    fn download(&mut self, _: &str, _: &mut dyn std::io::Write, progress: remote::Progress) -> remote::Result<()> {
        self.report(progress)
    }
    fn upload(&mut self, _: &str, _: &mut dyn std::io::Read, _: u64, progress: remote::Progress) -> remote::Result<()> {
        self.report(progress)
    }
    fn home(&mut self) -> remote::Result<String> {
        Ok("/".into())
    }
    fn is_link(&mut self, _: &str) -> remote::Result<bool> {
        Ok(false)
    }
    fn alive(&mut self) -> bool {
        true
    }
}

/// A transfer whose count goes back (a part sent again) neither wraps the queue's bytes
/// around nor counts the part twice: the row ends at the file's size.
#[test]
fn a_count_that_goes_back_neither_wraps_nor_counts_twice() {
    let dir = std::env::temp_dir().join(format!("oe-servers-resend-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let local = dir.join("x.bin");
    std::fs::write(&local, [0u8; 30]).unwrap();
    let server = Server { id: "s".into(), name: "S".into(), protocol: Protocol::Dav, brand: None, host: "127.0.0.1".into(), port: 8080, user: String::new(), root: "/".into(), key: None, host_key: None, cert: None, connections: 1, implicit: false, base_id: String::new(), base_path: Vec::new(), base: None };
    let p = Progress::new(None);
    send(&mut Resends(vec![10, 20, 5, 30]), &server, &local, "/x.bin", false, "", &Resolver::fixed(conflict::Choice::Replace), &mut false, &mut false, &p).unwrap();
    assert_eq!(p.bytes.load(Ordering::Relaxed), 30);
    let p = Progress::new(None);
    fetch(&mut Resends(vec![10, 20, 5, 30]), &server, "/x.bin", false, None, &dir.join("y.bin"), true, &mut false, "", None, &mut false, false, &p, 0).unwrap();
    assert_eq!(p.bytes.load(Ordering::Relaxed), 30);
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn cancelled_folder_upload_keeps_completed_files_and_removes_empty_folder() {
    struct CancelOn {
        cancel_after: usize,
        uploaded: Vec<String>,
        removed_files: Vec<String>,
        removed_dirs: Vec<String>,
        progress: Option<Arc<Progress>>,
    }
    impl Conn for CancelOn {
        fn list(&mut self, _: &str) -> remote::Result<Vec<Item>> {
            Ok(Vec::new())
        }
        fn stat(&mut self, _: &str) -> remote::Result<Option<Item>> {
            Ok(None)
        }
        fn mkdir(&mut self, _: &str) -> remote::Result<()> {
            Ok(())
        }
        fn rename(&mut self, _: &str, _: &str) -> remote::Result<()> {
            Ok(())
        }
        fn remove_file(&mut self, path: &str) -> remote::Result<()> {
            self.removed_files.push(path.into());
            Ok(())
        }
        fn remove_dir(&mut self, path: &str) -> remote::Result<()> {
            self.removed_dirs.push(path.into());
            Ok(())
        }
        fn download(&mut self, _: &str, _: &mut dyn std::io::Write, _: remote::Progress) -> remote::Result<()> {
            Ok(())
        }
        fn upload(&mut self, path: &str, _: &mut dyn std::io::Read, _: u64, _: remote::Progress) -> remote::Result<()> {
            self.uploaded.push(path.into());
            if self.uploaded.len() > self.cancel_after {
                if let Some(p) = &self.progress {
                    p.cancel();
                }
                return Err(remote::CANCELLED.into());
            }
            Ok(())
        }
        fn home(&mut self) -> remote::Result<String> {
            Ok("/".into())
        }
        fn is_link(&mut self, _: &str) -> remote::Result<bool> {
            Ok(false)
        }
        fn alive(&mut self) -> bool {
            true
        }
    }

    let dir = std::env::temp_dir().join(format!("oe-servers-cancel-folder-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("a.bin"), b"1").unwrap();
    std::fs::write(dir.join("b.bin"), b"2").unwrap();
    let server = Server { id: "s".into(), name: "S".into(), protocol: Protocol::Dav, brand: None, host: "127.0.0.1".into(), port: 8080, user: String::new(), root: "/".into(), key: None, host_key: None, cert: None, connections: 1, implicit: false, base_id: String::new(), base_path: Vec::new(), base: None };
    let resolver = Resolver::fixed(conflict::Choice::Replace);

    // First file uploads, second cancels: folder and completed file stay, only the cancelled file is removed.
    let p = Arc::new(Progress::new(None));
    let mut conn = CancelOn { cancel_after: 1, uploaded: Vec::new(), removed_files: Vec::new(), removed_dirs: Vec::new(), progress: Some(Arc::clone(&p)) };
    let mut wrote = false;
    let res = send(&mut conn, &server, &dir, "/to", false, "", &resolver, &mut false, &mut wrote, &p);
    assert_eq!(res, Err(CANCELLED.into()));
    assert!(wrote);
    assert_eq!(conn.uploaded.len(), 2);
    assert_eq!(conn.removed_files, [conn.uploaded[1].clone()]);
    assert!(conn.removed_dirs.is_empty());

    // First file cancels before anything finishes: empty folder is removed.
    let p = Arc::new(Progress::new(None));
    let mut conn = CancelOn { cancel_after: 0, uploaded: Vec::new(), removed_files: Vec::new(), removed_dirs: Vec::new(), progress: Some(Arc::clone(&p)) };
    let mut wrote = false;
    let res = send(&mut conn, &server, &dir, "/to", false, "", &resolver, &mut false, &mut wrote, &p);
    assert_eq!(res, Err(CANCELLED.into()));
    assert!(!wrote);
    assert_eq!(conn.removed_files, [conn.uploaded[0].clone()]);
    assert_eq!(conn.removed_dirs, ["/to"]);

    let _ = std::fs::remove_dir_all(dir);
}

/// `fetch` passes the `segmented` setting through to `Conn::download_file` with a file handle
/// opened read+write so providers can read back written bytes to verify hashes.
#[test]
fn fetch_passes_segmented_and_read_write_file() {
    use std::io::{Read, Seek, SeekFrom, Write};

    struct RecordDownload {
        body: &'static [u8],
        seen: Vec<(String, bool, Vec<u8>)>,
    }
    impl Conn for RecordDownload {
        fn list(&mut self, _: &str) -> remote::Result<Vec<Item>> {
            Ok(Vec::new())
        }
        fn stat(&mut self, _: &str) -> remote::Result<Option<Item>> {
            Ok(None)
        }
        fn mkdir(&mut self, _: &str) -> remote::Result<()> {
            Ok(())
        }
        fn rename(&mut self, _: &str, _: &str) -> remote::Result<()> {
            Ok(())
        }
        fn remove_file(&mut self, _: &str) -> remote::Result<()> {
            Ok(())
        }
        fn remove_dir(&mut self, _: &str) -> remote::Result<()> {
            Ok(())
        }
        fn download(&mut self, _: &str, _: &mut dyn std::io::Write, _: remote::Progress) -> remote::Result<()> {
            Err("unexpected fallback to download".into())
        }
        fn download_file(&mut self, path: &str, mut file: &std::fs::File, segmented: bool, progress: remote::Progress) -> remote::Result<()> {
            file.write_all(self.body).map_err(|e| e.to_string())?;
            file.seek(SeekFrom::Start(0)).map_err(|e| e.to_string())?;
            let mut back = Vec::new();
            file.read_to_end(&mut back).map_err(|e| e.to_string())?;
            assert!(progress(self.body.len() as u64));
            self.seen.push((path.into(), segmented, back));
            Ok(())
        }
        fn upload(&mut self, _: &str, _: &mut dyn std::io::Read, _: u64, _: remote::Progress) -> remote::Result<()> {
            Ok(())
        }
        fn home(&mut self) -> remote::Result<String> {
            Ok("/".into())
        }
        fn is_link(&mut self, _: &str) -> remote::Result<bool> {
            Ok(false)
        }
        fn alive(&mut self) -> bool {
            true
        }
    }

    let dir = std::env::temp_dir().join(format!("oe-servers-segmented-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let server = Server { id: "s".into(), name: "S".into(), protocol: Protocol::Dav, brand: None, host: "127.0.0.1".into(), port: 8080, user: String::new(), root: "/".into(), key: None, host_key: None, cert: None, connections: 1, implicit: false, base_id: String::new(), base_path: Vec::new(), base: None };
    let mut conn = RecordDownload { body: b"verified-bytes", seen: Vec::new() };
    for (name, segmented) in [("on.bin", true), ("off.bin", false)] {
        let p = Progress::new(None);
        let dst = dir.join(name);
        fetch(&mut conn, &server, &format!("/{name}"), false, None, &dst, true, &mut false, "", None, &mut false, segmented, &p, 0).unwrap();
        assert_eq!(std::fs::read(&dst).unwrap(), b"verified-bytes");
        assert_eq!(p.bytes.load(Ordering::Relaxed), b"verified-bytes".len() as u64);
    }
    assert_eq!(
        conn.seen,
        vec![
            ("/on.bin".into(), true, b"verified-bytes".to_vec()),
            ("/off.bin".into(), false, b"verified-bytes".to_vec()),
        ]
    );
    let _ = std::fs::remove_dir_all(dir);
}

/// A sleep between rows or during one: the worker goes on over a new connection, and a row
/// cut by it goes again, once, where that's safe; elsewhere it fails as it would. A row that
/// failed on a connection that still answers keeps that connection.
#[test]
fn after_a_sleep_a_worker_takes_a_new_connection_and_sends_a_cut_file_again() {
    use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering::SeqCst};
    let mut list = Vec::new();
    let end = || transfers::End::local(Path::new(r"C:\x"));
    let batch = transfers::queue(&mut list, None, Op::Upload, (0..5).map(|_| (end(), end())));
    let (wakes, logins) = (AtomicU64::new(0), AtomicUsize::new(0));
    let ran = std::sync::Mutex::new(Vec::new());
    let lease = |work: &mut dyn FnMut(&mut dyn Conn) -> Result<bool, String>| {
        logins.fetch_add(1, SeqCst);
        work(&mut Resends(Vec::new()))
    };
    let step = |_: &mut dyn Conn, _: &(), rows: &[(usize, &Progress)], _: &dyn Fn()| -> Vec<Result<(), String>> {
        rows.iter()
            .map(|(i, p)| {
                let login = logins.load(SeqCst);
                ran.lock().unwrap().push((*i, login));
                // Going again, it starts from nothing: what the first try sent isn't counted twice.
                assert_eq!(p.bytes.load(SeqCst), 0, "row {i}");
                p.add_bytes(10);
                match (*i, login) {
                    // Came through a sleep: the next row goes over a new connection.
                    (0, _) => {
                        wakes.fetch_add(1, SeqCst);
                        Ok(())
                    }
                    // Cut by one: sent again over the next connection, where it arrives.
                    (1, 2) | (2, 3) => {
                        wakes.fetch_add(1, SeqCst);
                        Err("the connection was reset".into())
                    }
                    (3, _) => Err("permission denied".into()),
                    _ => Ok(()),
                }
            })
            .collect()
    };
    let slots = std::sync::Arc::new(crate::work::Slots::new(1));
    let ticket = slots.register();
    let next = std::sync::atomic::AtomicUsize::new(0);
    let held_count = std::sync::atomic::AtomicUsize::new(0);
    // Row 2 isn't safe to do twice.
    worker(&lease, &|| wakes.load(SeqCst), &|_| false, &ticket, &batch, &next, &[], &held_count, &(), &|_, _| false, &|_, i| i != 2, &step).unwrap();
    assert_eq!(*ran.lock().unwrap(), [(0, 1), (1, 2), (1, 3), (2, 3), (3, 4), (4, 4)]);
    let stages: Vec<Stage> = batch.rows().iter().map(|p| p.stage()).collect();
    assert_eq!(stages, [Stage::Done, Stage::Done, Stage::Failed, Stage::Failed, Stage::Done]);
    assert_eq!(batch.rows()[2].error(), "the connection was reset");
}

/// Just after a wake the network may not be back: logging in again is tried while patience
/// lasts, and the cut row goes once it works. Past it, the rows held end with why; and no
/// longer once every row was cancelled meanwhile.
#[test]
fn after_a_wake_logging_in_is_tried_again_while_the_network_comes_back() {
    use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering::SeqCst};
    for (patient, cancel) in [(true, false), (false, false), (true, true)] {
        let mut list = Vec::new();
        let end = || transfers::End::local(Path::new(r"C:\x"));
        let batch = transfers::queue(&mut list, None, Op::Download, (0..2).map(|_| (end(), end())));
        let (wakes, attempts) = (AtomicU64::new(0), AtomicUsize::new(0));
        let lease = |work: &mut dyn FnMut(&mut dyn Conn) -> Result<bool, String>| {
            let n = attempts.fetch_add(1, SeqCst) + 1;
            // The first works; the next two, right after the wake, don't.
            if n == 2 || n == 3 {
                return Err("no network".to_string());
            }
            work(&mut Resends(Vec::new()))
        };
        let step = |_: &mut dyn Conn, _: &(), rows: &[(usize, &Progress)], _: &dyn Fn()| -> Vec<Result<(), String>> {
            rows.iter()
                .map(|(i, _)| {
                    if *i == 0 && attempts.load(SeqCst) == 1 {
                        wakes.fetch_add(1, SeqCst);
                        return Err("the connection was reset".into());
                    }
                    Ok(())
                })
                .collect()
        };
        let tried = AtomicUsize::new(0);
        let patience = |n: u32| {
            tried.store(n as usize, SeqCst);
            if cancel {
                batch.rows().iter().for_each(|p| p.cancel());
            }
            patient && n <= 5
        };
        let (slots, next, held_count) = (std::sync::Arc::new(crate::work::Slots::new(1)), std::sync::atomic::AtomicUsize::new(0), std::sync::atomic::AtomicUsize::new(0));
        let ticket = slots.register();
        let done = worker(&lease, &|| wakes.load(SeqCst), &patience, &ticket, &batch, &next, &[], &held_count, &(), &|_, _| false, &|_, _| true, &step);
        let stages: Vec<Stage> = batch.rows().iter().map(|p| p.stage()).collect();
        if cancel {
            assert_eq!(done, Err("no network".to_string()));
            assert_eq!(tried.load(SeqCst), 1, "not tried again once all was cancelled");
            assert_eq!(stages[0], Stage::Cancelled);
        } else if patient {
            assert_eq!(done, Ok(()));
            assert_eq!((attempts.load(SeqCst), tried.load(SeqCst)), (4, 2));
            assert_eq!(stages, [Stage::Done, Stage::Done]);
        } else {
            assert_eq!(done, Err("no network".to_string()));
            assert_eq!(stages[0], Stage::Failed);
            assert_eq!(batch.rows()[0].error(), "no network");
            // Never taken: left to the other workers, or to the batch's end.
            assert_eq!(stages[1], Stage::Waiting);
        }
    }
}

fn server(protocol: Protocol, host: &str, root: &str) -> Server {
    Server { id: format!("{host}{root}"), name: host.into(), protocol, brand: None, host: host.into(), port: protocol.default_port(), user: "ana".into(), root: root.into(), key: None, host_key: None, cert: None, connections: 4, implicit: false, base_id: String::new(), base_path: Vec::new(), base: None }
}

/// A server edited into one of another kind, by an address pasted over the old one, is in one
/// list only: in both, it would come back after being removed.
#[test]
fn a_server_edited_into_a_shared_folder_changes_lists() {
    let dir = std::env::temp_dir().join(format!("oe-servers-kind-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let nas = server(Protocol::Sftp, "nas", "/");
    let shared = Server { protocol: Protocol::Smb, port: 445, root: "/Fotos".into(), ..nas.clone() };
    let mut s = crate::init();
    s.cache = crate::cache::Cache::memory_only();
    s.servers.store = Store::at(dir.join("servers.json"));
    s.servers.store.save(nas.clone(), None).unwrap();
    s.servers.list = vec![nas.clone()];
    for (from, to) in [(&nas, &shared), (&shared, &nas)] {
        let mut f = Form::of(from);
        f.checking = Some(7);
        s.account_form = Some(Box::new(f));
        checked(&mut s, 7, Ok(to.clone()), None);
        assert_eq!(s.servers.store_of(to).servers(), std::slice::from_ref(to));
        assert!(s.servers.store_of(from).servers().is_empty());
        assert_eq!(s.servers.list, std::slice::from_ref(to));
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// An encrypted folder is saved to and removed from `crypt.json` alone, `servers.json` left
/// as it was. It's listed with the server it's kept on, takes that server's edits, and goes
/// with it, password and all.
#[test]
fn encrypted_folders_live_in_a_list_of_their_own() {
    let dir = std::env::temp_dir().join(format!("oe-servers-crypt-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let nas = Server { id: format!("teste-base-{}", std::process::id()), name: "NAS".into(), ..server(Protocol::Sftp, "nas", "/") };
    let cofre = Server { id: format!("teste-cofre-{}", std::process::id()), name: "Cofre".into(), protocol: Protocol::Crypt, base_id: nas.id.clone(), base_path: vec!["Cofre".into()], ..server(Protocol::Sftp, "", "/") };
    let mut s = crate::init();
    s.cache = crate::cache::Cache::memory_only();
    s.servers.store = Store::at(dir.join("servers.json"));
    s.servers.store.save(nas.clone(), None).unwrap();
    let servers_json = || std::fs::read(dir.join("servers.json")).unwrap();
    let before = servers_json();
    s.servers.store_of(&cofre).save(cofre.clone(), None).unwrap();
    assert_eq!(servers_json(), before);
    assert_eq!(crypt_store(&s.servers.store).servers(), std::slice::from_ref(&cofre));

    let found = encrypted_folders(&s.servers.store, std::slice::from_ref(&nas));
    assert_eq!(found[0].base.as_deref(), Some(&nas));
    assert_eq!(Provider::of_server(&found[0]), Provider::Sftp);
    assert_eq!(encrypted_folders(&s.servers.store, &[])[0].base, None);

    // The server it's kept on, edited: the folder takes it as it now is.
    s.servers.list = vec![nas.clone(), found[0].clone()];
    s.servers.list[0].host = "nas2".into();
    rebase(&mut s, &nas.id);
    assert_eq!(s.servers.list[1].base.as_ref().map(|b| b.host.as_str()), Some("nas2"));

    // The account form doesn't open on it.
    ask_edit(&mut s, &cofre.id);
    assert!(s.account_form.is_none());

    // Removed: its entry goes from `crypt.json` only.
    remove(&mut s, &cofre.id);
    assert!(crypt_store(&s.servers.store).servers().is_empty());
    assert_eq!(servers_json(), before);
    assert_eq!(s.servers.list.len(), 1);

    // The server it's kept on removed: the folder's entry and password go too, and a pane in
    // it goes home.
    s.servers.store_of(&cofre).save(cofre.clone(), None).unwrap();
    remote::store::hold(&cofre.id, "s3nha");
    s.servers.list.push(found[0].clone());
    s.panes[0].loc = folder(&found[0], Vec::new());
    remove(&mut s, &nas.id);
    assert!(s.servers.list.is_empty());
    assert!(crypt_store(&s.servers.store).servers().is_empty());
    assert_eq!(remote::store::secret(&cofre.id), None);
    assert!(!matches!(s.panes[0].loc, Location::Server { .. }));
    let _ = std::fs::remove_dir_all(dir);
}

/// A server's folder changed in its settings: each encrypted folder kept on it below the new
/// folder is found there again, saved so; one outside it, or that is the new folder itself,
/// is left as it was, unless one found again lands where it's kept: forgotten then.
#[test]
fn a_servers_new_folder_keeps_its_encrypted_folders() {
    let dir = std::env::temp_dir().join(format!("oe-servers-reroot-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let mut s = crate::init();
    s.cache = crate::cache::Cache::memory_only();
    s.servers.store = Store::at(dir.join("servers.json"));
    let nas = Server { id: format!("teste-reroot-{}", std::process::id()), ..server(Protocol::Sftp, "nas", "/srv") };
    s.servers.store.save(nas.clone(), None).unwrap();
    let on = |tag: &str, path: &[&str]| Server { id: format!("teste-reroot-{tag}-{}", std::process::id()), ..crate::encrypted::folder_on(&nas, path.iter().map(|p| p.to_string()).collect(), path.last().unwrap().to_string()) };
    let (cofre, fora, topo) = (on("cofre", &["Docs", "Cofre"]), on("fora", &["Outra", "Y"]), on("topo", &["Docs"]));
    // Outside the new folder, where `cofre` lands once found there: it's forgotten.
    let velho = on("velho", &["Cofre"]);
    s.servers.list = vec![nas.clone(), cofre.clone(), fora.clone(), topo.clone(), velho.clone()];
    for f in [&cofre, &fora, &topo, &velho] {
        s.servers.store_of(f).save(f.clone(), None).unwrap();
    }
    remote::store::hold(&velho.id, "s3nha");
    let mut form = Form::new();
    form.editing = Some(nas.id.clone());
    form.checking = Some(1);
    s.account_form = Some(Box::new(form));
    checked(&mut s, 1, Ok(Server { root: "/srv/Docs".into(), ..nas.clone() }), None);
    let paths = |list: Vec<Server>| {
        let mut out: Vec<(String, Vec<String>)> = list.into_iter().filter(|f| f.protocol == Protocol::Crypt).map(|f| (f.id, f.base_path)).collect();
        out.sort();
        out
    };
    let mut want = vec![(cofre.id.clone(), vec!["Cofre".to_string()]), (fora.id.clone(), fora.base_path.clone()), (topo.id.clone(), topo.base_path.clone())];
    want.sort();
    assert_eq!(paths(s.servers.list.clone()), want);
    assert_eq!(paths(crypt_store(&s.servers.store).servers()), want);
    assert_eq!(s.servers.list.iter().find(|f| f.id == cofre.id).and_then(|f| f.base.as_ref()).map(|b| b.root.as_str()), Some("/srv/Docs"));
    assert_eq!(remote::store::secret(&velho.id), None);
    let _ = std::fs::remove_dir_all(dir);
}

/// A server where every folder deletes but the one at `.0`.
struct Refuses(&'static str);

impl Conn for Refuses {
    fn list(&mut self, _: &str) -> remote::Result<Vec<Item>> {
        Ok(Vec::new())
    }
    fn stat(&mut self, _: &str) -> remote::Result<Option<Item>> {
        Ok(None)
    }
    fn mkdir(&mut self, _: &str) -> remote::Result<()> {
        Ok(())
    }
    fn rename(&mut self, _: &str, _: &str) -> remote::Result<()> {
        Ok(())
    }
    fn remove_file(&mut self, _: &str) -> remote::Result<()> {
        Ok(())
    }
    fn remove_dir(&mut self, path: &str) -> remote::Result<()> {
        if path == self.0 { Err("refused".into()) } else { Ok(()) }
    }
    fn download(&mut self, _: &str, _: &mut dyn std::io::Write, _: remote::Progress) -> remote::Result<()> {
        Ok(())
    }
    fn upload(&mut self, _: &str, _: &mut dyn std::io::Read, _: u64, _: remote::Progress) -> remote::Result<()> {
        Ok(())
    }
    fn home(&mut self) -> remote::Result<String> {
        Ok("/".into())
    }
    fn is_link(&mut self, _: &str) -> remote::Result<bool> {
        Ok(false)
    }
    fn alive(&mut self) -> bool {
        true
    }
}

/// Deleting folders stops at the first that fails: the encrypted folders kept in each one
/// deleted before it are told gone, and the rest aren't.
#[test]
fn a_delete_tells_each_folder_it_deleted() {
    let mut s = crate::init();
    let nas = server(Protocol::Sftp, "nas", "/srv");
    let in_folder = |dir: &str| crate::encrypted::folder_on(&nas, vec![dir.into(), "Cofre".into()], "Cofre".into());
    let (a, b, c) = (in_folder("A"), in_folder("B"), in_folder("C"));
    s.servers.list = vec![nas.clone(), a.clone(), b.clone(), c.clone()];
    let dirs: Vec<Entry> = ["A", "B", "C"].iter().map(|name| entry(Item { name: name.to_string(), is_dir: true, size: None, modified: None, link: false })).collect();
    let gone = crate::encrypted::deleting(&s, &folder(&nas, Vec::new()), &dirs);
    let paths: Vec<(String, bool)> = ["/srv/A", "/srv/B", "/srv/C"].iter().map(|p| (p.to_string(), true)).collect();
    assert!(delete_each(&mut Refuses("/srv/B"), &paths, &gone).is_err());
    let mut told = Vec::new();
    while let Ok(msg) = s.inbox.try_recv() {
        if let Msg::Encrypted(crate::encrypted::Answer::Deleted(ids)) = msg {
            told.extend(ids);
        }
    }
    assert_eq!(told, [a.id]);
}

/// Removing a server: it leaves its store and the list, and the panes, their history and
/// the clipboard on it go; a cloud account's own forgetting is its module's (`accounts`).
#[test]
fn a_removed_server_leaves_the_list_and_the_panes() {
    let base = std::env::temp_dir().join(format!("oe-servers-remove-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&base);
    let sv = Server { id: format!("teste-remover-{}", std::process::id()), name: "Teste".into(), ..server(Protocol::Sftp, "nas", "/") };
    let mut s = crate::init();
    s.cache = crate::cache::Cache::memory_only();
    s.servers.store = Store::at(base.join("servers.json"));
    s.servers.store.save(sv.clone(), None).unwrap();
    s.servers.list = vec![sv.clone()];
    s.panes[0].loc = folder(&sv, vec!["x".into()]);
    s.panes[1].back.push(folder(&sv, vec![]));
    s.clip = Some(crate::actions::Clip { mode: crate::actions::ClipMode::Copy, from: folder(&sv, vec![]), items: Vec::new(), picked_at: 0.0 });
    remove(&mut s, &sv.id);
    assert!(s.servers.store.servers().is_empty() && s.servers.list.is_empty());
    assert!(!matches!(s.panes[0].loc, Location::Server { .. }) && s.panes[1].back.is_empty() && s.clip.is_none());
    assert_eq!(s.status, "Servidor removido: Teste");
    let _ = std::fs::remove_dir_all(base);
}

#[test]
fn addresses_are_read_whole() {
    let a = parse_address("sftp://ana%40casa:s3nh%40@nas.local:2222/home/ana/F%C3%A9rias").unwrap();
    assert_eq!(a, Address { protocol: Protocol::Sftp, user: "ana@casa".into(), password: Some("s3nh@".into()), host: "nas.local".into(), port: Some(2222), path: "/home/ana/Férias".into() });
    let a = parse_address("https://cloud.example.com").unwrap();
    assert_eq!((a.protocol, a.port, a.path.as_str(), a.user.as_str()), (Protocol::Davs, None, "/", ""));
    assert_eq!(parse_address("ftp://[::1]:21/x").map(|a| (a.host, a.port)), Some(("::1".into(), Some(21))));
    assert!(parse_address(r"C:\Users").is_none());
    assert!(parse_address("gopher://x").is_none());
    assert!(parse_address("ftp://host:porta").is_none());
    assert!(parse_address("ftp://host:0").is_none());
    assert!(parse_address("ftp://[::1]:porta").is_none());
}

/// A shared folder's address, as Windows, a file manager or a person writes it, all say the same.
#[test]
fn a_shared_folder_is_read_however_its_written() {
    let s = crate::init();
    let read = |host: &str, folder: &str| {
        let mut f = Form::for_provider(Provider::Smb);
        f.host = TextEdit::new(host);
        f.folder = TextEdit::new(folder);
        f.server(&s).map(|(sv, _)| (sv.protocol, sv.host, sv.port, sv.root, sv.name))
    };
    let photos = Ok((Protocol::Smb, "nas".to_string(), 445, "/Fotos/2026".to_string(), "2026 (nas)".to_string()));
    for (host, folder) in [("nas", "Fotos/2026"), ("nas", r"\Fotos\2026\"), ("nas", "/Fotos/2026/"), (r"\\nas\Fotos\2026", ""), ("//nas/Fotos/2026", ""), ("nas/Fotos/2026", ""), ("smb://nas/Fotos/2026", "")] {
        assert_eq!(read(host, folder), photos, "{host} + {folder}");
    }
    for (host, folder) in [("nas", ""), ("nas", "/"), (r"\\nas", ""), ("smb://nas", "")] {
        assert_eq!(read(host, folder), Err(t!("remote.say_which_shared_folder").to_string()), "{host} + {folder}");
    }

    let a = parse_address(r"smb://EMPRESA%5Cana:s3nh%40@nas/Fotos").unwrap();
    let f = Form::of_address(&a);
    assert_eq!((f.provider, f.folder.text.as_str(), f.user.text.as_str(), f.password.text.as_str()), (Provider::Smb, "/Fotos", r"EMPRESA\ana", "s3nh@"));
    let (added, _) = f.server(&s).unwrap();
    assert!(matches!(reach(std::slice::from_ref(&added), &a), Ok(Location::Server { path, .. }) if path.is_empty()));
    assert_eq!(parse_address(&format!("{}{}", added.address(), added.root)).unwrap().user, added.user);
    // In another case, the share is the same one; what's under it stays as typed.
    let typed = |text: &str| reach(std::slice::from_ref(&added), &parse_address(text).unwrap());
    assert!(matches!(typed("smb://nas/fotos/Praia"), Ok(Location::Server { server, path, .. }) if server.root == "/Fotos" && path == ["Praia"]));
    assert!(typed("smb://nas/fotos2").is_err() && typed("smb://nas/").is_err());
}

#[test]
fn a_password_is_left_out_of_an_address() {
    assert_eq!(without_password("sftp://ana%40casa:s3nh@@nas:2222/a:b@c"), "sftp://ana%40casa@nas:2222/a:b@c");
    assert_eq!(without_password("\"ftp://ana:s3nh@nas\""), "\"ftp://ana@nas\"");
    for text in ["sftp://ana@nas/docs", "ftp://[::1]:21/x", r"C:\Fotos", "foo://ana:s3nh@nas", "https://drive.google.com/file/d/1a@b:c"] {
        assert_eq!(without_password(text), text);
    }
}

#[test]
fn an_address_finds_its_server_and_folder() {
    let list = vec![server(Protocol::Sftp, "nas", "/home/ana"), server(Protocol::Sftp, "nas", "/"), server(Protocol::Davs, "cloud", "/dav/files/ana")];
    let at = |text: &str| reach(&list, &parse_address(text).unwrap());
    let Ok(Location::Server { server: sv, path, .. }) = at("sftp://nas/home/ana/Fotos/2024") else { panic!() };
    assert_eq!((sv.root.as_str(), path), ("/home/ana", vec!["Fotos".to_string(), "2024".to_string()]));
    let Ok(Location::Server { server: sv, path, .. }) = at("sftp://ana@NAS/etc") else { panic!() };
    assert_eq!((sv.root.as_str(), path), ("/", vec!["etc".to_string()]));
    let Ok(Location::Server { path, .. }) = at("https://cloud/dav/files/ana/") else { panic!() };
    assert!(path.is_empty());
    assert!(at("https://cloud/outro").unwrap_err().contains("fora da pasta"));
    // A server not added yet: the caller offers to add it.
    assert_eq!(at("ftp://nas/"), Err(String::new()));
    assert_eq!(at("sftp://bia@nas/"), Err(String::new()));
    // And the address bar shows it back.
    let loc = folder(&list[0], vec!["Fotos".into()]);
    assert_eq!(address_text(&loc), "sftp://ana@nas/home/ana/Fotos");
    assert_eq!(reach(&list, &parse_address(&address_text(&loc)).unwrap()), Ok(loc));
    // A MEGA account's folder goes there and back too.
    let mega = Server::mega("ana@exemplo.com");
    let at = folder(&mega, vec!["Drive na nuvem".into(), "Fotos 2024".into()]);
    assert_eq!(address_text(&at), "mega://ana@exemplo.com/Drive na nuvem/Fotos 2024");
    let list = [list.to_vec(), vec![mega]].concat();
    assert_eq!(reach(&list, &parse_address(&address_text(&at)).unwrap()), Ok(at));
    assert_eq!(reach(&list, &parse_address("mega://bia@exemplo.com/").unwrap()), Err(String::new()), "an account not connected");
    // A Telegram account's, by its user id.
    let tg = Server::telegram(123456789, "Ana Souza");
    let at = folder(&tg, vec!["Fotos".into(), "Férias 2026".into()]);
    assert_eq!(address_text(&at), "telegram://123456789/Fotos/Férias 2026");
    let list = [list.to_vec(), vec![tg]].concat();
    assert_eq!(reach(&list, &parse_address(&address_text(&at)).unwrap()), Ok(at));
    assert_eq!(reach(&list, &parse_address("telegram://5").unwrap()), Err(String::new()), "an account not connected");
    assert!(parse_address("telegram://ana/").is_none());
    assert!(parse_address("mega://semarroba/x").is_none());
}

#[test]
fn results_open_where_they_were_found() {
    let sv = server(Protocol::Ftp, "nas", "/srv");
    let found = Location::Server { server: Box::new(sv.clone()), path: vec!["a".into()], find: Some("x".into()) };
    let e = |id: &str| Entry { id: id.into(), name: id.rsplit('/').next().unwrap().into(), is_dir: false, size: None, modified: None, target: None, mime: None, md5: None, starred: false, drive_origin: None };
    assert_eq!(path_of(&found, &e("b/c/x.txt")).as_deref(), Some("/srv/a/b/c/x.txt"));
    assert_eq!(path_of(&folder(&sv, vec!["a".into()]), &e("x.txt")).as_deref(), Some("/srv/a/x.txt"));
    assert!(target(&found).is_none());
    assert_eq!(target(&folder(&sv, vec![])).map(|(_, d)| d), Some("/srv".into()));
}

/// A ready-made WebDAV service fills its server and folder: the user types only their login
/// (and, where the address holds the account, that part of it), and the server keeps which
/// service it is, so editing it opens the same form.
#[test]
fn ready_made_webdav_services_fill_the_server() {
    let s = crate::init();
    let mut f = Form::new();
    f.filter = TextEdit::new("pcloud");
    assert_eq!(f.visible_variants(), [ProviderVariant::Service(Brand::PCloudEu), ProviderVariant::Service(Brand::PCloud)]);
    f.filter = TextEdit::new("");
    f.category = Category::Nas;
    assert!(f.visible_providers().iter().all(|p| !matches!(p, Provider::Service(_))));
    f.category = Category::Business;
    assert!(f.visible_providers().contains(&Provider::Service(Brand::KDrive)) && !f.visible_providers().contains(&Provider::Service(Brand::Koofr)));

    let mut koofr = Form::for_provider(Provider::Service(Brand::Koofr));
    assert_eq!((koofr.step, koofr.protocol, koofr.host.text.as_str()), (Step::Configure, Protocol::Davs, "app.koofr.net"));
    koofr.user = TextEdit::new("ana@exemplo.com");
    let (sv, _) = koofr.server(&s).unwrap();
    assert_eq!((sv.host.as_str(), sv.port, sv.root.as_str(), sv.brand, sv.name.as_str()), ("app.koofr.net", 443, "/dav/Koofr", Some(Brand::Koofr), "Koofr (ana@exemplo.com)"));
    // Editing it opens the service's form again, with what was saved.
    let again = Form::of(&sv);
    assert_eq!((again.provider, again.folder.text.as_str()), (Provider::Service(Brand::Koofr), "/dav/Koofr"));

    let mut kdrive = Form::for_provider(Provider::Service(Brand::KDrive));
    assert!(kdrive.host.text.is_empty() && kdrive.host.focused);
    kdrive.host = TextEdit::new("123456");
    kdrive.user = TextEdit::new("ana@exemplo.ch");
    let (sv, _) = kdrive.server(&s).unwrap();
    assert_eq!((sv.host.as_str(), sv.root.as_str()), ("123456.connect.kdrive.infomaniak.com", ""));

    let mut onlime = Form::for_provider(Provider::Service(Brand::Onlime));
    onlime.user = TextEdit::new("web123");
    assert_eq!(onlime.server(&s).unwrap().0.host, "web123-dav.onlime.ch");

    let mut hidrive = Form::for_provider(Provider::Service(Brand::HiDrive));
    hidrive.user = TextEdit::new("Ana");
    assert_eq!(hidrive.server(&s).unwrap().0.user, "ana", "HiDrive takes user names in lower case");
    let mut stack = Form::for_provider(Provider::Service(Brand::Stack));
    stack.host = TextEdit::new("minhaconta");
    stack.user = TextEdit::new("Ana");
    assert_eq!(stack.server(&s).unwrap().0.user, "ana", "Stack takes user names in lower case");
    stack.host = TextEdit::new("https://Ana@minhaconta.stack.storage/remote.php/webdav/");
    stack.user = TextEdit::new("");
    assert_eq!(stack.server(&s).unwrap().0.user, "ana", "a pasted address's user name too");
    // Onlime shows no server field: an empty one is asked for by the field it comes from.
    let mut onlime = Form::for_provider(Provider::Service(Brand::Onlime));
    assert_eq!(onlime.server(&s).unwrap_err(), "Preencha \"Hospedagem (webNNN)\".");
    onlime.user = TextEdit::new("web123");
    let (sv, _) = onlime.server(&s).unwrap();
    let again = Form::of(&sv);
    assert!(again.user.focused && !again.host.focused, "editing it focuses a field that is shown");

    // InfiniCLOUD's address is copied whole, path included, and stays InfiniCLOUD.
    let mut infini = Form::for_provider(Provider::Service(Brand::InfiniCloud));
    infini.host = TextEdit::new("https://ana.teracloud.jp/dav/");
    infini.sync_host_scheme();
    infini.user = TextEdit::new("ana");
    let (sv, _) = infini.server(&s).unwrap();
    assert_eq!((infini.provider, sv.host.as_str(), sv.root.as_str(), sv.brand), (Provider::Service(Brand::InfiniCloud), "ana.teracloud.jp", "/dav/", Some(Brand::InfiniCloud)));
}

#[test]
fn unified_catalog_filters_and_configures_presets() {
    // The A–Z list is sorted alphabetically (case-insensitive).
    let az_labels: Vec<String> = ProviderVariant::all_az().iter().map(|v| v.label().to_lowercase()).collect();
    let mut sorted = az_labels.clone();
    sorted.sort();
    assert_eq!(az_labels, sorted);

    let mut f = Form::new();
    assert_eq!(f.step, Step::Pick);
    let services = crate::services::all().len();
    assert_eq!(f.visible_providers().len(), 15 + services);
    assert_eq!(f.visible_variants().len(), 28 + services);
    assert_eq!(f.visible_popular().len(), 8);
    // The built-in providers per category; the WebDAV services are checked on their own.
    let built_in = |f: &Form| f.visible_providers().into_iter().filter(|p| !matches!(p, Provider::Service(_))).collect::<Vec<_>>();
    f.category = Category::Personal;
    assert_eq!(built_in(&f), [Provider::GoogleDrive, Provider::OneDrive, Provider::Dropbox, Provider::Box, Provider::Mega, Provider::Telegram, Provider::Seafile, Provider::Nextcloud, Provider::OwnCloud]);
    f.category = Category::Business;
    assert_eq!(built_in(&f), [Provider::GoogleDrive, Provider::OneDrive, Provider::Dropbox, Provider::Box, Provider::B2, Provider::S3, Provider::Seafile, Provider::Nextcloud, Provider::OwnCloud, Provider::Sftp, Provider::Smb, Provider::WebDav]);
    f.category = Category::Nas;
    assert_eq!(f.visible_providers(), [Provider::S3, Provider::Seafile, Provider::Nextcloud, Provider::OwnCloud, Provider::Sftp, Provider::Smb, Provider::Ftp, Provider::WebDav]);
    f.category = Category::All;
    f.filter = TextEdit::new("s3");
    assert_eq!(f.visible_providers(), [Provider::B2, Provider::S3]);
    assert_eq!(f.visible_variants().len(), 8);
    f.filter = TextEdit::new("wasabi");
    assert_eq!(f.visible_variants(), [ProviderVariant::S3Wasabi]);
    f.filter = TextEdit::new("ftps");
    assert_eq!(f.visible_providers(), [Provider::Ftp]);
    assert_eq!(f.visible_variants(), [ProviderVariant::Ftps]);

    let s = crate::init();
    let mut nc = Form::for_provider(Provider::Nextcloud);
    assert_eq!((nc.step, nc.protocol), (Step::Configure, Protocol::Davs));
    nc.host = TextEdit::new("cloud.exemplo.com");
    nc.user = TextEdit::new("ana");
    let (sv, _) = nc.server(&s).unwrap();
    assert_eq!((sv.brand, sv.protocol, sv.root.as_str(), sv.name.as_str()), (Some(Brand::Nextcloud), Protocol::Davs, "/remote.php/webdav", "Nextcloud (cloud.exemplo.com)"));

    // Subfolder install pasted without /remote.php gets /remote.php/webdav appended.
    nc.host = TextEdit::new("https://exemplo.com/nc");
    let (sv, _) = nc.server(&s).unwrap();
    assert_eq!((sv.host.as_str(), sv.root.as_str()), ("exemplo.com", "/nc/remote.php/webdav"));

    // Full Nextcloud WebDAV URL pasted keeps its exact path.
    nc.host = TextEdit::new("https://cloud.exemplo.com/remote.php/dav/files/ana");
    let (sv, _) = nc.server(&s).unwrap();
    assert_eq!(sv.root, "/remote.php/dav/files/ana");

    // An install's address typed in the picker or the address bar reaches its WebDAV too.
    let typed = Form::of_address(&parse_address("https://exemplo.com/nextcloud/").unwrap());
    let (sv, _) = typed.server(&s).unwrap();
    assert_eq!((typed.provider, sv.brand, sv.root.as_str()), (Provider::Nextcloud, Some(Brand::Nextcloud), "/nextcloud/remote.php/webdav"));
    let typed = Form::of_address(&parse_address("https://exemplo.com/nextcloud/remote.php/dav/files/ana").unwrap());
    assert_eq!(typed.folder.text, "/nextcloud/remote.php/dav/files/ana");

    // Domain-root Nextcloud, copied browser UI URLs, bare /remote.php, and non-Nextcloud deep paths.
    let dom = Form::of_address(&parse_address("https://nextcloud.empresa.com/index.php/apps/files/").unwrap());
    assert_eq!((dom.provider, dom.folder.text.as_str()), (Provider::Nextcloud, "/remote.php/webdav"));
    let bare = Form::of_address(&parse_address("https://nextcloud.empresa.com/remote.php").unwrap());
    assert_eq!(bare.folder.text, "/remote.php/webdav");
    let plain_dav = Form::of_address(&parse_address("https://dav.empresa.com/backups/nextcloud").unwrap());
    assert_eq!((plain_dav.provider, plain_dav.folder.text.as_str()), (Provider::WebDav, "/backups/nextcloud"));

    // Unschemed `host:port` splits cleanly instead of formatting as IPv6, and trusted certs don't leak across hosts.
    nc.host = TextEdit::new("cloud.exemplo.com:8443");
    let (sv, _) = nc.server(&s).unwrap();
    assert_eq!((sv.host.as_str(), sv.port), ("cloud.exemplo.com", 8443));
    let mut edited = Form::of(&Server { cert: Some("AA:BB".into()), ..sv });
    assert_eq!(edited.active_trusted(), Some("AA:BB"));
    edited.host = TextEdit::new("outro.exemplo.com");
    assert_eq!(edited.active_trusted(), None);
    assert_eq!(edited.server(&s).unwrap().0.cert, None);

    // Multi-version dropdown toggle and variant selection.
    let mut s2 = s;
    ask_add(&mut s2);
    toggle_group(&mut s2, Provider::GoogleDrive);
    assert_eq!(s2.account_form.as_ref().and_then(|f| f.open_group), Some(Provider::GoogleDrive));
    pick_variant(&mut s2, ProviderVariant::GoogleDriveCustom);
    let f_gd = s2.account_form.as_ref().unwrap();
    assert_eq!((f_gd.step, f_gd.provider, f_gd.custom_oauth, f_gd.open_group), (Step::Configure, Provider::GoogleDrive, true, None));
    back_to_pick(&mut s2);
    pick_variant(&mut s2, ProviderVariant::OneDriveBusiness);
    let f_od = s2.account_form.as_ref().unwrap();
    assert_eq!((f_od.provider, f_od.onedrive_tenant), (Provider::OneDrive, Some("organizations")));

    // Toggling SSL/TLS rewrites an explicit `ftp://` scheme in `Servidor` so submit keeps FTPS.
    let mut ftp_form = Form::for_provider(Provider::Ftp);
    ftp_form.host = TextEdit::new("ftp://192.168.0.10");
    s2.open_account_form(ftp_form);
    toggle_tls(&mut s2);
    let Some(f2) = &s2.account_form else { panic!() };
    assert_eq!((f2.protocol, f2.host.text.as_str()), (Protocol::Ftps, "ftps://192.168.0.10"));
    assert_eq!(f2.server(&s2).unwrap().0.protocol, Protocol::Ftps);
}

#[test]
fn worker_drains_for_idle_slots_on_last_file_but_holds_turn_for_folder() {
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering::SeqCst};
    let end = || transfers::End::local(Path::new(r"C:\x"));
    let lease = |work: &mut dyn FnMut(&mut dyn Conn) -> Result<bool, String>| work(&mut Resends(Vec::new()));

    struct Unblock<'a>(&'a (std::sync::Mutex<bool>, std::sync::Condvar));
    impl Drop for Unblock<'_> {
        fn drop(&mut self) {
            *self.0.0.lock().unwrap() = true;
            self.0.1.notify_all();
        }
    }

    // Case 1: 2 files with limit 2 -> turn is held while resolving conflicts, then drained once
    // `on_dispatched` fires before the last file finishes uploading.
    let mut list1 = Vec::new();
    let batch1 = transfers::queue(&mut list1, None, Op::Upload, (0..2).map(|_| (end(), end())));
    let slots1 = std::sync::Arc::new(crate::work::Slots::new(2));
    let t1 = slots1.register();
    let t2 = slots1.register();
    let t2_got_turn = AtomicBool::new(false);
    let t2_spilled = AtomicBool::new(false);
    let release_conflict = std::sync::Arc::new((std::sync::Mutex::new(false), std::sync::Condvar::new()));
    let release_file = std::sync::Arc::new((std::sync::Mutex::new(false), std::sync::Condvar::new()));
    let next1 = AtomicUsize::new(0);
    let held1 = AtomicUsize::new(0);
    let is_file1 = [true, true];
    let started = AtomicUsize::new(0);
    let step1 = |_: &mut dyn Conn, _: &(), rows: &[(usize, &Progress)], on_dispatched: &dyn Fn()| -> Vec<Result<(), String>> {
        let n = started.fetch_add(rows.len(), SeqCst) + rows.len();
        if n == 2 {
            let (mc, cvc) = &*release_conflict;
            let mut gc = mc.lock().unwrap();
            while !*gc {
                gc = cvc.wait(gc).unwrap();
            }
            drop(gc);
            on_dispatched();
            let (m, cv) = &*release_file;
            let mut g = m.lock().unwrap();
            while !*g {
                g = cv.wait(g).unwrap();
            }
        }
        rows.iter().map(|_| Ok(())).collect()
    };
    std::thread::scope(|scope| {
        let _unblock_c = Unblock(&release_conflict);
        let _unblock_f = Unblock(&release_file);
        let w1 = scope.spawn(|| worker(&lease, &|| 0, &|_| false, &t1, &batch1, &next1, &is_file1, &held1, &(), &|_, _| false, &|_, _| false, &step1));
        let waiter = scope.spawn(|| {
            assert!(t2.wait_turn(|| false));
            t2_got_turn.store(true, SeqCst);
            if !*release_file.0.lock().unwrap() {
                t2_spilled.store(true, SeqCst);
            }
        });
        let until = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while started.load(SeqCst) < 2 && std::time::Instant::now() < until {
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        // Still resolving conflict (before `on_dispatched`): batch 2 must wait.
        std::thread::sleep(std::time::Duration::from_millis(40));
        assert!(!t2_got_turn.load(SeqCst), "second batch bypassed conflict resolution");
        *release_conflict.0.lock().unwrap() = true;
        release_conflict.1.notify_all();
        waiter.join().unwrap();
        assert!(t2_spilled.load(SeqCst), "second batch should get its turn once last file dispatched");
        *release_file.0.lock().unwrap() = true;
        release_file.1.notify_all();
        w1.join().unwrap().unwrap();
    });

    // Case 2: 1 folder with limit 2 -> turn is held until the folder finishes.
    let mut list2 = Vec::new();
    let batch2 = transfers::queue(&mut list2, None, Op::Upload, [(end(), end())]);
    let slots2 = std::sync::Arc::new(crate::work::Slots::new(2));
    let f1 = slots2.register();
    let f2 = slots2.register();
    let f2_got_turn = AtomicBool::new(false);
    let release_folder = std::sync::Arc::new((std::sync::Mutex::new(false), std::sync::Condvar::new()));
    let next2 = AtomicUsize::new(0);
    let held2 = AtomicUsize::new(0);
    let is_file2 = [false];
    let entered = AtomicBool::new(false);
    let step2 = |_: &mut dyn Conn, _: &(), rows: &[(usize, &Progress)], _: &dyn Fn()| -> Vec<Result<(), String>> {
        entered.store(true, SeqCst);
        let (m, cv) = &*release_folder;
        let mut g = m.lock().unwrap();
        while !*g {
            g = cv.wait(g).unwrap();
        }
        rows.iter().map(|_| Ok(())).collect()
    };
    std::thread::scope(|scope| {
        let _unblock = Unblock(&release_folder);
        let w1 = scope.spawn(|| worker(&lease, &|| 0, &|_| false, &f1, &batch2, &next2, &is_file2, &held2, &(), &|_, _| false, &|_, _| false, &step2));
        let waiter = scope.spawn(|| {
            assert!(f2.wait_turn(|| false));
            f2_got_turn.store(true, SeqCst);
        });
        let until = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while !entered.load(SeqCst) && std::time::Instant::now() < until {
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        std::thread::sleep(std::time::Duration::from_millis(40));
        assert!(!f2_got_turn.load(SeqCst), "folder row must hold the turn until it finishes");
        *release_folder.0.lock().unwrap() = true;
        release_folder.1.notify_all();
        w1.join().unwrap().unwrap();
        waiter.join().unwrap();
        assert!(f2_got_turn.load(SeqCst));
    });
}

#[test]
fn colliding_upload_keys_detects_case_folded_duplicate_basenames() {
    let sources = vec![
        PathBuf::from("A/report.txt"),
        PathBuf::from("B/REPORT.txt"),
        PathBuf::from("A/unique.txt"),
        PathBuf::from("C/Sub"),
        PathBuf::from("D/sub"),
    ];
    let colliding = super::transfers::colliding_upload_keys(&sources);
    assert!(colliding.contains("report.txt"), "case-folded duplicate file detected");
    assert!(colliding.contains("sub"), "case-folded duplicate folder detected");
    assert!(!colliding.contains("unique.txt"), "unique file stays on parallel fast path");
}

#[test]
fn free_name_avoiding_skips_numbered_basenames_reserved_by_other_sources() {
    let sources = [
        PathBuf::from("A/report.txt"),
        PathBuf::from("B/report.txt"),
        PathBuf::from("C/report (2).txt"),
    ];
    let reserved: std::collections::HashSet<String> = sources
        .iter()
        .filter_map(|p| p.file_name().map(|n| n.to_string_lossy().to_lowercase()))
        .collect();
    let mut taken: std::collections::HashSet<String> = ["report.txt".to_string()].into();

    // KeepBoth for B/report.txt must skip "report (2).txt" (which C/report (2).txt will upload to).
    let chosen = super::transfers::free_name_avoiding("report.txt", false, &taken, &reserved);
    assert_eq!(chosen, "report (3).txt");
    taken.insert(chosen.to_lowercase());

    // C/report (2).txt is not in `taken`, so it keeps its original name cleanly.
    let c_name = super::transfers::free_name_avoiding("report (2).txt", false, &taken, &reserved);
    assert_eq!(c_name, "report (2).txt");
}

#[test]
fn paused_first_row_is_deferred_so_following_rows_finish() {
    use std::sync::atomic::AtomicUsize;
    let end = || transfers::End::local(Path::new(r"C:\x"));
    let lease = |work: &mut dyn FnMut(&mut dyn Conn) -> Result<bool, String>| work(&mut Resends(Vec::new()));
    let mut list = Vec::new();
    let batch = transfers::queue(&mut list, None, Op::Upload, (0..2).map(|_| (end(), end())));
    let p0 = list[0].progress.clone();
    let p1 = list[1].progress.clone();
    assert!(p0.pause_manual());

    let slots = std::sync::Arc::new(crate::work::Slots::new(1));
    let ticket = slots.register();
    let next = AtomicUsize::new(0);
    let held = AtomicUsize::new(0);
    let is_file = [true, true];
    let step = |_: &mut dyn Conn, _: &(), rows: &[(usize, &Progress)], on_dispatched: &dyn Fn()| -> Vec<Result<(), String>> {
        on_dispatched();
        rows.iter().map(|_| Ok(())).collect()
    };
    std::thread::scope(|scope| {
        let w = scope.spawn(|| worker(&lease, &|| 0, &|_| false, &ticket, &batch, &next, &is_file, &held, &(), &|_, _| false, &|_, _| false, &step));
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while !p1.over() && std::time::Instant::now() < deadline {
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        assert_eq!(p1.stage(), crate::ops::Stage::Done, "row 1 must finish while row 0 is paused");
        assert!(p0.is_paused() && !p0.over(), "row 0 must still be paused");
        assert!(p0.resume_manual());
        w.join().unwrap().unwrap();
        assert_eq!(p0.stage(), crate::ops::Stage::Done, "row 0 must finish after resume");
    });
}

#[test]
fn worker_preserves_wake_login_patience_across_pause_wait() {
    use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering::SeqCst};
    let end = || transfers::End::local(Path::new(r"C:\x"));
    let mut list = Vec::new();
    let batch = transfers::queue(&mut list, None, Op::Download, [(end(), end())]);
    let p0 = list[0].progress.clone();
    assert!(p0.pause_offline());

    let wake_count = AtomicU64::new(0);
    let fail_once = AtomicBool::new(true);
    let lease = |work: &mut dyn FnMut(&mut dyn Conn) -> Result<bool, String>| {
        if wake_count.load(SeqCst) > 0 && fail_once.swap(false, SeqCst) {
            return Err("transient reconnect error".into());
        }
        work(&mut Resends(Vec::new()))
    };
    let patience_calls = AtomicUsize::new(0);
    let patience = |tries: u32| {
        patience_calls.fetch_add(1, SeqCst);
        tries <= 1
    };
    let slots = std::sync::Arc::new(crate::work::Slots::new(1));
    let ticket = slots.register();
    let next = AtomicUsize::new(0);
    let held = AtomicUsize::new(0);
    let is_file = [true];
    let step = |_: &mut dyn Conn, _: &(), rows: &[(usize, &Progress)], on_dispatched: &dyn Fn()| -> Vec<Result<(), String>> {
        on_dispatched();
        rows.iter().map(|_| Ok(())).collect()
    };
    std::thread::scope(|scope| {
        let w = scope.spawn(|| worker(&lease, &|| wake_count.load(SeqCst), &patience, &ticket, &batch, &next, &is_file, &held, &(), &|_, _| false, &|_, _| false, &step));
        std::thread::sleep(std::time::Duration::from_millis(60));
        wake_count.store(1, SeqCst);
        assert!(p0.resume_offline());
        w.join().unwrap().unwrap();
    });
    assert_eq!(patience_calls.load(SeqCst), 1, "wake during pause wait must grant login patience");
    assert_eq!(p0.stage(), crate::ops::Stage::Done);
}
