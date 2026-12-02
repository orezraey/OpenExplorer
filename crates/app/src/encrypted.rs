//! Encrypted folders on screen (the format is `remote`'s `crypt.rs`): New encrypted folder, the
//! padlock on the folder that holds one, opening it (asking its password when this computer
//! doesn't keep it), Open as encrypted folder for one made elsewhere, and its entry following
//! the folder renamed or deleted here. An encrypted folder is a place of its own
//! (`Protocol::Crypt`), listed with the accounts in `Servers::list` but shown only inside the
//! folder that holds it.

use std::sync::atomic::{AtomicU64, Ordering};

use openexplorer_i18n::{t, tr};
use openexplorer_remote::{Protocol, Server};
use rune::{El, TextEdit, Tx, el, text};
use rune_kit::{Button, ButtonVariant, Kit, TextInput};

use crate::actions::{self, Dialog};
use crate::model::{Entry, Location};
use crate::servers::{self, folder, segs_of};
use crate::ui::{acct_line, eye_toggle, opt_card, opt_divider, opt_switch_row, small_dialog, warn_strip};
use crate::{Msg, State, background, catch_panic};

/// A field of New encrypted folder, which an error under it rings.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Field {
    Name,
    Password,
    Repeat,
}

/// New encrypted folder: a folder to make in `loc` (pane `pane`'s folder, or one of the tree's).
pub struct Create {
    pub pane: usize,
    pub loc: Location,
    pub name: TextEdit,
    pub password: TextEdit,
    pub repeat: TextEdit,
    /// The passwords shown as typed (the eye on the first shows both).
    pub reveal: bool,
    pub remember: bool,
    pub error: Option<(Field, String)>,
}

/// Open "name": the password of encrypted folder `folder`, which this computer doesn't keep.
/// Pane `pane` goes to `to`, in it, once the password opens it; until then it stays where it
/// was. `new`: a folder made elsewhere (Open as encrypted folder), kept only once it opens.
pub struct Unlock {
    pub pane: usize,
    pub folder: Server,
    pub to: Location,
    pub new: bool,
    pub password: TextEdit,
    pub reveal: bool,
    pub remember: bool,
    pub error: Option<String>,
    /// The check under way, if any: an answer to another is late, and dropped.
    pub checking: Option<u64>,
}

/// What background work on encrypted folders brought back.
pub enum Answer {
    /// `folder` was made where it's kept: it's kept now, with its password, and the panes
    /// showing `reload` read again, saying `said`.
    Made { folder: Box<Server>, secret: String, remember: bool, reload: Vec<Location>, said: String },
    /// Password check `attempt` ended.
    Checked { attempt: u64, result: Result<(), String> },
    /// Folder `from` of server `id` was renamed to `to`: the encrypted folders in it follow.
    Renamed { id: String, from: Vec<String>, to: Vec<String> },
}

// ---------------------------------------------------------------------------------------------
// Where they are

/// Whether `loc` takes a new encrypted folder (and offers Open as encrypted folder): a folder
/// of a server or a cloud account other than Google Drive, where things can be put. Not inside
/// an encrypted folder, whose folders couldn't find it again at the next start (they're found
/// among the accounts only, see `Servers::load`), nor in search results.
pub fn offered(loc: &Location) -> bool {
    matches!(loc, Location::Server { server, .. } if server.protocol != Protocol::Crypt) && actions::editable(loc)
}

/// The encrypted folder of `list` kept at `path` of server `id`, if any.
pub fn at<'a>(list: &'a [Server], id: &str, path: &[String]) -> Option<&'a Server> {
    list.iter().find(|f| f.protocol == Protocol::Crypt && f.base_id == id && f.base_path == path)
}

/// The encrypted folders of `list` kept at `path` of server `id` or in its folders.
fn under<'a>(list: &'a [Server], id: &'a str, path: &'a [String]) -> impl Iterator<Item = &'a Server> {
    list.iter().filter(move |f| f.protocol == Protocol::Crypt && f.base_id == id && f.base_path.starts_with(path))
}

/// The encrypted folder that folder `e`, listed in `loc`, holds.
pub fn of_entry<'a>(s: &'a State, loc: &Location, e: &Entry) -> Option<&'a Server> {
    let Location::Server { server, .. } = loc else { return None };
    let list = &s.servers.list;
    // Most folders hold none: the path is built only on a server that has some.
    if !e.is_dir || !list.iter().any(|f| f.protocol == Protocol::Crypt && f.base_id == server.id) {
        return None;
    }
    at(list, &server.id, &segs_of(loc, e))
}

/// Where going to `loc` lands: in the encrypted folder kept there or above it, if there's one
/// (its folders read as stored there are names only it can read).
pub fn opened(s: &State, loc: Location) -> Location {
    if let Location::Server { server, path, find: None } = &loc
        && server.protocol != Protocol::Crypt
        && let Some(f) = s.servers.list.iter().find(|f| f.protocol == Protocol::Crypt && f.base_id == server.id && path.starts_with(&f.base_path))
    {
        return folder(f, path[f.base_path.len()..].to_vec());
    }
    loc
}

/// The step of `loc`'s path that is its encrypted folder, which the path bar marks with a
/// padlock (see `model::crumbs`).
pub fn lock_step(loc: &Location) -> Option<usize> {
    match loc {
        Location::Server { server, .. } if server.protocol == Protocol::Crypt && server.base.is_some() => Some(server.base_path.len()),
        _ => None,
    }
}

/// Up from the top of an encrypted folder: the folder it's kept in, and its name there.
pub fn up(loc: &Location) -> Option<(Location, String)> {
    let Location::Server { server, path, find: None } = loc else { return None };
    let base = server.base.as_deref().filter(|_| server.protocol == Protocol::Crypt && path.is_empty())?;
    let (name, parent) = server.base_path.split_last()?;
    Some((folder(base, parent.to_vec()), name.clone()))
}

/// The encrypted folder `name` at `path` of `base`, under a new id.
pub(crate) fn folder_on(base: &Server, path: Vec<String>, name: String) -> Server {
    Server {
        id: openexplorer_remote::store::new_id(),
        name,
        protocol: Protocol::Crypt,
        brand: None,
        host: String::new(),
        port: 0,
        user: String::new(),
        root: "/".into(),
        key: None,
        host_key: None,
        cert: None,
        connections: base.connections,
        implicit: false,
        base_id: base.id.clone(),
        base_path: path,
        base: Some(Box::new(base.clone())),
    }
}

// ---------------------------------------------------------------------------------------------
// Making one

/// New encrypted folder in `loc`, for pane `p`.
pub fn ask_create(s: &mut State, p: usize, loc: Location) {
    if !offered(&loc) {
        s.status = actions::why_not(&loc);
        return;
    }
    s.dialog = Some(Dialog::NewEncrypted(Box::new(Create {
        pane: p,
        loc,
        name: TextEdit::new(""),
        password: TextEdit::new("").secure(),
        repeat: TextEdit::new("").secure(),
        reveal: false,
        remember: true,
        error: None,
    })));
}

/// Create: the folder is made where it's kept, on a thread; it's kept as an encrypted folder
/// only once that worked (see [`Answer::Made`]).
pub fn submit_create(s: &mut State) {
    let Some(Dialog::NewEncrypted(c)) = &s.dialog else { return };
    let name = c.name.text.trim().to_string();
    let pane = &s.panes[c.pane];
    let taken = pane.loc == c.loc && pane.entries.iter().any(|e| e.name.eq_ignore_ascii_case(&name));
    let error = if let Some(why) = actions::name_problem(&c.loc, &name) {
        Some((Field::Name, why))
    } else if taken {
        Some((Field::Name, tr!("ops.theres_already_an_item_named_name_here", name)))
    } else if c.password.text.is_empty() {
        Some((Field::Password, t!("encrypted.type_the_password").to_string()))
    } else if c.password.text != c.repeat.text {
        Some((Field::Repeat, t!("encrypted.the_passwords_dont_match").to_string()))
    } else {
        None
    };
    if let Some(error) = error {
        if let Some(Dialog::NewEncrypted(c)) = &mut s.dialog {
            c.error = Some(error);
        }
        return;
    }
    let Some(Dialog::NewEncrypted(c)) = s.dialog.take() else { return };
    let Location::Server { server, path, .. } = &c.loc else { return };
    let folder = folder_on(server, path.iter().cloned().chain([name.clone()]).collect(), name.clone());
    let to = servers::child(&server.path(path), &name);
    let (pool, base, reload, secret, remember) = (s.servers.pool.clone(), Server::clone(server), vec![c.loc.clone()], c.password.text.clone(), c.remember);
    background(s, move |emit| {
        let said = tr!("common.folder_name_created", name);
        match catch_panic(t!("common.work_on_the_server"), || servers::with(&pool, &base, |c| c.mkdir(&to))) {
            Ok(()) => emit(Msg::Encrypted(Answer::Made { folder: Box::new(folder), secret, remember, reload, said })),
            Err(e) => emit(Msg::Done { reload, result: Err(e) }),
        }
    });
}

/// Keeps encrypted folder `folder` (when `new`) and its password `secret`: in the credential
/// store when `remember`, else until the app closes.
fn keep(s: &mut State, folder: &Server, secret: &str, remember: bool, new: bool) -> Result<(), String> {
    if new || remember {
        s.servers.store_of(folder).save(folder.clone(), remember.then_some(secret))?;
    }
    if !remember {
        openexplorer_remote::store::hold(&folder.id, secret);
    }
    if new {
        s.servers.list.push(folder.clone());
        // The tree's node of the folder holding it becomes the encrypted folder's.
        if let Some((parent, _)) = up(&folder_of(folder)) {
            crate::tree::reread(s, &parent);
        }
    }
    Ok(())
}

/// The top of encrypted folder `f`.
fn folder_of(f: &Server) -> Location {
    folder(f, Vec::new())
}

// ---------------------------------------------------------------------------------------------
// Opening one

/// Whether pane `p` going to `loc` waits for a password: into an encrypted folder, from outside
/// it, whose password this computer doesn't keep. Open "name" asks for it then.
pub fn asks(s: &mut State, p: usize, loc: &Location) -> bool {
    let Location::Server { server, .. } = loc else { return false };
    // One whose place is gone says so in the pane; Procurar pasta has no room for the dialog.
    if server.protocol != Protocol::Crypt || server.base.is_none() || p == crate::layout::PICKER_PANE {
        return false;
    }
    if matches!(&s.panes[p].loc, Location::Server { server: here, .. } if here.id == server.id) {
        return false;
    }
    if openexplorer_remote::store::secret(&server.id).is_some() {
        return false;
    }
    ask(s, p, Server::clone(server), loc.clone(), false);
    true
}

/// Pane `p`'s encrypted folder couldn't be listed for want of its password (one reached by
/// Back or a tab, or a password kept that no longer opens it): Open "name" asks for it.
pub fn listing_failed(s: &mut State, p: usize, error: &str) {
    let locked = error == t!("remote.crypt_password_needed") || error == t!("remote.crypt_wrong_password");
    if !locked || s.dialog.is_some() || p == crate::layout::PICKER_PANE {
        return;
    }
    let loc = s.panes[p].loc.clone();
    if let Location::Server { server, .. } = &loc
        && server.protocol == Protocol::Crypt
    {
        ask(s, p, Server::clone(server), loc.clone(), false);
    }
}

fn ask(s: &mut State, p: usize, folder: Server, to: Location, new: bool) {
    s.dialog = Some(Dialog::Unlock(Box::new(Unlock {
        pane: p,
        folder,
        to,
        new,
        password: TextEdit::new("").secure(),
        reveal: false,
        remember: true,
        error: None,
        checking: None,
    })));
}

/// Open as encrypted folder, on the one folder selected in pane `p`: one made by rclone or on
/// another computer, opened with its password and kept from then on.
pub fn ask_open_as(s: &mut State, p: usize, _: &mut Tx) {
    let loc = s.panes[p].loc.clone();
    let Some(e) = open_as_target(s, p) else { return };
    let Location::Server { server, .. } = &loc else { return };
    let f = folder_on(server, segs_of(&loc, &e), e.name.clone());
    let to = folder_of(&f);
    ask(s, p, f, to, true);
}

/// The folder Open as encrypted folder would open in pane `p`: the one selected, of a place
/// that takes encrypted folders, not one already.
pub fn open_as_target(s: &State, p: usize) -> Option<Entry> {
    let loc = &s.panes[p].loc;
    let [e] = actions::selected(s, p).try_into().ok()?;
    (e.is_dir && offered(loc) && of_entry(s, loc, &e).is_none()).then_some(e)
}

/// Open: the password is tried on a thread, over a connection of its own (the pool's may hold
/// keys from another one).
pub fn submit_unlock(s: &mut State) {
    static ATTEMPTS: AtomicU64 = AtomicU64::new(1);
    let Some(Dialog::Unlock(u)) = &mut s.dialog else { return };
    if u.checking.is_some() {
        return;
    }
    if u.password.text.is_empty() {
        u.error = Some(t!("encrypted.type_the_password").into());
        return;
    }
    let attempt = ATTEMPTS.fetch_add(1, Ordering::Relaxed);
    u.checking = Some(attempt);
    let (folder, secret) = (u.folder.clone(), u.password.text.clone());
    background(s, move |emit| {
        let result = catch_panic(t!("common.work_on_the_server"), || {
            let mut c = openexplorer_remote::connect(&folder, Some(&secret))?;
            c.list("/").map(|_| ())
        });
        emit(Msg::Encrypted(Answer::Checked { attempt, result }));
    });
}

// ---------------------------------------------------------------------------------------------
// Following the folder that holds one

/// Excluir (or Excluir permanentemente) of `items` in `loc`: the encrypted folders in those
/// folders are forgotten, with their passwords. Nothing of what they hold is touched here.
pub fn forget_deleted(s: &mut State, loc: &Location, items: &[Entry]) {
    let Location::Server { server, .. } = loc else { return };
    let gone: Vec<String> = items
        .iter()
        .filter(|e| e.is_dir)
        .flat_map(|e| {
            let segs = segs_of(loc, e);
            under(&s.servers.list, &server.id, &segs).map(|f| f.id.clone()).collect::<Vec<_>>()
        })
        .collect();
    for id in gone {
        servers::remove(s, &id);
    }
}

/// What a rename of folder `item` in `loc` to `name` says once done, if encrypted folders are
/// kept in it: their entries follow it then (see [`Answer::Renamed`]).
pub fn renamed(s: &State, loc: &Location, item: &Entry, name: &str) -> Option<Msg> {
    let Location::Server { server, .. } = loc else { return None };
    let from = segs_of(loc, item);
    under(&s.servers.list, &server.id, &from).next()?;
    let mut to = from.clone();
    *to.last_mut()? = name.to_string();
    Some(Msg::Encrypted(Answer::Renamed { id: server.id.clone(), from, to }))
}

// ---------------------------------------------------------------------------------------------
// Answers

pub fn arrived(s: &mut State, answer: Answer) {
    match answer {
        Answer::Made { folder, secret, remember, reload, said } => {
            // Not kept, it's a plain folder: said so, never as made.
            let result = keep(s, &folder, &secret, remember, true).map(|_| said);
            let _ = s.outbox.send(Msg::Done { reload, result });
        }
        Answer::Checked { attempt, result } => {
            let Some(Dialog::Unlock(u)) = &mut s.dialog else { return };
            if u.checking != Some(attempt) {
                return;
            }
            u.checking = None;
            if let Err(e) = result {
                u.error = Some(if e == t!("remote.crypt_wrong_password") { t!("encrypted.wrong_password_try_again").into() } else { e });
                // Selected, so typing again replaces it.
                let n = u.password.text.len();
                u.password.set_selection(0, n);
                return;
            }
            let Some(Dialog::Unlock(u)) = s.dialog.take() else { return };
            if let Err(e) = keep(s, &u.folder, &u.password.text, u.remember, u.new) {
                s.dialog = Some(Dialog::Unlock(Box::new(Unlock { error: Some(e), ..*u })));
                return;
            }
            // Connections made with a password that no longer opens it go.
            s.servers.pool.forget(&u.folder.id);
            if s.panes[u.pane].loc == u.to {
                crate::load(s, u.pane);
            } else {
                crate::navigate(s, u.pane, u.to);
            }
        }
        Answer::Renamed { id, from, to } => {
            let mut moved = Vec::new();
            for f in s.servers.list.iter_mut().filter(|f| f.protocol == Protocol::Crypt && f.base_id == id && f.base_path.starts_with(&from)) {
                if f.base_path == from {
                    f.name = to.last().cloned().unwrap_or_default();
                }
                f.base_path = to.iter().chain(&f.base_path[from.len()..]).cloned().collect();
                moved.push(f.clone());
            }
            for f in &moved {
                if let Err(e) = s.servers.store_of(f).save(f.clone(), None) {
                    crate::fail(s, e);
                }
            }
            // Their connections and the panes in them take the new place.
            servers::rebase(s, &id);
        }
    }
}

// ---------------------------------------------------------------------------------------------
// Dialogs

fn create_part(s: &mut State, pick: fn(&mut Create) -> &mut TextEdit) -> &mut TextEdit {
    match &mut s.dialog {
        Some(Dialog::NewEncrypted(c)) => pick(c),
        _ => &mut s.name_edit,
    }
}

fn unlock_part(s: &mut State) -> &mut TextEdit {
    match &mut s.dialog {
        Some(Dialog::Unlock(u)) => &mut u.password,
        _ => &mut s.name_edit,
    }
}

fn close(s: &mut State) {
    s.dialog = None;
}

/// The Remember the password row, which `flip` turns on and off.
fn remember_row(k: &Kit, on: bool, flip: fn(&mut State)) -> El {
    opt_card(k, "remember-card").child(opt_switch_row(
        k,
        "remember",
        t!("encrypted.remember_the_password_on_this"),
        t!("encrypted.kept_in_this_computers_credential"),
        None,
        on,
        flip,
    ))
}

fn error_line(k: &Kit, words: &str) -> El {
    text(words.to_string()).key("error").font(k.ty.text_xsmall).color(k.c.danger.fg).wrap().w_full().min_w(0.0)
}

/// New encrypted folder: name, password twice, Remember, the warning, Cancel and Create.
pub fn create_dialog(k: &Kit, c: &Create, layer: &mut Vec<El>) {
    let ring = |field: Field| c.error.as_ref().is_some_and(|(f, _)| *f == field);
    let input = |edit: &TextEdit, label: &str, field: Field, pick: fn(&mut Create) -> &mut TextEdit| {
        TextInput::new(edit)
            .width(None)
            .label(label)
            .invalid(ring(field))
            .revealed(c.reveal)
            .on_edit(move |s: &mut State| create_part(s, pick))
            .on_submit(|s: &mut State, _: &mut Tx| submit_create(s))
    };
    let eye = eye_toggle(k, "pass-eye", c.reveal, |s| {
        if let Some(Dialog::NewEncrypted(c)) = &mut s.dialog {
            c.reveal = !c.reveal;
        }
    });
    let fields = opt_card(k, "fields")
        .child(acct_line(k, "name", t!("common.name"), input(&c.name, t!("common.name"), Field::Name, |c| &mut c.name).build(k)))
        .child(opt_divider(k))
        .child(acct_line(k, "password", t!("common.password"), input(&c.password, t!("common.password"), Field::Password, |c| &mut c.password).trailing(eye).build(k)))
        .child(opt_divider(k))
        .child(acct_line(k, "repeat", t!("encrypted.repeat_password"), input(&c.repeat, t!("encrypted.repeat_password"), Field::Repeat, |c| &mut c.repeat).build(k)));
    let mut extra = vec![fields];
    if let Some((_, e)) = &c.error {
        extra.push(error_line(k, e));
    }
    extra.push(remember_row(k, c.remember, |s| {
        if let Some(Dialog::NewEncrypted(c)) = &mut s.dialog {
            c.remember = !c.remember;
        }
    }));
    extra.push(warn_strip(k, "lost", t!("encrypted.if_the_password_is_lost")));
    let cancel = Button::new(t!("common.cancel")).variant(ButtonVariant::Neutral).on_press(close).build(k).cursor(rune::Cursor::Pointer);
    let create = Button::new(t!("ui.create")).variant(ButtonVariant::Submit).on_press(submit_create).build(k).default_button().cursor(rune::Cursor::Pointer);
    let title = t!("encrypted.new_encrypted_folder");
    small_dialog(k, "new-encrypted", title, t!("encrypted.files_are_encrypted_on_this"), &crate::icons::M_FOLDER_LOCK, k.c.text_accent, extra, el(), vec![cancel, create], 440.0, close, layer);
}

/// Open "name": its password, Remember, Cancel and Open.
pub fn unlock_dialog(k: &Kit, u: &Unlock, layer: &mut Vec<El>) {
    let eye = eye_toggle(k, "pass-eye", u.reveal, |s| {
        if let Some(Dialog::Unlock(u)) = &mut s.dialog {
            u.reveal = !u.reveal;
        }
    });
    let field = TextInput::new(&u.password)
        .width(None)
        .label(t!("common.password"))
        .invalid(u.error.is_some())
        .revealed(u.reveal)
        .trailing(eye)
        .on_edit(unlock_part)
        .on_submit(|s: &mut State, _: &mut Tx| submit_unlock(s))
        .build(k);
    let mut extra = vec![opt_card(k, "fields").child(acct_line(k, "password", t!("common.password"), field))];
    if let Some(e) = &u.error {
        extra.push(error_line(k, e));
    }
    extra.push(remember_row(k, u.remember, |s| {
        if let Some(Dialog::Unlock(u)) = &mut s.dialog {
            u.remember = !u.remember;
        }
    }));
    let cancel = Button::new(t!("common.cancel")).variant(ButtonVariant::Neutral).on_press(close).build(k).cursor(rune::Cursor::Pointer);
    let open = Button::new(t!("common.open")).variant(ButtonVariant::Submit).disabled(u.checking.is_some()).on_press(submit_unlock).build(k).default_button().cursor(rune::Cursor::Pointer);
    let title = tr!("encrypted.open_name", name = u.folder.name);
    small_dialog(k, "unlock", &title, t!("encrypted.this_folder_is_encrypted_enter"), k.glyph.lock, k.c.text_accent, extra, el(), vec![cancel, open], 420.0, close, layer);
}

#[cfg(test)]
mod tests {
    use super::*;
    use openexplorer_remote::store::Store;

    fn account(id: &str, protocol: Protocol) -> Server {
        Server { id: id.into(), name: id.into(), protocol, brand: None, host: "h".into(), port: 22, user: String::new(), root: "/".into(), key: None, host_key: None, cert: None, connections: 4, implicit: false, base_id: String::new(), base_path: Vec::new(), base: None }
    }

    fn dir(name: &str) -> Entry {
        Entry { id: name.into(), name: name.into(), is_dir: true, size: None, modified: None, target: None, mime: None, md5: None, starred: false, drive_origin: None }
    }

    fn segs(path: &[&str]) -> Vec<String> {
        path.iter().map(|p| p.to_string()).collect()
    }

    /// New encrypted folder is offered on a server's or cloud account's folder, not on Google
    /// Drive, the computer, inside an encrypted folder or in search results.
    #[test]
    fn offered_on_servers_and_accounts_only() {
        let nas = account("nas", Protocol::Sftp);
        assert!(offered(&folder(&nas, segs(&["Docs"]))));
        assert!(offered(&folder(&Server::dropbox("ana@example.com"), Vec::new())));
        assert!(!offered(&Location::drive("ana@gmail.com", crate::model::Space::MyDrive)));
        assert!(!offered(&Location::Local(crate::test_path("Fotos"))));
        assert!(!offered(&Location::Server { server: Box::new(nas.clone()), path: Vec::new(), find: Some("x".into()) }));
        let inside = folder_on(&nas, segs(&["Cofre"]), "Cofre".into());
        assert!(!offered(&folder(&inside, Vec::new())));
    }

    /// A folder listed where an encrypted folder is kept is that encrypted folder: by server and
    /// path, in the folder shown or in a search's results; Up from its top goes back there.
    #[test]
    fn a_listed_folder_matches_its_encrypted_folder() {
        let mut s = crate::init();
        let nas = account("nas", Protocol::Sftp);
        let other = account("other", Protocol::Sftp);
        let cofre = folder_on(&nas, segs(&["Docs", "Cofre"]), "Cofre".into());
        s.servers.list = vec![nas.clone(), other.clone(), cofre.clone()];
        let docs = folder(&nas, segs(&["Docs"]));
        assert_eq!(of_entry(&s, &docs, &dir("Cofre")).map(|f| &f.id), Some(&cofre.id));
        assert!(of_entry(&s, &docs, &dir("Fotos")).is_none());
        assert!(of_entry(&s, &folder(&nas, Vec::new()), &dir("Cofre")).is_none());
        assert!(of_entry(&s, &folder(&other, segs(&["Docs"])), &dir("Cofre")).is_none());
        let found = Location::Server { server: Box::new(nas.clone()), path: Vec::new(), find: Some("cofre".into()) };
        assert!(of_entry(&s, &found, &Entry { id: "Docs/Cofre".into(), ..dir("Cofre") }).is_some());
        assert!(of_entry(&s, &docs, &Entry { is_dir: false, ..dir("Cofre") }).is_none());
        // Going there opens it at its top; up from there is the folder it's kept in.
        let inside = opened(&s, folder(&nas, segs(&["Docs", "Cofre"])));
        assert_eq!(inside, folder(&cofre, Vec::new()));
        assert_eq!(up(&inside), Some((docs.clone(), "Cofre".to_string())));
        assert_eq!(up(&folder(&cofre, segs(&["Sub"]))), None);
        assert_eq!(lock_step(&inside), Some(2));
        // A folder in it, as stored there, is its folder; a file dropped on it goes in it.
        assert_eq!(opened(&s, folder(&nas, segs(&["Docs", "Cofre", "Sub"]))), folder(&cofre, segs(&["Sub"])));
        assert_eq!(opened(&s, crate::folder_in(&docs, &dir("Cofre"))), inside);
        assert_eq!(opened(&s, folder(&nas, segs(&["Docs"]))), docs);
        // Its address is the place it's kept, which leads back in.
        assert_eq!(servers::address_text(&folder(&cofre, segs(&["Sub"]))), servers::address_text(&folder(&nas, segs(&["Docs", "Cofre", "Sub"]))));
    }

    /// Made, an encrypted folder is kept in `crypt.json` and never in `servers.json`; renaming
    /// the folder that holds it moves its entry along, and deleting it forgets the entry.
    #[test]
    fn made_kept_apart_renamed_and_deleted_with_its_folder() {
        let dir_path = std::env::temp_dir().join(format!("oe-encrypted-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir_path);
        let mut s = crate::init();
        s.cache = crate::cache::Cache::memory_only();
        s.servers.store = Store::at(dir_path.join("servers.json"));
        let nas = account(&format!("teste-nas-{}", std::process::id()), Protocol::Sftp);
        s.servers.store.save(nas.clone(), None).unwrap();
        let servers_json = std::fs::read(dir_path.join("servers.json")).unwrap();
        s.servers.list = vec![nas.clone()];
        let made = folder_on(&nas, segs(&["Docs", "Cofre"]), "Cofre".into());
        // Not remembered: held for this run, nothing written to the credential store.
        arrived(&mut s, Answer::Made { folder: Box::new(made.clone()), secret: "s3nha".into(), remember: false, reload: Vec::new(), said: String::new() });
        assert_eq!(openexplorer_remote::store::secret(&made.id).as_deref(), Some("s3nha"));
        assert_eq!(std::fs::read(dir_path.join("servers.json")).unwrap(), servers_json);
        let kept = || Store::at(dir_path.join(openexplorer_remote::store::CRYPT_FILE)).servers();
        assert_eq!(kept().iter().map(|f| (f.id.clone(), f.base_path.clone())).collect::<Vec<_>>(), [(made.id.clone(), segs(&["Docs", "Cofre"]))]);
        assert!(s.servers.list.iter().any(|f| f.id == made.id));

        // The folder above it renamed: the entry follows, saved, and so does a pane inside.
        s.panes[0].go(folder(&made, segs(&["Sub"])));
        let docs = folder(&nas, Vec::new());
        let Some(Msg::Encrypted(answer)) = renamed(&s, &docs, &dir("Docs"), "Papers") else { panic!("no rename to follow") };
        assert!(renamed(&s, &docs, &dir("Photos"), "Pics").is_none());
        arrived(&mut s, answer);
        assert_eq!(kept()[0].base_path, segs(&["Papers", "Cofre"]));
        let Location::Server { server, .. } = &s.panes[0].loc else { panic!() };
        assert_eq!(server.base_path, segs(&["Papers", "Cofre"]));
        // The folder itself renamed: its name too.
        let Some(Msg::Encrypted(answer)) = renamed(&s, &folder(&nas, segs(&["Papers"])), &dir("Cofre"), "Vault") else { panic!() };
        arrived(&mut s, answer);
        assert_eq!((kept()[0].name.as_str(), kept()[0].base_path.clone()), ("Vault", segs(&["Papers", "Vault"])));

        // Deleting a folder above it: the entry and the password go; servers.json stays.
        forget_deleted(&mut s, &docs, &[dir("Photos")]);
        assert_eq!(kept().len(), 1);
        forget_deleted(&mut s, &docs, &[dir("Papers")]);
        assert!(kept().is_empty());
        assert!(!s.servers.list.iter().any(|f| f.id == made.id));
        assert_eq!(openexplorer_remote::store::secret(&made.id), None);
        assert_eq!(std::fs::read(dir_path.join("servers.json")).unwrap(), servers_json);
        let _ = std::fs::remove_dir_all(dir_path);
    }
}
