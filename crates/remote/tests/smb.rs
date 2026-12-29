//! Shared folders against a real Samba. Needs smbd, pdbedit and getfacl on the PATH, so it's ignored by
//! default: `cargo test -p openexplorer-remote --test smb -- --ignored`. To try another server
//! (a NAS, a Windows computer), set OE_SMB to `user:password@host:port/share` and OE_SMB_DIR to
//! an empty folder where that share is seen from here.
#![cfg(unix)]

use std::io::{Read, Write};
use std::net::TcpListener;
use std::os::unix::fs::{PermissionsExt, symlink};
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::{Duration, Instant, SystemTime};

use openexplorer_remote::{CANCELLED, Conn, Item, Protocol, Server, connect, probe};

const PASSWORD: &str = "s3nh@ forte";

struct Served {
    smbd: Option<Child>,
    /// Everything the server keeps, or the test's own folder in the share of OE_SMB.
    dir: PathBuf,
    /// The test's folder, as seen from here.
    files: PathBuf,
    server: Server,
    secret: String,
}

impl Drop for Served {
    fn drop(&mut self) {
        self.stop();
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

impl Served {
    fn stop(&mut self) {
        if let Some(mut smbd) = self.smbd.take() {
            // Its children, one per connection, are in its process group.
            let _ = Command::new("kill").args(["-9", "--", &format!("-{}", smbd.id())]).status();
            let _ = smbd.wait();
        }
    }

    fn connect(&self) -> Box<dyn Conn> {
        connect(&self.server, Some(&self.secret)).unwrap()
    }

    /// Where `name`, in the test's folder, is on the server.
    fn at(&self, name: &str) -> String {
        format!("{}/{name}", self.server.root)
    }
}

fn server(host: &str, port: u16, user: &str, root: String) -> Server {
    Server { id: "smb".into(), name: "NAS".into(), protocol: Protocol::Smb, brand: None, host: host.into(), port, user: user.into(), root, key: None, host_key: None, cert: None, connections: 4, implicit: false, base_id: String::new(), base_path: Vec::new(), base: None }
}

fn serve() -> Served {
    use std::os::unix::process::CommandExt;
    static NEXT: AtomicU32 = AtomicU32::new(0);
    let own = format!("oe-smb-{}-{}", std::process::id(), NEXT.fetch_add(1, Ordering::Relaxed));
    if let (Ok(to), Ok(seen)) = (std::env::var("OE_SMB"), std::env::var("OE_SMB_DIR")) {
        let (login, place) = to.rsplit_once('@').unwrap();
        let (user, secret) = login.split_once(':').unwrap();
        let (address, share) = place.split_once('/').unwrap();
        let (host, port) = address.rsplit_once(':').unwrap();
        let files = PathBuf::from(seen).join(&own);
        std::fs::create_dir(&files).unwrap();
        return Served { smbd: None, dir: files.clone(), files, server: server(host, port.parse().unwrap(), user, format!("/{share}/{own}")), secret: secret.into() };
    }
    let dir = std::env::temp_dir().join(own);
    let files = dir.join("fotos");
    std::fs::create_dir_all(&files).unwrap();
    let user = String::from_utf8(Command::new("id").arg("-un").output().unwrap().stdout).unwrap().trim().to_string();
    let port = TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
    let mut conf = format!("[global]\nserver role = standalone server\ninterfaces = 127.0.0.1/8\nbind interfaces only = yes\nsmb ports = {port}\nmap to guest = bad user\nguest account = {user}\ndisable spoolss = yes\nload printers = no\nlog file = {0}/log\npassdb backend = tdbsam:{0}/passdb.tdb\n", dir.display());
    for kind in ["private dir", "lock directory", "state directory", "cache directory", "pid directory", "ncalrpc dir"] {
        let at = dir.join(kind.replace(' ', "-"));
        std::fs::create_dir(&at).unwrap();
        conf += &format!("{kind} = {}\n", at.display());
    }
    conf += &format!("[Fotos]\npath = {0}\nread only = no\n[Todos]\npath = {0}\nread only = no\nguest ok = yes\n", files.display());
    let file = dir.join("smb.conf");
    std::fs::write(&file, conf).unwrap();
    let mut add = Command::new("pdbedit").arg("-s").arg(&file).args(["-a", "-t", "-u", &user]).stdin(Stdio::piped()).stdout(Stdio::null()).stderr(Stdio::null()).spawn().expect("pdbedit on the PATH");
    add.stdin.take().unwrap().write_all(format!("{PASSWORD}\n{PASSWORD}\n").as_bytes()).unwrap();
    assert!(add.wait().unwrap().success());
    let smbd = Command::new("smbd").args(["--foreground", "--no-process-group", "-s"]).arg(&file).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).process_group(0).spawn().expect("smbd on the PATH");
    let start = Instant::now();
    while std::net::TcpStream::connect(("127.0.0.1", port)).is_err() {
        assert!(start.elapsed() < Duration::from_secs(20), "smbd didn't start");
        std::thread::sleep(Duration::from_millis(50));
    }
    Served { smbd: Some(smbd), dir, files, server: server("127.0.0.1", port, &user, "/Fotos".into()), secret: PASSWORD.into() }
}

fn bytes(n: u32) -> Vec<u8> {
    (0..n).map(|i| (i * 19 % 251) as u8).collect()
}

fn names(c: &mut dyn Conn, dir: &str) -> Vec<String> {
    let mut names: Vec<_> = c.list(dir).unwrap().into_iter().map(|i| i.name).collect();
    names.sort();
    names
}

/// Everything the panes do with a server, start to end.
#[test]
#[ignore = "needs Samba"]
fn round_trip() {
    let s = serve();
    std::fs::create_dir(s.files.join("Férias")).unwrap();
    std::fs::write(s.files.join("Férias/praia #1.txt"), b"areia").unwrap();
    probe(&mut s.server.clone(), Some(&s.secret)).unwrap();
    let refused = connect(&s.server, Some("errada")).map(|_| ()).unwrap_err();
    assert!(refused.contains("recusou"), "{refused}");
    let nowhere = connect(&Server { root: "/Nada".into(), ..s.server.clone() }, Some(&s.secret)).map(|_| ()).unwrap_err();
    assert!(nowhere.contains("Nada"), "{nowhere}");
    let mut c = s.connect();
    assert!(c.list(&s.server.root).unwrap().iter().any(|i| i.name == "Férias" && i.is_dir && i.size.is_none()));
    let inner = c.list(&s.at("Férias")).unwrap();
    assert_eq!(inner.iter().map(|i| (i.name.as_str(), i.size)).collect::<Vec<_>>(), [("praia #1.txt", Some(5))]);
    let mut got = Vec::new();
    c.download(&s.at("Férias/praia #1.txt"), &mut got, &mut |_| true).unwrap();
    assert_eq!(got, b"areia");

    c.mkdir(&s.at("Novo")).unwrap();
    assert!(c.mkdir(&s.at("Novo")).is_err());
    let data = bytes(20_000_000);
    let mut seen = 0;
    c.upload(&s.at("Novo/grande.bin"), &mut data.as_slice(), data.len() as u64, &mut |n| { seen = n; true }).unwrap();
    assert_eq!(seen, data.len() as u64);
    assert!(std::fs::read(s.files.join("Novo/grande.bin")).unwrap() == data);
    let mut got = Vec::new();
    c.download(&s.at("Novo/grande.bin"), &mut got, &mut |_| true).unwrap();
    assert!(got == data);
    c.upload(&s.at("Novo/vazio"), &mut [].as_slice(), 0, &mut |_| true).unwrap();
    assert_eq!(c.stat(&s.at("Novo/vazio")).unwrap().unwrap().size, Some(0));
    c.remove_file(&s.at("Novo/vazio")).unwrap();
    let mut range = |from: usize, to: usize| c.read_range(&s.at("Novo/grande.bin"), 1, from as u64, to as u64, &|| true).unwrap();
    assert!(range(0, 1024) == data[..1024]);
    assert!(range(3_000_000, 9_000_001) == data[3_000_000..9_000_001]);
    assert!(range(19_999_000, 30_000_000) == data[19_999_000..]);
    assert!(range(30_000_000, 30_000_010).is_empty());

    assert_eq!(c.stat(&s.at("Novo/grande.bin")).unwrap().and_then(|i| i.size), Some(data.len() as u64));
    assert!(c.stat(&s.at("Novo")).unwrap().is_some_and(|i| i.is_dir));
    assert_eq!(c.stat(&s.at("nada aqui")).unwrap(), None);
    let date = SystemTime::UNIX_EPOCH + Duration::from_secs(1_500_000_000);
    assert!(c.set_modified(&s.at("Novo/grande.bin"), date).unwrap());
    assert_eq!(c.stat(&s.at("Novo/grande.bin")).unwrap().unwrap().modified, Some(date));

    // A cancelled transfer leaves nothing behind, and the connection goes on working.
    let stopped = c.upload(&s.at("Novo/parado.bin"), &mut data.as_slice(), data.len() as u64, &mut |n| n < 3_000_000).unwrap_err();
    assert_eq!(stopped, CANCELLED);
    assert_eq!(c.download(&s.at("Novo/grande.bin"), &mut std::io::sink(), &mut |n| n < 3_000_000).unwrap_err(), CANCELLED);
    assert_eq!(names(&mut *c, &s.at("Novo")), ["grande.bin"]);
    assert!(c.alive() && c.reusable());

    c.rename(&s.at("Novo/grande.bin"), &s.at("Novo/Grande.bin")).unwrap();
    assert_eq!(names(&mut *c, &s.at("Novo")), ["Grande.bin"]);
    std::fs::write(s.files.join("Novo/b"), b"b").unwrap();
    assert!(c.rename(&s.at("Novo/b"), &s.at("Novo/Grande.bin")).is_err());
    assert_eq!(std::fs::metadata(s.files.join("Novo/Grande.bin")).unwrap().len(), data.len() as u64);
    c.rename(&s.at("Novo"), &s.at("Férias/Novo")).unwrap();
    c.remove(&s.at("Férias"), true).unwrap();
    assert!(names(&mut *c, &s.server.root).is_empty());
}

/// With no user name, a folder open to visitors is read and written; one that isn't, refused.
#[test]
#[ignore = "needs Samba"]
fn a_visitor() {
    let s = serve();
    if s.smbd.is_none() {
        return;
    }
    let open = Server { user: String::new(), root: "/Todos".into(), ..s.server.clone() };
    let mut c = connect(&open, None).unwrap();
    c.upload("/Todos/a.txt", &mut &b"ola"[..], 3, &mut |_| true).unwrap();
    assert_eq!(names(&mut *c, "/Todos"), ["a.txt"]);
    c.remove("/Todos/a.txt", false).unwrap();
    assert!(names(&mut *c, "/Todos").is_empty());
    assert!(connect(&Server { user: String::new(), ..s.server.clone() }, None).is_err());
}

/// Deleting a folder deletes the links in it, never what they point to. Older Sambas show a link
/// to a folder as that folder, say so nowhere, and won't delete it: then the deletion stops.
#[test]
#[ignore = "needs Samba"]
fn links_are_never_gone_through() {
    let s = serve();
    let mut c = s.connect();
    let make = |links: &[(&str, &str)]| {
        for dir in ["originais/dentro", "album/fotos"] {
            std::fs::create_dir_all(s.files.join(dir)).unwrap();
        }
        for file in ["originais/a.jpg", "originais/dentro/b.jpg", "album/fotos/c.jpg"] {
            std::fs::write(s.files.join(file), b"foto").unwrap();
        }
        for (to, at) in links {
            symlink(to, s.files.join(at)).unwrap();
        }
    };
    let whole = || ["originais/a.jpg", "originais/dentro/b.jpg"].iter().all(|f| s.files.join(f).is_file());
    for links in [
        [("../originais", "album/atalho")].as_slice(),
        &[("../../originais/dentro", "album/fotos/atalho")],
        &[("../originais/a.jpg", "album/a.jpg")],
        &[("fotos", "album/ao lado")],
        &[(".", "album/ele mesmo")],
        &[("..", "album/acima")],
    ] {
        make(links);
        let gone = c.remove(&s.at("album"), true);
        assert!(whole(), "{links:?}: {gone:?}");
        match gone {
            Ok(()) => assert!(!s.files.join("album").exists(), "{links:?}"),
            Err(e) => assert!(e.contains("atalho") && std::env::var_os("OE_SMB").is_some(), "{links:?}: {e}"),
        }
        let _ = std::fs::remove_dir_all(s.files.join("album"));
    }
    // A link to a folder deleted before it.
    std::fs::create_dir(s.files.join("album")).unwrap();
    symlink("fotos", s.files.join("album/ao lado")).unwrap();
    make(&[]);
    let gone = c.remove(&s.at("album"), true);
    assert!(gone.is_ok() || std::env::var_os("OE_SMB").is_some(), "{gone:?}");
    let _ = std::fs::remove_dir_all(s.files.join("album"));
    // The link itself, picked in the pane.
    for (to, at) in [("../originais", "album/atalho"), ("fotos", "album/ao lado")] {
        make(&[(to, at)]);
        assert!(c.is_link(&s.at(at)).unwrap());
        let gone = c.remove(&s.at(at), true);
        assert!(whole() && s.files.join("album/fotos/c.jpg").is_file(), "{at}: {gone:?}");
        assert!(gone.is_ok() || std::env::var_os("OE_SMB").is_some(), "{at}: {gone:?}");
        std::fs::remove_dir_all(s.files.join("album")).unwrap();
    }
    // Picked by a name that changed only its case meanwhile.
    make(&[("../originais", "album/atalho")]);
    let gone = c.remove(&s.at("album/ATALHO"), true);
    assert!(whole(), "{gone:?}");
    std::fs::remove_dir_all(s.files.join("album")).unwrap();
    make(&[]);
    assert!(!c.is_link(&s.at("album/fotos")).unwrap() && !c.is_link(&s.at("album")).unwrap());
}

/// The names a server ignores the case of are asked for as they were typed.
#[test]
#[ignore = "needs Samba"]
fn a_link_is_found_whatever_its_case() {
    let s = serve();
    std::fs::create_dir_all(s.files.join("album/fotos")).unwrap();
    std::fs::write(s.files.join("album/fotos/c.jpg"), b"foto").unwrap();
    std::fs::write(s.files.join("fora.txt"), b"fora").unwrap();
    symlink("../fora.txt", s.files.join("album/atalho.txt")).unwrap();
    symlink("fotos", s.files.join("album/ao lado")).unwrap();
    let mut c = s.connect();
    assert!(c.stat(&s.at("album/ATALHO.TXT")).unwrap().is_some_and(|i| !i.is_dir && i.size == Some(4)));
    let is_link = c.is_link(&s.at("album/fotos")).unwrap();
    assert_eq!(c.is_link(&s.at("album/FOTOS")).unwrap(), is_link);
    assert!(c.is_link(&s.at("album/AO LADO")).unwrap());
    if s.smbd.is_some() {
        assert!(!is_link);
        c.remove(&s.at("album/FOTOS"), true).unwrap();
        assert!(!s.files.join("album/fotos").exists() && s.files.join("album/ao lado").is_symlink());
    }
}

/// Deleting an encrypted folder leaves what a link in it points to.
#[test]
#[ignore = "needs Samba"]
fn an_encrypted_folder_with_a_link_in_it() {
    let s = serve();
    let cofre = Server { id: "cofre".into(), protocol: Protocol::Crypt, base_id: "smb".into(), base: Some(Box::new(s.server.clone())), ..s.server.clone() };
    openexplorer_remote::store::hold("smb", &s.secret);
    let mut c = connect(&cofre, Some("senha")).unwrap();
    // Each stored name, by what it stands for: the ones the server has once made here.
    let mut stored = |name: &str| {
        let seen = |at: &std::path::Path| std::fs::read_dir(at).unwrap().map(|e| e.unwrap().file_name()).collect::<std::collections::HashSet<_>>();
        let before = seen(&s.files);
        c.mkdir(&format!("/{name}")).unwrap();
        let new = seen(&s.files).difference(&before).next().unwrap().clone();
        std::fs::remove_dir(s.files.join(&new)).unwrap();
        new
    };
    let (fora, album, atalho, foto) = (stored("fora"), stored("album"), stored("atalho"), stored("foto"));
    let make = |strange: bool| {
        std::fs::create_dir_all(s.files.join(&fora)).unwrap();
        std::fs::create_dir_all(s.files.join(&album)).unwrap();
        // An empty file, as rclone stores it.
        std::fs::write(s.files.join(&fora).join(&foto), [&b"RCLONE\0\0"[..], &[7; 24]].concat()).unwrap();
        if strange {
            std::fs::write(s.files.join(&fora).join("estranho.txt"), b"x").unwrap();
        }
        symlink(std::path::Path::new("..").join(&fora), s.files.join(&album).join(&atalho)).unwrap();
    };
    for strange in [false, true] {
        make(strange);
        for at in ["/album/atalho", "/album"] {
            let gone = c.remove(at, true);
            assert!(s.files.join(&fora).join(&foto).is_file(), "{at} {strange}: {gone:?}");
            assert!(gone.is_ok() || std::env::var_os("OE_SMB").is_some(), "{at} {strange}: {gone:?}");
        }
        let _ = std::fs::remove_dir_all(s.files.join(&album));
        make(strange);
        let gone = c.remove("/album", true);
        assert!(s.files.join(&fora).join(&foto).is_file(), "{strange}: {gone:?}");
        assert!(gone.is_ok() || std::env::var_os("OE_SMB").is_some(), "{strange}: {gone:?}");
        let _ = std::fs::remove_dir_all(s.files.join(&album));
        std::fs::remove_dir_all(s.files.join(&fora)).unwrap();
    }
}

/// A walk tells a link to a folder from a folder, though Samba lists them alike.
#[test]
#[ignore = "needs Samba"]
fn a_walk_doesnt_go_through_links() {
    let s = serve();
    for dir in ["fora/dentro", "album/fotos/2026", "album/vazia"] {
        std::fs::create_dir_all(s.files.join(dir)).unwrap();
    }
    for (to, at) in [("../fora", "album/atalho"), ("../../fora/dentro", "album/fotos/atalho"), (".", "album/ele mesmo"), ("..", "album/acima"), ("../..", "album/fotos/acima")] {
        symlink(to, s.files.join(at)).unwrap();
    }
    fn walk(c: &mut dyn Conn, dir: &str, items: Vec<Item>, found: &mut Vec<(String, bool)>) {
        for i in items {
            let at = format!("{dir}/{}", i.name);
            let inside = c.list_unless_link(&at).unwrap();
            found.push((at.clone(), inside.is_none()));
            walk(c, &at, inside.unwrap_or_default(), found);
        }
    }
    let mut c = s.connect();
    let mut walked = |from: &str| {
        let items = c.list(from).unwrap();
        let mut found = Vec::new();
        walk(&mut *c, from, items, &mut found);
        found.sort();
        found.into_iter().map(|(at, link)| (at[from.len() + 1..].to_string(), link)).collect::<Vec<_>>()
    };
    let expected = [("acima", true), ("atalho", true), ("ele mesmo", true), ("fotos", false), ("fotos/2026", false), ("fotos/acima", true), ("fotos/atalho", true), ("vazia", false)];
    assert_eq!(walked(&s.at("album")), expected.map(|(at, link)| (at.to_string(), link)));
    // A folder that became a link since the last walk.
    std::fs::remove_dir(s.files.join("album/vazia")).unwrap();
    symlink("../fora", s.files.join("album/vazia")).unwrap();
    assert!(walked(&s.at("album")).contains(&("vazia".to_string(), true)));
}

/// Over a file already there, the old one stays until the new one arrived whole, and the new
/// one is no less private.
#[test]
#[ignore = "needs Samba"]
fn replacing_a_file() {
    let s = serve();
    let mut c = s.connect();
    let (at, file) = (s.at("notas.txt"), s.files.join("notas.txt"));
    c.upload(&at, &mut b"velho".as_slice(), 5, &mut |_| true).unwrap();
    std::fs::set_permissions(&file, PermissionsExt::from_mode(0o600)).unwrap();
    let data = bytes(5_000_000);
    assert_eq!(c.upload(&at, &mut data.as_slice(), 5_000_000, &mut |n| n < 3_000_000).unwrap_err(), CANCELLED);
    assert_eq!(std::fs::read(&file).unwrap(), b"velho");
    assert_eq!(names(&mut *c, &s.server.root), ["notas.txt"]);
    c.upload(&at, &mut data.as_slice(), 5_000_000, &mut |_| true).unwrap();
    assert!(std::fs::read(&file).unwrap() == data);
    // Samba keeps the permissions as an ACL, where the file's mode no longer tells who gets in.
    let access = String::from_utf8(Command::new("getfacl").args(["-c", "-p"]).arg(&file).output().expect("getfacl on the PATH").stdout).unwrap();
    assert!(access.contains("group::---") && access.contains("other::---"), "{access}");
    assert_eq!(names(&mut *c, &s.server.root), ["notas.txt"]);
    // Through a link, the file it points to is the one that changes.
    // Older Sambas don't tell the link: the new file takes its place.
    std::fs::create_dir(s.files.join("outra")).unwrap();
    std::fs::rename(&file, s.files.join("outra/notas.txt")).unwrap();
    symlink("outra/notas.txt", s.files.join("atalho.txt")).unwrap();
    assert_eq!(c.upload(&s.at("atalho.txt"), &mut data.as_slice(), 5_000_000, &mut |_| false).unwrap_err(), CANCELLED);
    assert!(s.files.join("atalho.txt").is_symlink());
    assert!(std::fs::read(s.files.join("outra/notas.txt")).unwrap() == data);
    c.upload(&s.at("atalho.txt"), &mut b"novo".as_slice(), 4, &mut |_| true).unwrap();
    assert_eq!(std::fs::read(s.files.join("atalho.txt")).unwrap(), b"novo");
    if s.smbd.is_some() {
        assert!(s.files.join("atalho.txt").is_symlink());
        assert_eq!(std::fs::read(s.files.join("outra/notas.txt")).unwrap(), b"novo");
    }
}

/// Only what an upload made is taken away when it fails: not the file someone else finished
/// under the same name meanwhile, nor an old one there's no room beside.
#[test]
#[ignore = "needs Samba"]
fn a_failed_upload_leaves_the_others_files() {
    let s = serve();
    let (mut a, mut b) = (s.connect(), s.connect());
    let (at, file, data) = (s.at("lista.txt"), s.files.join("lista.txt"), bytes(5_000_000));
    // On a thread of its own, as the app's transfers are.
    let mut other = || std::thread::scope(|t| t.spawn(|| b.upload(&at, &mut b"da outra".as_slice(), 8, &mut |_| true).unwrap()).join().unwrap());
    let stopped = a.upload(&at, &mut data.as_slice(), 5_000_000, &mut |_| {
        other();
        false
    });
    assert_eq!(stopped.unwrap_err(), CANCELLED);
    assert_eq!(std::fs::read(&file).unwrap(), b"da outra");
    std::fs::remove_file(&file).unwrap();
    let mut first = true;
    let late = a.upload(&at, &mut data.as_slice(), 5_000_000, &mut |_| {
        if std::mem::take(&mut first) {
            other();
        }
        true
    });
    assert!(late.is_err());
    assert_eq!(std::fs::read(&file).unwrap(), b"da outra");
    assert_eq!(names(&mut *a, &s.server.root), ["lista.txt"]);

    std::fs::set_permissions(&s.files, PermissionsExt::from_mode(0o555)).unwrap();
    let refused = a.upload(&at, &mut data.as_slice(), 5_000_000, &mut |_| false);
    std::fs::set_permissions(&s.files, PermissionsExt::from_mode(0o755)).unwrap();
    assert_ne!(refused.unwrap_err(), CANCELLED);
    assert_eq!(std::fs::read(&file).unwrap(), b"da outra");
}

/// A file cut shorter while it's downloaded isn't taken as whole.
#[test]
#[ignore = "needs Samba"]
fn a_download_that_ends_early() {
    let s = serve();
    std::fs::write(s.files.join("grande.bin"), bytes(64 << 20)).unwrap();
    let cut = s.connect().download(&s.at("grande.bin"), &mut std::io::sink(), &mut |_| {
        std::fs::File::options().write(true).open(s.files.join("grande.bin")).unwrap().set_len(1000).unwrap();
        true
    });
    assert!(cut.unwrap_err().contains("mudou"));
}

/// A server that goes away in the middle of a copy fails it soon, and the old file stays.
#[test]
#[ignore = "needs Samba"]
fn a_server_that_goes_away() {
    if std::env::var_os("OE_SMB").is_some() {
        return;
    }
    struct Endless<'a>(&'a mut Served, usize);
    impl Read for Endless<'_> {
        fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
            self.1 += buf.len();
            if self.1 > 8 << 20 {
                self.0.stop();
            }
            Ok(buf.len())
        }
    }
    let mut s = serve();
    let (at, file) = (s.at("a.bin"), s.files.join("a.bin"));
    std::fs::write(&file, b"velho").unwrap();
    let mut c = s.connect();
    let start = Instant::now();
    assert_ne!(c.upload(&at, &mut Endless(&mut s, 0), 1 << 40, &mut |_| true).unwrap_err(), CANCELLED);
    assert!(start.elapsed() < Duration::from_secs(20), "{:?}", start.elapsed());
    assert_eq!(std::fs::read(&file).unwrap(), b"velho");
    assert!(!c.reusable() && !c.alive());
    let e = connect(&s.server, Some(&s.secret)).map(|_| ()).unwrap_err();
    assert!(e.contains("recusou a conexão"), "{e}");
}
