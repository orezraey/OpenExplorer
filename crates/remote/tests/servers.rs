//! Each protocol against a real server: `rclone serve` on a temporary folder. Needs rclone on
//! the PATH, so it's ignored by default: `cargo test -p openexplorer-remote -- --ignored`.

use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use openexplorer_remote::{Pool, Protocol, Server, connect, probe};

struct Served {
    child: Child,
    dir: PathBuf,
}

impl Drop for Served {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

fn serve(kind: &str, port: u16) -> Served {
    serve_with(kind, port, false)
}

/// With `tls`, over TLS with a certificate of its own, as a NAS has: self-signed, a CA, and
/// issued for "nas.local" while it's reached as 127.0.0.1. Needs openssl on the PATH.
fn serve_with(kind: &str, port: u16, tls: bool) -> Served {
    let dir = std::env::temp_dir().join(format!("oe-remote-{kind}-{port}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(dir.join("raiz/Fotos de férias")).unwrap();
    std::fs::write(dir.join("raiz/Fotos de férias/praia #1.txt"), b"areia").unwrap();
    let mut args = vec!["serve".to_string(), kind.into(), dir.join("raiz").display().to_string(), "--addr".into(), format!("127.0.0.1:{port}"), "--user".into(), "ana".into(), "--pass".into(), "s3nh@ forte".into()];
    if kind == "ftp" {
        args.extend(["--passive-port".into(), format!("{}-{}", port + 1, port + 40)]);
    }
    if tls {
        let (cert, key) = (dir.join("cert.pem"), dir.join("key.pem"));
        let made = Command::new("openssl")
            .args(["req", "-x509", "-newkey", "rsa:2048", "-nodes", "-days", "30", "-subj", "/CN=nas.local", "-addext", "basicConstraints=critical,CA:TRUE"])
            .arg("-keyout")
            .arg(&key)
            .arg("-out")
            .arg(&cert)
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .expect("openssl on the PATH");
        assert!(made.success());
        args.extend(["--cert".into(), cert.display().to_string(), "--key".into(), key.display().to_string()]);
    }
    let child = Command::new("rclone").args(&args).stdout(Stdio::null()).stderr(Stdio::null()).spawn().expect("rclone on the PATH");
    let start = Instant::now();
    while std::net::TcpStream::connect(("127.0.0.1", port)).is_err() {
        assert!(start.elapsed() < Duration::from_secs(20), "rclone serve {kind} didn't start");
        std::thread::sleep(Duration::from_millis(100));
    }
    Served { child, dir }
}

fn server(protocol: Protocol, port: u16) -> Server {
    Server { id: format!("t-{port}"), name: "teste".into(), protocol, brand: None, host: "127.0.0.1".into(), port, user: "ana".into(), root: String::new(), key: None, host_key: None, cert: None, connections: 4, implicit: false, base_id: String::new(), base_path: Vec::new(), base: None }
}

/// Everything the panes do with a server, start to end.
fn round_trip(protocol: Protocol, kind: &str, port: u16) {
    let served = serve(kind, port);
    let mut s = server(protocol, port);
    let secret = Some("s3nh@ forte");
    probe(&mut s, secret).unwrap_or_else(|e| panic!("{kind}: {e}"));
    assert_eq!(s.root, "/", "{kind}");
    if protocol == Protocol::Sftp {
        assert!(s.host_key.as_deref().is_some_and(|k| k.starts_with("SHA256:")), "{:?}", s.host_key);
    }

    // A wrong password is refused with a clear message.
    let refused = connect(&s, Some("errada")).map(|_| ()).unwrap_err();
    assert!(refused.contains("recusou"), "{kind}: {refused}");

    let pool = Pool::default();
    let mut c = pool.take(&s, || secret.map(str::to_string)).unwrap();
    let top = c.list("/").unwrap();
    assert!(top.iter().any(|i| i.name == "Fotos de férias" && i.is_dir), "{kind}: {top:?}");
    let inner = c.list("/Fotos de férias").unwrap();
    assert_eq!(inner.len(), 1, "{kind}: {inner:?}");
    assert_eq!((inner[0].name.as_str(), inner[0].size), ("praia #1.txt", Some(5)), "{kind}");

    let mut got = Vec::new();
    c.download("/Fotos de férias/praia #1.txt", &mut got, &mut |_| true).unwrap();
    assert_eq!(got, b"areia", "{kind}");

    c.mkdir("/Novo").unwrap();
    let data: Vec<u8> = (0..600_000u32).map(|i| (i * 19 % 251) as u8).collect();
    let mut seen = 0;
    c.upload("/Novo/grande.bin", &mut data.as_slice(), data.len() as u64, &mut |n| {
        seen = n;
        true
    })
    .unwrap();
    assert_eq!(seen, 600_000, "{kind}");
    if s.supports_stream() {
        assert_eq!(c.read_range("/Novo/grande.bin", 1, 0, 1024, &|| true).unwrap(), &data[..1024], "{kind}: head range");
        assert_eq!(c.read_range("/Novo/grande.bin", 1, 250_000, 300_000, &|| true).unwrap(), &data[250_000..300_000], "{kind}: middle range");
        assert_eq!(c.read_range("/Novo/grande.bin", 1, 599_000, 700_000, &|| true).unwrap(), &data[599_000..], "{kind}: tail range clamped at EOF");
        assert!(c.read_range("/Novo/grande.bin", 1, 700_000, 701_000, &|| true).unwrap().is_empty(), "{kind}: past EOF");
    }
    assert_eq!(std::fs::read(served.dir.join("raiz/Novo/grande.bin")).unwrap().len(), 600_000, "{kind}");
    assert_eq!(c.stat("/Novo/grande.bin").unwrap().and_then(|i| i.size), Some(600_000), "{kind}");
    assert!(c.stat("/Novo").unwrap().is_some_and(|i| i.is_dir), "{kind}");
    assert_eq!(c.stat("/nada aqui").unwrap(), None, "{kind}");

    // A cancelled upload leaves nothing behind.
    let stopped = c.upload("/Novo/parado.bin", &mut data.as_slice(), data.len() as u64, &mut |n| n < 300_000).unwrap_err();
    assert_eq!(stopped, openexplorer_remote::CANCELLED, "{kind}");
    c.done();
    let mut c = pool.take(&s, || secret.map(str::to_string)).unwrap();
    assert_eq!(c.stat("/Novo/parado.bin").unwrap(), None, "{kind}");

    c.rename("/Novo/grande.bin", "/Novo/renomeado.bin").unwrap();
    assert!(c.rename("/Fotos de férias", "/Novo").is_err(), "{kind}: renaming onto an existing folder");
    c.rename("/Novo", "/Fotos de férias/Novo").unwrap();
    assert!(served.dir.join("raiz/Fotos de férias/Novo/renomeado.bin").exists(), "{kind}");

    c.remove("/Fotos de férias", true).unwrap();
    assert!(c.list("/").unwrap().is_empty(), "{kind}");
    c.done();
}

#[test]
#[ignore]
fn ftp() {
    round_trip(Protocol::Ftp, "ftp", 21210);
}

#[test]
#[ignore]
fn sftp() {
    round_trip(Protocol::Sftp, "sftp", 22220);
}

#[test]
#[ignore]
fn webdav() {
    round_trip(Protocol::Dav, "webdav", 28080);
}

/// A file sent with its date is listed by the server with that date, which is what a
/// synchronization compares; `kept` says whether this protocol and this server have a way to
/// keep one. Where they have none, the file still arrives and the connection goes on working.
fn a_file_sent_keeps_its_date(protocol: Protocol, kind: &str, port: u16, kept: bool) {
    use std::time::UNIX_EPOCH;
    let served = serve(kind, port);
    let mut s = server(protocol, port);
    let secret = Some("s3nh@ forte");
    probe(&mut s, secret).unwrap_or_else(|e| panic!("{kind}: {e}"));
    let pool = Pool::default();
    let mut c = pool.take(&s, || secret.map(str::to_string)).unwrap();
    let local = served.dir.join("local.bin");
    std::fs::write(&local, vec![9u8; 300_000]).unwrap();
    // 2020-01-02 03:04:05 UTC.
    let old = UNIX_EPOCH + Duration::from_secs(1_577_934_245);
    let apart = |a: std::time::SystemTime, b: std::time::SystemTime| a.duration_since(b).or_else(|_| b.duration_since(a)).unwrap();
    c.mkdir("/Datas").unwrap();
    // Twice: WebDAV learns from the first whether the server keeps dates.
    for name in ["um.bin", "dois.bin"] {
        let said = c.upload_file_dated(&format!("/Datas/{name}"), &local, old, &mut |_| true).unwrap_or_else(|e| panic!("{kind}: {e}"));
        assert_eq!(said, Some(kept), "{kind}: {name}");
        let listed = c.list("/Datas").unwrap().into_iter().find(|i| i.name == name).unwrap_or_else(|| panic!("{kind}: {name} isn't listed"));
        assert_eq!(listed.size, Some(300_000), "{kind}: {name}");
        let on_disk = std::fs::metadata(served.dir.join("raiz/Datas").join(name)).unwrap().modified().unwrap();
        let listed = listed.modified.unwrap_or_else(|| panic!("{kind}: {name} is listed with no date"));
        if kept {
            assert!(apart(listed, old) < Duration::from_secs(2) && apart(on_disk, old) < Duration::from_secs(2), "{kind}: {name} listed {listed:?}, on disk {on_disk:?}");
        } else {
            assert!(apart(listed, old) > Duration::from_secs(86_400), "{kind}: {name} listed {listed:?}");
        }
    }
    // A date by itself, for a file already there: SFTP has a request for it.
    let later = old + Duration::from_secs(86_400);
    let set = c.set_modified("/Datas/um.bin", later).unwrap_or_else(|e| panic!("{kind}: {e}"));
    assert_eq!(set, protocol == Protocol::Sftp, "{kind}");
    if set {
        let listed = c.stat("/Datas/um.bin").unwrap().and_then(|i| i.modified).unwrap();
        assert!(apart(listed, later) < Duration::from_secs(2), "{kind}: {listed:?}");
    }
    // After a date the server wouldn't take, the same connection still answers.
    assert_eq!(c.list("/Datas").unwrap().len(), 2, "{kind}");
    c.done();
}

/// `rclone serve ftp` has no MFMT: the date isn't kept, and nothing is asked of the server.
#[test]
#[ignore]
fn ftp_without_mfmt_keeps_no_date() {
    a_file_sent_keeps_its_date(Protocol::Ftp, "ftp", 21290, false);
}

#[test]
#[ignore]
fn sftp_keeps_a_sent_files_date() {
    a_file_sent_keeps_its_date(Protocol::Sftp, "sftp", 22290, true);
}

/// `rclone serve webdav` takes `X-OC-Mtime`, as ownCloud and Nextcloud do.
#[test]
#[ignore]
fn webdav_keeps_a_sent_files_date() {
    a_file_sent_keeps_its_date(Protocol::Dav, "webdav", 28090, true);
}

/// A source that gives a little and then breaks.
struct Breaks(bool);

impl std::io::Read for Breaks {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        if std::mem::replace(&mut self.0, true) {
            return Err(std::io::Error::other("connection lost"));
        }
        buf[..4].copy_from_slice(b"half");
        Ok(4)
    }
}

/// `rclone serve sftp` opens a file already there when asked for a new one: a shorter one over it
/// must not keep the old one's end.
#[test]
#[ignore]
fn sftp_a_shorter_file_replaces_all_of_a_longer_one() {
    let served = serve("sftp", 22250);
    let mut s = server(Protocol::Sftp, 22250);
    let secret = Some("s3nh@ forte");
    probe(&mut s, secret).unwrap();
    let mut c = connect(&s, secret).unwrap();
    c.upload("/Fotos de férias/praia #1.txt", &mut &b"mar"[..], 3, &mut |_| true).unwrap();
    assert_eq!(std::fs::read(served.dir.join("raiz/Fotos de férias/praia #1.txt")).unwrap(), b"mar");
}

/// An upload over a file that fails leaves the old one as it was and nothing beside it; one
/// that arrives takes its place and its permissions. A link stays a link, and a read-only file
/// is refused. Needs OpenSSH's `sshd` in `/usr/sbin`, which `rclone serve` doesn't stand in for:
/// it opens a file already there when asked for a new one.
#[cfg(unix)]
#[test]
#[ignore]
fn sftp_keeps_the_old_file_until_the_new_one_arrived() {
    use std::os::unix::fs::PermissionsExt;
    let port = 22240;
    let dir = std::env::temp_dir().join(format!("oe-remote-sshd-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let root = dir.join("raiz");
    std::fs::create_dir_all(&root).unwrap();
    for key in ["host", "user"] {
        assert!(Command::new("ssh-keygen").args(["-q", "-t", "ed25519", "-N", "", "-f"]).arg(dir.join(key)).status().unwrap().success());
    }
    let conf = dir.join("sshd.conf");
    let at = dir.display();
    std::fs::write(&conf, format!("Port {port}\nListenAddress 127.0.0.1\nHostKey {at}/host\nAuthorizedKeysFile {at}/user.pub\nPidFile none\nStrictModes no\nSubsystem sftp internal-sftp\n")).unwrap();
    let child = Command::new("/usr/sbin/sshd").arg("-D").arg("-f").arg(&conf).stderr(Stdio::null()).spawn().expect("sshd in /usr/sbin");
    let _served = Served { child, dir: dir.clone() };
    let start = Instant::now();
    while std::net::TcpStream::connect(("127.0.0.1", port)).is_err() {
        assert!(start.elapsed() < Duration::from_secs(20), "sshd didn't start");
        std::thread::sleep(Duration::from_millis(50));
    }
    let mut s = Server { user: std::env::var("USER").unwrap(), key: Some(dir.join("user").display().to_string()), ..server(Protocol::Sftp, port) };
    probe(&mut s, None).unwrap_or_else(|e| panic!("{e}"));
    let mut c = connect(&s, None).unwrap();
    let on_server = |name: &str| root.join(name).display().to_string();
    let put = |name: &str, mode: u32| {
        std::fs::write(root.join(name), b"areia").unwrap();
        std::fs::set_permissions(root.join(name), std::fs::Permissions::from_mode(mode)).unwrap();
    };
    let read = |name: &str| std::fs::read_to_string(root.join(name)).unwrap();
    let count = || std::fs::read_dir(&root).unwrap().count();

    put("praia.txt", 0o664);
    let broke = c.upload(&on_server("praia.txt"), &mut Breaks(false), 8, &mut |_| true).unwrap_err();
    assert!(broke.contains("connection lost"), "{broke}");
    assert_eq!(c.upload(&on_server("praia.txt"), &mut &b"mar"[..], 3, &mut |_| false).unwrap_err(), openexplorer_remote::CANCELLED);
    assert_eq!((read("praia.txt").as_str(), count()), ("areia", 1));
    c.upload(&on_server("praia.txt"), &mut &b"mar"[..], 3, &mut |_| true).unwrap();
    assert_eq!((read("praia.txt").as_str(), count()), ("mar", 1));
    assert_eq!(std::fs::metadata(root.join("praia.txt")).unwrap().permissions().mode() & 0o777, 0o664);
    // Nor is one lost whose name has no room for more letters.
    let long = format!("{}n", "é".repeat(127));
    put(&long, 0o644);
    assert!(c.upload(&on_server(&long), &mut Breaks(false), 8, &mut |_| true).is_err());
    assert_eq!((read(&long).as_str(), count()), ("areia", 2));
    std::fs::remove_file(root.join(&long)).unwrap();
    // A new file that fails still leaves nothing.
    assert!(c.upload(&on_server("nova.txt"), &mut Breaks(false), 8, &mut |_| true).is_err());
    assert_eq!(count(), 1);

    std::os::unix::fs::symlink("praia.txt", root.join("atalho")).unwrap();
    c.upload(&on_server("atalho"), &mut &b"sol"[..], 3, &mut |_| true).unwrap();
    assert!(std::fs::symlink_metadata(root.join("atalho")).unwrap().is_symlink());
    assert_eq!(read("praia.txt"), "sol");
    put("fixa.txt", 0o444);
    assert!(c.upload(&on_server("fixa.txt"), &mut &b"mar"[..], 3, &mut |_| true).is_err());
    assert_eq!(read("fixa.txt"), "areia");
}

/// The same over FTP: an upload over a file that fails leaves the old one and nothing beside it.
#[test]
#[ignore]
fn ftp_keeps_the_old_file_until_the_new_one_arrived() {
    let served = serve("ftp", 21330);
    let mut s = server(Protocol::Ftp, 21330);
    let secret = Some("s3nh@ forte");
    probe(&mut s, secret).unwrap();
    let folder = served.dir.join("raiz/Fotos de férias");
    let files = || {
        let mut all: Vec<_> = std::fs::read_dir(&folder).unwrap().map(|e| e.unwrap().path()).filter_map(|p| Some((p.file_name().unwrap().to_string_lossy().into_owned(), std::fs::read(&p).ok()?))).collect();
        all.sort();
        all
    };
    // The server takes a moment to finish with a stopped upload and delete it.
    let becomes = |wanted: &[(String, Vec<u8>)]| {
        let start = Instant::now();
        while files() != wanted && start.elapsed() < Duration::from_secs(5) {
            std::thread::sleep(Duration::from_millis(20));
        }
        assert_eq!(files(), wanted);
    };
    let before = files();
    let old = "/Fotos de férias/praia #1.txt";
    // A connection whose transfer stopped midway isn't used again.
    let connected = || connect(&s, secret).unwrap();
    let broke = connected().upload(old, &mut Breaks(false), 8, &mut |_| true).unwrap_err();
    assert!(broke.contains("connection lost"), "{broke}");
    becomes(&before);
    assert_eq!(connected().upload(old, &mut &b"mar"[..], 3, &mut |_| false).unwrap_err(), openexplorer_remote::CANCELLED);
    becomes(&before);
    // A new file that fails still leaves nothing.
    assert!(connected().upload("/Fotos de férias/nova.txt", &mut Breaks(false), 8, &mut |_| true).is_err());
    becomes(&before);
    connected().upload(old, &mut &b"mar"[..], 3, &mut |_| true).unwrap();
    becomes(&[("praia #1.txt".to_string(), b"mar".to_vec())]);
}

#[test]
#[ignore]
fn sftp_refuses_a_changed_host_key() {
    let _served = serve("sftp", 22260);
    let mut s = server(Protocol::Sftp, 22260);
    s.host_key = Some("SHA256:outra".into());
    let e = connect(&s, Some("s3nh@ forte")).map(|_| ()).unwrap_err();
    assert!(e.contains("mudou"), "{e}");
}

#[test]
#[ignore]
fn a_server_gets_at_most_a_few_connections_at_once() {
    let _served = serve("webdav", 28084);
    let s = server(Protocol::Dav, 28084);
    let pool = std::sync::Arc::new(Pool::default());
    let held: Vec<_> = (0..s.limit()).map(|_| pool.take(&s, || Some("s3nh@ forte".into())).unwrap()).collect();
    // One more waits until one comes back.
    let (tx, rx) = std::sync::mpsc::channel();
    let (p, s2) = (pool.clone(), s.clone());
    std::thread::spawn(move || {
        let c = p.take(&s2, || Some("s3nh@ forte".into())).unwrap();
        tx.send(()).unwrap();
        c.done();
    });
    assert!(rx.recv_timeout(Duration::from_millis(500)).is_err(), "a fifth connection was opened");
    drop(held);
    rx.recv_timeout(Duration::from_secs(5)).expect("the waiting job got a connection");
}

/// A server with a certificate of its own: refused until trusted by its fingerprint, then used
/// like any other; another certificate under the same address is refused again.
fn own_certificate(protocol: Protocol, kind: &str, port: u16) {
    let _served = serve_with(kind, port, true);
    let mut s = server(protocol, port);
    let secret = Some("s3nh@ forte");
    let r = match probe(&mut s, secret) {
        Err(openexplorer_remote::Refusal::Untrusted(r)) => r,
        other => panic!("{kind}: an untrusted certificate went through: {other:?}"),
    };
    assert!(r.fingerprint.len() == 95 && r.why.contains("autoridade"), "{kind}: {r:?}");
    assert!(connect(&s, secret).map(|_| ()).unwrap_err().contains("não é confiável"), "{kind}");

    s.cert = Some(r.fingerprint.clone());
    // rclone's FTPS is implicit and won't encrypt the data connections (PROT P): trusted, the
    // certificate passes, and the refusal says what's left.
    if protocol == Protocol::Ftps {
        let e = probe(&mut s, secret).unwrap_err().to_string();
        assert!(e.contains("criptografar as transferências"), "{e}");
        return;
    }
    probe(&mut s, secret).unwrap_or_else(|e| panic!("{kind}: {e}"));
    let pool = Pool::default();
    let mut c = pool.take(&s, || secret.map(str::to_string)).unwrap();
    let inner = c.list("/Fotos de férias").unwrap();
    assert_eq!(inner.iter().map(|i| i.name.as_str()).collect::<Vec<_>>(), ["praia #1.txt"], "{kind}");
    let mut got = Vec::new();
    c.download("/Fotos de férias/praia #1.txt", &mut got, &mut |_| true).unwrap();
    assert_eq!(got, b"areia", "{kind}: the data connection goes through TLS too");
    c.done();

    s.cert = Some("00:11".into());
    let e = connect(&s, secret).map(|_| ()).unwrap_err();
    assert!(e.contains("mudou") && e.contains(&r.fingerprint), "{kind}: {e}");
}

#[test]
#[ignore]
fn webdav_with_its_own_certificate() {
    own_certificate(Protocol::Davs, "webdav", 28440);
}

#[test]
#[ignore]
fn ftps_with_its_own_certificate() {
    own_certificate(Protocol::Ftps, "ftp", 21440);
}

/// Explicit FTPS (AUTH TLS), TLS required on the data connections too, with a certificate of
/// its own: refused until trusted, then the whole round trip. Needs a Python with pyftpdlib and
/// pyOpenSSL, named by `OE_FTPS_PYTHON`, and openssl.
#[test]
#[ignore]
fn explicit_ftps_with_its_own_certificate() {
    let python = std::env::var("OE_FTPS_PYTHON").expect("OE_FTPS_PYTHON: um Python com pyftpdlib e pyOpenSSL");
    let port = 21600;
    let dir = std::env::temp_dir().join(format!("oe-remote-ftps-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(dir.join("raiz/Fotos de férias")).unwrap();
    std::fs::write(dir.join("raiz/Fotos de férias/praia #1.txt"), b"areia").unwrap();
    let (cert, key) = (dir.join("cert.pem"), dir.join("key.pem"));
    let made = Command::new("openssl")
        .args(["req", "-x509", "-newkey", "rsa:2048", "-nodes", "-days", "30", "-subj", "/CN=nas.local", "-addext", "basicConstraints=critical,CA:TRUE"])
        .arg("-keyout")
        .arg(&key)
        .arg("-out")
        .arg(&cert)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .expect("openssl on the PATH");
    assert!(made.success());
    let script = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/ftps_server.py");
    let child = Command::new(python)
        .arg("-I")
        .arg(&script)
        .arg(dir.join("raiz"))
        .arg(port.to_string())
        .arg(&cert)
        .arg(&key)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .expect("the test FTPS server");
    let _served = Served { child, dir: dir.clone() };
    let start = Instant::now();
    while std::net::TcpStream::connect(("127.0.0.1", port)).is_err() {
        assert!(start.elapsed() < Duration::from_secs(20), "the FTPS server didn't start");
        std::thread::sleep(Duration::from_millis(100));
    }
    let mut s = server(Protocol::Ftps, port);
    let secret = Some("s3nh@ forte");
    let r = match probe(&mut s, secret) {
        Err(openexplorer_remote::Refusal::Untrusted(r)) => r,
        other => panic!("an untrusted certificate went through: {other:?}"),
    };
    assert!(!s.implicit, "explicit FTPS taken for implicit");
    s.cert = Some(r.fingerprint.clone());
    probe(&mut s, secret).unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(s.root, "/");

    let pool = Pool::default();
    let mut c = pool.take(&s, || secret.map(str::to_string)).unwrap();
    let inner = c.list("/Fotos de férias").unwrap();
    assert_eq!(inner.iter().map(|i| (i.name.as_str(), i.size)).collect::<Vec<_>>(), [("praia #1.txt", Some(5))]);
    let mut got = Vec::new();
    c.download("/Fotos de férias/praia #1.txt", &mut got, &mut |_| true).unwrap();
    assert_eq!(got, b"areia");
    c.mkdir("/Novo").unwrap();
    let data = vec![7u8; 600_000];
    c.upload("/Novo/grande.bin", &mut data.as_slice(), data.len() as u64, &mut |_| true).unwrap();
    assert_eq!(std::fs::read(dir.join("raiz/Novo/grande.bin")).unwrap().len(), 600_000);
    assert_eq!(c.stat("/Novo/grande.bin").unwrap().and_then(|i| i.size), Some(600_000));
    let stopped = c.upload("/Novo/parado.bin", &mut data.as_slice(), data.len() as u64, &mut |n| n < 300_000).unwrap_err();
    assert_eq!(stopped, openexplorer_remote::CANCELLED);
    c.done();
    let mut c = pool.take(&s, || secret.map(str::to_string)).unwrap();
    assert_eq!(c.stat("/Novo/parado.bin").unwrap(), None);
    c.rename("/Novo/grande.bin", "/Novo/renomeado.bin").unwrap();
    c.remove("/Novo", true).unwrap();
    assert!(!dir.join("raiz/Novo").exists());
    c.done();

    s.cert = Some("00:11".into());
    let e = connect(&s, secret).map(|_| ()).unwrap_err();
    assert!(e.contains("mudou"), "{e}");
}
