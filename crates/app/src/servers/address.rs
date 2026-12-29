//! Addresses like `sftp://ana@nas:2222/home/ana`: read from what is typed or pasted, written
//! for the address bar, and led to among the servers added.

use openexplorer_i18n::tr;
use openexplorer_remote::{Protocol, Server};

use crate::model::Location;

use super::folder;

/// What an address like `sftp://ana@nas:2222/home/ana` says.
#[derive(Clone, Debug, PartialEq)]
pub struct Address {
    pub protocol: Protocol,
    pub user: String,
    pub password: Option<String>,
    pub host: String,
    pub port: Option<u16>,
    /// Decoded, from `/`.
    pub path: String,
}

fn decode(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && let Some(b) = s.get(i + 1..i + 3).and_then(|h| u8::from_str_radix(h, 16).ok())
        {
            out.push(b);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// Reads `scheme://[user[:password]@]host[:port][/path]`; `None` for any other text.
pub fn parse_address(text: &str) -> Option<Address> {
    let (scheme, rest) = text.trim().split_once("://")?;
    // A B2 bucket's address (`b2://bucket/pasta`): bucket names are unique across B2.
    if scheme.eq_ignore_ascii_case("b2") {
        return Some(crate::b2::address(rest, decode));
    }
    // A MEGA or Dropbox account's own address (`mega://ana@exemplo.com/Drive na nuvem`,
    // `dropbox://ana@exemplo.com/Fotos`), which only reaches an account already connected: the
    // e-mail is the whole authority.
    let account = if scheme.eq_ignore_ascii_case("mega") {
        Some((Protocol::Mega, "mega.nz"))
    } else if scheme.eq_ignore_ascii_case("dropbox") {
        Some((Protocol::Dropbox, "dropbox.com"))
    } else if scheme.eq_ignore_ascii_case("box") {
        Some((Protocol::Box, "api.box.com"))
    } else {
        None
    };
    if let Some((protocol, host)) = account {
        let (email, path) = rest.split_once('/').map_or((rest, "/"), |(e, p)| (e, p));
        let email = decode(email).trim().to_lowercase();
        if !email.contains('@') {
            return None;
        }
        let path = format!("/{}", decode(path).trim_start_matches('/'));
        return Some(Address { protocol, user: email, password: None, host: host.into(), port: None, path });
    }
    // A Telegram account's address names its user id (`telegram://123456789/Fotos`).
    if scheme.eq_ignore_ascii_case("telegram") {
        let (id, path) = rest.split_once('/').unwrap_or((rest, ""));
        id.parse::<i64>().ok()?;
        let path = format!("/{}", decode(path).trim_start_matches('/'));
        return Some(Address { protocol: Protocol::Telegram, user: id.into(), password: None, host: "telegram.org".into(), port: None, path });
    }
    if scheme.eq_ignore_ascii_case("onedrive") {
        let (email, path) = crate::onedrive::address(&decode(rest))?;
        return Some(Address { protocol: Protocol::OneDrive, user: email, password: None, host: "graph.microsoft.com".into(), port: None, path });
    }
    if scheme.eq_ignore_ascii_case("s3") {
        return crate::s3::address(rest, decode);
    }
    if scheme.eq_ignore_ascii_case("seafile") {
        return crate::seafile::address(rest, decode);
    }
    let protocol = Protocol::from_scheme(scheme)?;
    let (authority, path) = match rest.find('/') {
        Some(i) => (&rest[..i], &rest[i..]),
        None => (rest, "/"),
    };
    let (login, hostport) = match authority.rfind('@') {
        Some(i) => (Some(&authority[..i]), &authority[i + 1..]),
        None => (None, authority),
    };
    let (user, password) = match login {
        Some(l) => match l.split_once(':') {
            Some((u, p)) => (decode(u), Some(decode(p))),
            None => (decode(l), None),
        },
        None => (String::new(), None),
    };
    let (host, port) = if let Some(v6) = hostport.strip_prefix('[') {
        let (h, after) = v6.split_once(']')?;
        let port = match after {
            "" => None,
            _ => Some(after.strip_prefix(':')?.parse::<u16>().ok().filter(|p| *p > 0)?),
        };
        (h.to_string(), port)
    } else {
        match hostport.rsplit_once(':') {
            Some((h, p)) => (h.to_string(), Some(p.parse::<u16>().ok().filter(|p| *p > 0)?)),
            None => (hostport.to_string(), None),
        }
    };
    if host.is_empty() {
        return None;
    }
    let path = decode(path.split(['?', '#']).next().unwrap_or("/"));
    Some(Address { protocol, user, password, host, port, path })
}

/// `text` without the password of a server's address (`sftp://ana:s3nh@@nas/docs`); any other
/// text as it is.
pub fn without_password(text: &str) -> String {
    // Read as the address field reads it, quotes aside.
    if parse_address(text.trim().trim_matches('"')).is_none_or(|a| a.password.is_none()) {
        return text.into();
    }
    let Some((scheme, rest)) = text.split_once("://") else { return text.into() };
    let (authority, path) = rest.split_at(rest.find('/').unwrap_or(rest.len()));
    match authority.rsplit_once('@').and_then(|(login, host)| Some((login.split_once(':')?.0, host))) {
        Some((user, host)) => format!("{scheme}://{user}@{host}{path}"),
        None => text.into(),
    }
}

/// The address bar's text for a server location: the server's address and the full path.
pub fn address_text(loc: &Location) -> String {
    let Location::Server { server, path, .. } = loc else { return String::new() };
    if server.is_b2() {
        return crate::b2::address_text(path);
    }
    // An encrypted folder's, as the place it's kept: typed back, it leads in again.
    if let Some(base) = server.base.as_deref().filter(|_| server.protocol == Protocol::Crypt) {
        return address_text(&folder(base, server.base_path.iter().chain(path).cloned().collect()));
    }
    format!("{}{}", server.address(), server.path(path))
}

/// The server location an address leads to, among the servers added: the same protocol, host
/// and port (and user, when the address names one), and a path under the server's folder.
pub fn reach(servers: &[Server], a: &Address) -> Result<Location, String> {
    if a.protocol == Protocol::B2 {
        return crate::b2::reach_address(servers, a);
    }
    if a.protocol == Protocol::S3 {
        return crate::s3::reach_address(servers, a);
    }
    if a.protocol == Protocol::Seafile {
        return crate::seafile::reach_address(servers, a);
    }
    let port = a.port.unwrap_or(a.protocol.default_port());
    // A OneDrive account's address names its e-mail (the server's name), not its drive id.
    let user = |sv: &Server| if sv.is_onedrive() { sv.name.to_lowercase() == a.user } else { sv.user == a.user };
    let same = |sv: &&Server| sv.protocol == a.protocol && sv.host.eq_ignore_ascii_case(&a.host) && sv.port == port && (a.user.is_empty() || user(sv));
    let candidates: Vec<&Server> = servers.iter().filter(same).collect();
    if candidates.is_empty() {
        return Err(String::new());
    }
    let names = |path: &str| path.split('/').filter(|s| !s.is_empty()).map(str::to_string).collect::<Vec<_>>();
    let wanted = names(&a.path);
    // A shared folder is the same one in any case.
    let alike = |x: &String, y: &String| x == y || a.protocol == Protocol::Smb && x.to_lowercase() == y.to_lowercase();
    // The server whose folder holds the path most closely.
    let best = candidates
        .iter()
        .map(|sv| (sv, names(&sv.root)))
        .filter(|(_, root)| root.len() <= wanted.len() && root.iter().zip(&wanted).all(|(x, y)| alike(x, y)))
        .max_by_key(|(_, root)| root.len());
    let Some((sv, root)) = best else {
        return Err(tr!("servers.path_is_outside_the_servers", path = a.path, root = candidates[0].root));
    };
    let path = wanted[root.len()..].to_vec();
    Ok(folder(sv, path))
}
