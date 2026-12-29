//! The servers the user added: their addresses in `servers.json`, their passwords in the OS
//! credential store, never on disk in the clear.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{LazyLock, Mutex, MutexGuard};

use openexplorer_i18n::tr;

use crate::{Protocol, Result, Server};

const SERVICE: &str = "OpenExplorer servidor";

/// The file the encrypted folders are kept in, beside `servers.json`: an older app meeting
/// one in `servers.json` would read that whole list as empty.
pub const CRYPT_FILE: &str = "crypt.json";

/// The file the shared folders ([`Protocol::Smb`]) are kept in, apart for the same reason.
pub const SMB_FILE: &str = "smb.json";

/// Where the list is kept: the app's config folder, a temporary one in tests.
#[derive(Clone, Debug)]
pub struct Store {
    pub file: PathBuf,
}

impl Store {
    pub fn at(file: PathBuf) -> Store {
        Store { file }
    }

    pub fn servers(&self) -> Vec<Server> {
        std::fs::read_to_string(&self.file).ok().and_then(|t| serde_json::from_str(&t).ok()).unwrap_or_default()
    }

    fn write(&self, list: &[Server]) -> Result<()> {
        if let Some(dir) = self.file.parent() {
            std::fs::create_dir_all(dir).map_err(|e| tr!("common.couldnt_create_dir_error", dir = dir.display(), error = e))?;
        }
        let text = serde_json::to_string_pretty(list).map_err(|e| e.to_string())?;
        std::fs::write(&self.file, text).map_err(|e| tr!("remote.couldnt_save_the_list_of", error = e))
    }

    /// Adds or replaces `server`, and its password: `None` keeps the one stored, `Some("")`
    /// forgets it.
    pub fn save(&self, server: Server, secret: Option<&str>) -> Result<()> {
        // MEGA accounts live in the MEGA crate's store; one here would make an older app read
        // the whole list as empty.
        if server.is_mega() || server.is_onedrive() {
            return Err(openexplorer_i18n::t!("remote.mega_and_onedrive_accounts_arent").into());
        }
        if server.is_dropbox() {
            return Err(openexplorer_i18n::t!("remote.dropbox_accounts_arent_kept_in").into());
        }
        if server.is_box() {
            return Err(openexplorer_i18n::t!("remote.box_accounts_arent_kept_in").into());
        }
        if server.is_b2() {
            return Err(openexplorer_i18n::t!("remote.b2_accounts_arent_kept_in").into());
        }
        if server.is_telegram() {
            return Err(openexplorer_i18n::t!("remote.telegram_accounts_arent_kept_in").into());
        }
        if server.is_s3() {
            return Err(openexplorer_i18n::t!("remote.s3_accounts_arent_kept_in").into());
        }
        if server.is_seafile() {
            return Err(openexplorer_i18n::t!("remote.seafile_accounts_arent_kept_in").into());
        }
        if server.protocol == Protocol::Crypt && self.file.file_name().is_none_or(|n| n != CRYPT_FILE) {
            return Err(openexplorer_i18n::t!("remote.encrypted_folders_arent_kept_in").into());
        }
        if server.protocol == Protocol::Smb && self.file.file_name().is_none_or(|n| n != SMB_FILE) {
            return Err(openexplorer_i18n::t!("remote.shared_folders_arent_kept_in").into());
        }
        match secret {
            Some("") => forget_secret(&server.id),
            Some(s) => {
                entry(&server.id)?.set_password(s).map_err(|e| tr!("remote.couldnt_keep_the_password_in", error = e))?;
                held().remove(&server.id);
            }
            None => {}
        }
        let mut list = self.servers();
        match list.iter_mut().find(|s| s.id == server.id) {
            Some(s) => *s = server,
            None => list.push(server),
        }
        self.write(&list)
    }

    /// Forgets a server and its password.
    pub fn remove(&self, id: &str) -> Result<()> {
        forget_secret(id);
        self.take_out(id)
    }

    /// Takes a server out of this list, its password kept: it's in another list now.
    pub fn take_out(&self, id: &str) -> Result<()> {
        let mut list = self.servers();
        list.retain(|s| s.id != id);
        self.write(&list)
    }
}

fn entry(id: &str) -> Result<keyring::Entry> {
    keyring::Entry::new(SERVICE, id).map_err(|e| tr!("common.credential_store_unavailable_error", error = e))
}

fn forget_secret(id: &str) {
    held().remove(id);
    if let Ok(e) = entry(id) {
        let _ = e.delete_credential();
    }
}

/// Passwords kept only while the app runs, by server id (an encrypted folder's, when the user
/// chose not to keep it on this computer).
fn held() -> MutexGuard<'static, HashMap<String, String>> {
    static HELD: LazyLock<Mutex<HashMap<String, String>>> = LazyLock::new(Default::default);
    HELD.lock().unwrap_or_else(|e| e.into_inner())
}

/// Keeps `secret` as server `id`'s password until the app closes or the server is forgotten,
/// without storing it.
pub fn hold(id: &str, secret: &str) {
    held().insert(id.to_string(), secret.to_string());
}

/// The password held or stored for server `id`, if any.
pub fn secret(id: &str) -> Option<String> {
    if let Some(s) = held().get(id) {
        return Some(s.clone());
    }
    entry(id).ok()?.get_password().ok()
}

/// A new server id: the time and a random number, never reused.
pub fn new_id() -> String {
    let nanos = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(0);
    format!("s{nanos:x}")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn crypt_folder() -> Server {
        Server { id: format!("teste-cofre-{}", std::process::id()), name: "Cofre".into(), protocol: Protocol::Crypt, host: String::new(), port: 0, user: String::new(), ..Server::mega("") }
    }

    /// An encrypted folder goes to `crypt.json` and never to `servers.json`, which an older app
    /// still reads whole.
    #[test]
    fn encrypted_folders_are_kept_apart() {
        let dir = std::env::temp_dir().join(format!("oe-store-crypt-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let servers = Store::at(dir.join("servers.json"));
        let nas = Server { id: "nas".into(), protocol: Protocol::Sftp, host: "nas".into(), port: 22, ..Server::mega("ana") };
        servers.save(nas.clone(), None).unwrap();
        assert_eq!(servers.save(crypt_folder(), None), Err(openexplorer_i18n::t!("remote.encrypted_folders_arent_kept_in").to_string()));
        let crypts = Store::at(dir.join(CRYPT_FILE));
        crypts.save(crypt_folder(), None).unwrap();
        assert_eq!(crypts.servers(), [crypt_folder()]);
        // What an older app reads: the list as it was, with no protocol it doesn't know.
        let text = std::fs::read_to_string(&servers.file).unwrap();
        assert!(!text.contains("crypt"), "{text}");
        assert_eq!(serde_json::from_str::<Vec<Server>>(&text).unwrap(), [nas]);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A shared folder goes to `smb.json` and never to `servers.json`, for the same reason.
    #[test]
    fn shared_folders_are_kept_apart() {
        let dir = std::env::temp_dir().join(format!("oe-store-smb-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let photos = Server { id: "fotos".into(), protocol: Protocol::Smb, host: "nas".into(), port: 445, root: "/Fotos".into(), ..Server::mega("ana") };
        let servers = Store::at(dir.join("servers.json"));
        assert_eq!(servers.save(photos.clone(), None), Err(openexplorer_i18n::t!("remote.shared_folders_arent_kept_in").to_string()));
        assert!(!servers.file.exists());
        let shares = Store::at(dir.join(SMB_FILE));
        shares.save(photos.clone(), None).unwrap();
        assert_eq!(shares.servers(), [photos]);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A password held for the session is found first, and forgotten with the server.
    #[test]
    fn a_held_password_lasts_until_forgotten() {
        let id = crypt_folder().id;
        hold(&id, "s3nha");
        assert_eq!(secret(&id).as_deref(), Some("s3nha"));
        forget_secret(&id);
        assert_eq!(held().get(&id), None);
    }
}
