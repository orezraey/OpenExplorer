//! Encrypted folders: a folder on another server or account whose files and names are kept in
//! rclone's crypt format (names encrypted the standard way, folder names too, in base32), so
//! rclone with the same password reads what is written here, and the other way round.
//!
//! - Keys: scrypt of the password with rclone's built-in salt gives 80 bytes: the content key,
//!   the names' AES-256 key and the names' tweak.
//! - Names: each path segment padded (PKCS#7), encrypted with EME over AES-256, written as
//!   lowercase base32hex without padding.
//! - Content: `RCLONE\0\0` and a random 24-byte nonce, then the bytes in 64 KiB blocks, each
//!   sealed with NaCl's secretbox (XSalsa20 and Poly1305), the nonce counted up per block.
//!
//! [`Crypt`] wraps the connection to the place the folder is kept and encrypts on the way: the
//! inner connection never sees a name or a byte in the clear.

use std::io::{self, Read, Write};
use std::time::SystemTime;

use aes::Aes256;
use aes::cipher::{BlockCipherDecrypt, BlockCipherEncrypt, KeyInit};
use data_encoding::BASE32HEX_NOPAD;
use openexplorer_i18n::{t, tr};
use poly1305::Poly1305;
use salsa20::XSalsa20;
use salsa20::cipher::{KeyIvInit, StreamCipher};

use crate::{Conn, Item, Progress, Result, Server};

/// rclone's salt for a crypt remote without a second password (`defaultSalt` in rclone's
/// `backend/crypt/cipher.go`).
const SALT: [u8; 16] = [0xA8, 0x0D, 0xF4, 0x3A, 0x8F, 0xBD, 0x03, 0x08, 0xA7, 0xCA, 0xB8, 0x3E, 0x58, 0x1F, 0x86, 0xB1];
const MAGIC: &[u8; 8] = b"RCLONE\0\0";
/// The magic and the file's first nonce.
const HEADER: usize = 32;
/// Plain bytes per sealed block, and the tag in front of each.
const BLOCK: usize = 64 * 1024;
const TAG: usize = 16;
const SEALED: usize = BLOCK + TAG;

/// The keys a password gives.
pub(crate) struct Keys {
    data: [u8; 32],
    name: Aes256,
    tweak: [u8; 16],
}

impl Keys {
    pub(crate) fn new(password: &str) -> Keys {
        let params = scrypt::Params::new(14, 8, 1).expect("rclone's scrypt parameters are valid");
        let mut k = [0u8; 80];
        scrypt::scrypt(password.as_bytes(), &SALT, &params, &mut k).expect("80 bytes is a valid scrypt length");
        Keys { data: k[..32].try_into().expect("32 bytes"), name: Aes256::new_from_slice(&k[32..64]).expect("32 bytes"), tweak: k[64..].try_into().expect("16 bytes") }
    }

    /// The name `plain` is stored under.
    pub(crate) fn encrypt_name(&self, plain: &str) -> String {
        if plain.is_empty() {
            return String::new();
        }
        let mut buf = plain.as_bytes().to_vec();
        let pad = 16 - buf.len() % 16;
        buf.resize(buf.len() + pad, pad as u8);
        eme(&self.name, &self.tweak, &mut buf, true);
        BASE32HEX_NOPAD.encode(&buf).to_ascii_lowercase()
    }

    /// The name stored as `stored`; `None` for a name this password didn't write, or one that
    /// isn't a name (see [`a_name`]).
    pub(crate) fn decrypt_name(&self, stored: &str) -> Option<String> {
        let mut buf = BASE32HEX_NOPAD.decode(stored.to_ascii_uppercase().as_bytes()).ok()?;
        if buf.is_empty() || !buf.len().is_multiple_of(16) {
            return None;
        }
        eme(&self.name, &self.tweak, &mut buf, false);
        let pad = *buf.last()? as usize;
        if pad == 0 || pad > 16 || buf[buf.len() - pad..].iter().any(|&b| b as usize != pad) {
            return None;
        }
        buf.truncate(buf.len() - pad);
        String::from_utf8(buf).ok().filter(|n| a_name(n))
    }
}

/// Whether `name` can be one item's name: not empty, `.` or `..`, and no `/`, `\` or NUL, which
/// would reach another folder than the one it's listed in.
fn a_name(name: &str) -> bool {
    !name.is_empty() && name != "." && name != ".." && !name.contains(['/', '\\', '\0'])
}

fn xor(a: &mut [u8; 16], b: &[u8; 16]) {
    for (x, y) in a.iter_mut().zip(b) {
        *x ^= y;
    }
}

/// Multiplies by 2 in GF(2^128), as EME does (little-endian).
fn double(b: &mut [u8; 16]) {
    let carry = b[15] >> 7;
    for j in (1..16).rev() {
        b[j] = (b[j] << 1) | (b[j - 1] >> 7);
    }
    b[0] = (b[0] << 1) ^ (carry * 135);
}

/// EME (Halevi and Rogaway's wide-block mode) over whole 16-byte blocks, as rclone's
/// `github.com/rfjakob/eme` does it.
fn eme(c: &Aes256, tweak: &[u8; 16], data: &mut [u8], encrypt: bool) {
    let aes = |b: &mut [u8; 16]| {
        if encrypt {
            c.encrypt_block(b.into());
        } else {
            c.decrypt_block(b.into());
        }
    };
    let blocks = data.as_chunks_mut::<16>().0;
    let mut l = [0u8; 16];
    c.encrypt_block((&mut l).into());
    let table: Vec<[u8; 16]> = blocks
        .iter()
        .map(|_| {
            double(&mut l);
            l
        })
        .collect();
    for (b, l) in blocks.iter_mut().zip(&table) {
        xor(b, l);
        aes(b);
    }
    let mut mp = *tweak;
    for b in blocks.iter() {
        xor(&mut mp, b);
    }
    let mut mc = mp;
    aes(&mut mc);
    let mut m = mp;
    xor(&mut m, &mc);
    for b in blocks[1..].iter_mut() {
        double(&mut m);
        xor(b, &m);
    }
    let mut first = mc;
    xor(&mut first, tweak);
    for b in &blocks[1..] {
        xor(&mut first, b);
    }
    blocks[0] = first;
    for (b, l) in blocks.iter_mut().zip(&table) {
        aes(b);
        xor(b, l);
    }
}

/// The cipher for one block and the Poly1305 key it starts with (secretbox's first 32 bytes).
fn block_cipher(key: &[u8; 32], nonce: &[u8; 24]) -> (XSalsa20, Poly1305) {
    let mut s = XSalsa20::new(key.into(), nonce.into());
    let mut mac_key = [0u8; 32];
    s.apply_keystream(&mut mac_key);
    (s, Poly1305::new((&mac_key).into()))
}

/// Appends `plain` sealed (the tag, then the encrypted bytes) to `out`.
fn seal(key: &[u8; 32], nonce: &[u8; 24], plain: &[u8], out: &mut Vec<u8>) {
    let (mut s, mac) = block_cipher(key, nonce);
    let start = out.len();
    out.extend_from_slice(&[0; TAG]);
    out.extend_from_slice(plain);
    s.apply_keystream(&mut out[start + TAG..]);
    let tag = mac.compute_unpadded(&out[start + TAG..]);
    out[start..start + TAG].copy_from_slice(&tag);
}

/// Opens a sealed block in place: its plain bytes after the tag, or `None` if it was changed.
fn open(key: &[u8; 32], nonce: &[u8; 24], sealed: &mut [u8]) -> Option<()> {
    let (mut s, mac) = block_cipher(key, nonce);
    let (tag, body) = sealed.split_at_mut(TAG);
    let want = mac.compute_unpadded(body);
    // Every byte compared, so how long the check takes says nothing of where it differs.
    if tag.iter().zip(want.iter()).fold(0, |d, (a, b)| d | (a ^ b)) != 0 {
        return None;
    }
    s.apply_keystream(body);
    Some(())
}

/// Counts the nonce up by one, little-endian.
fn bump(n: &mut [u8; 24]) {
    for b in n.iter_mut() {
        *b = b.wrapping_add(1);
        if *b != 0 {
            break;
        }
    }
}

/// The stored size of a file of `n` bytes.
pub(crate) fn encrypted_size(n: u64) -> u64 {
    HEADER as u64 + n + TAG as u64 * n.div_ceil(BLOCK as u64)
}

/// The plain bytes in the first `n` stored ones (whole blocks and what's past a tag).
fn plain_part(n: u64) -> u64 {
    let body = n.saturating_sub(HEADER as u64);
    let (blocks, rest) = (body / SEALED as u64, body % SEALED as u64);
    blocks * BLOCK as u64 + rest.saturating_sub(TAG as u64)
}

/// The size of the file stored in `n` bytes; `None` when no file is stored in that many.
pub(crate) fn decrypted_size(n: u64) -> Option<u64> {
    let rest = n.checked_sub(HEADER as u64)? % SEALED as u64;
    if rest != 0 && rest <= TAG as u64 {
        return None;
    }
    Some(plain_part(n))
}

/// The stored bytes of the `len` bytes `src` gives, read as they're asked for.
struct Sealer<'a> {
    src: io::Take<&'a mut dyn Read>,
    key: [u8; 32],
    nonce: [u8; 24],
    /// What's ready to be read, from `at` on.
    out: Vec<u8>,
    at: usize,
    plain: Vec<u8>,
}

impl<'a> Sealer<'a> {
    fn new(src: &'a mut dyn Read, len: u64, key: [u8; 32], nonce: [u8; 24]) -> Sealer<'a> {
        let mut out = Vec::with_capacity(SEALED);
        out.extend_from_slice(MAGIC);
        out.extend_from_slice(&nonce);
        Sealer { src: src.take(len), key, nonce, out, at: 0, plain: Vec::with_capacity(BLOCK) }
    }
}

impl Read for Sealer<'_> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if self.at == self.out.len() {
            self.plain.clear();
            (&mut self.src).take(BLOCK as u64).read_to_end(&mut self.plain)?;
            if self.plain.is_empty() {
                return Ok(0);
            }
            self.out.clear();
            self.at = 0;
            seal(&self.key, &self.nonce, &self.plain, &mut self.out);
            bump(&mut self.nonce);
        }
        let n = buf.len().min(self.out.len() - self.at);
        buf[..n].copy_from_slice(&self.out[self.at..self.at + n]);
        self.at += n;
        Ok(n)
    }
}

/// Writes the plain bytes of the stored ones written to it into `out`; [`Opener::finish`] at
/// the end opens the last, shorter block.
struct Opener<'a> {
    out: &'a mut dyn Write,
    key: [u8; 32],
    /// `None` until the header came.
    nonce: Option<[u8; 24]>,
    buf: Vec<u8>,
    /// The plain bytes written so far.
    written: u64,
}

fn damaged() -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, t!("remote.crypt_damaged_file").to_string())
}

impl<'a> Opener<'a> {
    fn new(out: &'a mut dyn Write, key: [u8; 32]) -> Opener<'a> {
        Opener { out, key, nonce: None, buf: Vec::with_capacity(SEALED), written: 0 }
    }

    /// Takes the header, or opens a block and writes it out.
    fn take(&mut self) -> io::Result<()> {
        match &mut self.nonce {
            None => {
                if &self.buf[..8] != MAGIC {
                    return Err(damaged());
                }
                self.nonce = Some(self.buf[8..HEADER].try_into().expect("24 bytes"));
            }
            Some(nonce) => {
                open(&self.key, nonce, &mut self.buf).ok_or_else(damaged)?;
                bump(nonce);
                self.out.write_all(&self.buf[TAG..])?;
                self.written += (self.buf.len() - TAG) as u64;
            }
        }
        self.buf.clear();
        Ok(())
    }

    /// `None` when the end shows the file whole: its last block, shorter, opened. Ended where a
    /// block ends, it may have been cut there: the plain bytes written, for the file's size to
    /// tell (see [`Crypt::download`]).
    fn finish(mut self) -> Result<Option<u64>> {
        if self.nonce.is_none() {
            return Err(t!("remote.crypt_damaged_file").into());
        }
        if self.buf.is_empty() {
            return Ok(Some(self.written));
        }
        if self.buf.len() > TAG && self.take().is_ok() { Ok(None) } else { Err(t!("remote.crypt_damaged_file").into()) }
    }
}

impl Write for Opener<'_> {
    fn write(&mut self, data: &[u8]) -> io::Result<usize> {
        let mut rest = data;
        while !rest.is_empty() {
            let want = if self.nonce.is_none() { HEADER } else { SEALED };
            let n = (want - self.buf.len()).min(rest.len());
            self.buf.extend_from_slice(&rest[..n]);
            rest = &rest[n..];
            if self.buf.len() == want {
                self.take()?;
            }
        }
        Ok(data.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        self.out.flush()
    }
}

/// Whether `name` reads as one rclone stored, with some password: lowercase base32hex, no dot,
/// of whole 16-byte blocks.
fn looks_encrypted(name: &str) -> bool {
    name.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'v').contains(&b))
        && BASE32HEX_NOPAD.decode(name.to_ascii_uppercase().as_bytes()).is_ok_and(|b| !b.is_empty() && b.len().is_multiple_of(16))
}

/// Whether `name` is another program's own file, which any folder may hold: `desktop.ini`,
/// `Thumbs.db`, or a dot-file such as `.DS_Store`.
fn other_programs(name: &str) -> bool {
    name.starts_with('.') || name.eq_ignore_ascii_case("desktop.ini") || name.eq_ignore_ascii_case("thumbs.db")
}

/// Whether stored item `i` is a file a desktop writes into any folder it shows (`.DS_Store`,
/// `._` files, `desktop.ini`, `Thumbs.db`), which a delete takes with the folder holding it.
/// Other dot-files (`.env`) and folders (`.git`) may be someone's work: they stay.
fn others_file(i: &Item) -> bool {
    let n = &i.name;
    !i.is_dir
        && (n == ".DS_Store" || n.starts_with("._") || n.eq_ignore_ascii_case("desktop.ini") || n.eq_ignore_ascii_case("thumbs.db"))
}

/// Tries password `secret` on encrypted folder `server`: `true` when the folder holds nothing
/// to check it against. With `new` (a folder opened as an encrypted folder for the first time),
/// one holding files that aren't encrypted is refused: it's a plain folder.
pub fn try_password(server: &Server, secret: &str, new: bool) -> Result<bool> {
    connect(server, secret)?.try_password(new)
}

/// An encrypted folder: the connection `inner` to where it's kept, `root` its folder there.
/// Paths given to it hang from the encrypted folder's top, "/".
pub(crate) struct Crypt {
    inner: Box<dyn Conn>,
    root: String,
    keys: Keys,
}

/// Opens the encrypted folder `server` with its password `secret`, over a connection of its
/// own to the place it's kept: never a second one from the pool, which a job holding the first
/// could wait on forever.
pub(crate) fn connect(server: &Server, secret: &str) -> Result<Crypt> {
    // With no password the keys would be the empty password's: what was sent would be lost to
    // the folder's own.
    if secret.is_empty() {
        return Err(t!("remote.crypt_password_needed").into());
    }
    let base = server.base.as_deref().ok_or_else(|| t!("remote.crypt_base_missing").to_string())?;
    let inner = crate::connect(base, crate::store::secret(&base.id).as_deref())?;
    Ok(Crypt::new(inner, base.path(&server.base_path), secret))
}

impl Crypt {
    pub(crate) fn new(inner: Box<dyn Conn>, root: String, password: &str) -> Crypt {
        Crypt { inner, root, keys: Keys::new(password) }
    }

    fn try_password(&mut self, new: bool) -> Result<bool> {
        if new && self.inner.list(&self.root)?.iter().any(|i| !looks_encrypted(&i.name) && !other_programs(&i.name)) {
            return Err(t!("remote.crypt_holds_plain_files").into());
        }
        self.list("/").map(|items| items.is_empty())
    }

    /// Where `path` is kept on the inner connection.
    fn inner_path(&self, path: &str) -> String {
        let segs: Vec<String> = path.split('/').filter(|s| !s.is_empty()).map(|s| self.keys.encrypt_name(s)).collect();
        crate::join(&self.root, &segs)
    }

    /// `item` as stored, in the clear, named `name`; `None` for a file whose size no file
    /// stored here can have.
    fn plain(item: Item, name: String) -> Option<Item> {
        let size = match (item.is_dir, item.size) {
            (false, Some(n)) => Some(decrypted_size(n)?),
            (_, size) => size,
        };
        Some(Item { name, size, ..item })
    }

    /// The item of the stored folder listing `i`, in the clear: `None` for one this password
    /// can't read (its name, or a size no file stored here can have).
    fn ours(&self, i: Item) -> Option<Item> {
        let name = self.keys.decrypt_name(&i.name)?;
        Crypt::plain(i, name)
    }

    /// Whether this password reads everything in the stored folder `stored` and its folders,
    /// other programs' files aside (see [`others_file`]). Only lists, one listing per folder.
    fn all_ours(&mut self, stored: &str) -> Result<bool> {
        let Some(items) = self.inner.list_unless_link(stored)? else { return Ok(true) };
        for i in items {
            if others_file(&i) {
                continue;
            }
            let at = crate::join(stored, std::slice::from_ref(&i.name));
            match self.ours(i) {
                // A link goes as a file, never what it points to.
                Some(i) if i.is_dir && !i.link => {
                    if !self.all_ours(&at)? {
                        return Ok(false);
                    }
                }
                Some(_) => {}
                None => return Ok(false),
            }
        }
        Ok(true)
    }

    /// Deletes what this password wrote in the stored folder `stored` and other programs' files
    /// (see [`others_file`]), then the folder, when nothing else is left in it: what it can't
    /// read (another password's, a plain file) stays, and so does the folder holding it. `false`
    /// when something stayed.
    fn clear(&mut self, stored: &str) -> Result<bool> {
        let Some(items) = self.inner.list_unless_link(stored)? else {
            return self.inner.remove(stored, true).map(|()| true);
        };
        let mut whole = true;
        for i in items {
            let at = crate::join(stored, std::slice::from_ref(&i.name));
            if others_file(&i) {
                self.inner.remove_file(&at)?;
                continue;
            }
            match self.ours(i) {
                // A link goes, never what it points to.
                Some(i) if i.is_dir && !i.link => whole &= self.clear(&at)?,
                Some(_) => self.inner.remove_file(&at)?,
                None => whole = false,
            }
        }
        if !whole {
            return Ok(false);
        }
        match self.inner.list(stored) {
            Ok(left) if left.is_empty() => self.inner.remove_dir(stored).map(|()| true),
            Ok(_) => Ok(false),
            // Gone already, as a folder of B2 goes with its last file.
            Err(e) => if self.inner.stat(stored)?.is_none() { Ok(true) } else { Err(e) },
        }
    }

    /// What a folder holding `stored` shows.
    ///
    /// Items this password didn't write (their name doesn't decrypt) aren't shown, as rclone
    /// doesn't show them. A folder where none does, but some look written by rclone, was most
    /// likely written with another password; one where some are files that aren't encrypted is
    /// a plain folder; one of other programs' files only (`desktop.ini`, `.DS_Store`) is empty.
    fn readable(&self, stored: Vec<Item>) -> Result<Vec<Item>> {
        let (mut ours, mut theirs, mut plain) = (false, false, false);
        let items: Vec<Item> = stored
            .into_iter()
            .filter_map(|i| match self.keys.decrypt_name(&i.name) {
                Some(name) => {
                    ours = true;
                    Crypt::plain(i, name)
                }
                None => {
                    let encrypted = looks_encrypted(&i.name);
                    theirs |= encrypted;
                    plain |= !encrypted && !other_programs(&i.name);
                    None
                }
            })
            .collect();
        if theirs && !ours {
            return Err(t!("remote.crypt_wrong_password").into());
        }
        if plain && !ours {
            return Err(t!("remote.crypt_holds_plain_files").into());
        }
        Ok(items)
    }
}

fn items_left() -> String {
    t!("remote.crypt_items_left").into()
}

impl Conn for Crypt {
    fn list(&mut self, dir: &str) -> Result<Vec<Item>> {
        let stored = self.inner.list(&self.inner_path(dir))?;
        self.readable(stored)
    }

    fn list_unless_link(&mut self, dir: &str) -> Result<Option<Vec<Item>>> {
        let stored = self.inner.list_unless_link(&self.inner_path(dir))?;
        stored.map(|items| self.readable(items)).transpose()
    }

    fn stat(&mut self, path: &str) -> Result<Option<Item>> {
        let name = path.rsplit('/').next().unwrap_or_default().to_string();
        if !a_name(&name) {
            return Ok(None);
        }
        Ok(self.inner.stat(&self.inner_path(path))?.and_then(|i| Crypt::plain(i, name)))
    }

    fn stat_now(&mut self, path: &str) -> Result<Option<Item>> {
        let name = path.rsplit('/').next().unwrap_or_default().to_string();
        if !a_name(&name) {
            return Ok(None);
        }
        Ok(self.inner.stat_now(&self.inner_path(path))?.and_then(|i| Crypt::plain(i, name)))
    }

    fn mkdir(&mut self, path: &str) -> Result<()> {
        self.inner.mkdir(&self.inner_path(path))
    }

    fn rename(&mut self, from: &str, to: &str) -> Result<()> {
        self.inner.rename(&self.inner_path(from), &self.inner_path(to))
    }

    fn remove_file(&mut self, path: &str) -> Result<()> {
        self.inner.remove_file(&self.inner_path(path))
    }

    /// A folder that looks empty here may hold items this password can't read (sync removes
    /// folders it emptied): it stays then, as [`Crypt::clear`] leaves it, since a cloud's folder
    /// delete takes everything inside, and the delete says so. Other programs' files alone go
    /// with it (see [`others_file`]). One still holding items of its own (listed after the
    /// caller's look) stays as it is: WebDAV's folder delete would take them.
    fn remove_dir(&mut self, path: &str) -> Result<()> {
        let stored = self.inner_path(path);
        let (others, left): (Vec<Item>, Vec<Item>) = self.inner.list(&stored)?.into_iter().partition(others_file);
        let empty = left.is_empty();
        if left.into_iter().any(|i| self.ours(i).is_none()) {
            return Err(items_left());
        }
        if !empty {
            return Ok(());
        }
        for i in others {
            self.inner.remove_file(&crate::join(&stored, std::slice::from_ref(&i.name)))?;
        }
        self.inner.remove_dir(&stored)
    }

    /// Progress counts the plain bytes, so it ends at the file's own size. A file cut where a
    /// block ends reads as whole, block by block: when it ends there, its size is asked for, to
    /// tell (most files end in a shorter block and need no asking). A server that gives no size
    /// (some WebDAV ones) can't tell, and the file is taken as whole.
    fn download(&mut self, path: &str, out: &mut dyn Write, progress: Progress) -> Result<()> {
        let stored = self.inner_path(path);
        let mut opener = Opener::new(out, self.keys.data);
        self.inner.download(&stored, &mut opener, &mut |n| progress(plain_part(n)))?;
        if let Some(written) = opener.finish()?
            && let Some(size) = self.inner.stat(&stored)?.and_then(|i| i.size)
            && decrypted_size(size) != Some(written)
        {
            return Err(t!("remote.crypt_damaged_file").into());
        }
        Ok(())
    }

    /// The inner connection is sent the stored bytes, sealed as they're read; progress counts
    /// the plain ones. `upload_file` and the others are the trait's own, which come here: a
    /// service's own (Dropbox's, B2's) would send the file in the clear.
    fn upload(&mut self, path: &str, src: &mut dyn Read, len: u64, progress: Progress) -> Result<()> {
        let mut nonce = [0u8; 24];
        getrandom::fill(&mut nonce).map_err(|e| tr!("remote.the_transfer_stopped_error", error = e))?;
        let stored = self.inner_path(path);
        let mut sealer = Sealer::new(src, len, self.keys.data, nonce);
        self.inner.upload(&stored, &mut sealer, encrypted_size(len), &mut |n| progress(plain_part(n).min(len)))
    }

    fn home(&mut self) -> Result<String> {
        Ok("/".into())
    }

    fn sets_dates(&self) -> bool {
        self.inner.sets_dates()
    }

    fn set_modified(&mut self, path: &str, at: SystemTime) -> Result<bool> {
        self.inner.set_modified(&self.inner_path(path), at)
    }

    fn is_link(&mut self, path: &str) -> Result<bool> {
        self.inner.is_link(&self.inner_path(path))
    }

    /// The stored file copied as it is: its content doesn't depend on its name.
    fn copy(&mut self, from: &str, to: &str) -> Result<bool> {
        self.inner.copy(&self.inner_path(from), &self.inner_path(to))
    }

    /// A folder this password reads all of (other programs' files aside) goes in one go, once
    /// read through; one holding items it can't read goes item by item, those items left, and
    /// so are the folders holding them (see [`Crypt::clear`]), and the delete says so.
    fn remove(&mut self, path: &str, is_dir: bool) -> Result<()> {
        if !is_dir || self.is_link(path)? {
            return self.remove_file(path);
        }
        let stored = self.inner_path(path);
        if self.all_ours(&stored)? {
            return self.inner.remove(&stored, true);
        }
        if self.clear(&stored)? { Ok(()) } else { Err(items_left()) }
    }

    fn alive(&mut self) -> bool {
        self.inner.alive()
    }

    fn reusable(&self) -> bool {
        self.inner.reusable()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeSet;
    use std::path::{Path, PathBuf};
    use std::sync::{Arc, Mutex, OnceLock};

    const PASSWORD: &str = "s3nha forte";
    /// A name of eight EME blocks.
    const LONG: &str = "Uma pasta com um nome bem comprido, para passar de oito blocos de dezesseis bytes cada um no EME - ação.txt";

    fn keys() -> &'static Keys {
        static KEYS: OnceLock<Keys> = OnceLock::new();
        KEYS.get_or_init(|| Keys::new(PASSWORD))
    }

    /// What rclone 1.76 wrote for the password "s3nha forte" (`rclone cryptdecode --reverse`).
    #[test]
    fn names_are_rclones() {
        for (plain, stored) in [("hello", "ttq7svkgukp84cm770l040nh4g"), ("Férias 2024", "2ii65jv2htb53tf801ssbrnrh8"), ("x", "klog7qhmvvg20pavajiqapipns"), ("a", "318k7p3gt2315r0vhrpv6mrmro"), ("b c", "m23addu96a26v9g31l17bkmas4"), ("d", "3a335lodbqmrt8bfub2099dkg4"), ("Relatório anual de despesas - 2024 v2.xlsx", "5pd6gp3j8f14ldfbkuf9m3ktva52vgsck903fnk6dr9ldcnmjbjmvjjnh4879aufr5bp91etl7rhk"), (LONG, "42bsoob7ebla8c3nqhdgkgqg0disi9rmks61o6ar3sr69ku8566cm7seh9rsaocjfeat5nk0o4t5deiq72pnm6ugiph0opgmgc7g12ajr41qmi9r3fl6qg7nmt39d2so0rgrqrbcni462auec7tm6j9p7e5flibdarpirdhdvkch9f95bct0")] {
            assert_eq!(keys().encrypt_name(plain), stored, "{plain}");
            assert_eq!(keys().decrypt_name(stored).as_deref(), Some(plain));
        }
    }

    #[test]
    fn names_go_and_come_back() {
        let long = "ç".repeat(100);
        for name in ["a", "exactly sixteen!", "fifteen chars!!", "seventeen chars!!", "日本語のファイル名.txt", ".hidden", long.as_str()] {
            let stored = keys().encrypt_name(name);
            assert!(stored.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'v').contains(&b)), "{stored}");
            assert_eq!(keys().decrypt_name(&stored).as_deref(), Some(name));
        }
        // Not a name this password wrote: not base32, not whole blocks, or bad padding.
        for stored in ["Desktop.ini", "abc", "ttq7svkgukp84cm770l040nh4", "", "0000000000000000000000000"] {
            assert_eq!(keys().decrypt_name(stored), None, "{stored}");
        }
        assert_eq!(Keys::new("outra senha").decrypt_name(&keys().encrypt_name("hello")), None);
    }

    fn sealed(plain: &[u8]) -> Vec<u8> {
        let mut out = Vec::new();
        let mut src: &[u8] = plain;
        Sealer::new(&mut src, plain.len() as u64, keys().data, [7; 24]).read_to_end(&mut out).unwrap();
        out
    }

    fn opened(stored: &[u8], key: [u8; 32]) -> Result<Vec<u8>> {
        let mut out = Vec::new();
        let mut opener = Opener::new(&mut out, key);
        // In uneven pieces, as a download gives them.
        for piece in stored.chunks(10_007) {
            opener.write_all(piece).map_err(|e| e.to_string())?;
        }
        opener.finish()?;
        Ok(out)
    }

    /// The 3 bytes "abc" as rclone 1.76 stored them for "s3nha forte".
    #[test]
    fn content_is_rclones() {
        let hex = "52434c4f4e4500001e1f0dff533840d57d8c4270f0a98e1422a7f0d659236be99775eefd6705b482d85b9732c7c88c095c6e35";
        let stored: Vec<u8> = (0..hex.len()).step_by(2).map(|i| u8::from_str_radix(&hex[i..i + 2], 16).unwrap()).collect();
        assert_eq!(opened(&stored, keys().data).unwrap(), b"abc");
    }

    fn pattern(n: usize) -> Vec<u8> {
        (0..n).map(|i| (i * 31 % 251) as u8).collect()
    }

    #[test]
    fn content_goes_and_comes_back() {
        for n in [0, 1, 65535, 65536, 65537, 200000] {
            let plain = pattern(n);
            let stored = sealed(&plain);
            assert_eq!(stored.len() as u64, encrypted_size(n as u64), "{n}");
            assert_eq!(decrypted_size(stored.len() as u64), Some(n as u64));
            assert_eq!(&stored[..8], MAGIC);
            assert_eq!(opened(&stored, keys().data).unwrap(), plain, "{n}");
        }
    }

    #[test]
    fn a_changed_or_cut_file_is_refused() {
        let stored = sealed(&pattern(200000));
        // A byte in each block (and in the magic) flipped.
        for at in [0, HEADER, HEADER + 5, HEADER + SEALED + 100, HEADER + 2 * SEALED + TAG, stored.len() - 1] {
            let mut bad = stored.clone();
            bad[at] ^= 1;
            assert!(opened(&bad, keys().data).is_err(), "byte {at}");
        }
        // Cut short: in the header, inside a tag, or inside the last block.
        for len in [0, 10, HEADER + SEALED + TAG, stored.len() - 1] {
            assert!(opened(&stored[..len], keys().data).is_err(), "cut at {len}");
        }
        // Another password's key.
        assert!(opened(&stored, Keys::new("outra senha").data).is_err());
    }

    #[test]
    fn sizes_convert_both_ways() {
        for n in (0..300_000u64).step_by(997).chain([65535, 65536, 65537, 131072, 131073]) {
            assert_eq!(decrypted_size(encrypted_size(n)), Some(n), "{n}");
        }
        // Shorter than the header, or a last block with no byte past its tag.
        for n in [0, 31, 33, 48, 32 + SEALED as u64 + 16] {
            assert_eq!(decrypted_size(n), None, "{n}");
        }
        assert_eq!((decrypted_size(32), decrypted_size(49)), (Some(0), Some(1)));
    }

    /// What reached the inner connection: every path it was given, every byte sent to it.
    #[derive(Default)]
    struct Seen {
        paths: Vec<String>,
        bytes: Vec<u8>,
        /// Each delete asked: `remove_file`, `remove_dir` or `remove` (a folder in one go).
        deletes: Vec<&'static str>,
    }

    /// A folder on this computer standing for a server, which notes what it's given. With
    /// `cut`, a download stops after that many bytes, as a connection dropped there would;
    /// `stat_as` changes what `stat` answers (a server that gives no size, say).
    struct Disk {
        dir: PathBuf,
        seen: Arc<Mutex<Seen>>,
        cut: Option<usize>,
        stat_as: fn(Option<Item>) -> Option<Item>,
    }

    impl Disk {
        fn at(&self, path: &str) -> PathBuf {
            self.seen.lock().unwrap().paths.push(path.to_string());
            self.dir.join(path.trim_start_matches('/'))
        }
    }

    fn item(name: String, m: &std::fs::Metadata) -> Item {
        Item { name, is_dir: m.is_dir(), size: m.is_file().then_some(m.len()), modified: m.modified().ok(), link: false }
    }

    impl Conn for Disk {
        fn list(&mut self, dir: &str) -> Result<Vec<Item>> {
            let rd = std::fs::read_dir(self.at(dir)).map_err(|e| e.to_string())?;
            Ok(rd.flatten().map(|e| item(e.file_name().to_string_lossy().into(), &e.metadata().unwrap())).collect())
        }
        fn stat(&mut self, path: &str) -> Result<Option<Item>> {
            let p = self.at(path);
            Ok((self.stat_as)(std::fs::metadata(&p).ok().map(|m| item(p.file_name().map(|n| n.to_string_lossy().into()).unwrap_or_default(), &m))))
        }
        fn mkdir(&mut self, path: &str) -> Result<()> {
            std::fs::create_dir(self.at(path)).map_err(|e| e.to_string())
        }
        fn rename(&mut self, from: &str, to: &str) -> Result<()> {
            std::fs::rename(self.at(from), self.at(to)).map_err(|e| e.to_string())
        }
        fn remove_file(&mut self, path: &str) -> Result<()> {
            self.seen.lock().unwrap().deletes.push("remove_file");
            std::fs::remove_file(self.at(path)).map_err(|e| e.to_string())
        }
        fn remove_dir(&mut self, path: &str) -> Result<()> {
            self.seen.lock().unwrap().deletes.push("remove_dir");
            std::fs::remove_dir(self.at(path)).map_err(|e| e.to_string())
        }
        /// A folder in one go, as a cloud deletes one.
        fn remove(&mut self, path: &str, is_dir: bool) -> Result<()> {
            if !is_dir {
                return self.remove_file(path);
            }
            self.seen.lock().unwrap().deletes.push("remove");
            std::fs::remove_dir_all(self.at(path)).map_err(|e| e.to_string())
        }
        fn download(&mut self, path: &str, out: &mut dyn Write, progress: Progress) -> Result<()> {
            let mut f = std::fs::File::open(self.at(path)).map_err(|e| e.to_string())?;
            match self.cut {
                Some(n) => crate::pump(&mut f.take(n as u64), out, progress).map(|_| ()),
                None => crate::pump(&mut f, out, progress).map(|_| ()),
            }
        }
        fn upload(&mut self, path: &str, src: &mut dyn Read, len: u64, progress: Progress) -> Result<()> {
            let mut bytes = Vec::new();
            src.read_to_end(&mut bytes).map_err(|e| e.to_string())?;
            assert_eq!(bytes.len() as u64, len, "the length announced is the length sent");
            std::fs::write(self.at(path), &bytes).map_err(|e| e.to_string())?;
            progress(len);
            self.seen.lock().unwrap().bytes.extend_from_slice(&bytes);
            Ok(())
        }
        fn home(&mut self) -> Result<String> {
            Ok("/".into())
        }
        fn is_link(&mut self, _: &str) -> Result<bool> {
            Ok(false)
        }
        fn alive(&mut self) -> bool {
            true
        }
    }

    fn temp(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("oe-crypt-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    /// An encrypted folder at `root` of a disk folder `dir`, and what the disk was given.
    fn crypt(dir: &Path, root: &str, password: &str) -> (Crypt, Arc<Mutex<Seen>>) {
        let seen = Arc::new(Mutex::new(Seen::default()));
        let disk = Disk { dir: dir.to_path_buf(), seen: seen.clone(), cut: None, stat_as: |i| i };
        (Crypt::new(Box::new(disk), root.into(), password), seen)
    }

    fn get(c: &mut Crypt, path: &str) -> Vec<u8> {
        let mut out = Vec::new();
        let mut top = 0;
        c.download(path, &mut out, &mut |n| {
            top = n;
            true
        })
        .unwrap();
        assert!(top <= out.len() as u64, "progress passed the file's size");
        out
    }

    /// Every way in: no name and no byte reaches the server in the clear, and what comes back
    /// through the folder is what went in.
    #[test]
    fn the_server_never_sees_a_name_or_a_byte() {
        let dir = temp("seen");
        let (mut c, seen) = crypt(&dir, "/", PASSWORD);
        let secret = b"Conteudo Secreto ".repeat(9000);
        let local = dir.with_extension("local");
        std::fs::create_dir_all(&local).unwrap();
        for (name, bytes) in [("Diario Um.txt", &secret[..]), ("Lista Dois.txt", &secret[..100]), ("Nota Tres.txt", &secret[..70000])] {
            std::fs::write(local.join(name), bytes).unwrap();
        }
        c.mkdir("/Pasta Secreta").unwrap();
        c.mkdir("/Pasta Secreta/Funda Mesmo").unwrap();
        c.upload("/Pasta Secreta/Carta Velha.txt", &mut &secret[..1000], 1000, &mut |_| true).unwrap();
        c.upload_file("/Pasta Secreta/Funda Mesmo/Diario Um.txt", &local.join("Diario Um.txt"), &mut |_| true).unwrap();
        let files = [("/Lista Dois.txt".to_string(), local.join("Lista Dois.txt")), ("/Pasta Secreta/Nota Tres.txt".to_string(), local.join("Nota Tres.txt"))];
        assert!(c.upload_files(&files, &mut |_, _| true).iter().all(Result::is_ok));
        assert_eq!(c.upload_file_dated("/Datado Zero.txt", &local.join("Lista Dois.txt"), SystemTime::UNIX_EPOCH, &mut |_| true), Ok(None));
        c.rename("/Pasta Secreta/Carta Velha.txt", "/Pasta Secreta/Carta Nova.txt").unwrap();

        let unseen = || {
            let seen = seen.lock().unwrap();
            for name in ["Pasta Secreta", "Funda Mesmo", "Carta Velha", "Carta Nova", "Diario Um", "Lista Dois", "Nota Tres", "Datado Zero"] {
                assert!(!seen.paths.iter().any(|p| p.contains(name)), "{name} reached the server");
            }
            assert!(!seen.bytes.is_empty());
            assert!(!seen.bytes.windows(16).any(|w| w == b"Conteudo Secreto"), "content reached the server");
        };
        unseen();

        let names = |c: &mut Crypt, dir: &str| c.list(dir).unwrap().into_iter().map(|i| (i.name, i.is_dir, i.size)).collect::<BTreeSet<_>>();
        assert_eq!(names(&mut c, "/"), BTreeSet::from([("Pasta Secreta".into(), true, None), ("Lista Dois.txt".into(), false, Some(100)), ("Datado Zero.txt".into(), false, Some(100))]));
        assert_eq!(names(&mut c, "/Pasta Secreta"), BTreeSet::from([("Funda Mesmo".into(), true, None), ("Carta Nova.txt".into(), false, Some(1000)), ("Nota Tres.txt".into(), false, Some(70000))]));
        assert_eq!(get(&mut c, "/Pasta Secreta/Funda Mesmo/Diario Um.txt"), secret);
        assert_eq!(get(&mut c, "/Pasta Secreta/Nota Tres.txt"), &secret[..70000]);
        assert_eq!(get(&mut c, "/Pasta Secreta/Carta Nova.txt"), &secret[..1000]);
        assert_eq!(c.stat("/Pasta Secreta/Nota Tres.txt").unwrap().map(|i| (i.name, i.size)), Some(("Nota Tres.txt".into(), Some(70000))));
        assert_eq!(c.stat("/Nada Aqui").unwrap(), None);

        // Another password reads none of it, and says so rather than show an empty folder.
        let (mut other, _) = crypt(&dir, "/", "outra senha");
        assert_eq!(other.list("/"), Err(t!("remote.crypt_wrong_password").to_string()));
        // A file not written by any password beside ones that are: hidden, the rest shown.
        std::fs::write(dir.join("desktop.ini"), b"x").unwrap();
        assert_eq!(names(&mut c, "/").len(), 3);

        c.remove("/Pasta Secreta", true).unwrap();
        assert_eq!(names(&mut c, "/").len(), 2);
        // Nor did reading, finding or deleting give a name away.
        unseen();
        let _ = std::fs::remove_dir_all(&dir);
        let _ = std::fs::remove_dir_all(&local);
    }

    /// A file cut where a block ends opens block by block: its size, asked for then, says it was
    /// cut. One whose size is whole blocks reads whole.
    #[test]
    fn a_file_cut_at_a_block_end_is_refused() {
        let dir = temp("cut");
        let (mut c, _) = crypt(&dir, "/", PASSWORD);
        let (long, whole) = (pattern(200000), pattern(BLOCK));
        c.upload("/long.bin", &mut &long[..], long.len() as u64, &mut |_| true).unwrap();
        c.upload("/whole.bin", &mut &whole[..], whole.len() as u64, &mut |_| true).unwrap();
        let disk = Disk { dir: dir.clone(), seen: Arc::default(), cut: Some(HEADER + SEALED), stat_as: |i| i };
        let mut cut = Crypt::new(Box::new(disk), "/".into(), PASSWORD);
        let damaged = Err(t!("remote.crypt_damaged_file").to_string());
        let mut out = Vec::new();
        assert_eq!(cut.download("/long.bin", &mut out, &mut |_| true), damaged);
        assert_eq!(get(&mut cut, "/whole.bin"), whole);
        assert_eq!(get(&mut c, "/long.bin"), long);

        // A server that gives no size (some WebDAV ones) can't tell: whole files, the empty one
        // included, still read, rather than every such file being refused.
        c.upload("/empty.bin", &mut &b""[..], 0, &mut |_| true).unwrap();
        c.upload("/short.bin", &mut &long[..100], 100, &mut |_| true).unwrap();
        let no_size: fn(Option<Item>) -> Option<Item> = |i| i.map(|i| Item { size: None, ..i });
        for stat_as in [no_size, |_| None] {
            for (path, want) in [("/whole.bin", &whole[..]), ("/empty.bin", &b""[..]), ("/short.bin", &long[..100])] {
                let disk = Disk { dir: dir.clone(), seen: Arc::default(), cut: None, stat_as };
                assert_eq!(get(&mut Crypt::new(Box::new(disk), "/".into(), PASSWORD), path), want, "{path}");
            }
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// `Conn::download_file` inherits the default that routes through `Crypt::download`, so
    /// even when `segmented` is `true` it decrypts through `Opener` and still catches tampered
    /// or truncated files.
    #[test]
    fn download_file_still_decrypts_and_checks_integrity() {
        let dir = temp("download-file");
        let (mut c, _) = crypt(&dir, "/", PASSWORD);
        let long = pattern(200_000);
        c.upload("/long.bin", &mut &long[..], long.len() as u64, &mut |_| true).unwrap();

        let out_path = dir.join("out.bin");
        let out_file = std::fs::OpenOptions::new().read(true).write(true).create(true).truncate(true).open(&out_path).unwrap();
        let mut top = 0;
        c.download_file("/long.bin", &out_file, true, &mut |n| {
            top = n;
            true
        })
        .unwrap();
        assert_eq!(std::fs::read(&out_path).unwrap(), long);
        assert!(top <= long.len() as u64, "progress passed the file's size");

        // Truncated at a block boundary: refused.
        let disk = Disk { dir: dir.clone(), seen: Arc::default(), cut: Some(HEADER + SEALED), stat_as: |i| i };
        let mut cut = Crypt::new(Box::new(disk), "/".into(), PASSWORD);
        let bad_file = std::fs::OpenOptions::new().read(true).write(true).create(true).truncate(true).open(dir.join("cut.bin")).unwrap();
        assert_eq!(cut.download_file("/long.bin", &bad_file, true, &mut |_| true), Err(t!("remote.crypt_damaged_file").to_string()));

        // Tampered byte in the ciphertext: refused.
        let stored_path = dir.join(keys().encrypt_name("long.bin"));
        let mut bytes = std::fs::read(&stored_path).unwrap();
        bytes[HEADER + TAG + 5] ^= 0x01;
        std::fs::write(&stored_path, bytes).unwrap();
        let tampered_file = std::fs::OpenOptions::new().read(true).write(true).create(true).truncate(true).open(dir.join("tampered.bin")).unwrap();
        let err = c.download_file("/long.bin", &tampered_file, true, &mut |_| true).unwrap_err();
        assert!(err.contains(t!("remote.crypt_damaged_file")), "unexpected error: {err}");

        drop((out_file, bad_file, tampered_file));
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A folder holding only files no password wrote (a system's own) is empty, not one of
    /// another password; one name of another password among them says it is.
    #[test]
    fn a_folder_of_other_files_only_is_empty() {
        let dir = temp("foreign");
        std::fs::write(dir.join("desktop.ini"), b"x").unwrap();
        std::fs::write(dir.join(".DS_Store"), b"x").unwrap();
        let (mut c, _) = crypt(&dir, "/", PASSWORD);
        assert_eq!(c.list("/"), Ok(Vec::new()));
        std::fs::create_dir(dir.join(Keys::new("outra senha").encrypt_name("Pasta"))).unwrap();
        assert_eq!(c.list("/"), Err(t!("remote.crypt_wrong_password").to_string()));
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Deleting a folder deletes what this password wrote in it, item by item: a file it can't
    /// read stays, with the folders that hold it, and the delete says so; a folder of its own
    /// only goes whole.
    #[test]
    fn a_delete_leaves_what_the_password_cant_read() {
        let dir = temp("remove");
        let (mut c, _) = crypt(&dir, "/", PASSWORD);
        for d in ["/Pasta", "/Pasta/Sub", "/Pasta/Vazia", "/Outra"] {
            c.mkdir(d).unwrap();
        }
        for f in ["/Pasta/a.txt", "/Pasta/Sub/b.txt", "/Outra/c.txt"] {
            c.upload(f, &mut &b"abc"[..], 3, &mut |_| true).unwrap();
        }
        let stored = |segs: &[&str]| segs.iter().fold(dir.clone(), |p, s| p.join(keys().encrypt_name(s)));
        std::fs::write(stored(&["Pasta", "Sub"]).join("estranho.txt"), b"x").unwrap();
        let left = Err(t!("remote.crypt_items_left").to_string());
        assert_eq!(c.remove("/Pasta", true), left);
        let names = |c: &mut Crypt, d: &str| c.list(d).unwrap().into_iter().map(|i| i.name).collect::<Vec<_>>();
        assert_eq!(names(&mut c, "/Pasta"), ["Sub"]);
        assert_eq!(c.list("/Pasta/Sub"), Err(t!("remote.crypt_holds_plain_files").to_string()));
        assert!(stored(&["Pasta", "Sub"]).join("estranho.txt").exists(), "a file it can't read went");
        // Emptied as far as this password sees, as sync leaves a folder: it stays, said so.
        assert_eq!(c.remove_dir("/Pasta/Sub"), left);
        assert!(stored(&["Pasta", "Sub"]).join("estranho.txt").exists(), "a file it can't read went");
        c.remove("/Outra", true).unwrap();
        assert!(!stored(&["Outra"]).exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A folder all of whose items this password wrote (names and sizes) is read first, then
    /// deleted in one call, no item one by one. One holding an item it can't read, a name or a
    /// size, is deleted item by item, that item and its folders kept.
    #[test]
    fn a_folder_all_its_own_goes_in_one_call() {
        let dir = temp("one-call");
        let (mut c, seen) = crypt(&dir, "/", PASSWORD);
        let fill = |c: &mut Crypt| {
            for d in ["/Pasta", "/Pasta/Sub", "/Pasta/Sub/Funda"] {
                c.mkdir(d).unwrap();
            }
            for i in 0..20 {
                c.upload(&format!("/Pasta/Sub/{i}.txt"), &mut &b"abc"[..], 3, &mut |_| true).unwrap();
            }
            c.upload("/Pasta/Sub/Funda/x.txt", &mut &b"abc"[..], 3, &mut |_| true).unwrap();
        };
        let deletes = || std::mem::take(&mut seen.lock().unwrap().deletes);
        fill(&mut c);
        deletes();
        c.remove("/Pasta", true).unwrap();
        assert_eq!(deletes(), ["remove"]);
        assert!(!dir.join(keys().encrypt_name("Pasta")).exists());

        let stored = |segs: &[&str]| segs.iter().fold(dir.clone(), |p, s| p.join(keys().encrypt_name(s)));
        let left = Err(t!("remote.crypt_items_left").to_string());
        for (name, bytes) in [("estranho.txt".to_string(), &b"x"[..]), (keys().encrypt_name("tamanho.bin"), &[0u8; 33][..])] {
            fill(&mut c);
            let odd = stored(&["Pasta", "Sub", "Funda"]).join(name);
            std::fs::write(&odd, bytes).unwrap();
            deletes();
            assert_eq!(c.remove("/Pasta", true), left);
            let done = deletes();
            assert!(!done.contains(&"remove") && done.contains(&"remove_file"), "{done:?}");
            assert!(odd.exists(), "an item it can't read went");
            assert!(!stored(&["Pasta", "Sub"]).join(keys().encrypt_name("0.txt")).exists());
            std::fs::remove_dir_all(stored(&["Pasta"])).unwrap();
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Other programs' files (`.DS_Store`, `desktop.ini`, `Thumbs.db`) don't hold a delete: a
    /// folder of its own beside them still goes in one call; item by item, they go with their
    /// folder, and a folder emptied of the rest goes too. A folder named like one (`.git`) is
    /// no such file: it's kept, as an item the password can't read.
    #[test]
    fn other_programs_files_dont_hold_a_delete() {
        let dir = temp("others");
        let (mut c, seen) = crypt(&dir, "/", PASSWORD);
        let stored = |segs: &[&str]| segs.iter().fold(dir.clone(), |p, s| p.join(keys().encrypt_name(s)));
        let deletes = || std::mem::take(&mut seen.lock().unwrap().deletes);
        let fill = |c: &mut Crypt| {
            for d in ["/Pasta", "/Pasta/Sub", "/Pasta/Outra"] {
                c.mkdir(d).unwrap();
            }
            for f in ["/Pasta/a.txt", "/Pasta/Sub/b.txt", "/Pasta/Outra/c.txt"] {
                c.upload(f, &mut &b"abc"[..], 3, &mut |_| true).unwrap();
            }
        };
        fill(&mut c);
        for name in [".DS_Store", "desktop.ini", "Thumbs.db"] {
            std::fs::write(stored(&["Pasta", "Sub"]).join(name), b"x").unwrap();
        }
        deletes();
        c.remove("/Pasta", true).unwrap();
        assert_eq!(deletes(), ["remove"]);
        assert!(!stored(&["Pasta"]).exists());

        // Beside a file it can't read, item by item: the `.DS_Store` goes with its folder.
        fill(&mut c);
        std::fs::write(stored(&["Pasta", "Sub"]).join("estranho.txt"), b"x").unwrap();
        std::fs::write(stored(&["Pasta", "Outra"]).join(".DS_Store"), b"x").unwrap();
        let left = Err(t!("remote.crypt_items_left").to_string());
        assert_eq!(c.remove("/Pasta", true), left);
        assert!(!stored(&["Pasta", "Outra"]).exists(), "a folder of its own and a .DS_Store stayed");
        assert!(stored(&["Pasta", "Sub"]).join("estranho.txt").exists(), "a file it can't read went");

        // Emptied as far as this password sees (as sync leaves a folder): it goes, them with it.
        c.mkdir("/Pasta/Vazia").unwrap();
        std::fs::write(stored(&["Pasta", "Vazia"]).join(".DS_Store"), b"x").unwrap();
        std::fs::write(stored(&["Pasta", "Vazia"]).join("desktop.ini"), b"x").unwrap();
        c.remove_dir("/Pasta/Vazia").unwrap();
        assert!(!stored(&["Pasta", "Vazia"]).exists());

        // Any other dot-file may be someone's work (`.env`): it stays, and its folder with it.
        c.mkdir("/Pasta/Env").unwrap();
        std::fs::write(stored(&["Pasta", "Env"]).join(".env"), b"x").unwrap();
        assert_eq!(c.remove_dir("/Pasta/Env"), left);
        assert!(stored(&["Pasta", "Env"]).join(".env").exists(), "a .env went");
        std::fs::remove_dir_all(stored(&["Pasta", "Env"])).unwrap();

        // A folder named like another program's file is kept, and so is what holds it.
        std::fs::remove_dir_all(stored(&["Pasta"])).unwrap();
        fill(&mut c);
        let git = stored(&["Pasta", "Sub"]).join(".git");
        std::fs::create_dir(&git).unwrap();
        std::fs::write(git.join("config"), b"x").unwrap();
        deletes();
        assert_eq!(c.remove("/Pasta", true), left);
        assert!(!deletes().contains(&"remove"));
        assert!(git.join("config").exists(), "a folder it can't read went");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A folder deleted on its own that still holds items this password reads (they came after
    /// the caller looked) stays whole: WebDAV's folder delete would take them.
    #[test]
    fn a_folder_not_empty_stays_whole() {
        let dir = temp("not-empty");
        let (mut c, seen) = crypt(&dir, "/", PASSWORD);
        c.mkdir("/Pasta").unwrap();
        c.upload("/Pasta/a.txt", &mut &b"abc"[..], 3, &mut |_| true).unwrap();
        let ds_store = dir.join(keys().encrypt_name("Pasta")).join(".DS_Store");
        std::fs::write(&ds_store, b"x").unwrap();
        seen.lock().unwrap().deletes.clear();
        assert_eq!(c.remove_dir("/Pasta"), Ok(()));
        assert!(seen.lock().unwrap().deletes.is_empty());
        assert!(ds_store.exists());
        assert_eq!(get(&mut c, "/Pasta/a.txt"), b"abc");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A folder where no name decrypts but some are of files that aren't encrypted is a plain
    /// folder, and says so; one of other programs' files only is empty; where some names
    /// decrypt, those are listed.
    #[test]
    fn a_folder_of_plain_files_lists_as_one() {
        let dir = temp("plain-list");
        std::fs::write(dir.join("desktop.ini"), b"x").unwrap();
        let (mut c, _) = crypt(&dir, "/", PASSWORD);
        assert_eq!(c.list("/"), Ok(Vec::new()));
        std::fs::write(dir.join("Relatorio.pdf"), b"x").unwrap();
        assert_eq!(c.list("/"), Err(t!("remote.crypt_holds_plain_files").to_string()));
        c.upload("/a.txt", &mut &b"abc"[..], 3, &mut |_| true).unwrap();
        assert_eq!(c.list("/").unwrap().into_iter().map(|i| i.name).collect::<Vec<_>>(), ["a.txt"]);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A stored name that decrypts to no name an item can have (empty, `.`, `..`, or with a
    /// slash, a backslash or a NUL) isn't shown, nor found.
    #[test]
    fn names_that_reach_another_folder_are_hidden() {
        let dir = temp("names");
        let (mut c, _) = crypt(&dir, "/", PASSWORD);
        let mut empty = [16u8; 16];
        eme(&keys().name, &keys().tweak, &mut empty, true);
        let bad = [".", "..", "a/b", "a\\b", "a\0b"].map(|n| keys().encrypt_name(n));
        for name in bad.iter().cloned().chain([BASE32HEX_NOPAD.encode(&empty).to_ascii_lowercase(), keys().encrypt_name("ok.txt")]) {
            std::fs::write(dir.join(name), sealed(b"x")).unwrap();
        }
        assert_eq!(c.list("/").unwrap().into_iter().map(|i| i.name).collect::<Vec<_>>(), ["ok.txt"]);
        for path in ["/..", "/.", "/a\\b", "/a\0b"] {
            assert_eq!(c.stat(path), Ok(None), "{path:?}");
        }
        assert!(c.stat("/ok.txt").unwrap().is_some());
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Opened as an encrypted folder for the first time, a folder holding files that aren't
    /// encrypted is refused, beside encrypted ones too; other programs' files alone, or nothing,
    /// leave it empty (to be asked for twice). A folder already kept is refused only while none
    /// of its names decrypt (see [`Crypt::list`]).
    #[test]
    fn a_folder_of_plain_files_isnt_opened_as_encrypted() {
        let dir = temp("plain");
        for name in ["desktop.ini", "Thumbs.db", ".DS_Store", ".hidden"] {
            std::fs::write(dir.join(name), b"x").unwrap();
        }
        let (mut c, _) = crypt(&dir, "/", PASSWORD);
        assert_eq!(c.try_password(true), Ok(true));
        std::fs::write(dir.join("Relatorio.pdf"), b"x").unwrap();
        let refused = Err(t!("remote.crypt_holds_plain_files").to_string());
        assert_eq!(c.try_password(true), refused);
        assert_eq!(c.try_password(false), refused);
        c.upload("/a.txt", &mut &b"abc"[..], 3, &mut |_| true).unwrap();
        assert_eq!(c.try_password(true), refused);
        assert_eq!(c.try_password(false), Ok(false));
        let empty = temp("plain-empty");
        assert_eq!(crypt(&empty, "/", PASSWORD).0.try_password(true), Ok(true));
        for d in [dir, empty] {
            let _ = std::fs::remove_dir_all(d);
        }
    }

    /// No password opens nothing, nor does a folder whose place is gone; neither tries to log in
    /// to that place.
    #[test]
    fn a_folder_without_its_password_or_its_place_doesnt_open() {
        let nas = Server { id: "nas".into(), protocol: crate::Protocol::Sftp, host: "nas.invalid".into(), ..Server::mega("ana") };
        let mut folder = Server { id: "cofre".into(), protocol: crate::Protocol::Crypt, base_id: nas.id.clone(), base: Some(Box::new(nas)), ..Server::mega("") };
        assert_eq!(crate::connect(&folder, None).err(), Some(t!("remote.crypt_password_needed").to_string()));
        folder.base = None;
        assert_eq!(crate::connect(&folder, Some(PASSWORD)).err(), Some(t!("remote.crypt_base_missing").to_string()));
    }

    /// rclone 1.76 (on PATH) reads what is written here, and this reads what rclone writes,
    /// over folders in the temporary folder. Starts rclone only as a child of the test, with
    /// the remote given in its environment: no rclone config file is read or written.
    #[test]
    #[ignore = "needs rclone on PATH"]
    fn rclone_reads_ours_and_we_read_rclones() {
        let rclone = |remote: &Path, args: &[&str]| -> Vec<u8> {
            let obscured = std::process::Command::new("rclone").args(["obscure", PASSWORD]).output().unwrap();
            let out = std::process::Command::new("rclone")
                .args(args)
                .env("RCLONE_CONFIG", remote.with_extension("conf"))
                .env("RCLONE_CRYPT_REMOTE", remote)
                .env("RCLONE_CRYPT_PASSWORD", String::from_utf8(obscured.stdout).unwrap().trim())
                .output()
                .unwrap();
            assert!(out.status.success(), "rclone {args:?}: {}", String::from_utf8_lossy(&out.stderr));
            out.stdout
        };
        // A long name, and a file past the nonce's first carry (256 blocks).
        let long = format!("Pasta A/{LONG}");
        let files: Vec<(&str, Vec<u8>)> = vec![("Pasta A/um.txt", b"abc".to_vec()), ("Pasta A/Sub B/dois.bin", pattern(200000)), ("vazio.txt", Vec::new()), ("Férias 2024.txt", pattern(65536)), ("Pasta A/Sub B/日本.txt", pattern(65537)), (&long, pattern(17 << 20))];

        // Ours, in a folder below the disk's top, read by rclone.
        let dir = temp("ours");
        std::fs::create_dir(dir.join("cofre")).unwrap();
        let (mut c, _) = crypt(&dir, "/cofre", PASSWORD);
        c.mkdir("/Pasta A").unwrap();
        c.mkdir("/Pasta A/Sub B").unwrap();
        for (path, bytes) in &files {
            c.upload(&format!("/{path}"), &mut &bytes[..], bytes.len() as u64, &mut |_| true).unwrap();
        }
        let listed = String::from_utf8(rclone(&dir.join("cofre"), &["lsf", "-R", "--files-only", "--format", "ps", ":crypt:"])).unwrap();
        let listed: BTreeSet<&str> = listed.lines().collect();
        let want: Vec<String> = files.iter().map(|(p, b)| format!("{p};{}", b.len())).collect();
        assert_eq!(listed, want.iter().map(String::as_str).collect());
        for (path, bytes) in &files {
            assert_eq!(&rclone(&dir.join("cofre"), &["cat", &format!(":crypt:{path}")]), bytes, "{path}");
        }

        // rclone's, read here.
        let plain = temp("plain");
        for (path, bytes) in &files {
            let p = plain.join(path);
            std::fs::create_dir_all(p.parent().unwrap()).unwrap();
            std::fs::write(p, bytes).unwrap();
        }
        let theirs = temp("theirs");
        rclone(&theirs, &["copy", plain.to_str().unwrap(), ":crypt:"]);
        let (mut c, _) = crypt(&theirs, "/", PASSWORD);
        let mut found = BTreeSet::new();
        let mut dirs = vec![String::new()];
        while let Some(d) = dirs.pop() {
            for i in c.list(&format!("/{d}")).unwrap() {
                let path = if d.is_empty() { i.name.clone() } else { format!("{d}/{}", i.name) };
                if i.is_dir {
                    dirs.push(path);
                } else {
                    found.insert(format!("{path};{}", i.size.unwrap()));
                    let bytes = &files.iter().find(|(p, _)| *p == path).unwrap().1;
                    assert_eq!(&get(&mut c, &format!("/{path}")), bytes, "{path}");
                }
            }
        }
        assert_eq!(found, want.into_iter().collect());
        assert!(!dir.join("cofre").with_extension("conf").exists() && !theirs.with_extension("conf").exists(), "rclone wrote a config file");
        for d in [dir, plain, theirs] {
            let _ = std::fs::remove_dir_all(&d);
        }
    }
}
