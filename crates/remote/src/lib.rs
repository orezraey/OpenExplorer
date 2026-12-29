//! FTP, SFTP, SMB and WebDAV servers for Open Explorer: the servers the user added, their passwords in
//! the OS credential store, and one blocking connection type the panes list and copy through.
//!
//! Everything here blocks; the app runs it on background threads.

mod b2;
mod box_cloud;
mod crypt;
mod dav;
mod dropbox;
mod ftp;
mod mega;
mod onedrive;
mod s3;
mod seafile;
mod sftp;
mod smb;
mod telegram;
pub mod store;
mod tls;

use std::io::{Read, Write};
use std::collections::HashMap;
use std::sync::{Condvar, Mutex};
use std::time::{Duration, Instant, SystemTime};

use openexplorer_i18n::{t, tr};
use serde::{Deserialize, Serialize};

pub use crypt::try_password;
pub use dav::set_log as set_dav_log;
pub use store::Store;
pub use tls::{Rejected, fingerprint};

/// Errors are shown to the user as they are, so they're plain sentences in the interface's
/// language (see `openexplorer_i18n`).
pub type Result<T> = std::result::Result<T, String>;

/// How long connecting, or a stalled answer, may take before giving up.
pub const TIMEOUT: Duration = Duration::from_secs(20);

/// Returned by a transfer whose progress callback asked it to stop.
pub const CANCELLED: &str = "Cancelado.";

/// The largest file read whole into memory for preview; larger ones stream by range where supported.
pub const STREAM_CAP: u64 = 64 << 20;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Protocol {
    Ftp,
    /// FTP over TLS, explicit (AUTH TLS on the usual port).
    Ftps,
    Sftp,
    /// WebDAV over plain HTTP.
    Dav,
    /// WebDAV over HTTPS.
    Davs,
    /// A MEGA account (see `mega.rs`). Never written to `servers.json`: MEGA accounts are kept
    /// apart, so an older app reading that list doesn't meet a protocol it can't read.
    Mega,
    /// A Dropbox account (see `dropbox.rs`), kept apart like MEGA's.
    Dropbox,
    /// A Backblaze B2 application key (see `b2.rs`); kept apart like MEGA.
    B2,
    /// A Box account (see `box_cloud.rs`), kept apart like Dropbox.
    Box,
    /// A OneDrive account (see `onedrive.rs`), kept apart from `servers.json` as MEGA is.
    OneDrive,
    /// A Telegram account's storage channel (see `telegram.rs`), kept apart as MEGA is.
    Telegram,
    /// An S3-compatible account (see `s3.rs`), kept apart from `servers.json` as B2 is.
    S3,
    /// A Seafile account (see `seafile.rs`), kept apart from `servers.json` as MEGA is.
    Seafile,
    /// An encrypted folder on another server or account, in rclone's crypt format (see
    /// `crypt.rs`); kept apart in `crypt.json` as MEGA is.
    Crypt,
    /// A shared folder of a NAS or a Windows computer (see `smb.rs`); kept apart in `smb.json` as
    /// MEGA is.
    Smb,
}

impl Protocol {
    pub const ALL: [Protocol; 5] = [Protocol::Sftp, Protocol::Ftps, Protocol::Ftp, Protocol::Davs, Protocol::Dav];

    pub fn label(self) -> &'static str {
        match self {
            Protocol::Ftp => "FTP",
            Protocol::Ftps => "FTPS",
            Protocol::Sftp => "SFTP",
            Protocol::Dav => "WebDAV (http)",
            Protocol::Davs => "WebDAV (https)",
            Protocol::Mega => "MEGA",
            Protocol::Dropbox => "Dropbox",
            Protocol::B2 => "Backblaze B2",
            Protocol::Box => "Box",
            Protocol::OneDrive => "OneDrive",
            Protocol::Telegram => "Telegram",
            Protocol::S3 => "S3",
            Protocol::Seafile => "Seafile",
            Protocol::Crypt => "Crypt",
            Protocol::Smb => "SMB",
        }
    }

    /// The protocol picker's label, short enough for its segment.
    pub fn short(self) -> &'static str {
        match self {
            Protocol::Dav => "WebDAV http",
            Protocol::Davs => "WebDAV",
            p => p.label(),
        }
    }

    /// The scheme of the server's address: `sftp://user@host/...`.
    pub fn scheme(self) -> &'static str {
        match self {
            Protocol::Ftp => "ftp",
            Protocol::Ftps => "ftps",
            Protocol::Sftp => "sftp",
            Protocol::Dav => "http",
            Protocol::Davs => "https",
            Protocol::Mega => "mega",
            Protocol::Dropbox => "dropbox",
            Protocol::B2 => "b2",
            Protocol::Box => "box",
            Protocol::OneDrive => "onedrive",
            Protocol::Telegram => "telegram",
            Protocol::S3 => "s3",
            Protocol::Seafile => "seafile",
            Protocol::Crypt => "crypt",
            Protocol::Smb => "smb",
        }
    }

    pub fn from_scheme(s: &str) -> Option<Protocol> {
        Some(match s.to_ascii_lowercase().as_str() {
            "ftp" => Protocol::Ftp,
            "ftps" | "ftpes" => Protocol::Ftps,
            "sftp" | "ssh" => Protocol::Sftp,
            "smb" | "cifs" => Protocol::Smb,
            "http" | "dav" | "webdav" => Protocol::Dav,
            "https" | "davs" | "webdavs" => Protocol::Davs,
            _ => return None,
        })
    }

    pub fn default_port(self) -> u16 {
        match self {
            Protocol::Ftp | Protocol::Ftps => 21,
            Protocol::Sftp => 22,
            Protocol::Smb => 445,
            Protocol::Dav => 80,
            Protocol::Davs | Protocol::Mega | Protocol::Dropbox | Protocol::B2 | Protocol::Box | Protocol::OneDrive | Protocol::Telegram | Protocol::S3 | Protocol::Seafile => 443,
            // Reached through another server's connection: no port of its own.
            Protocol::Crypt => 0,
        }
    }

    /// Whether the password crosses the network in the clear.
    pub fn plain(self) -> bool {
        matches!(self, Protocol::Ftp | Protocol::Dav)
    }

    /// Whether a file sent again to the same path replaces what the first try left, rather than
    /// adding a second file beside it (MEGA's twins, Telegram's messages, a Drive's ids): a file
    /// server's. Only there may an upload cut short be sent again without asking.
    pub fn by_path(self) -> bool {
        matches!(self, Protocol::Ftp | Protocol::Ftps | Protocol::Sftp | Protocol::Dav | Protocol::Davs | Protocol::Smb)
    }
}

/// A known cloud/NAS software preset running on top of a server protocol (such as WebDAV),
/// kept so the tree and edit dialog show its own icon and defaults. The cloud services are the
/// WebDAV ones offered ready-made in "Registrar conta" (the app's `services.rs`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Brand {
    Nextcloud,
    OwnCloud,
    Koofr,
    InfiniCloud,
    MagentaCloud,
    MailRu,
    Yandex,
    Stack,
    Onlime,
    HiDrive,
    HiDriveIonos,
    KDrive,
    PCloud,
    PCloudEu,
    MailCom,
    AwsS3,
    Wasabi,
    IdriveE2,
    CloudflareR2,
    AlibabaOss,
    FlexibleEngine,
}

impl Brand {
    pub const ALL: [Brand; 21] = [
        Brand::Nextcloud,
        Brand::OwnCloud,
        Brand::Koofr,
        Brand::InfiniCloud,
        Brand::MagentaCloud,
        Brand::MailRu,
        Brand::Yandex,
        Brand::Stack,
        Brand::Onlime,
        Brand::HiDrive,
        Brand::HiDriveIonos,
        Brand::KDrive,
        Brand::PCloud,
        Brand::PCloudEu,
        Brand::MailCom,
        Brand::AwsS3,
        Brand::Wasabi,
        Brand::IdriveE2,
        Brand::CloudflareR2,
        Brand::AlibabaOss,
        Brand::FlexibleEngine,
    ];

    /// How `servers.json` names it (serde's lowercase name).
    pub fn key(self) -> &'static str {
        match self {
            Brand::Nextcloud => "nextcloud",
            Brand::OwnCloud => "owncloud",
            Brand::Koofr => "koofr",
            Brand::InfiniCloud => "infinicloud",
            Brand::MagentaCloud => "magentacloud",
            Brand::MailRu => "mailru",
            Brand::Yandex => "yandex",
            Brand::Stack => "stack",
            Brand::Onlime => "onlime",
            Brand::HiDrive => "hidrive",
            Brand::HiDriveIonos => "hidriveionos",
            Brand::KDrive => "kdrive",
            Brand::PCloud => "pcloud",
            Brand::PCloudEu => "pcloudeu",
            Brand::MailCom => "mailcom",
            Brand::AwsS3 => "awss3",
            Brand::Wasabi => "wasabi",
            Brand::IdriveE2 => "idrivee2",
            Brand::CloudflareR2 => "cloudflarer2",
            Brand::AlibabaOss => "alibabaoss",
            Brand::FlexibleEngine => "flexibleengine",
        }
    }

    pub fn from_s3_preset(preset: openexplorer_s3::Preset) -> Option<Brand> {
        match preset {
            openexplorer_s3::Preset::Aws => Some(Brand::AwsS3),
            openexplorer_s3::Preset::Wasabi => Some(Brand::Wasabi),
            openexplorer_s3::Preset::IdriveE2 => Some(Brand::IdriveE2),
            openexplorer_s3::Preset::CloudflareR2 => Some(Brand::CloudflareR2),
            openexplorer_s3::Preset::AlibabaOss => Some(Brand::AlibabaOss),
            openexplorer_s3::Preset::FlexibleEngine => Some(Brand::FlexibleEngine),
            openexplorer_s3::Preset::Custom => None,
        }
    }

    pub fn s3_preset(self) -> Option<openexplorer_s3::Preset> {
        match self {
            Brand::AwsS3 => Some(openexplorer_s3::Preset::Aws),
            Brand::Wasabi => Some(openexplorer_s3::Preset::Wasabi),
            Brand::IdriveE2 => Some(openexplorer_s3::Preset::IdriveE2),
            Brand::CloudflareR2 => Some(openexplorer_s3::Preset::CloudflareR2),
            Brand::AlibabaOss => Some(openexplorer_s3::Preset::AlibabaOss),
            Brand::FlexibleEngine => Some(openexplorer_s3::Preset::FlexibleEngine),
            Brand::Nextcloud
            | Brand::OwnCloud
            | Brand::Koofr
            | Brand::InfiniCloud
            | Brand::MagentaCloud
            | Brand::MailRu
            | Brand::Yandex
            | Brand::Stack
            | Brand::Onlime
            | Brand::HiDrive
            | Brand::HiDriveIonos
            | Brand::KDrive
            | Brand::PCloud
            | Brand::PCloudEu
            | Brand::MailCom => None,
        }
    }
}

/// A brand this version doesn't know (a newer one's) reads as none: the server stays plain.
fn deserialize_brand<'de, D: serde::Deserializer<'de>>(d: D) -> std::result::Result<Option<Brand>, D::Error> {
    let raw = Option::<String>::deserialize(d)?;
    Ok(raw.and_then(|r| Brand::ALL.into_iter().find(|b| b.key() == r)))
}

/// A server the user added. Its password, if any, is in the credential store under `id`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Server {
    pub id: String,
    /// What the tree shows.
    pub name: String,
    pub protocol: Protocol,
    #[serde(default, deserialize_with = "deserialize_brand", skip_serializing_if = "Option::is_none")]
    pub brand: Option<Brand>,
    pub host: String,
    pub port: u16,
    #[serde(default)]
    pub user: String,
    /// The folder the server opens in, which its listing hangs from: "/" or "/home/ana", or a
    /// WebDAV address's path ("/remote.php/dav/files/ana").
    pub root: String,
    /// An SSH private key to log in with, instead of or besides the password.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub key: Option<String>,
    /// SFTP: the host key's fingerprint seen when it was added; a different key is refused.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub host_key: Option<String>,
    /// FTPS and https: the fingerprint of a certificate the usual authorities don't vouch for
    /// (a NAS's own) that the user chose to trust; any other such certificate is refused.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cert: Option<String>,
    /// How many connections to it may be open at once, from 1 to [`MOST_CONNECTIONS`]: some
    /// servers cap them per user.
    #[serde(default = "usual_connections")]
    pub connections: u8,
    /// FTPS that starts with TLS (implicit) rather than switching to it (explicit): port 990,
    /// or a server found not to greet in the clear when it was added.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub implicit: bool,
    /// An encrypted folder ([`Protocol::Crypt`]): the id of the server or account it's kept on,
    /// and the folders from that one's root down to it.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub base_id: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub base_path: Vec<String>,
    /// That server or account, as the app found it; `None` once it's gone.
    #[serde(skip)]
    pub base: Option<Box<Server>>,
}

/// The connections a server gets unless told otherwise.
pub const USUAL_CONNECTIONS: u8 = 4;
/// The most a server may get.
pub const MOST_CONNECTIONS: u8 = 10;

fn usual_connections() -> u8 {
    USUAL_CONNECTIONS
}

impl Server {
    /// The server a MEGA account shows as in the panes: its e-mail is the user, its session in
    /// the MEGA crate's own store.
    pub fn mega(email: &str) -> Server {
        Server {
            id: format!("mega:{email}"),
            name: email.to_string(),
            protocol: Protocol::Mega,
            brand: None,
            host: "mega.nz".into(),
            port: 443,
            user: email.to_string(),
            root: "/".into(),
            key: None,
            host_key: None,
            cert: None,
            connections: 6,
            implicit: false,
            base_id: String::new(), base_path: Vec::new(), base: None,
        }
    }

    pub fn is_mega(&self) -> bool {
        self.protocol == Protocol::Mega
    }

    /// The server a Dropbox account shows as in the panes: its e-mail is the user, its refresh
    /// token in the Dropbox crate's own store.
    pub fn dropbox(email: &str) -> Server {
        Server { id: format!("dropbox:{email}"), protocol: Protocol::Dropbox, host: "dropbox.com".into(), ..Server::mega(email) }
    }

    pub fn is_dropbox(&self) -> bool {
        self.protocol == Protocol::Dropbox
    }

    /// The server a Backblaze B2 key shows as in the panes: its key ID is the user, its
    /// application key in the B2 crate's own store. `name` is what the tree shows.
    pub fn b2(key_id: &str, name: &str) -> Server {
        Server {
            id: format!("b2:{key_id}"),
            name: name.to_string(),
            protocol: Protocol::B2,
            brand: None,
            host: "backblazeb2.com".into(),
            port: 443,
            user: key_id.to_string(),
            root: "/".into(),
            key: None,
            host_key: None,
            cert: None,
            connections: 6,
            implicit: false,
            base_id: String::new(), base_path: Vec::new(), base: None,
        }
    }

    pub fn is_b2(&self) -> bool {
        self.protocol == Protocol::B2
    }

    /// The server a Box account shows as in the panes: its e-mail is the user, its refresh
    /// token in the Box crate's own store.
    pub fn box_cloud(email: &str) -> Server {
        Server { id: format!("box:{email}"), protocol: Protocol::Box, host: "api.box.com".into(), ..Server::mega(email) }
    }

    pub fn is_box(&self) -> bool {
        self.protocol == Protocol::Box
    }

    /// The server a OneDrive account shows as: the drive's id is the user (the account's key in
    /// the OneDrive crate), its e-mail the name.
    pub fn onedrive(drive: &str, email: &str) -> Server {
        Server { id: format!("onedrive:{drive}"), name: email.to_string(), protocol: Protocol::OneDrive, host: "graph.microsoft.com".into(), user: drive.to_string(), connections: 6, ..Server::mega("") }
    }

    pub fn is_onedrive(&self) -> bool {
        self.protocol == Protocol::OneDrive
    }

    /// The server a Telegram account shows as: its user id is the user (the account's key in the
    /// Telegram crate), the person's name on Telegram the name.
    pub fn telegram(user_id: i64, name: &str) -> Server {
        Server { id: format!("telegram:{user_id}"), name: name.to_string(), protocol: Protocol::Telegram, host: "telegram.org".into(), user: user_id.to_string(), connections: 6, ..Server::mega("") }
    }

    pub fn is_telegram(&self) -> bool {
        self.protocol == Protocol::Telegram
    }

    /// The server an S3-compatible account shows as in the panes: `id` is the account key
    /// (stored in `user` for `openexplorer_s3::reach`), `endpoint` is the service URL, and
    /// `name` is what the tree shows.
    pub fn s3(id: &str, endpoint: &str, name: &str) -> Server {
        let (host, port) = parse_host_port(endpoint);
        Server {
            id: format!("s3:{id}"),
            name: name.to_string(),
            protocol: Protocol::S3,
            host,
            port,
            user: id.to_string(),
            connections: 6,
            ..Server::mega("")
        }
    }

    pub fn is_s3(&self) -> bool {
        self.protocol == Protocol::S3
    }

    pub fn with_s3_preset(mut self, preset: openexplorer_s3::Preset) -> Server {
        self.brand = Brand::from_s3_preset(preset);
        self
    }

    /// The server a Seafile account shows as in the panes: `id` is the account key (stored in
    /// `user` for `openexplorer_seafile::reach`), `url` is the server URL, and `name` is what
    /// the tree shows.
    pub fn seafile(id: &str, url: &str, name: &str) -> Server {
        let (host, port) = parse_host_port(url);
        Server {
            id: format!("seafile:{id}"),
            name: name.to_string(),
            protocol: Protocol::Seafile,
            host,
            port,
            user: id.to_string(),
            connections: 6,
            ..Server::mega("")
        }
    }

    pub fn is_seafile(&self) -> bool {
        self.protocol == Protocol::Seafile
    }

    /// `sftp://ana@host:2222`, the port only when it isn't the usual one. Never the password.
    pub fn address(&self) -> String {
        if self.is_mega() {
            return format!("mega://{}", self.user);
        }
        if self.is_dropbox() {
            return format!("dropbox://{}", self.user);
        }
        if self.is_box() {
            return format!("box://{}", self.user);
        }
        // Bucket names are unique across B2: an address names the bucket, not the key.
        if self.is_b2() {
            return "b2://".into();
        }
        if self.is_onedrive() {
            return format!("onedrive://{}", self.name);
        }
        // The user id: a name on Telegram is neither unique nor fixed.
        if self.is_telegram() {
            return format!("telegram://{}", self.user);
        }
        if self.is_s3() {
            return format!("s3://{}", self.user);
        }
        if self.is_seafile() {
            return format!("seafile://{}", self.user);
        }
        if self.protocol == Protocol::Crypt {
            return format!("crypt://{}", self.name);
        }
        let user = if self.user.is_empty() { String::new() } else { format!("{}@", encode_user(&self.user)) };
        let host = if self.host.contains(':') { format!("[{}]", self.host) } else { self.host.clone() };
        let port = if self.port == self.protocol.default_port() { String::new() } else { format!(":{}", self.port) };
        format!("{}://{user}{host}{port}", self.protocol.scheme())
    }

    /// How many connections it gets, within bounds.
    pub fn limit(&self) -> usize {
        // An encrypted folder's connections are logins to the account it sits on.
        if let Some(base) = &self.base {
            return base.limit();
        }
        self.connections.clamp(1, MOST_CONNECTIONS) as usize
    }

    /// Whether this server or account supports random-access range streaming for media preview.
    pub fn supports_stream(&self) -> bool {
        match self.protocol {
            Protocol::Sftp
            | Protocol::Smb
            | Protocol::Dav
            | Protocol::Davs
            | Protocol::Mega
            | Protocol::Dropbox
            | Protocol::B2
            | Protocol::Box
            | Protocol::OneDrive
            | Protocol::S3 => true,
            Protocol::Ftp | Protocol::Ftps | Protocol::Telegram | Protocol::Seafile | Protocol::Crypt => false,
        }
    }

    /// The full path on the server of `segs` under [`Server::root`].
    pub fn path(&self, segs: &[String]) -> String {
        join(&self.root, segs)
    }
}

fn encode_user(u: &str) -> String {
    u.replace('%', "%25").replace('@', "%40").replace(':', "%3A").replace('/', "%2F")
}

/// Extracts `(host, port)` from an `http://` or `https://` URL without extra dependencies.
fn parse_host_port(url: &str) -> (String, u16) {
    let (default_port, rest) = if let Some(r) = url.strip_prefix("http://") {
        (80u16, r)
    } else if let Some(r) = url.strip_prefix("https://") {
        (443u16, r)
    } else {
        (443u16, url)
    };
    let authority = rest.split('/').next().unwrap_or("");
    if let Some(bracketed) = authority.strip_prefix('[')
        && let Some((ipv6, after)) = bracketed.split_once(']')
    {
        let port = after.strip_prefix(':').and_then(|p| p.parse().ok()).unwrap_or(default_port);
        return (ipv6.to_string(), port);
    }
    match authority.rsplit_once(':') {
        Some((h, p)) if !h.is_empty() && p.parse::<u16>().is_ok() => (h.to_string(), p.parse().unwrap()),
        _ => (authority.to_string(), default_port),
    }
}

/// `root` + `segs`, with one `/` between each: `join("/a", ["b"])` is "/a/b".
pub fn join(root: &str, segs: &[String]) -> String {
    let mut out = root.trim_end_matches('/').to_string();
    for s in segs {
        out.push('/');
        out.push_str(s);
    }
    if out.is_empty() { "/".into() } else { out }
}

/// What a folder holds.
#[derive(Clone, Debug, PartialEq)]
pub struct Item {
    pub name: String,
    pub is_dir: bool,
    pub size: Option<u64>,
    pub modified: Option<SystemTime>,
    /// A symbolic link: listed as what it points to, but deleting it removes only the link.
    pub link: bool,
}

/// Called with the bytes moved so far, never fewer than before (see [`onward`]); `false` stops
/// the transfer with [`CANCELLED`].
pub type Progress<'a> = &'a mut dyn FnMut(u64) -> bool;

/// A transfer's progress that never goes back, as every [`Conn`] hands it on: a part or a file
/// a cloud service is sent again (after a busy answer, or OneDrive's upload session past
/// 4 MiB) starts its count over, and the queue's rows add what's new since the last count.
/// SFTP, FTP and WebDAV count up by themselves (see [`pump`]); the cloud accounts' connections
/// pass what their crates report through this.
pub(crate) fn onward(progress: Progress<'_>) -> impl FnMut(u64) -> bool + '_ {
    let mut top = 0;
    move |n| {
        top = top.max(n);
        progress(top)
    }
}

/// [`onward`] for each file of a batch ([`Conn::upload_files`]).
pub(crate) fn onward_each(progress: &mut dyn FnMut(usize, u64) -> bool) -> impl FnMut(usize, u64) -> bool + '_ {
    let mut top: Vec<u64> = Vec::new();
    move |i, n| {
        if top.len() <= i {
            top.resize(i + 1, 0);
        }
        top[i] = top[i].max(n);
        progress(i, top[i])
    }
}

/// A logged-in connection. FTP serves one command at a time, so a connection is never shared:
/// each job takes one from the [`Pool`] and gives it back.
pub trait Conn: Send {
    /// The folder `dir`'s items, without `.` and `..`.
    fn list(&mut self, dir: &str) -> Result<Vec<Item>>;
    /// [`Conn::list`] in pages, each given to `page` as it comes, with whether more follow, so a
    /// big folder shows as it loads; `page` answering false stops. One page where the service
    /// sends the folder whole.
    fn list_pages(&mut self, dir: &str, page: &mut dyn FnMut(Vec<Item>, bool) -> bool) -> Result<()> {
        page(self.list(dir)?, false);
        Ok(())
    }
    /// The item at `path`, or `None` when there's nothing there.
    fn stat(&mut self, path: &str) -> Result<Option<Item>>;
    /// [`Conn::stat`] asked of the service now, where the account would answer from what it keeps.
    fn stat_now(&mut self, path: &str) -> Result<Option<Item>> {
        self.stat(path)
    }
    fn mkdir(&mut self, path: &str) -> Result<()>;
    /// Renames or moves, within the server. Fails if `to` exists.
    fn rename(&mut self, from: &str, to: &str) -> Result<()>;
    fn remove_file(&mut self, path: &str) -> Result<()>;
    /// An empty folder.
    fn remove_dir(&mut self, path: &str) -> Result<()>;
    /// Writes the file at `path` into `out`.
    fn download(&mut self, path: &str, out: &mut dyn Write, progress: Progress) -> Result<()>;
    /// Writes the file at `path` into `file` (opened read+write so providers may verify hashes),
    /// using parallel segments for large files when `segmented` is true and supported; defaults
    /// to [`Conn::download`].
    fn download_file(&mut self, path: &str, file: &std::fs::File, segmented: bool, progress: Progress) -> Result<()> {
        let _ = segmented;
        let mut out = file;
        self.download(path, &mut out, progress)
    }
    /// Reads bytes `[start, end)` of `path` (clamped at EOF) for stream `session`, cancelling
    /// with [`CANCELLED`] when `keep_going` returns `false`.
    fn read_range(&mut self, path: &str, session: u64, start: u64, end: u64, keep_going: &dyn Fn() -> bool) -> Result<Vec<u8>> {
        let _ = (path, session, start, end, keep_going);
        Err(t!("remote.the_server_doesnt_allow_that").into())
    }
    /// Creates or replaces the file at `path` with the `len` bytes of `src`.
    fn upload(&mut self, path: &str, src: &mut dyn Read, len: u64, progress: Progress) -> Result<()>;
    /// The folder the server puts the user in at login.
    fn home(&mut self) -> Result<String>;

    /// Sends the file `local` on this computer to `path`, as [`Conn::upload`] does; a server
    /// that can tell it already has the same bytes may skip sending them.
    fn upload_file(&mut self, path: &str, local: &std::path::Path, progress: Progress) -> Result<()> {
        send_file(self, path, local, progress)
    }

    /// Whether the protocol has a request that gives a file a date, which
    /// [`Conn::set_modified`] then makes. Not so by default: of a service that has none, or
    /// whose uploads carry the date themselves, nothing here says whether a date was kept.
    fn sets_dates(&self) -> bool {
        false
    }

    /// Gives the file at `path` the modification time `at`. `false` when the server has no way
    /// to (FTP without MFMT) or won't: nothing by default.
    fn set_modified(&mut self, _path: &str, _at: SystemTime) -> Result<bool> {
        Ok(false)
    }

    /// [`Conn::upload_file`] of a file that is to keep the date `modified` on the server, as a
    /// synchronization needs: with the date of the upload, the copy would read as newer than
    /// what it was copied from, and be copied again the next time. Returns whether the server
    /// kept the date, or `None` where that isn't known (see [`Conn::sets_dates`]). A date the
    /// server can't or won't keep is not a failed upload.
    fn upload_file_dated(&mut self, path: &str, local: &std::path::Path, modified: SystemTime, progress: Progress) -> Result<Option<bool>> {
        self.upload_file(path, local, progress)?;
        Ok(if self.sets_dates() { Some(self.set_modified(path, modified).unwrap_or(false)) } else { None })
    }

    /// Whether `path` is a symbolic link itself.
    fn is_link(&mut self, path: &str) -> Result<bool>;

    /// [`Conn::list`] of a folder found in a walk that doesn't go through links; `None` when it's
    /// one after all, which an SMB server may leave out of the listing that named it.
    fn list_unless_link(&mut self, dir: &str) -> Result<Option<Vec<Item>>> {
        self.list(dir).map(Some)
    }

    /// Whether a walk from above `path` (a search, a size, a whole-folder copy) passes over it:
    /// a Telegram account's folder of chats and each chat in it, thousands of them read a month
    /// at a time. A walk that starts in a chat goes into its months.
    fn passed_over(&mut self, _path: &str) -> bool {
        false
    }

    /// Before a walk through folder `dir` (already listed) and the folders in it: reads those
    /// folders ahead, many in a request, where the server allows it, so listing them each
    /// costs nothing. Nothing by default.
    fn read_ahead(&mut self, _dir: &str) {}

    /// Copies a file or a whole folder within the server, on the server's side; `false` when
    /// the protocol has no such command (FTP, SFTP), and the bytes have to go through the app.
    /// Fails if `to` exists.
    fn copy(&mut self, from: &str, to: &str) -> Result<bool> {
        let _ = (from, to);
        Ok(false)
    }

    /// [`Conn::rename`] of each `(from, to)`: each one's result, in order, one failing leaving
    /// the others to go on. A server with a batch command (Dropbox) does them in a few requests
    /// (see [`Conn::batches`]).
    fn rename_many(&mut self, moves: &[(String, String)]) -> Vec<Result<()>> {
        moves.iter().map(|(from, to)| self.rename(from, to)).collect()
    }

    /// [`Conn::copy`] of each `(from, to)`: each one's result, in order, as `rename_many`.
    fn copy_many(&mut self, copies: &[(String, String)]) -> Vec<Result<bool>> {
        copies.iter().map(|(from, to)| self.copy(from, to)).collect()
    }

    /// [`Conn::upload_file`] of each `(path, local)`: each one's result, in order.
    /// `progress(i, bytes)` hears file `i`'s bytes so far, never fewer than before; `false`
    /// stops that file with [`CANCELLED`], and the others go on. A server that takes files in
    /// batches sends them together (see [`Conn::batches`]).
    fn upload_files(&mut self, files: &[(String, std::path::PathBuf)], progress: &mut dyn FnMut(usize, u64) -> bool) -> Vec<Result<()>> {
        files.iter().enumerate().map(|(i, (path, local))| self.upload_file(path, local, &mut |n| progress(i, n))).collect()
    }

    /// How many items are worth giving [`Conn::rename_many`], [`Conn::copy_many`] and
    /// [`Conn::upload_files`] at once, and the largest file worth putting in an upload batch:
    /// `(1, 0)` where they go one by one anyway.
    fn batches(&self) -> (usize, u64) {
        (1, 0)
    }

    /// A file, or a folder and all it holds. A link, to a folder or not, goes alone: what it
    /// points to stays.
    fn remove(&mut self, path: &str, is_dir: bool) -> Result<()> {
        if !is_dir || self.is_link(path)? {
            return self.remove_file(path);
        }
        remove_tree(self, path)
    }

    /// A path that keeps naming the item at `path` while the items around it change, for a
    /// batch that works through several: the path itself, except where a listing's names can
    /// shift as items go (MEGA's twins, shown as "name (2)").
    fn pin(&mut self, path: &str) -> Result<String> {
        Ok(path.to_string())
    }

    /// Whether the connection still answers, to reuse it from the pool.
    fn alive(&mut self) -> bool;

    /// Whether it can go back to the pool once its job ends: not after a transfer stopped
    /// midway, which can leave the server's answers out of step.
    fn reusable(&self) -> bool {
        true
    }
}

/// [`Conn::upload`] of the file `local`.
pub(crate) fn send_file<C: Conn + ?Sized>(c: &mut C, path: &str, local: &std::path::Path, progress: Progress) -> Result<()> {
    let mut file = std::fs::File::open(local).map_err(|e| tr!("common.couldnt_open_local_error", local = local.display(), error = e))?;
    let len = file.metadata().map(|m| m.len()).unwrap_or(0);
    c.upload(path, &mut file, len, progress)
}

/// Empties folder `path` and removes it, never going through a link.
fn remove_tree<C: Conn + ?Sized>(c: &mut C, path: &str) -> Result<()> {
    for item in c.list(path)? {
        let child = format!("{}/{}", path.trim_end_matches('/'), item.name);
        if item.is_dir && !item.link {
            remove_tree(c, &child)?;
        } else {
            c.remove_file(&child)?;
        }
    }
    c.remove_dir(path)
}

/// Logs in to `server` with the TLS trust `trust` gives. `secret` is its password (or the key's
/// passphrase).
fn open(server: &Server, secret: &str, trust: &tls::Trust) -> Result<Box<dyn Conn>> {
    match server.protocol {
        Protocol::Ftp | Protocol::Ftps => Ok(Box::new(ftp::Ftp::connect(server, secret, trust)?)),
        Protocol::Sftp => Ok(Box::new(sftp::Sftp::connect(server, secret)?)),
        Protocol::Smb => Ok(Box::new(smb::Smb::connect(server, secret)?)),
        Protocol::Dav | Protocol::Davs => Ok(Box::new(dav::Dav::connect(server, secret, trust)?)),
        Protocol::Mega => Ok(Box::new(mega::Mega::connect(server)?)),
        Protocol::Dropbox => Ok(Box::new(dropbox::Dropbox::connect(server)?)),
        Protocol::B2 => Ok(Box::new(b2::B2::connect(server)?)),
        Protocol::Box => Ok(Box::new(box_cloud::BoxConn::connect(server)?)),
        Protocol::OneDrive => Ok(Box::new(onedrive::OneDrive::connect(server)?)),
        Protocol::Telegram => Ok(Box::new(telegram::Telegram::connect(server)?)),
        Protocol::S3 => Ok(Box::new(s3::S3::connect(server)?)),
        Protocol::Seafile => Ok(Box::new(seafile::Seafile::connect(server)?)),
        Protocol::Crypt => Ok(Box::new(crypt::connect(server, secret)?)),
    }
}

/// Logs in to `server`. `secret` is its password (or the key's passphrase).
pub fn connect(server: &Server, secret: Option<&str>) -> Result<Box<dyn Conn>> {
    let trust = tls::Trust::new(server.cert.clone());
    open(server, secret.unwrap_or(""), &trust).map_err(|e| trust.refusal(&server.host).unwrap_or(e))
}

/// Why adding a server didn't work.
#[derive(Clone, Debug, PartialEq)]
pub enum Refusal {
    /// Its certificate isn't one the usual authorities vouch for (nor the one trusted before):
    /// the user may trust it by its fingerprint.
    Untrusted(Rejected),
    Failed(String),
}

impl std::fmt::Display for Refusal {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Refusal::Untrusted(r) => f.write_str(&tr!("remote.the_servers_certificate_is_not", why = r.why, fingerprint = r.fingerprint)),
            Refusal::Failed(e) => f.write_str(e),
        }
    }
}

impl From<String> for Refusal {
    fn from(e: String) -> Refusal {
        Refusal::Failed(e)
    }
}

/// Logs in to a server being added: checks the address, user and password, and fills in what
/// only the server knows (its home folder when no folder was given, its host key).
pub fn probe(server: &mut Server, secret: Option<&str>) -> std::result::Result<(), Refusal> {
    let secret = secret.unwrap_or("");
    let trust = tls::Trust::new(server.cert.clone());
    // Which FTPS it is, found out once here rather than at every connection.
    if server.protocol == Protocol::Ftps {
        // Silence on connecting can also be an explicit server slow to greet (a reverse DNS
        // lookup, say): implicit only if a greeting does come over TLS.
        server.implicit = server.port == 990 || ftp::silent(&server.host, server.port) && ftp::greets_over_tls(&server.host, server.port, &trust);
    }
    let opened = match server.protocol {
        // A key seen before is checked, never taken anew: a server changed under the same
        // address is refused.
        Protocol::Sftp if server.host_key.is_none() => sftp::Sftp::connect_seeing(server, secret).map(|(conn, seen)| {
            server.host_key = Some(seen);
            Box::new(conn) as Box<dyn Conn>
        }),
        _ => open(server, secret, &trust),
    };
    let mut conn = match (opened, trust.rejected()) {
        (Ok(c), _) => c,
        (Err(_), Some(r)) => return Err(Refusal::Untrusted(r)),
        (Err(e), None) => return Err(Refusal::Failed(e)),
    };
    if server.root.trim().is_empty() {
        server.root = conn.home()?;
    }
    let root = server.root.clone();
    match conn.stat(&root)? {
        Some(i) if i.is_dir => Ok(()),
        Some(_) => Err(Refusal::Failed(tr!("remote.root_is_a_file_not", root))),
        None => Err(Refusal::Failed(tr!("remote.the_folder_root_doesnt_exist", root))),
    }
}

/// An idle connection given back this recently is taken as alive without asking the server.
const FRESH: Duration = Duration::from_secs(15);
/// One idle longer is closed rather than asked: a connection a router dropped silently would
/// take a long timeout to answer.
const STALE: Duration = Duration::from_secs(120);

/// Open connections waiting to be used again, per server. Connecting takes a round trip or
/// several (TLS, SSH): a folder opened after another reuses the same login. At most
/// [`Server::limit`] are out at once, so a busy server (or one capped per user) isn't flooded by
/// a tree opening down a deep folder while a copy runs; another job waits for one to come back.
#[derive(Default)]
pub struct Pool {
    state: Mutex<Slots>,
    freed: Condvar,
}

struct Idle {
    id: String,
    conn: Box<dyn Conn>,
    since: Instant,
}

#[derive(Default)]
struct Slots {
    idle: Vec<Idle>,
    /// Connections out, per server.
    busy: HashMap<String, usize>,
    /// Bumped by [`Pool::forget`]: a connection made before (with the server's old address or
    /// password) isn't kept when its job ends.
    era: HashMap<String, u64>,
    /// An encrypted folder's id to the id of the account it sits on: forgetting the account
    /// forgets the folder's connections too, since each holds a login to the account.
    bases: HashMap<String, String>,
    /// Bumped by [`Pool::woke`]: no connection from before the system slept is kept.
    wakes: u64,
}

/// Closes connections on a thread of their own: closing politely waits on the network, which
/// mustn't hold the window or the pool.
fn close_later(conns: Vec<Box<dyn Conn>>) {
    if !conns.is_empty() {
        std::thread::spawn(move || drop(conns));
    }
}

/// A connection taken from the [`Pool`]: [`Lease::done`] gives it back for the next job;
/// dropped without it (after a panic, say) it's closed. Its place is freed either way.
pub struct Lease<'a> {
    conn: Option<Box<dyn Conn>>,
    pool: &'a Pool,
    id: String,
    era: u64,
    wakes: u64,
}

impl Lease<'_> {
    pub fn done(mut self) {
        let Some(conn) = self.conn.take() else { return };
        let mut st = self.pool.state.lock().unwrap_or_else(|e| e.into_inner());
        if conn.reusable() && st.era.get(&self.id).copied().unwrap_or(0) == self.era && st.wakes == self.wakes {
            st.idle.push(Idle { id: self.id.clone(), conn, since: Instant::now() });
        } else {
            drop(st);
            close_later(vec![conn]);
        }
    }
}

impl std::ops::Deref for Lease<'_> {
    type Target = dyn Conn;
    fn deref(&self) -> &(dyn Conn + 'static) {
        self.conn.as_deref().expect("a lease holds its connection")
    }
}

impl std::ops::DerefMut for Lease<'_> {
    fn deref_mut(&mut self) -> &mut (dyn Conn + 'static) {
        self.conn.as_deref_mut().expect("a lease holds its connection")
    }
}

impl Drop for Lease<'_> {
    fn drop(&mut self) {
        let mut st = self.pool.state.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(n) = st.busy.get_mut(&self.id) {
            *n = n.saturating_sub(1);
        }
        drop(st);
        self.pool.freed.notify_all();
    }
}

impl Pool {
    /// A connection to `server`: an idle one that still answers, else a new login once fewer
    /// than [`Server::limit`] are out. `secret` gives the password, asked only for a new login.
    pub fn take(&self, server: &Server, secret: impl Fn() -> Option<String>) -> Result<Lease<'_>> {
        Ok(self.take_all(&[(server, &secret)])?.remove(0))
    }

    /// A connection to each of two servers (or two to one), taken together: a job that held one
    /// while waiting for the other could wait forever on another job doing the same. Two to one
    /// server need it to allow two.
    pub fn take_two(&self, a: (&Server, &dyn Fn() -> Option<String>), b: (&Server, &dyn Fn() -> Option<String>)) -> Result<(Lease<'_>, Lease<'_>)> {
        if a.0.id == b.0.id && a.0.limit() < 2 {
            return Err(tr!("remote.server_allows_only_one_connection", server = a.0.name));
        }
        let mut both = self.take_all(&[a, b])?;
        let second = both.pop().expect("two leases");
        Ok((both.pop().expect("two leases"), second))
    }

    fn take_all(&self, wants: &[(&Server, &dyn Fn() -> Option<String>)]) -> Result<Vec<Lease<'_>>> {
        let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        for (sv, _) in wants {
            if let Some(base) = &sv.base {
                st.bases.insert(sv.id.clone(), base.id.clone());
            }
        }
        // Idle ones gone stale are closed, never asked.
        let (stale, keep): (Vec<Idle>, Vec<Idle>) = std::mem::take(&mut st.idle).into_iter().partition(|i| i.since.elapsed() > STALE);
        st.idle = keep;
        close_later(stale.into_iter().map(|i| i.conn).collect());
        // Each server must have room for all it's asked for (idle ones count among those out:
        // a server's idle and busy connections together stay within its limit).
        let fits = |st: &Slots| {
            wants.iter().all(|(sv, _)| {
                let asked = wants.iter().filter(|(o, _)| o.id == sv.id).count();
                st.busy.get(&sv.id).copied().unwrap_or(0) + asked <= sv.limit()
            })
        };
        while !fits(&st) {
            st = self.freed.wait(st).unwrap_or_else(|e| e.into_inner());
        }
        let mut found = Vec::new();
        for (sv, _) in wants {
            *st.busy.entry(sv.id.clone()).or_default() += 1;
            let idle = st.idle.iter().position(|i| i.id == sv.id).map(|i| st.idle.swap_remove(i));
            found.push((idle, st.era.get(&sv.id).copied().unwrap_or(0)));
        }
        let wakes = st.wakes;
        drop(st);
        // From here each place is its lease's: an error frees them as the leases drop.
        let mut leases: Vec<Lease<'_>> = wants.iter().zip(&found).map(|((sv, _), (_, era))| Lease { conn: None, pool: self, id: sv.id.clone(), era: *era, wakes }).collect();
        for ((lease, (sv, secret)), (idle, _)) in leases.iter_mut().zip(wants).zip(found) {
            // One used a moment ago is alive; an older one is asked, and replaced if gone.
            let reused = idle.and_then(|mut i| {
                if i.since.elapsed() < FRESH || i.conn.alive() {
                    Some(i.conn)
                } else {
                    close_later(vec![i.conn]);
                    None
                }
            });
            lease.conn = Some(match reused {
                Some(c) => c,
                None => connect(sv, secret().as_deref())?,
            });
        }
        Ok(leases)
    }

    /// Closes the idle connections to `id`, and those out when they come back: its address or
    /// password changed, or it was removed.
    pub fn forget(&self, id: &str) {
        let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let mut ids: Vec<String> = st.bases.iter().filter(|(_, base)| *base == id).map(|(folder, _)| folder.clone()).collect();
        ids.push(id.to_string());
        for id in &ids {
            *st.era.entry(id.clone()).or_default() += 1;
        }
        let (gone, keep): (Vec<Idle>, Vec<Idle>) = std::mem::take(&mut st.idle).into_iter().partition(|i| ids.contains(&i.id));
        st.idle = keep;
        drop(st);
        close_later(gone.into_iter().map(|i| i.conn).collect());
    }

    /// The system woke from sleep: every idle connection is closed, and those out are closed
    /// when they come back. A router or the server dropped them meanwhile, most likely without a
    /// word, and [`FRESH`] can't tell: the clock it's measured by may not count the time asleep.
    pub fn woke(&self) {
        let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        st.wakes += 1;
        let gone = std::mem::take(&mut st.idle);
        drop(st);
        close_later(gone.into_iter().map(|i| i.conn).collect());
    }

    /// How many wakes [`Pool::woke`] was told of: a job that keeps a connection for a run of items
    /// takes a new one once this moved on.
    pub fn wakes(&self) -> u64 {
        self.state.lock().unwrap_or_else(|e| e.into_inner()).wakes
    }
}

/// Failure kind returned by [`pump_split`] so resumable downloads never retry local write errors.
pub(crate) enum PumpErr {
    Read(String),
    Write(String),
    Cancelled,
}

/// Copies `src` to `out` in chunks, reporting the bytes so far and separating read vs write errors.
pub(crate) fn pump_split(src: &mut dyn Read, out: &mut dyn Write, progress: Progress) -> std::result::Result<u64, PumpErr> {
    let mut buf = vec![0u8; 256 * 1024];
    let mut done = 0u64;
    loop {
        let n = match src.read(&mut buf) {
            Ok(0) => return Ok(done),
            Ok(n) => n,
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(PumpErr::Read(tr!("remote.the_transfer_stopped_error", error = e))),
        };
        out.write_all(&buf[..n]).map_err(|e| PumpErr::Write(tr!("remote.the_transfer_stopped_error", error = e)))?;
        done += n as u64;
        if !progress(done) {
            return Err(PumpErr::Cancelled);
        }
    }
}

/// Copies `src` to `out` in chunks, reporting the bytes so far.
pub(crate) fn pump(src: &mut dyn Read, out: &mut dyn Write, progress: Progress) -> Result<u64> {
    pump_split(src, out, progress).map_err(|e| match e {
        PumpErr::Read(m) | PumpErr::Write(m) => m,
        PumpErr::Cancelled => CANCELLED.into(),
    })
}

/// The message for an I/O error while reaching a host.
pub(crate) fn unreachable(host: &str, e: &std::io::Error) -> String {
    use std::io::ErrorKind::*;
    match e.kind() {
        ConnectionRefused => tr!("remote.host_refused_the_connection_the", host),
        TimedOut | WouldBlock => tr!("remote.host_didnt_answer_in_time", host),
        NotFound => tr!("remote.couldnt_find_the_server_host", host),
        _ => tr!("remote.couldnt_connect_to_host_error", host, error = e),
    }
}

/// The socket address of `host:port`, for a connect with a timeout.
pub(crate) fn resolve(host: &str, port: u16) -> Result<std::net::SocketAddr> {
    use std::net::ToSocketAddrs;
    (host, port)
        .to_socket_addrs()
        .map_err(|_| tr!("remote.couldnt_find_the_server_host", host))?
        .next()
        .ok_or_else(|| tr!("remote.couldnt_find_the_server_host", host))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn server(protocol: Protocol, port: u16) -> Server {
        Server { id: "x".into(), name: "x".into(), protocol, brand: None, host: "nas".into(), port, user: "ana@casa".into(), root: "/".into(), key: None, host_key: None, cert: None, connections: 4, implicit: false, base_id: String::new(), base_path: Vec::new(), base: None }
    }

    #[test]
    fn progress_handed_on_never_goes_back() {
        let mut seen = Vec::new();
        let mut report = |n| {
            seen.push(n);
            true
        };
        let mut onward = onward(&mut report);
        for n in [10, 20, 0, 5, 30] {
            onward(n);
        }
        drop(onward);
        assert_eq!(seen, [10, 20, 20, 20, 30]);
        // Each file of a batch on its own.
        let mut seen = Vec::new();
        let mut report = |i, n| {
            seen.push((i, n));
            true
        };
        let mut each = onward_each(&mut report);
        for (i, n) in [(1, 10), (0, 4), (1, 3), (0, 8), (1, 12)] {
            each(i, n);
        }
        drop(each);
        assert_eq!(seen, [(1, 10), (0, 4), (1, 10), (0, 8), (1, 12)]);
    }

    #[test]
    fn addresses_leave_out_the_usual_port_and_never_carry_a_password() {
        assert_eq!(server(Protocol::Sftp, 22).address(), "sftp://ana%40casa@nas");
        assert_eq!(server(Protocol::Ftp, 2121).address(), "ftp://ana%40casa@nas:2121");
        assert_eq!(server(Protocol::Davs, 443).address(), "https://ana%40casa@nas");
    }

    #[test]
    fn forgetting_an_account_forgets_its_encrypted_folders() {
        let pool = Pool::default();
        {
            let mut st = pool.state.lock().unwrap();
            st.bases.insert("cofre".into(), "conta".into());
            for id in ["conta", "cofre", "outra"] {
                st.idle.push(Idle { id: id.into(), conn: Box::new(Fake(Vec::new())), since: Instant::now() });
            }
        }
        pool.forget("conta");
        let st = pool.state.lock().unwrap();
        let left: Vec<&str> = st.idle.iter().map(|i| i.id.as_str()).collect();
        assert_eq!(left, ["outra"]);
        assert_eq!(st.era.get("cofre"), Some(&1));
        // An encrypted folder gets as many connections as its account allows, counted apart
        // from the account's own.
        let mut base = server(Protocol::Sftp, 22);
        base.connections = 2;
        let mut folder = server(Protocol::Crypt, 0);
        folder.base = Some(Box::new(base));
        assert_eq!(folder.limit(), 2);
    }

    /// A server in memory: each path, whether it's a folder, whether it's a link (to `/alvo`).
    struct Fake(Vec<(String, bool, bool)>);

    impl Conn for Fake {
        fn list(&mut self, dir: &str) -> Result<Vec<Item>> {
            // A link to a folder lists what the folder holds.
            let real = if self.0.iter().any(|(p, _, l)| p == dir && *l) { "/alvo/".to_string() } else { format!("{}/", dir.trim_end_matches('/')) };
            Ok(self
                .0
                .iter()
                .filter(|(p, ..)| p.starts_with(&real) && !p[real.len()..].contains('/'))
                .map(|(p, d, l)| Item { name: p[real.len()..].into(), is_dir: *d, size: None, modified: None, link: *l })
                .collect())
        }
        fn stat(&mut self, _: &str) -> Result<Option<Item>> {
            unimplemented!()
        }
        fn mkdir(&mut self, _: &str) -> Result<()> {
            unimplemented!()
        }
        fn rename(&mut self, _: &str, _: &str) -> Result<()> {
            unimplemented!()
        }
        fn remove_file(&mut self, path: &str) -> Result<()> {
            self.0.retain(|(p, ..)| p != path);
            Ok(())
        }
        fn remove_dir(&mut self, path: &str) -> Result<()> {
            assert!(!self.0.iter().any(|(p, ..)| p.starts_with(&format!("{path}/"))), "{path} isn't empty");
            self.0.retain(|(p, ..)| p != path);
            Ok(())
        }
        fn download(&mut self, _: &str, _: &mut dyn Write, _: Progress) -> Result<()> {
            unimplemented!()
        }
        fn upload(&mut self, path: &str, _: &mut dyn Read, _: u64, _: Progress) -> Result<()> {
            self.0.push((path.into(), false, false));
            Ok(())
        }
        fn home(&mut self) -> Result<String> {
            unimplemented!()
        }
        fn is_link(&mut self, path: &str) -> Result<bool> {
            Ok(self.0.iter().any(|(p, _, l)| p == path && *l))
        }
        fn alive(&mut self) -> bool {
            true
        }
    }

    /// A service with no request for a file's date (it may keep the date by itself, as
    /// Telegram's uploads do, or not at all) sends the file and says nothing of the date: it is
    /// not counted among the ones known to have lost it.
    #[test]
    fn a_service_that_sets_no_dates_says_nothing_of_them() {
        let local = std::env::temp_dir().join(format!("oe-remote-dated-{}", std::process::id()));
        std::fs::write(&local, b"x").unwrap();
        let mut c = Fake(Vec::new());
        assert!(!c.sets_dates());
        assert_eq!(c.upload_file_dated("/a.txt", &local, SystemTime::UNIX_EPOCH, &mut |_| true), Ok(None));
        assert_eq!(c.0, [("/a.txt".to_string(), false, false)]);
        assert_eq!(c.set_modified("/a.txt", SystemTime::UNIX_EPOCH), Ok(false));
        let _ = std::fs::remove_file(&local);
    }

    #[test]
    fn deleting_a_link_leaves_what_it_points_to() {
        let tree = |extra: &[(&str, bool, bool)]| {
            let mut v: Vec<(String, bool, bool)> = [("/alvo", true, false), ("/alvo/importante.txt", false, false)].iter().chain(extra).map(|(p, d, l)| (p.to_string(), *d, *l)).collect();
            v.sort();
            v
        };
        // The link itself, deleted as the folder it shows as.
        let mut c = Fake(tree(&[("/atalho", true, true)]));
        c.remove("/atalho", true).unwrap();
        assert_eq!(c.0, tree(&[]));
        // A folder holding a link: the folder goes, the link with it, the target stays.
        let mut c = Fake(tree(&[("/pasta", true, false), ("/pasta/atalho", true, true), ("/pasta/a.txt", false, false)]));
        c.remove("/pasta", true).unwrap();
        assert_eq!(c.0, tree(&[]));
    }

    /// Each brand is saved under its key, and one from a newer version reads as none.
    #[test]
    fn brands_are_written_and_read_by_their_key() {
        for b in Brand::ALL {
            assert_eq!(serde_json::to_string(&b).unwrap(), format!("\"{}\"", b.key()));
        }
        let mut sv = server(Protocol::Davs, 443);
        sv.brand = Some(Brand::KDrive);
        let back: Server = serde_json::from_str(&serde_json::to_string(&sv).unwrap()).unwrap();
        assert_eq!(back.brand, Some(Brand::KDrive));
        let text = serde_json::to_string(&sv).unwrap().replace("\"kdrive\"", "\"some-future-cloud\"");
        assert_eq!(serde_json::from_str::<Server>(&text).unwrap().brand, None);
    }

    #[test]
    fn s3_presets_roundtrip_through_brand() {
        for preset in openexplorer_s3::Preset::ALL {
            let brand = Brand::from_s3_preset(preset);
            if preset == openexplorer_s3::Preset::Custom {
                assert_eq!(brand, None);
            } else {
                let b = brand.expect("named S3 preset has a Brand");
                assert_eq!(b.s3_preset(), Some(preset));
            }
            let sv = Server::s3("id", "https://s3.example.com", "Test").with_s3_preset(preset);
            assert_eq!(sv.brand, brand);
        }
    }

    /// A list saved before servers had certificates, a connection limit or implicit FTPS
    /// still loads, with the usual values.
    #[test]
    fn an_older_server_list_still_loads() {
        let old = r#"[{"id":"s1","name":"NAS","protocol":"ftps","host":"nas","port":21,"user":"ana","root":"/"},{"id":"s2","name":"Futuro","protocol":"davs","brand":"synology","host":"nas","port":443,"user":"ana","root":"/"}]"#;
        let list: Vec<Server> = serde_json::from_str(old).unwrap();
        assert_eq!((list[0].cert.as_ref(), list[0].connections, list[0].implicit), (None, USUAL_CONNECTIONS, false));
        assert_eq!(list[0].limit(), 4);
        assert_eq!(list[1].brand, None);
    }

    #[test]
    fn paths_hang_from_the_root() {
        assert_eq!(join("/", &[]), "/");
        assert_eq!(join("/", &["a".into(), "b c".into()]), "/a/b c");
        assert_eq!(join("/home/ana/", &["x".into()]), "/home/ana/x");
        assert_eq!(join("", &[]), "/");
    }

    #[test]
    fn supports_stream_matches_protocol() {
        for p in [Protocol::Sftp, Protocol::Smb, Protocol::Dav, Protocol::Davs, Protocol::Mega, Protocol::Dropbox, Protocol::B2, Protocol::Box, Protocol::OneDrive, Protocol::S3] {
            assert!(server(p, 443).supports_stream(), "{p:?}");
        }
        for p in [Protocol::Ftp, Protocol::Ftps, Protocol::Telegram, Protocol::Seafile, Protocol::Crypt] {
            assert!(!server(p, 21).supports_stream(), "{p:?}");
        }
    }
}
