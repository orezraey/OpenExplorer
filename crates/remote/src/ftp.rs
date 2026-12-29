//! FTP and FTPS (explicit, AUTH TLS, or implicit, TLS from the start), through suppaftp.

use std::io::{Read, Write};
use std::net::TcpStream;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, SystemTime};

use openexplorer_i18n::{t, tr};
use suppaftp::list::{ListParser, PosixPexQuery};
use suppaftp::types::FileType;
use suppaftp::{FtpError, RustlsConnector, RustlsFtpStream, Status};

use crate::{Conn, Item, Progress, Protocol, Result, Server, TIMEOUT, pump, resolve, unreachable};

pub struct Ftp {
    s: RustlsFtpStream,
    /// The server lists folders with MLSD, whose dates and sizes don't need guessing.
    mlsd: bool,
    /// Whether the server takes MFMT, which gives a file a modification time: as its features
    /// say, or not known yet when they couldn't be read.
    mfmt: Option<bool>,
    /// A transfer stopped midway (ABOR): the server's answers may be out of step from here.
    broken: bool,
}

/// How long a stalled answer may take on an open connection.
const STALL: Duration = Duration::from_secs(60);

fn socket(addr: std::net::SocketAddr, host: &str) -> Result<TcpStream> {
    let tcp = TcpStream::connect_timeout(&addr, TIMEOUT).map_err(|e| unreachable(host, &e))?;
    let _ = tcp.set_read_timeout(Some(STALL));
    let _ = tcp.set_write_timeout(Some(STALL));
    Ok(tcp)
}

/// Whether the server at `host:port` says nothing on connecting: it waits for TLS first
/// (implicit FTPS), rather than greeting in the clear and switching on AUTH TLS (explicit).
pub(crate) fn silent(host: &str, port: u16) -> bool {
    let Ok(addr) = resolve(host, port) else { return false };
    let Ok(tcp) = TcpStream::connect_timeout(&addr, TIMEOUT) else { return false };
    let _ = tcp.set_read_timeout(Some(Duration::from_secs(4)));
    matches!(tcp.peek(&mut [0u8; 1]), Err(e) if matches!(e.kind(), std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut))
}

/// Whether the server at `host:port` greets once TLS is up (implicit FTPS). A certificate
/// turned down counts: TLS was what it spoke, and `trust` notes the certificate.
pub(crate) fn greets_over_tls(host: &str, port: u16, trust: &crate::tls::Trust) -> bool {
    let Ok(addr) = resolve(host, port) else { return false };
    // suppaftp waits on this connection without a limit: a server that answers nothing at all
    // would hold the check forever, so it runs aside, and is given up on after a while.
    let (tx, rx) = std::sync::mpsc::channel();
    let (config, host_name) = (crate::tls::config(trust), host.to_string());
    std::thread::spawn(move || {
        let _ = tx.send(RustlsFtpStream::connect_secure_implicit(addr, RustlsConnector::from(config), &host_name).is_ok());
    });
    rx.recv_timeout(TIMEOUT).unwrap_or(false) || trust.rejected().is_some()
}

impl Ftp {
    pub fn connect(server: &Server, secret: &str, trust: &crate::tls::Trust) -> Result<Ftp> {
        let host = server.host.as_str();
        let addr = resolve(host, server.port)?;
        let tls = server.protocol == Protocol::Ftps;
        // Implicit FTPS (port 990, and servers that greet only over TLS) starts with TLS;
        // explicit FTPS greets in the clear, then switches.
        let implicit = tls && (server.port == 990 || server.implicit);
        let mut s = if implicit {
            let s = RustlsFtpStream::connect_secure_implicit(addr, RustlsConnector::from(crate::tls::config(trust)), host).map_err(|e| secure(host, e))?;
            // suppaftp opens this one without the timeouts the others get.
            let _ = s.get_ref().set_read_timeout(Some(STALL));
            let _ = s.get_ref().set_write_timeout(Some(STALL));
            s
        } else {
            RustlsFtpStream::connect_with_stream(socket(addr, host)?).map_err(|e| said(host, e))?
        };
        // A server behind NAT answers PASV with its private address: use the one we reached.
        s.set_passive_nat_workaround(true);
        let named = host.to_string();
        let mut s = s.passive_stream_builder(move |addr| socket(addr, &named).map_err(|e| FtpError::ConnectionError(std::io::Error::other(e))));
        if tls && !implicit {
            s = s.into_secure(RustlsConnector::from(crate::tls::config(trust)), host).map_err(|e| secure(host, e))?;
        }
        let user = if server.user.is_empty() { "anonymous" } else { server.user.as_str() };
        // Anonymous FTP asks for some password, by custom an e-mail; many refuse an empty one.
        let secret = if server.user.is_empty() && secret.is_empty() { "anonymous@" } else { secret };
        s.login(user, secret).map_err(|e| match e {
            FtpError::UnexpectedResponse(r) if r.status == Status::NotLoggedIn => tr!("remote.host_refused_the_user_name", host),
            e => said(host, e),
        })?;
        // Implicit FTPS asks for the data connections to be encrypted too (suppaftp does it only
        // on the explicit switch, and always encrypts them): a server that won't can't be used.
        if implicit {
            for command in ["PBSZ 0", "PROT P"] {
                s.custom_command(command, &[Status::CommandOk])
                    .map_err(|_| {
                        tr!("remote.host_uses_ftps_but_wont", host, command)
                    })?;
            }
        }
        s.transfer_type(FileType::Binary).map_err(|e| said(host, e))?;
        // What the server lists among its features, or nothing known when the list can't be
        // read: suppaftp gives up on a list with a line it doesn't expect (rclone's has a blank
        // one), though the server has the features all the same.
        let features = s.feat().ok();
        let lists = |f: &str| features.as_ref().map(|all| all.keys().any(|k| k.eq_ignore_ascii_case(f)));
        if lists("UTF8") != Some(false) {
            let _ = s.opts("UTF8", Some("ON"));
        }
        // With no list to go by, MLST is tried on the root: where it answers, folders are
        // listed by MLSD, with dates to the second (LIST gives the minute, or only the day for
        // a file of last year, and a date compared against one never matches).
        let mlsd = match lists("MLST") {
            Some(listed) => listed,
            None => s.mlst(Some("/")).is_ok(),
        };
        Ok(Ftp { s, mlsd, mfmt: lists("MFMT"), broken: false })
    }

    /// Whether there's a plain file at `path`, with its permissions where the server lists them.
    /// Not so a folder, nor a link, whose target is what an upload changes.
    fn plain_file(&mut self, path: &str) -> Option<Option<u32>> {
        let sized = match self.s.size(path) {
            Ok(_) => true,
            // Most uploads are of new files, and this is the one request they need.
            Err(FtpError::UnexpectedResponse(r)) if matches!(r.status.code(), 450 | 550) => return None,
            Err(_) => false,
        };
        // Some give a folder's size too (rclone's), and listing one tells what's inside it.
        if sized && self.enters(path) {
            return None;
        }
        let (folder, name) = path.rsplit_once('/')?;
        let folder = if folder.is_empty() { "/" } else { folder };
        // The file alone, or its folder for a server that won't list one, or takes the name for
        // a pattern ("photo [1].jpg").
        for place in sized.then_some(path).into_iter().chain([folder]) {
            let lines = self.s.list(Some(place)).unwrap_or_default();
            let mut files = lines.iter().filter_map(|l| ListParser::parse_posix(l).map(|f| (f, true)).or_else(|_| ListParser::parse_dos(l).map(|f| (f, false))).ok());
            if let Some((old, modes)) = files.find(|(f, _)| f.name().rsplit('/').next() == Some(name)) {
                // A DOS line has no permissions, and reads as if everyone had them all.
                if !modes {
                    return old.is_file().then_some(None);
                }
                let bits = |who| u32::from(old.can_read(who)) << 2 | u32::from(old.can_write(who)) << 1 | u32::from(old.can_execute(who));
                return old.is_file().then(|| Some(bits(PosixPexQuery::Owner) << 6 | bits(PosixPexQuery::Group) << 3 | bits(PosixPexQuery::Others)));
            }
        }
        // One the server has but doesn't list, as many do with ".htaccess".
        sized.then_some(None)
    }

    /// Gives `part` the name of the file at `path`, which is never deleted before that.
    fn replace(&mut self, part: &str, path: &str) -> Result<()> {
        let name = part.rsplit('/').next().unwrap_or(part);
        let failed = |e| tr!("remote.the_new_file_arrived_as_name", name, error = said(server(), e));
        match self.s.rename(part, path) {
            Err(FtpError::UnexpectedResponse(_)) => {}
            first => return first.map_err(failed),
        }
        // This server doesn't rename over a file, so the old one steps aside, and comes back if
        // the new one still can't take its name.
        let aside = format!("{part}-old");
        self.s.rename(path, &aside).map_err(failed)?;
        if let Err(e) = self.s.rename(part, path) {
            return Err(match self.s.rename(aside.as_str(), path) {
                Ok(()) => failed(e),
                Err(_) => tr!("remote.the_old_file_is_now_old", old = format!("{name}-old"), name, error = said(server(), e)),
            });
        }
        let _ = self.s.rm(&aside);
        Ok(())
    }

    /// Whether `path` is a folder: it can be entered.
    fn enters(&mut self, path: &str) -> bool {
        self.s.cwd(path).is_ok()
    }
}

/// The command that gives `path` the modification time `at`: the time as `YYYYMMDDHHMMSS` in
/// UTC, to the second.
fn mfmt(path: &str, at: SystemTime) -> String {
    format!("MFMT {} {path}", chrono::DateTime::<chrono::Utc>::from(at).format("%Y%m%d%H%M%S"))
}

fn secure(host: &str, e: FtpError) -> String {
    match e {
        FtpError::UnexpectedResponse(_) => tr!("remote.host_doesnt_take_ftps_try", host),
        e => said(host, e),
    }
}

/// What a message calls the server where the host isn't at hand.
fn server() -> &'static str {
    t!("remote.the_server")
}

/// The message for an FTP error, from the server's own words when it gave some.
fn said(host: &str, e: FtpError) -> String {
    match e {
        FtpError::ConnectionError(e) => unreachable(host, &e),
        FtpError::UnexpectedResponse(r) => {
            let text = String::from_utf8_lossy(&r.body).trim().to_string();
            match r.status {
                Status::NotLoggedIn => tr!("remote.host_refused_the_user_name", host),
                Status::FileUnavailable => tr!("remote.the_server_refused_text", text),
                Status::ExceededStorage => t!("remote.the_server_is_out_of").into(),
                Status::BadFilename => tr!("remote.the_server_doesnt_take_that", text),
                _ => tr!("remote.the_server_answered_text", text),
            }
        }
        FtpError::SecureError(m) => tr!("remote.tls_error_with_host_message", host, message = m),
        e => tr!("remote.ftp_error_with_host_error", host, error = e),
    }
}

impl Conn for Ftp {
    fn list(&mut self, dir: &str) -> Result<Vec<Item>> {
        let host = server();
        let mut out = Vec::new();
        let mut links = Vec::new();
        if self.mlsd {
            for line in self.s.mlsd(Some(dir)).map_err(|e| said(host, e))? {
                // Lines the parser can't read are skipped rather than failing the folder.
                let Ok(f) = ListParser::parse_mlsd(&line) else { continue };
                let name = f.name().to_string();
                if name == "." || name == ".." || name.is_empty() {
                    continue;
                }
                if f.is_symlink() {
                    links.push(out.len());
                }
                let is_dir = f.is_directory();
                out.push(Item { name, is_dir, size: (!is_dir).then_some(f.size() as u64), modified: Some(f.modified()), link: f.is_symlink() });
            }
        } else {
            for line in self.s.list(Some(dir)).map_err(|e| said(host, e))? {
                let Ok(f) = ListParser::parse_posix(&line).or_else(|_| ListParser::parse_dos(&line)) else { continue };
                let name = f.name().to_string();
                if name == "." || name == ".." || name.is_empty() {
                    continue;
                }
                if f.is_symlink() {
                    links.push(out.len());
                }
                let is_dir = f.is_directory();
                out.push(Item { name, is_dir, size: (!is_dir).then_some(f.size() as u64), modified: Some(f.modified()), link: f.is_symlink() });
            }
        }
        // A link to a folder opens like the folder.
        for i in links {
            let path = format!("{}/{}", dir.trim_end_matches('/'), out[i].name);
            if self.enters(&path) {
                out[i].is_dir = true;
                out[i].size = None;
            }
        }
        Ok(out)
    }

    fn stat(&mut self, path: &str) -> Result<Option<Item>> {
        let trimmed = path.trim_end_matches('/');
        if trimmed.is_empty() {
            return Ok(Some(Item { name: "/".into(), is_dir: true, size: None, modified: None, link: false }));
        }
        let (parent, name) = trimmed.rsplit_once('/').unwrap_or(("", trimmed));
        let parent = if parent.is_empty() { "/" } else { parent };
        if self.mlsd {
            return match self.s.mlst(Some(trimmed)) {
                Ok(line) => {
                    let line = line.lines().find(|l| l.contains(';')).unwrap_or(&line).trim().to_string();
                    let Ok(f) = ListParser::parse_mlst(&line) else {
                        return Ok(self.enters(trimmed).then(|| Item { name: name.into(), is_dir: true, size: None, modified: None, link: false }));
                    };
                    let is_dir = f.is_directory();
                    Ok(Some(Item { name: name.into(), is_dir, size: (!is_dir).then_some(f.size() as u64), modified: Some(f.modified()), link: false }))
                }
                Err(FtpError::UnexpectedResponse(r)) if r.status == Status::FileUnavailable => Ok(None),
                Err(e) => Err(said(server(), e)),
            };
        }
        if self.enters(trimmed) {
            return Ok(Some(Item { name: name.into(), is_dir: true, size: None, modified: None, link: false }));
        }
        Ok(self.list(parent)?.into_iter().find(|i| i.name == name))
    }

    fn is_link(&mut self, path: &str) -> Result<bool> {
        let trimmed = path.trim_end_matches('/');
        let Some((parent, name)) = trimmed.rsplit_once('/') else { return Ok(false) };
        let parent = if parent.is_empty() { "/" } else { parent };
        Ok(self.list(parent)?.into_iter().any(|i| i.name == name && i.link))
    }

    fn mkdir(&mut self, path: &str) -> Result<()> {
        self.s.mkdir(path).map_err(|e| said(server(), e))
    }

    fn rename(&mut self, from: &str, to: &str) -> Result<()> {
        if self.stat(to)?.is_some() {
            return Err(tr!("remote.theres_already_an_item_named", name = to.rsplit('/').next().unwrap_or(to)));
        }
        self.s.rename(from, to).map_err(|e| said(server(), e))
    }

    fn remove_file(&mut self, path: &str) -> Result<()> {
        self.s.rm(path).map_err(|e| said(server(), e))
    }

    fn remove_dir(&mut self, path: &str) -> Result<()> {
        self.s.rmdir(path).map_err(|e| said(server(), e))
    }

    fn download(&mut self, path: &str, out: &mut dyn Write, progress: Progress) -> Result<()> {
        let mut stream = self.s.retr_as_stream(path).map_err(|e| said(server(), e))?;
        match pump(&mut stream, out, progress) {
            Ok(_) => stream.finish().map_err(|e| said(server(), e)),
            Err(e) => {
                self.broken = true;
                let _ = self.s.abort(stream);
                Err(e)
            }
        }
    }

    /// Over a file already there, the new one is sent beside it and takes its place once it
    /// arrived whole, so one that fails leaves the old one. Written straight over are a link and
    /// a file in a folder that takes no new ones.
    fn upload(&mut self, path: &str, src: &mut dyn Read, _len: u64, progress: Progress) -> Result<()> {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let mut beside = self.plain_file(path).map(|mode| {
            // The start of the name is enough to tell whose it is, and always fits in 255 bytes.
            let (folder, name) = path.split_at(path.rfind('/').map_or(0, |i| i + 1));
            let name: String = name.chars().take(48).collect();
            (format!("{folder}{name}.{}-{}.openexplorer-part", std::process::id(), NEXT.fetch_add(1, Ordering::Relaxed)), mode)
        });
        let mut stream = match &beside {
            Some((part, _)) => self.s.put_with_stream(part),
            None => self.s.put_with_stream(path),
        };
        // Only when no new file may be made there: a full disk or a dropped transfer may pass.
        if beside.is_some() && matches!(&stream, Err(FtpError::UnexpectedResponse(r)) if matches!(r.status.code(), 550 | 553)) {
            beside = None;
            stream = self.s.put_with_stream(path);
        }
        let mut stream = stream.map_err(|e| said(server(), e))?;
        let made = beside.as_ref().map_or(path, |(part, _)| part);
        if let Err(e) = pump(src, &mut stream, progress) {
            self.broken = true;
            let _ = self.s.abort(stream);
            // What arrived of the file is no use.
            let _ = self.s.rm(made);
            return Err(e);
        }
        if let Err(e) = stream.finish() {
            if let Some((part, _)) = &beside {
                let _ = self.s.rm(part);
            }
            return Err(said(server(), e));
        }
        let Some((part, mode)) = &beside else { return Ok(()) };
        // Not every server has this command: there, the new file has the server's usual ones.
        if let Some(mode) = mode {
            let _ = self.s.site(format!("CHMOD {mode:o} {part}"));
        }
        self.replace(part, path)
    }

    fn sets_dates(&self) -> bool {
        true
    }

    /// MFMT, where the server lists it among its features: `MFMT 20240131235959 path`, in UTC.
    /// Not asked of a server that doesn't list it. One whose features couldn't be read is
    /// asked, and not again once it says it has no such command. A file's date refused says
    /// no more than that it wasn't kept.
    fn set_modified(&mut self, path: &str, at: SystemTime) -> Result<bool> {
        if self.mfmt == Some(false) {
            return Ok(false);
        }
        match self.s.custom_command(mfmt(path, at), &[Status::File]) {
            Ok(_) => {
                self.mfmt = Some(true);
                Ok(true)
            }
            Err(FtpError::UnexpectedResponse(r)) => {
                if self.mfmt.is_none() && matches!(r.status.code(), 500 | 502) {
                    self.mfmt = Some(false);
                }
                Ok(false)
            }
            Err(e) => {
                self.broken = true;
                Err(said(server(), e))
            }
        }
    }

    fn home(&mut self) -> Result<String> {
        self.s.pwd().map_err(|e| said(server(), e))
    }

    fn alive(&mut self) -> bool {
        !self.broken && self.s.noop().is_ok()
    }

    fn reusable(&self) -> bool {
        !self.broken
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// An FTP server's control connection, enough to log in: it lists `features`, takes MFMT
    /// unless the path holds "locked", and keeps every command it hears.
    fn fake(features: &'static [&'static str]) -> (Server, std::sync::Arc<std::sync::Mutex<Vec<String>>>) {
        use std::io::{BufRead, BufReader};
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let heard = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let log = heard.clone();
        // Each login on a connection of its own, as a pool makes them.
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(stream) = stream else { return };
                let log = log.clone();
                std::thread::spawn(move || answer(stream, &log, features));
            }
        });
        fn answer(stream: std::net::TcpStream, log: &std::sync::Mutex<Vec<String>>, features: &'static [&'static str]) {
            let mut out = stream.try_clone().unwrap();
            let mut say = move |line: &str| out.write_all(format!("{line}\r\n").as_bytes()).is_ok();
            let mut data = None;
            say("220 ready");
            for line in BufReader::new(stream).lines() {
                let Ok(line) = line else { return };
                log.lock().unwrap().push(line.clone());
                let (verb, rest) = line.split_once(' ').unwrap_or((line.as_str(), ""));
                let answered = match verb.to_ascii_uppercase().as_str() {
                    "USER" => say("331 password"),
                    "PASS" => say("230 in"),
                    // A feature named "" is a blank line, as rclone's list has; "no MFMT" is a
                    // server that has no such command, whatever its list says.
                    "FEAT" => say("211-Features:") && features.iter().filter(|f| **f != "no MFMT").all(|f| say(&if f.is_empty() { String::new() } else { format!(" {f}") })) && say("211 End"),
                    "MLST" if features.iter().any(|f| f.starts_with("MLST")) => say("250-Start") && say(&format!(" type=dir;modify=20200102030405; {rest}")) && say("250 End"),
                    "MLST" | "MFMT" if verb.eq_ignore_ascii_case("MLST") || features.contains(&"no MFMT") => say("500 no such command"),
                    "MFMT" if rest.contains("locked") => say("550 not allowed"),
                    "MFMT" => say(&format!("213 Modify={}", rest.replacen(' ', "; ", 1))),
                    "RNFR" if features.contains(&"no rename") => say("550 not allowed"),
                    "RNFR" => say("350 to what?"),
                    // The name is free once the old file was renamed to "…-old".
                    "RNTO" if features.contains(&"no rename over") && rest == "/a.txt" && !log.lock().unwrap().iter().any(|l| l.ends_with("-old")) => say("550 already there"),
                    "RNTO" if features.contains(&"name taken") && rest == "/a.txt" => say("550 already there"),
                    "RNTO" | "DELE" => say("250 done"),
                    "SIZE" if features.contains(&"no SIZE") => say("502 no such command"),
                    "SIZE" => say("213 3"),
                    "CWD" => say(if features.contains(&"folder") { "250 in" } else { "550 not a folder" }),
                    "PASV" => {
                        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
                        let port = l.local_addr().unwrap().port();
                        data = Some(l);
                        say(&format!("227 Passive (127,0,0,1,{},{})", port >> 8, port & 255))
                    }
                    "LIST" => {
                        let line = if features.contains(&"folder") && rest == "/" {
                            "drwxr-x---   2 u g 3 Dec 29 10:00 a.txt"
                        } else if features.contains(&"dos") { "12-29-26  10:00AM                    3 a.txt" } else { "-rw-r-----   1 u g 3 Dec 29 10:00 a.txt" };
                        say("150 here") && data.take().unwrap().accept().unwrap().0.write_all(format!("{line}\r\n").as_bytes()).is_ok() && say("226 done")
                    }
                    "STOR" if features.contains(&"busy") => say("451 try later"),
                    "STOR" if features.contains(&"no new files") && rest != "/a.txt" => say("553 not allowed"),
                    "STOR" => say("150 send") && std::io::copy(&mut data.take().unwrap().accept().unwrap().0, &mut std::io::sink()).is_ok() && say(if features.contains(&"full") { "552 no space" } else { "226 done" }),
                    "QUIT" => return,
                    _ => say("200 fine"),
                };
                if !answered {
                    return;
                }
            }
        }
        let server = Server { id: "x".into(), name: "x".into(), protocol: Protocol::Ftp, brand: None, host: "127.0.0.1".into(), port, user: "u".into(), root: "/".into(), key: None, host_key: None, cert: None, connections: 4, implicit: false, base_id: String::new(), base_path: Vec::new(), base: None };
        (server, heard)
    }

    /// After the system slept, no connection from before is used again: the idle ones are closed
    /// and one out then is closed when it comes back, so the next job logs in anew.
    #[test]
    fn connections_from_before_a_sleep_arent_used_again() {
        let (server, heard) = fake(&["UTF8"]);
        let logins = || heard.lock().unwrap().iter().filter(|l| l.starts_with("USER")).count();
        let pool = crate::Pool::default();
        let secret = || Some("p".to_string());
        pool.take(&server, secret).unwrap().done();
        pool.take(&server, secret).unwrap().done();
        assert_eq!(logins(), 1, "an idle connection is used again");
        assert_eq!(pool.wakes(), 0);

        pool.woke();
        assert_eq!(pool.wakes(), 1);
        let out = pool.take(&server, secret).unwrap();
        assert_eq!(logins(), 2, "the idle one went with the sleep");
        pool.woke();
        out.done();
        pool.take(&server, secret).unwrap().done();
        assert_eq!(logins(), 3, "one out across a sleep isn't kept");
        pool.take(&server, secret).unwrap().done();
        assert_eq!(logins(), 3, "one made after it is");
    }

    /// A server that lists MFMT is given a file's date in UTC to the second; one that refuses
    /// it for a file says so and goes on working; one that doesn't list it is never asked.
    #[test]
    fn a_files_date_goes_by_mfmt_where_the_server_lists_it() {
        // 2020-01-02 03:04:05 UTC, and a fraction that isn't sent.
        let at = SystemTime::UNIX_EPOCH + Duration::from_millis(1_577_934_245_700);
        assert_eq!(mfmt("/Photos/a b.txt", at), "MFMT 20200102030405 /Photos/a b.txt");

        let (server, heard) = fake(&["UTF8", "MFMT", "MLST type*;size*;modify*;"]);
        let mut c = Ftp::connect(&server, "p", &crate::tls::Trust::default()).unwrap();
        assert!(c.mfmt == Some(true) && c.mlsd);
        assert_eq!(c.set_modified("/Photos/a b.txt", at), Ok(true));
        assert_eq!(c.set_modified("/Photos/locked.txt", at), Ok(false));
        assert!(c.alive(), "a refused date leaves the connection as it was");
        assert_eq!(c.set_modified("/again.txt", at), Ok(true));
        let said: Vec<String> = heard.lock().unwrap().iter().filter(|l| l.starts_with("MFMT")).cloned().collect();
        assert_eq!(said, ["MFMT 20200102030405 /Photos/a b.txt", "MFMT 20200102030405 /Photos/locked.txt", "MFMT 20200102030405 /again.txt"]);

        let (server, heard) = fake(&["UTF8"]);
        let mut c = Ftp::connect(&server, "p", &crate::tls::Trust::default()).unwrap();
        assert!(c.mfmt == Some(false) && !c.mlsd);
        assert_eq!(c.set_modified("/a.txt", at), Ok(false));
        assert!(!heard.lock().unwrap().iter().any(|l| l.starts_with("MFMT") || l.starts_with("MLST")), "{:?}", heard.lock().unwrap());
    }

    /// Where the server doesn't rename over a file, the old one is deleted only once the new one
    /// has its name; where it renames nothing, the old one stays.
    #[test]
    fn a_refused_rename_never_deletes_the_old_file() {
        let swap = |features| {
            let (server, heard) = fake(features);
            let mut c = Ftp::connect(&server, "p", &crate::tls::Trust::default()).unwrap();
            let done = c.replace("/a.part", "/a.txt").is_ok();
            let said: Vec<String> = heard.lock().unwrap().iter().filter(|l| ["RNFR", "RNTO", "DELE"].contains(&&l[..4])).cloned().collect();
            (done, said.join(", "))
        };
        assert_eq!(swap(&["UTF8"]), (true, "RNFR /a.part, RNTO /a.txt".into()));
        assert_eq!(swap(&["UTF8", "no rename over"]), (true, "RNFR /a.part, RNTO /a.txt, RNFR /a.txt, RNTO /a.part-old, RNFR /a.part, RNTO /a.txt, DELE /a.part-old".into()));
        assert_eq!(swap(&["UTF8", "no rename"]), (false, "RNFR /a.part, RNFR /a.txt".into()));

        // When it can't come back either, the message gives the name it has now.
        let (server, _) = fake(&["UTF8", "name taken"]);
        let mut c = Ftp::connect(&server, "p", &crate::tls::Trust::default()).unwrap();
        let said = c.replace("/a.part", "/a.txt").unwrap_err();
        assert!(said.contains("a.part-old"), "{said}");
    }

    /// What an upload over "/a.txt" asks of the server: permissions only where they are listed,
    /// straight over the old file only where no new one may be made, and never a delete of it.
    #[test]
    fn an_upload_over_a_file_leaves_the_old_one_when_it_fails() {
        let send = |features| {
            let (server, heard) = fake(features);
            let mut c = Ftp::connect(&server, "p", &crate::tls::Trust::default()).unwrap();
            let done = c.upload("/a.txt", &mut &b"new"[..], 3, &mut |_| true).is_ok();
            let heard = heard.lock().unwrap();
            let part = heard.iter().find_map(|l| l.strip_prefix("STOR ").filter(|p| p.ends_with("-part"))).unwrap_or("PART");
            let said: Vec<String> = heard.iter().filter(|l| ["STOR", "SITE", "RNTO", "DELE"].contains(&&l[..4])).map(|l| l.replace(part, "PART")).collect();
            (done, said.join(", "))
        };
        assert_eq!(send(&["UTF8"]), (true, "STOR PART, SITE CHMOD 640 PART, RNTO /a.txt".into()));
        assert_eq!(send(&["UTF8", "dos"]), (true, "STOR PART, RNTO /a.txt".into()));
        assert_eq!(send(&["UTF8", "busy"]), (false, "STOR PART".into()));
        assert_eq!(send(&["UTF8", "full"]), (false, "STOR PART, DELE PART".into()));
        assert_eq!(send(&["UTF8", "no new files"]), (true, "STOR PART, STOR /a.txt".into()));
        // A folder "a.txt" with a file "a.txt" in it isn't that file, whether SIZE answers or not.
        assert_eq!(send(&["UTF8", "folder"]), (true, "STOR /a.txt".into()));
        assert_eq!(send(&["UTF8", "folder", "no SIZE"]), (true, "STOR /a.txt".into()));
        assert_eq!(send(&["UTF8", "no SIZE"]), (true, "STOR PART, SITE CHMOD 640 PART, RNTO /a.txt".into()));
        assert_eq!(send(&["UTF8", "no new files", "full"]), (false, "STOR PART, STOR /a.txt".into()));
    }

    /// A list of features that can't be read (a blank line in it, as rclone's has) says nothing
    /// of what the server can do: MLST is tried, so folders list by MLSD with dates to the
    /// second, and MFMT is tried on the first file and not again once the server has no such
    /// command.
    #[test]
    fn features_that_cant_be_read_are_found_by_trying() {
        let at = SystemTime::UNIX_EPOCH + Duration::from_secs(1_577_934_245);
        let commands = |heard: &std::sync::Mutex<Vec<String>>, verb: &str| heard.lock().unwrap().iter().filter(|l| l.starts_with(verb)).count();

        // rclone's: MLST among them, no MFMT.
        let (server, heard) = fake(&["UTF8", "MLST Type*;Modify*;Size*;", "", "no MFMT"]);
        let mut c = Ftp::connect(&server, "p", &crate::tls::Trust::default()).unwrap();
        assert!(c.mlsd && c.mfmt.is_none(), "MLST answered, MFMT not known yet");
        assert_eq!(commands(&heard, "OPTS UTF8 ON"), 1);
        assert_eq!(c.set_modified("/a.txt", at), Ok(false));
        assert_eq!(c.mfmt, Some(false));
        assert_eq!(c.set_modified("/b.txt", at), Ok(false));
        assert_eq!(commands(&heard, "MFMT"), 1, "asked once");
        assert!(c.alive());

        // One that takes MFMT though its list can't be read, and has no MLST.
        let (server, heard) = fake(&["", "UTF8"]);
        let mut c = Ftp::connect(&server, "p", &crate::tls::Trust::default()).unwrap();
        assert!(!c.mlsd && c.mfmt.is_none());
        // A file it won't date doesn't say the command is missing.
        assert_eq!(c.set_modified("/locked.txt", at), Ok(false));
        assert_eq!(c.mfmt, None);
        assert_eq!(c.set_modified("/a.txt", at), Ok(true));
        assert_eq!((c.mfmt, commands(&heard, "MFMT")), (Some(true), 2));
    }

    /// Both ways of listing, MLSD and LIST, against `rclone serve ftp`, whatever it offers.
    #[test]
    #[ignore]
    fn lists_with_and_without_mlsd() {
        let dir = std::env::temp_dir().join(format!("oe-ftp-list-{}", std::process::id()));
        std::fs::create_dir_all(dir.join("Pasta de fotos")).unwrap();
        std::fs::write(dir.join("Pasta de fotos/a b.txt"), b"12345").unwrap();
        let mut child = std::process::Command::new("rclone")
            .args(["serve", "ftp", &dir.display().to_string(), "--addr", "127.0.0.1:21250", "--passive-port", "21251-21270", "--user", "u", "--pass", "p"])
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
            .unwrap();
        while TcpStream::connect(("127.0.0.1", 21250)).is_err() {
            std::thread::sleep(Duration::from_millis(100));
        }
        let server = Server { id: "x".into(), name: "x".into(), protocol: Protocol::Ftp, brand: None, host: "127.0.0.1".into(), port: 21250, user: "u".into(), root: "/".into(), key: None, host_key: None, cert: None, connections: 4, implicit: false, base_id: String::new(), base_path: Vec::new(), base: None };
        let mut c = Ftp::connect(&server, "p", &crate::tls::Trust::default()).unwrap();
        let offered = c.mlsd;
        for mlsd in [true, false] {
            c.mlsd = mlsd;
            let top = c.list("/").unwrap();
            assert!(top.iter().any(|i| i.name == "Pasta de fotos" && i.is_dir), "mlsd {mlsd}: {top:?}");
            let inner = c.list("/Pasta de fotos").unwrap();
            assert_eq!(inner.iter().map(|i| (i.name.as_str(), i.size)).collect::<Vec<_>>(), [("a b.txt", Some(5))], "mlsd {mlsd}");
            assert!(c.stat("/Pasta de fotos").unwrap().is_some_and(|i| i.is_dir), "mlsd {mlsd}");
            assert_eq!(c.stat("/Pasta de fotos/a b.txt").unwrap().and_then(|i| i.size), Some(5), "mlsd {mlsd} (offered {offered})");
            assert_eq!(c.stat("/nada").unwrap(), None, "mlsd {mlsd}");
        }
        let _ = child.kill();
        let _ = child.wait();
        let _ = std::fs::remove_dir_all(&dir);
        eprintln!("rclone offers MLSD: {offered}");
    }
}

