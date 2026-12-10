//! Encrypted folders on screen (the format is `remote`'s `crypt.rs`): New encrypted folder, the
//! padlock on the folder that holds one, opening it (asking its password when this computer
//! doesn't keep it), Open as encrypted folder for one made elsewhere, and its entry following
//! the folder renamed, moved or deleted here. An encrypted folder is a place of its own
//! (`Protocol::Crypt`), listed with the accounts in `Servers::list` but shown only inside the
//! folder that holds it.

use std::sync::atomic::{AtomicU64, Ordering};

use openexplorer_i18n::{t, tn, tr};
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
    /// The password again, asked once the folder was found empty: with nothing in it to check
    /// the password against, it's taken when typed the same twice.
    pub repeat: Option<TextEdit>,
    pub reveal: bool,
    pub remember: bool,
    pub error: Option<(Field, String)>,
    /// The check under way, if any: an answer to another is late, and dropped.
    pub checking: Option<u64>,
    /// The password that check tries: the one kept once it opens the folder, whatever the field
    /// holds by then.
    pub checked: String,
}

/// What background work on encrypted folders brought back.
pub enum Answer {
    /// `folder` was made where it's kept: it's kept now, with its password, and the panes
    /// showing `reload` read again, saying `said`.
    Made { folder: Box<Server>, secret: String, remember: bool, reload: Vec<Location>, said: String },
    /// Password check `attempt` ended: `true` when the folder holds nothing it could be
    /// checked against.
    Checked { attempt: u64, result: Result<bool, String> },
    /// The folders holding encrypted folders `ids` were deleted: they're forgotten.
    Deleted(Vec<String>),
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

/// Whether `items` of `loc` are, or hold, an encrypted folder kept there.
pub fn holds_kept(s: &State, loc: &Location, items: &[Entry]) -> bool {
    let Location::Server { server, .. } = loc else { return false };
    items.iter().any(|e| e.is_dir && under(&s.servers.list, &server.id, &segs_of(loc, e)).next().is_some())
}

/// What removing account or server `id` adds to its question: the encrypted folders kept on it
/// it forgets, if any.
pub fn forgotten_with(s: &State, id: &str) -> Option<String> {
    let n = s.servers.list.iter().filter(|f| f.protocol == Protocol::Crypt && f.base_id == id).count();
    (n > 0).then(|| tn!("encrypted.its_encrypted_folders_will_be", n))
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
    opened_in(&s.servers.list, loc)
}

fn opened_in(list: &[Server], loc: Location) -> Location {
    if let Location::Server { server, path, find: None } = &loc
        && server.protocol != Protocol::Crypt
        && let Some(f) = list.iter().find(|f| f.protocol == Protocol::Crypt && f.base_id == server.id && path.starts_with(&f.base_path))
    {
        return folder(f, path[f.base_path.len()..].to_vec());
    }
    loc
}

/// The panes and tabs other than pane `but` showing a folder an encrypted folder now opens (or
/// a folder in it), and their Back and Forward, go into the encrypted folder.
fn show_opened(s: &mut State, but: usize) {
    let list = s.servers.list.clone();
    let open = |steps: &mut Vec<Location>| steps.iter_mut().for_each(|l| *l = opened_in(&list, l.clone()));
    for p in 0..crate::layout::MAX_PANES {
        open(&mut s.panes[p].back);
        open(&mut s.panes[p].forward);
        for pane in s.tabs[p].items.iter_mut().filter_map(|slot| slot.pane.as_mut()) {
            open(&mut pane.back);
            open(&mut pane.forward);
            let to = opened_in(&list, pane.loc.clone());
            if to != pane.loc {
                pane.go(to);
                pane.loading = true;
            }
        }
        let to = opened_in(&list, s.panes[p].loc.clone());
        if p != but && !s.tabs[p].is_picker() && to != s.panes[p].loc {
            crate::switch(s, p, to);
        }
    }
    // A closed tab reopens there too.
    for closed in &mut s.closed_tabs {
        closed.loc = opened_in(&list, closed.loc.clone());
    }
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
/// store when `remember`, else until the app closes, a password stored before forgotten. A new
/// one takes the place of any other kept at its folder (one deleted to a bin, or outside the
/// app): that one is forgotten.
fn keep(s: &mut State, folder: &Server, secret: &str, remember: bool, new: bool) -> Result<(), String> {
    s.servers.store_of(folder).save(folder.clone(), Some(if remember { secret } else { "" }))?;
    if !remember {
        openexplorer_remote::store::hold(&folder.id, secret);
    }
    if new {
        forget_others_at(s, folder);
        s.servers.list.push(folder.clone());
        // The tree's node of the folder holding it becomes the encrypted folder's.
        if let Some((parent, _)) = up(&folder_of(folder)) {
            crate::tree::reread(s, &parent);
        }
    }
    Ok(())
}

/// Forgets the encrypted folders other than `f` kept at its folder, entry and password (nothing
/// in the place they're kept), the status line left as it was.
fn forget_others_at(s: &mut State, f: &Server) {
    let others: Vec<String> = s.servers.list.iter().filter(|o| o.protocol == Protocol::Crypt && o.id != f.id && o.base_id == f.base_id && o.base_path == f.base_path).map(|o| o.id.clone()).collect();
    let status = std::mem::take(&mut s.status);
    for id in others {
        servers::remove(s, &id);
    }
    s.status = status;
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
        repeat: None,
        reveal: false,
        remember: true,
        error: None,
        checking: None,
        checked: String::new(),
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
/// keys from another one). In a folder found empty, it's taken once typed the same twice.
pub fn submit_unlock(s: &mut State) {
    static ATTEMPTS: AtomicU64 = AtomicU64::new(1);
    let Some(Dialog::Unlock(u)) = &mut s.dialog else { return };
    if u.checking.is_some() {
        return;
    }
    if u.password.text.is_empty() {
        u.error = Some((Field::Password, t!("encrypted.type_the_password").into()));
        return;
    }
    if let Some(repeat) = &u.repeat {
        if repeat.text != u.password.text {
            u.error = Some((Field::Repeat, t!("encrypted.the_passwords_dont_match").into()));
            return;
        }
        let secret = u.password.text.clone();
        return unlocked(s, secret);
    }
    let attempt = ATTEMPTS.fetch_add(1, Ordering::Relaxed);
    u.checking = Some(attempt);
    u.checked = u.password.text.clone();
    let (folder, secret, new) = (u.folder.clone(), u.password.text.clone(), u.new);
    background(s, move |emit| {
        // Opened as one for the first time, a plain folder is refused.
        let result = catch_panic(t!("common.work_on_the_server"), || openexplorer_remote::try_password(&folder, &secret, new));
        emit(Msg::Encrypted(Answer::Checked { attempt, result }));
    });
}

/// Password `secret` opens the folder: it's kept, and the pane goes in (the others showing it as
/// stored too, when it was opened as an encrypted folder just now); the others in it read it
/// again. One kept already is kept as it is now (moved, say, while the dialog was open); gone
/// since, nothing is kept.
fn unlocked(s: &mut State, secret: String) {
    let Some(Dialog::Unlock(mut u)) = s.dialog.take() else { return };
    if !u.new {
        let Some(now) = s.servers.list.iter().find(|f| f.id == u.folder.id) else { return };
        u.folder = now.clone();
        if let Location::Server { server, .. } = &mut u.to {
            **server = now.clone();
        }
    }
    if let Err(e) = keep(s, &u.folder, &secret, u.remember, u.new) {
        s.dialog = Some(Dialog::Unlock(Box::new(Unlock { error: Some((Field::Password, e)), ..*u })));
        return;
    }
    // Connections made with a password that no longer opens it go.
    s.servers.pool.forget(&u.folder.id);
    // The others in it read it again; a tab, once brought back.
    let in_it = |loc: &Location| matches!(loc, Location::Server { server, .. } if server.id == u.folder.id);
    for p in 0..crate::layout::MAX_PANES {
        if p != u.pane && in_it(&s.panes[p].loc) {
            crate::load(s, p);
        }
        for pane in s.tabs[p].items.iter_mut().filter_map(|slot| slot.pane.as_mut()) {
            if in_it(&pane.loc) {
                pane.loading = true;
            }
        }
    }
    if u.new {
        show_opened(s, u.pane);
    }
    if s.panes[u.pane].loc == u.to {
        crate::load(s, u.pane);
    } else {
        crate::navigate(s, u.pane, u.to);
    }
}

// ---------------------------------------------------------------------------------------------
// Following the folder that holds one

/// The encrypted folders kept in folders being deleted for good (Excluir on a server, Excluir
/// permanentemente; not Excluir to an account's bin, which Desfazer brings back), by the path of
/// the folder deleted on its server. The job deleting them says when one is gone
/// ([`Gone::done`]): its encrypted folders are forgotten then, with their passwords
/// ([`Answer::Deleted`]); a delete that fails forgets none of what it hadn't deleted yet.
#[derive(Clone, Default)]
pub struct Gone {
    out: Option<std::sync::mpsc::Sender<Msg>>,
    /// The window's waker, for the answer to be taken in at once, as `background` does.
    wake: Option<rune::Waker>,
    folders: Vec<(String, Vec<String>)>,
}

impl Gone {
    /// The folder at `path` was deleted.
    pub fn done(&self, path: &str) {
        let Some(out) = &self.out else { return };
        for (at, ids) in &self.folders {
            if at == path {
                let _ = out.send(Msg::Encrypted(Answer::Deleted(ids.clone())));
                if let Some(wake) = &self.wake {
                    wake();
                }
            }
        }
    }
}

/// What deleting `items` of `loc` forgets once done (see [`Gone`]). Nothing of what the
/// encrypted folders hold is touched here.
pub fn deleting(s: &State, loc: &Location, items: &[Entry]) -> Gone {
    let Location::Server { server, .. } = loc else { return Gone::default() };
    let folders: Vec<(String, Vec<String>)> = items
        .iter()
        .filter(|e| e.is_dir)
        .filter_map(|e| {
            let segs = segs_of(loc, e);
            let ids: Vec<String> = under(&s.servers.list, &server.id, &segs).map(|f| f.id.clone()).collect();
            (!ids.is_empty()).then(|| (server.path(&segs), ids))
        })
        .collect();
    let any = !folders.is_empty();
    Gone { out: any.then(|| s.outbox.clone()), wake: s.waker.clone().filter(|_| any), folders }
}

/// The steps from server `sv`'s folder down to `path`, one of its full paths (the other way of
/// [`Server::path`]).
fn segs_in(sv: &Server, path: &str) -> Option<Vec<String>> {
    let rest = path.strip_prefix(sv.root.trim_end_matches('/'))?;
    if !rest.is_empty() && !rest.starts_with('/') {
        return None;
    }
    Some(rest.split('/').filter(|s| !s.is_empty()).map(str::to_string).collect())
}

/// Items moved (renamed too) on servers by one action, each `(server, from, to)` in full paths:
/// the encrypted folders kept in them follow, the one that is the item itself taking its new
/// name, and so do the panes in them. All the moves are matched against where each folder was,
/// so a batch's swaps and chains move each once.
pub fn moved(s: &mut State, moves: &[(Server, String, String)]) {
    let mut changed: Vec<Server> = Vec::new();
    for f in s.servers.list.iter_mut().filter(|f| f.protocol == Protocol::Crypt) {
        let found = moves.iter().find_map(|(sv, from, to)| {
            let from = segs_in(sv, from).filter(|from| sv.id == f.base_id && !from.is_empty() && f.base_path.starts_with(from))?;
            Some((from, segs_in(sv, to)?))
        });
        let Some((from, to)) = found else { continue };
        if f.base_path == from {
            f.name = to.last().cloned().unwrap_or_default();
        }
        f.base_path = to.iter().chain(&f.base_path[from.len()..]).cloned().collect();
        changed.push(f.clone());
    }
    // One that lands where another is kept takes its place. All moved first: in a swap, each
    // lands where the other no longer is.
    for f in &changed {
        forget_others_at(s, f);
    }
    for f in &changed {
        if let Err(e) = s.servers.store_of(f).save(f.clone(), None) {
            crate::fail(s, e);
        }
    }
    // Their connections and the panes in them take the new place.
    let mut bases: Vec<String> = changed.into_iter().map(|f| f.base_id).collect();
    bases.dedup();
    for id in bases {
        servers::rebase(s, &id);
    }
}

/// Server `old` now starts in another folder (`new`'s root): each encrypted folder kept on it
/// below that folder is found there again, saved so. One outside it, or that is that folder
/// itself, is left as it was, unless one found again lands where it's kept: forgotten then, as
/// in [`moved`].
pub fn rerooted(s: &mut State, old: &Server, new: &Server) {
    let mut changed: Vec<Server> = Vec::new();
    for f in s.servers.list.iter_mut().filter(|f| f.protocol == Protocol::Crypt && f.base_id == old.id) {
        if let Some(segs) = segs_in(new, &old.path(&f.base_path)).filter(|segs| !segs.is_empty()) {
            f.base_path = segs;
            changed.push(f.clone());
        }
    }
    for f in &changed {
        forget_others_at(s, f);
    }
    for f in changed {
        if let Err(e) = s.servers.store_of(&f).save(f, None) {
            crate::fail(s, e);
        }
    }
}

// ---------------------------------------------------------------------------------------------
// Answers

pub fn arrived(s: &mut State, answer: Answer) {
    match answer {
        Answer::Made { mut folder, secret, remember, reload, said } => {
            // Kept on its account as it is now; with the account removed meanwhile, not kept.
            let Some(base) = s.servers.list.iter().find(|sv| sv.id == folder.base_id) else {
                let _ = s.outbox.send(Msg::Done { reload, result: Err(t!("remote.crypt_base_missing").into()) });
                return;
            };
            folder.base = Some(Box::new(base.clone()));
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
            match result {
                Err(e) => {
                    let e = if e == t!("remote.crypt_wrong_password") { t!("encrypted.wrong_password_try_again").into() } else { e };
                    u.error = Some((Field::Password, e));
                    // Selected, so typing again replaces it.
                    let n = u.password.text.len();
                    u.password.set_selection(0, n);
                }
                // Nothing to check it against: asked again, for a typo not to lock the files
                // away.
                Ok(true) => {
                    u.repeat = Some(TextEdit::new("").secure());
                    u.error = None;
                }
                Ok(false) => {
                    let secret = std::mem::take(&mut u.checked);
                    unlocked(s, secret);
                }
            }
        }
        Answer::Deleted(ids) => {
            // One forgotten meanwhile (with its account, say) is left alone.
            for id in ids {
                if s.servers.list.iter().any(|f| f.id == id) {
                    servers::remove(s, &id);
                }
            }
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

fn repeat_part(s: &mut State) -> &mut TextEdit {
    match &mut s.dialog {
        Some(Dialog::Unlock(u)) => match &mut u.repeat {
            Some(repeat) => repeat,
            None => &mut u.password,
        },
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

/// Open "name": its password (twice, in a folder found empty), Remember, Cancel and Open.
pub fn unlock_dialog(k: &Kit, u: &Unlock, layer: &mut Vec<El>) {
    let ring = |field: Field| u.error.as_ref().is_some_and(|(f, _)| *f == field);
    let eye = eye_toggle(k, "pass-eye", u.reveal, |s| {
        if let Some(Dialog::Unlock(u)) = &mut s.dialog {
            u.reveal = !u.reveal;
        }
    });
    let field = TextInput::new(&u.password)
        .width(None)
        .label(t!("common.password"))
        .invalid(ring(Field::Password))
        .revealed(u.reveal)
        .trailing(eye)
        .on_edit(unlock_part)
        .on_submit(|s: &mut State, _: &mut Tx| submit_unlock(s))
        .build(k);
    let mut fields = opt_card(k, "fields").child(acct_line(k, "password", t!("common.password"), field));
    if let Some(repeat) = &u.repeat {
        let input = TextInput::new(repeat)
            .width(None)
            .label(t!("encrypted.repeat_password"))
            .invalid(ring(Field::Repeat))
            .revealed(u.reveal)
            .on_edit(repeat_part)
            .on_submit(|s: &mut State, _: &mut Tx| submit_unlock(s))
            .build(k);
        fields = fields.child(opt_divider(k)).child(acct_line(k, "repeat", t!("encrypted.repeat_password"), input));
    }
    let mut extra = vec![fields];
    if u.repeat.is_some() {
        extra.push(text(t!("encrypted.this_folder_is_empty_so")).key("empty-note").font(k.ty.text_xsmall).color(k.c.text_muted).wrap().w_full().min_w(0.0));
    }
    if let Some((_, e)) = &u.error {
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

    /// A place for `crypt.json` and `servers.json` of its own, and server `nas` (kept on a port
    /// nothing answers, so a job on it fails at once) holding encrypted folder `Docs/Cofre`, its
    /// password held for this run.
    fn kept_scene(tag: &str) -> (State, std::path::PathBuf, Server, Server) {
        let dir_path = std::env::temp_dir().join(format!("oe-encrypted-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir_path);
        let mut s = crate::init();
        s.cache = crate::cache::Cache::memory_only();
        s.servers.store = Store::at(dir_path.join("servers.json"));
        let nas = Server { host: "127.0.0.1".into(), port: 1, root: "/srv".into(), ..account(&format!("teste-nas-{tag}-{}", std::process::id()), Protocol::Sftp) };
        s.servers.store.save(nas.clone(), None).unwrap();
        s.servers.list = vec![nas.clone()];
        let made = folder_on(&nas, segs(&["Docs", "Cofre"]), "Cofre".into());
        arrived(&mut s, Answer::Made { folder: Box::new(made.clone()), secret: "s3nha".into(), remember: false, reload: Vec::new(), said: String::new() });
        // Its Done, answered at once, is no job's.
        while s.inbox.try_recv().is_ok() {}
        (s, dir_path, nas, made)
    }

    fn kept(dir_path: &std::path::Path) -> Vec<Server> {
        Store::at(dir_path.join(openexplorer_remote::store::CRYPT_FILE)).servers()
    }

    /// The answers of background work, taken in, up to the job's own end.
    fn settle(s: &mut State) -> Result<String, String> {
        loop {
            match s.inbox.recv_timeout(std::time::Duration::from_secs(30)).expect("the job answers") {
                Msg::Encrypted(answer) => arrived(s, answer),
                Msg::Undo(answer) => crate::undo::arrived(s, answer),
                Msg::Done { result, .. } => return result,
                _ => {}
            }
        }
    }

    /// Made, an encrypted folder is kept in `crypt.json` and never in `servers.json`, its
    /// password held when not remembered.
    #[test]
    fn made_kept_apart() {
        let (s, dir_path, nas, made) = kept_scene("made");
        let servers_json = Store::at(dir_path.join("servers.json")).servers();
        assert_eq!(servers_json, [nas]);
        assert_eq!(openexplorer_remote::store::secret(&made.id).as_deref(), Some("s3nha"));
        assert_eq!(kept(&dir_path).iter().map(|f| (f.id.clone(), f.base_path.clone())).collect::<Vec<_>>(), [(made.id.clone(), segs(&["Docs", "Cofre"]))]);
        assert!(s.servers.list.iter().any(|f| f.id == made.id));
        let _ = std::fs::remove_dir_all(dir_path);
    }

    /// The folder holding one deleted (Excluir or Excluir permanentemente): asked, it's still
    /// kept while the delete runs, and a delete that fails keeps it. Once the job says its
    /// folder is gone, it's forgotten, password and all; `servers.json` stays.
    #[test]
    fn deleted_with_its_folder_only_once_gone() {
        let (mut s, dir_path, nas, made) = kept_scene("deleted");
        let servers_json = std::fs::read(dir_path.join("servers.json")).unwrap();
        let top = folder(&nas, Vec::new());
        let still_kept = |s: &State| {
            assert_eq!(kept(&dir_path).len(), 1);
            assert!(s.servers.list.iter().any(|f| f.id == made.id));
            assert_eq!(openexplorer_remote::store::secret(&made.id).as_deref(), Some("s3nha"));
        };
        s.dialog = Some(Dialog::Purge { loc: top.clone(), items: vec![dir("Docs")] });
        actions::purge(&mut s);
        still_kept(&s);
        assert!(settle(&mut s).is_err(), "nothing answers on the server's port");
        still_kept(&s);
        s.dialog = Some(Dialog::Delete { pane: 0, loc: top.clone(), items: vec![dir("Docs")] });
        actions::delete(&mut s);
        still_kept(&s);
        assert!(settle(&mut s).is_err());
        still_kept(&s);

        // The job tells each folder it deleted: another folder forgets nothing, this one it.
        let gone = deleting(&s, &top, &[dir("Docs"), dir("Photos"), Entry { is_dir: false, ..dir("Cofre") }]);
        gone.done("/srv/Photos");
        let _ = s.outbox.send(Msg::Done { reload: Vec::new(), result: Ok(String::new()) });
        assert!(settle(&mut s).is_ok());
        still_kept(&s);
        gone.done("/srv/Docs");
        let _ = s.outbox.send(Msg::Done { reload: Vec::new(), result: Ok(String::new()) });
        assert!(settle(&mut s).is_ok());
        assert!(kept(&dir_path).is_empty());
        assert!(!s.servers.list.iter().any(|f| f.id == made.id));
        assert_eq!(openexplorer_remote::store::secret(&made.id), None);
        assert_eq!(std::fs::read(dir_path.join("servers.json")).unwrap(), servers_json);
        let _ = std::fs::remove_dir_all(dir_path);
    }

    /// Told its folder is gone, the window wakes to forget it, as for any background answer:
    /// asleep, it would only once something else woke it.
    #[test]
    fn a_folder_gone_wakes_the_window() {
        let (mut s, dir_path, nas, _) = kept_scene("gone-wakes");
        let woken = std::sync::Arc::new(AtomicU64::new(0));
        let count = woken.clone();
        s.waker = Some(std::sync::Arc::new(move || {
            count.fetch_add(1, Ordering::Relaxed);
        }));
        let gone = deleting(&s, &folder(&nas, Vec::new()), &[dir("Docs")]);
        gone.done("/srv/Photos");
        assert_eq!(woken.load(Ordering::Relaxed), 0);
        gone.done("/srv/Docs");
        assert_eq!(woken.load(Ordering::Relaxed), 1);
        assert!(matches!(s.inbox.try_recv(), Ok(Msg::Encrypted(Answer::Deleted(_)))));
        let _ = std::fs::remove_dir_all(dir_path);
    }

    /// Told gone of an encrypted folder forgotten already (with its account, say), nothing more
    /// is done: no word of a server removed.
    #[test]
    fn told_gone_of_one_forgotten_already_does_nothing() {
        let (mut s, dir_path, _, made) = kept_scene("deleted-twice");
        s.status = "before".into();
        arrived(&mut s, Answer::Deleted(vec![format!("teste-forgotten-{}", std::process::id())]));
        assert_eq!(s.status, "before");
        assert!(s.servers.list.iter().any(|f| f.id == made.id));
        let _ = std::fs::remove_dir_all(dir_path);
    }

    /// A new encrypted folder kept where an older entry still points (its folder deleted to a
    /// bin, say, or outside the app) takes its place, made here or opened as one: the old entry
    /// and its password are forgotten. One moved onto another's place does the same.
    #[test]
    fn a_new_folder_at_an_old_ones_place_replaces_it() {
        let (mut s, dir_path, nas, made) = kept_scene("replaced");
        let pid = std::process::id();
        let new_at = |tag: &str, path: &[&str]| Server { id: format!("teste-{tag}-{pid}"), ..folder_on(&nas, segs(path), path.last().unwrap().to_string()) };
        let at_path = |s: &State, path: &[&str]| s.servers.list.iter().filter(|f| f.protocol == Protocol::Crypt && f.base_path == segs(path)).map(|f| f.id.clone()).collect::<Vec<_>>();
        let ids = |dir_path: &std::path::Path| kept(dir_path).into_iter().map(|f| f.id).collect::<Vec<_>>();
        let make = |s: &mut State, f: &Server| {
            arrived(s, Answer::Made { folder: Box::new(f.clone()), secret: "outra".into(), remember: false, reload: Vec::new(), said: String::new() });
            assert!(settle(s).is_ok());
        };
        // Made again at the same place.
        let again = new_at("again", &["Docs", "Cofre"]);
        make(&mut s, &again);
        assert_eq!(at_path(&s, &["Docs", "Cofre"]), [again.id.as_str()]);
        assert_eq!(ids(&dir_path), [again.id.as_str()]);
        assert_eq!(openexplorer_remote::store::secret(&made.id), None);
        // Another one beside it, in Archive.
        let other = new_at("other", &["Archive", "Cofre"]);
        make(&mut s, &other);
        // Opened as an encrypted folder at the same place.
        let found = new_at("found", &["Docs", "Cofre"]);
        ask(&mut s, 0, found.clone(), folder_of(&found), true);
        if let Some(Dialog::Unlock(u)) = &mut s.dialog {
            u.remember = false;
            u.checking = Some(7);
            u.checked = "s3nha".into();
        }
        arrived(&mut s, Answer::Checked { attempt: 7, result: Ok(false) });
        assert_eq!(at_path(&s, &["Docs", "Cofre"]), [found.id.as_str()]);
        assert_eq!(openexplorer_remote::store::secret(&again.id), None);
        assert_ne!(s.status, tr!("servers.server_removed_name", name = "Cofre"));
        // Moved onto the place of the one in Archive: the one moved stays.
        crate::undo::arrived(&mut s, did(&nas, &[("/srv/Docs/Cofre", "/srv/Archive/Cofre")]));
        assert_eq!(at_path(&s, &["Archive", "Cofre"]), [found.id.as_str()]);
        assert_eq!(ids(&dir_path), [found.id.as_str()]);
        assert_eq!(openexplorer_remote::store::secret(&other.id), None);
        let _ = std::fs::remove_dir_all(dir_path);
    }

    /// The record of `moves` (from, to) done on `server`: each step takes one back.
    fn record(server: &Server, moves: &[(&str, &str)]) -> crate::undo::Record {
        let steps = moves.iter().map(|(from, to)| crate::undo::Step::ServerMove { server: server.clone(), from: to.to_string(), to: from.to_string() }).collect();
        crate::undo::Record { what: String::new(), steps, reload: Vec::new() }
    }

    fn did(server: &Server, moves: &[(&str, &str)]) -> crate::undo::Answer {
        crate::undo::Answer::Did { record: Some(record(server, moves)), reload: Vec::new(), result: Ok(String::new()) }
    }

    /// The folder holding one, or a folder above it, renamed or moved (one at a time or in a
    /// batch, its swaps included), and that undone or redone: the entry follows, saved, its
    /// name with it when the folder itself is renamed, and so does a pane inside.
    #[test]
    fn moved_renamed_and_undone_with_its_folder() {
        let (mut s, dir_path, nas, made) = kept_scene("moved");
        let path = |s: &State| (kept(&dir_path)[0].base_path.clone(), s.servers.list.iter().find(|f| f.id == made.id).unwrap().base_path.clone());
        s.panes[0].go(folder(&made, segs(&["Sub"])));
        // Moved into Archive (Recortar and Colar), as `move_within` records it.
        crate::undo::arrived(&mut s, did(&nas, &[("/srv/Docs", "/srv/Archive/Docs")]));
        assert_eq!(path(&s), (segs(&["Archive", "Docs", "Cofre"]), segs(&["Archive", "Docs", "Cofre"])));
        let Location::Server { server, .. } = &s.panes[0].loc else { panic!() };
        assert_eq!(server.base_path, segs(&["Archive", "Docs", "Cofre"]));
        // Undone: the undo's record of what it did takes it back.
        let back = record(&nas, &[("/srv/Archive/Docs", "/srv/Docs")]);
        crate::undo::arrived(&mut s, crate::undo::Answer::Undid { redo: false, back: Some(back), left: None, reload: Vec::new(), result: Ok(String::new()) });
        assert_eq!(path(&s).0, segs(&["Docs", "Cofre"]));
        // A batch rename swapping Docs and Other: it moves once.
        crate::undo::arrived(&mut s, did(&nas, &[("/srv/Docs", "/srv/Other"), ("/srv/Other", "/srv/Docs")]));
        assert_eq!(path(&s).0, segs(&["Other", "Cofre"]));
        // The folder itself renamed: its name too.
        crate::undo::arrived(&mut s, did(&nas, &[("/srv/Other/Cofre", "/srv/Other/Vault")]));
        assert_eq!((kept(&dir_path)[0].name.clone(), path(&s).0), ("Vault".to_string(), segs(&["Other", "Vault"])));
        // The same paths moved on another server, or a folder beside it: nothing follows.
        let other = account("other", Protocol::Sftp);
        crate::undo::arrived(&mut s, did(&Server { root: "/srv".into(), ..other }, &[("/srv/Other", "/srv/Else")]));
        crate::undo::arrived(&mut s, did(&nas, &[("/srv/Oth", "/srv/Else")]));
        assert_eq!(path(&s).0, segs(&["Other", "Vault"]));
        let _ = std::fs::remove_dir_all(dir_path);
    }

    /// Server `nas` holding encrypted folder `Docs/Cofre`, not kept anywhere, its password not
    /// known: what the guard against plain files among encrypted ones is tried on.
    fn guarded() -> (State, Server, Server) {
        let mut s = crate::init();
        let nas = Server { host: "127.0.0.1".into(), port: 1, ..account(&format!("teste-guard-{}", std::process::id()), Protocol::Sftp) };
        let cofre = folder_on(&nas, segs(&["Docs", "Cofre"]), "Cofre".into());
        s.servers.list = vec![nas.clone(), cofre.clone()];
        s.panes[0] = crate::model::Pane::new(Location::Local(std::env::temp_dir()));
        (s, nas, cofre)
    }

    /// Going to the folder that holds one, or a folder in it (opening it, its address typed, its
    /// tree row: all go through `navigate`), goes into the encrypted folder, asking its password.
    #[test]
    fn going_to_its_folder_goes_into_it() {
        let (mut s, nas, cofre) = guarded();
        crate::navigate(&mut s, 0, folder(&nas, segs(&["Docs", "Cofre", "Sub"])));
        let Some(Dialog::Unlock(u)) = &s.dialog else { panic!("no password asked") };
        assert_eq!((u.folder.id.as_str(), &u.to), (cofre.id.as_str(), &folder(&cofre, segs(&["Sub"]))));
        assert_ne!(s.panes[0].loc, folder(&nas, segs(&["Docs", "Cofre", "Sub"])));
    }

    /// A pane showing the folder that holds one, the other pane's items dragged onto its row:
    /// they'd land in the encrypted folder.
    #[test]
    fn a_drag_onto_its_row_lands_in_it() {
        let (mut s, nas, cofre) = guarded();
        s.settings.pane_layout = crate::settings::PaneLayout::Two;
        s.panes[1] = crate::model::Pane::new(folder(&nas, segs(&["Docs"])));
        s.panes[1].set_entries(Ok(vec![dir("Cofre"), dir("Fotos")]));
        let map = crate::drop_map(&s, 0, &["nota.txt".into()]);
        let spots = &map.panes.iter().find(|spots| spots.p == 1).expect("the right pane").list.3;
        let into = |spot: &Option<crate::Spot>| match spot {
            Some(crate::Spot::Into { to, .. }) => Some(to.clone()),
            _ => None,
        };
        assert_eq!(into(&spots[0]), Some(folder(&cofre, Vec::new())));
        assert_eq!(into(&spots[1]), Some(folder(&nas, segs(&["Docs", "Fotos"]))));
    }

    /// Files from another app let go on its row in the list go up into the encrypted folder.
    #[test]
    fn files_dropped_on_its_row_go_into_it() {
        let (mut s, nas, cofre) = guarded();
        let file = std::env::temp_dir().join(format!("oe-encrypted-drop-{}.txt", std::process::id()));
        std::fs::write(&file, "oi").unwrap();
        s.settings.pane_layout = crate::settings::PaneLayout::Two;
        s.panes[1] = crate::model::Pane::new(folder(&nas, segs(&["Docs"])));
        s.panes[1].set_entries(Ok(vec![dir("Cofre")]));
        let mut rt = rune::Runtime::new(s, crate::ui::view, (1600.0, 1000.0), rune::Env::new(false, 1.0));
        for _ in 0..3 {
            rt.frame(1.0 / 60.0);
        }
        let at = rt.find(&crate::row_key("Cofre")).expect("its row is drawn");
        rt.drop_files_with(vec![file.clone()], Some(at), rune::Mods::default(), rune::DragOperations::COPY, Some(rune::DragOperation::Copy));
        rt.frame(1.0 / 60.0);
        rt.frame(1.0 / 60.0);
        let mut to = None;
        rt.update(|s, _| to = s.transfers.last().map(|t| t.to.text.clone()));
        assert_eq!(to, Some(servers::end(&folder(&cofre, Vec::new()), None).text));
        let _ = std::fs::remove_file(file);
    }

    /// Sync's Procurar pasta with its folder selected chooses the encrypted folder, which isn't
    /// among the places its menu starts from.
    #[test]
    fn picked_for_sync_it_is_the_encrypted_folder() {
        let (mut s, nas, cofre) = guarded();
        let starts = crate::sync::browse_starts(&s);
        assert!(starts.iter().any(|(.., l)| matches!(l, Location::Server { server, .. } if server.id == nas.id)));
        assert!(!starts.iter().any(|(.., l)| matches!(l, Location::Server { server, .. } if server.id == cofre.id)));
        let picker = crate::layout::PICKER_PANE;
        s.panes[picker] = crate::model::Pane::new(folder(&nas, segs(&["Docs"])));
        s.panes[picker].set_entries(Ok(vec![dir("Cofre")]));
        s.panes[picker].selected = ["Cofre".to_string()].into();
        assert_eq!(crate::sync::browse_chosen(&s), folder(&cofre, Vec::new()));
    }

    /// Open on an empty encrypted folder: nothing to check the password against, so it's asked
    /// again and taken only when both match.
    #[test]
    fn an_empty_folder_asks_its_password_twice() {
        let (mut s, dir_path, nas, _) = kept_scene("empty");
        let found = folder_on(&nas, segs(&["Rclone"]), "Rclone".into());
        ask(&mut s, 0, found.clone(), folder_of(&found), true);
        let type_in = |s: &mut State, password: &str, repeat: Option<&str>| {
            let Some(Dialog::Unlock(u)) = &mut s.dialog else { panic!("the dialog closed") };
            u.password = TextEdit::new(password).secure();
            u.remember = false;
            if let Some(repeat) = repeat {
                u.repeat = Some(TextEdit::new(repeat).secure());
            }
        };
        let not_kept = |s: &State| !s.servers.list.iter().any(|f| f.id == found.id) && openexplorer_remote::store::secret(&found.id).is_none();
        type_in(&mut s, "s3nha", None);
        if let Some(Dialog::Unlock(u)) = &mut s.dialog {
            u.checking = Some(7);
        }
        arrived(&mut s, Answer::Checked { attempt: 7, result: Ok(true) });
        let Some(Dialog::Unlock(u)) = &s.dialog else { panic!("taken unchecked") };
        assert!(u.repeat.is_some() && u.error.is_none());
        assert!(not_kept(&s));
        type_in(&mut s, "s3nha", Some("s3nhA"));
        submit_unlock(&mut s);
        let Some(Dialog::Unlock(u)) = &s.dialog else { panic!("taken unmatched") };
        assert_eq!(u.error, Some((Field::Repeat, t!("encrypted.the_passwords_dont_match").to_string())));
        assert!(not_kept(&s));
        type_in(&mut s, "s3nha", Some("s3nha"));
        submit_unlock(&mut s);
        assert!(s.dialog.is_none());
        assert_eq!(openexplorer_remote::store::secret(&found.id).as_deref(), Some("s3nha"));
        assert_eq!(kept(&dir_path).len(), 2);
        assert_eq!(s.panes[0].loc, folder_of(&found));
        let _ = std::fs::remove_dir_all(dir_path);
    }

    /// Opened as an encrypted folder, the folder shows opened in the other panes and tabs that
    /// show it (or a folder in it) as stored, and in their Back.
    #[test]
    fn opened_as_encrypted_the_other_panes_go_in() {
        let (mut s, dir_path, nas, _) = kept_scene("open-as");
        let raw = |path: &[&str]| folder(&nas, segs(path));
        s.panes[1] = crate::model::Pane::new(raw(&["Rclone", "Sub"]));
        s.panes[1].back.push(raw(&["Rclone"]));
        s.panes[2] = crate::model::Pane::new(raw(&["Rclone"]));
        crate::tabs::open_new_tab(&mut s, 2, Location::Local(std::env::temp_dir()));
        let found = folder_on(&nas, segs(&["Rclone"]), "Rclone".into());
        ask(&mut s, 0, found.clone(), folder_of(&found), true);
        if let Some(Dialog::Unlock(u)) = &mut s.dialog {
            u.password = TextEdit::new("s3nha").secure();
            u.remember = false;
            u.checking = Some(7);
            u.checked = "s3nha".into();
        }
        arrived(&mut s, Answer::Checked { attempt: 7, result: Ok(false) });
        assert!(s.dialog.is_none());
        assert_eq!(s.panes[0].loc, folder_of(&found));
        assert_eq!(s.panes[1].loc, folder(&found, segs(&["Sub"])));
        assert_eq!(s.panes[1].back.last(), Some(&folder_of(&found)));
        let tab = s.tabs[2].items.iter().find_map(|slot| slot.pane.as_ref()).expect("the tab left");
        assert_eq!(tab.loc, folder_of(&found));
        let _ = std::fs::remove_dir_all(dir_path);
    }

    /// The Open dialog of kept folder `made`, for pane 0, its password checked as `checked`
    /// and found to open it.
    fn opens_with(s: &mut State, made: &Server, checked: &str) {
        ask(s, 0, made.clone(), folder_of(made), false);
        if let Some(Dialog::Unlock(u)) = &mut s.dialog {
            u.remember = false;
            u.checking = Some(7);
            u.checked = checked.into();
            // Typed over while the check ran.
            u.password = TextEdit::new("typed later").secure();
        }
        arrived(s, Answer::Checked { attempt: 7, result: Ok(false) });
        assert!(s.dialog.is_none());
    }

    /// The password kept is the one checked, not what the field holds when the answer comes;
    /// every pane in the folder reads it again, not only the one that asked.
    #[test]
    fn the_password_checked_is_kept_and_its_panes_read_again() {
        let (mut s, dir_path, nas, made) = kept_scene("checked");
        s.panes[1] = crate::model::Pane::new(folder(&made, segs(&["Sub"])));
        s.panes[2] = crate::model::Pane::new(folder(&nas, segs(&["Docs"])));
        s.panes[3] = crate::model::Pane::new(folder(&made, Vec::new()));
        crate::tabs::open_new_tab(&mut s, 3, Location::Local(std::env::temp_dir()));
        let tab = |s: &State| s.tabs[3].items.iter().find_map(|slot| slot.pane.as_ref()).expect("the tab left").loading;
        assert!(!tab(&s));
        let read = |s: &State, p: usize| s.live[p].load(Ordering::Relaxed);
        let before = (read(&s, 1), read(&s, 2));
        opens_with(&mut s, &made, "n0va");
        assert_eq!(openexplorer_remote::store::secret(&made.id).as_deref(), Some("n0va"));
        assert_eq!(s.panes[0].loc, folder_of(&made));
        assert!(read(&s, 1) > before.0, "the other pane in it wasn't read again");
        assert!(tab(&s), "its tab won't read it again");
        assert_eq!(read(&s, 2), before.1);
        let _ = std::fs::remove_dir_all(dir_path);
    }

    /// A kept folder moved while its Open dialog was open opens where it is now; one forgotten
    /// meanwhile closes the dialog, its password not kept.
    #[test]
    fn an_open_dialog_follows_its_folder_moved_or_gone() {
        let (mut s, dir_path, _, made) = kept_scene("open-moved");
        let moved = Server { base_path: segs(&["Archive", "Cofre"]), ..made.clone() };
        *s.servers.list.iter_mut().find(|f| f.id == made.id).unwrap() = moved.clone();
        opens_with(&mut s, &made, "s3nha");
        assert_eq!(s.panes[0].loc, folder_of(&moved));
        s.servers.list.retain(|f| f.id != made.id);
        s.panes[0] = crate::model::Pane::new(Location::Local(std::env::temp_dir()));
        opens_with(&mut s, &made, "n0va");
        assert_eq!(openexplorer_remote::store::secret(&made.id).as_deref(), Some("s3nha"));
        assert_eq!(s.panes[0].loc, Location::Local(std::env::temp_dir()));
        let _ = std::fs::remove_dir_all(dir_path);
    }

    /// Made while its account changed, it's kept on the account as it is now; made while the
    /// account was removed, it isn't kept, and the status line says why.
    #[test]
    fn made_on_an_account_gone_meanwhile_isnt_kept() {
        let (mut s, dir_path, nas, _) = kept_scene("made-gone");
        let changed = Server { host: "127.0.0.2".into(), ..nas.clone() };
        s.servers.list[0] = changed.clone();
        let made = folder_on(&nas, segs(&["Outro"]), "Outro".into());
        arrived(&mut s, Answer::Made { folder: Box::new(made.clone()), secret: "s3nha".into(), remember: false, reload: Vec::new(), said: String::new() });
        assert!(settle(&mut s).is_ok());
        let kept_now = s.servers.list.iter().find(|f| f.id == made.id).expect("kept");
        assert_eq!(kept_now.base.as_deref(), Some(&changed));
        s.servers.list.retain(|sv| sv.id != nas.id);
        let orphan = folder_on(&nas, segs(&["Mais"]), "Mais".into());
        arrived(&mut s, Answer::Made { folder: Box::new(orphan.clone()), secret: "s3nha".into(), remember: false, reload: Vec::new(), said: String::new() });
        assert_eq!(settle(&mut s), Err(t!("remote.crypt_base_missing").to_string()));
        assert!(!s.servers.list.iter().any(|f| f.id == orphan.id));
        assert!(!kept(&dir_path).iter().any(|f| f.id == orphan.id));
        assert_eq!(openexplorer_remote::store::secret(&orphan.id), None);
        let _ = std::fs::remove_dir_all(dir_path);
    }

    /// Recortar of a folder that is, or holds, an encrypted folder, pasted on another server:
    /// copied, the original left, and the status line says why. A folder holding none moves.
    #[test]
    fn a_cut_holding_one_is_copied_to_another_place() {
        let (mut s, nas, _) = guarded();
        let other = Server { id: format!("teste-other-{}", std::process::id()), ..nas.clone() };
        s.servers.list.push(other.clone());
        let to = folder(&other, segs(&["Destino"]));
        let cut = |s: &mut State, items: Vec<Entry>| {
            s.clip = Some(crate::actions::Clip { mode: crate::actions::ClipMode::Cut, from: folder(&nas, Vec::new()), items, picked_at: 0.0 });
            s.status.clear();
            actions::paste_into(s, to.clone());
            s.transfers.last().map(|t| t.op)
        };
        assert_eq!(cut(&mut s, vec![dir("Docs")]), Some(crate::transfers::Op::Copy));
        assert_eq!(s.status, t!("encrypted.copying_not_moving_it_holds"));
        s.clip = Some(crate::actions::Clip { mode: crate::actions::ClipMode::Cut, from: folder(&nas, segs(&["Docs"])), items: vec![dir("Cofre")], picked_at: 0.0 });
        actions::paste_into(&mut s, to.clone());
        assert_eq!(s.transfers.last().map(|t| t.op), Some(crate::transfers::Op::Copy));
        assert_eq!(cut(&mut s, vec![dir("Fotos")]), Some(crate::transfers::Op::Move));
        assert_ne!(s.status, t!("encrypted.copying_not_moving_it_holds"));
    }

    /// The tree's node of an encrypted folder's top takes Recortar, Copiar, Excluir, Renomear
    /// and Propriedades as its row does in the folder that holds it.
    #[test]
    fn its_tree_node_acts_as_its_row() {
        let (_, nas, cofre) = guarded();
        let (parent, item) = actions::parent_and_entry(&folder(&cofre, Vec::new())).expect("its row");
        assert_eq!((parent, item.name.as_str(), item.is_dir), (folder(&nas, segs(&["Docs"])), "Cofre", true));
        assert_eq!(actions::parent_and_entry(&folder(&nas, Vec::new())), None);
    }

    /// The account remove question counts the encrypted folders it forgets; none, it says
    /// nothing of them.
    #[test]
    fn removing_its_account_says_it_goes_too() {
        let (mut s, nas, _) = guarded();
        s.servers.list.push(folder_on(&nas, segs(&["Fotos"]), "Fotos".into()));
        assert_eq!(forgotten_with(&s, &nas.id), Some(tn!("encrypted.its_encrypted_folders_will_be", 2usize)));
        assert!(forgotten_with(&s, &nas.id).unwrap().contains('2'));
        assert_eq!(forgotten_with(&s, "other"), None);
    }
}
