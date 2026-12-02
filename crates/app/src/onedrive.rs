//! OneDrive accounts (personal and work or school) in the panes. Each account shows in the tree
//! under Contas, beside the Google Drive and MEGA accounts and the servers, and opens like a
//! server (see `servers.rs`): its top holds Meus arquivos, and on a work or school account the
//! Lixeira. Listing, copying to and from anywhere, moving, renaming, new folders, searching and
//! dragging go through the servers' code, with the account as the connection
//! (`openexplorer_remote`'s `onedrive.rs`). What only OneDrive has lives here: signing in
//! through the browser, deleting to its recycle bin (undone by restoring), the Lixeira with
//! Restaurar, Excluir permanentemente and Esvaziar, sharing links, the storage in the status bar,
//! and folders that refresh when something changes elsewhere.
//!
//! Graph has no way to list a personal account's recycle bin, so it shows no Lixeira: deleted
//! items come back with Desfazer or from the website. A work or school account's comes through
//! SharePoint (see `openexplorer_onedrive::bin`), once its permission is granted: until then the
//! Lixeira says what to add to the app registration and offers to authorize it in the browser.

use std::collections::HashMap;

use openexplorer_i18n::{t, tr};
use openexplorer_onedrive::{self as od, Account, Changes, Kind, Quota, StoredAccount};
use openexplorer_remote::Server;
use rune::{El, TextEdit, Tx, col, icon, row, text};
use rune_kit::{Button, ButtonVariant, Kit};

use crate::actions::{Dialog, selected};
use crate::model::{Entry, Location};
use crate::servers::{Form, folder, path_of};
use crate::ui::{acct_connected, acct_group, acct_line, opt_card};
use crate::undo::{self, Step};
use crate::{Msg, State, background, catch_panic};

/// Where the app registration's portal is.
const PORTAL: &str = "https://entra.microsoft.com/#view/Microsoft_AAD_RegisteredApps/ApplicationsListBlade";

/// The OneDrive accounts' state beside the servers'.
pub struct Side {
    pub store: od::Store,
    /// The list as the store keeps it, read once: dialogs ask it every frame.
    pub accounts: Vec<StoredAccount>,
    /// Each account's storage, by server id: `None` while the answer is on its way.
    pub quotas: HashMap<String, Option<Quota>>,
    /// When each account a pane shows is next asked what changed.
    pub watch: HashMap<String, Watch>,
    /// The sign-in waiting for the browser, by number.
    pub login: Option<u64>,
}

impl Side {
    pub fn load() -> Side {
        let store = od::Store::at(openexplorer_gdrive::config_dir().join("onedrive-accounts.json"));
        Side { accounts: store.accounts(), store, quotas: HashMap::new(), watch: HashMap::new(), login: None }
    }

    /// The servers the connected accounts show as.
    pub fn servers(&self) -> Vec<Server> {
        self.accounts.iter().map(server_of).collect()
    }
}

pub fn server_of(a: &StoredAccount) -> Server {
    Server::onedrive(&a.id, &a.email)
}

/// The OneDrive account a location is in, and the path below its top.
pub fn at(loc: &Location) -> Option<(&Server, &[String])> {
    match loc {
        Location::Server { server, path, .. } if server.is_onedrive() => Some((server, path)),
        _ => None,
    }
}

/// Where a OneDrive location doesn't take new items: the account's top, and the Lixeira. `None`
/// where it does (or it isn't OneDrive).
pub fn why_not(loc: &Location) -> Option<String> {
    let (_, path) = at(loc)?;
    if path.is_empty() {
        return Some(t!("onedrive.the_onedrive_accounts_top_only").into());
    }
    in_bin(loc).then(|| od::bin::fixed().into())
}

fn is_bin(path: &[String]) -> bool {
    path.first().and_then(|p| od::Area::of(p)) == Some(od::Area::Bin)
}

/// Whether `loc` is in a OneDrive account's Lixeira.
pub fn in_bin(loc: &Location) -> bool {
    at(loc).is_some_and(|(_, path)| is_bin(path))
}

/// The Lixeira itself, where Restaurar, Excluir permanentemente and Esvaziar apply.
pub fn bin_top(loc: &Location) -> bool {
    matches!(loc, Location::Server { server, path, find: None } if server.is_onedrive() && path.len() == 1 && is_bin(path))
}

/// Whether the tree's node for `path` of `server` is a OneDrive Lixeira: its own icon, and no
/// arrow (folders in it don't open).
pub fn bin_node(server: &Server, path: &[String]) -> bool {
    server.is_onedrive() && path.len() == 1 && is_bin(path)
}

/// What the Excluir permanentemente question says in the Lixeira; `None` elsewhere (the
/// servers' words apply).
pub fn purge_note(loc: &Location) -> Option<&'static str> {
    in_bin(loc).then(|| t!("onedrive.the_items_will_be_deleted"))
}

/// Whether the items `loc` lists can be renamed, cut or deleted: not Meus arquivos itself.
pub fn items_fixed(loc: &Location) -> bool {
    at(loc).is_some_and(|(_, path)| path.is_empty())
}

/// Meus arquivos, where a new account opens.
pub fn files(server: &Server) -> Location {
    folder(server, vec![od::Area::Files.label().to_string()])
}

fn panes_on(s: &State, id: &str) -> Vec<Location> {
    s.panes.iter().map(|p| p.loc.clone()).filter(|l| matches!(l, Location::Server { server, .. } if server.id == id)).collect()
}

fn entry_of(i: od::Item) -> Entry {
    let modified = i.modified.filter(|t| *t > 0).map(|t| std::time::SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(t as u64));
    crate::servers::entry(openexplorer_remote::Item { name: i.name, is_dir: i.is_dir, size: i.size, modified, link: false })
}

/// Lists pane `p`'s folder in Meus arquivos on a thread: what the kept tree holds shows at once,
/// then the folder as the delta feed brings it (no request while the change watcher keeps the
/// tree current), and then the folders inside it are read ahead, so opening one is immediate.
/// `false` where the servers' listing does it (searches, the Lixeira, the account's top).
pub fn load(s: &mut State, p: usize, request: u64) -> bool {
    let Location::Server { server, path, find: None } = s.panes[p].loc.clone() else { return false };
    if path.first().and_then(|f| od::Area::of(f)) != Some(od::Area::Files) {
        return false;
    }
    let show_hidden = s.settings.show_hidden;
    let pane = &mut s.panes[p];
    pane.loading = true;
    pane.error = None;
    pane.free = None;
    background(s, move |emit| {
        let listed = |part, result| Msg::Listed { pane: p, request, part, result, at: None };
        let shown = |items: Vec<od::Item>| items.into_iter().filter(|i| show_hidden || !i.name.starts_with('.')).map(entry_of).collect::<Vec<_>>();
        let dir = server.path(&path);
        let account = match catch_panic(t!("onedrive.open_onedrive_task"), || od::reach(&server.user)) {
            Ok(a) => a,
            Err(e) => return emit(listed(crate::Part::WHOLE, Err(e))),
        };
        let kept = account.kept_list(&dir);
        if let Some(items) = &kept {
            emit(listed(crate::Part::Cached, Ok(shown(items.clone()))));
        }
        match catch_panic(t!("common.list"), || account.list(&dir)) {
            Ok(items) => emit(listed(crate::Part::WHOLE, Ok(shown(items)))),
            // The kept listing stays on screen; the error is said.
            Err(e) if kept.is_some() => emit(listed(crate::Part::Page { first: false, more: false }, Err(e))),
            Err(e) => return emit(listed(crate::Part::WHOLE, Err(e))),
        }
        let _ = catch_panic(t!("common.read_folders_ahead"), || {
            account.prefetch(&dir);
            Ok(())
        });
    });
    true
}

/// Atualizar: the folder pane `p` shows is read whole at its next opening, and the delta feed
/// asked, whatever the tree holds.
pub fn forget_shown(s: &State, p: usize) {
    if let Some((server, path)) = at(&s.panes[p].loc)
        && let Some(a) = od::cached(&server.user)
    {
        a.forget(&server.path(path));
    }
}

/// Runs `work` with the account on a thread, then `done` with the result.
fn task<T: Send + 'static>(s: &State, server: &Server, doing: &'static str, work: impl FnOnce(&Account) -> Result<T, String> + Send + 'static, done: impl FnOnce(Result<T, String>) -> Msg + Send + 'static) {
    let id = server.user.clone();
    background(s, move |emit| {
        let result = catch_panic(doing, || od::reach(&id).and_then(|a| work(&a)));
        emit(done(result));
    });
}

/// What background work on OneDrive brought back.
pub enum Answer {
    /// The sign-in `attempt` ended.
    Connected { attempt: u64, result: Result<StoredAccount, String> },
    Quota { id: String, result: Result<Quota, String> },
    /// What changed in account `id` since it was last asked.
    Changes { id: String, result: Result<Changes, String> },
    /// What Copiar link found: the item's link, or `None` when it has none yet.
    Link { server: Box<Server>, path: String, item: Entry, result: Result<Option<String>, String> },
    /// A link made (`Some`) or removed for the item named `name`.
    Linked { name: String, result: Result<Option<String>, String> },
    /// The sign-in that grants SharePoint for account `id` (its Lixeira) ended.
    BinGranted { id: String, result: Result<(), String> },
}

pub fn arrived(s: &mut State, a: Answer, tx: &mut Tx, now: f64) {
    match a {
        Answer::Connected { attempt, result } => connected(s, attempt, result),
        Answer::Quota { id, result } => match result {
            Ok(q) => {
                s.servers.onedrive.quotas.insert(id, Some(q));
            }
            Err(e) => openexplorer_gdrive::log(&format!("cota do OneDrive {id}: {e}")),
        },
        Answer::Changes { id, result } => changes_arrived(s, id, result, now),
        Answer::Link { server, path, item, result } => match result {
            Ok(Some(link)) => {
                crate::actions::copy_and_say(s, tx, link, tr!("onedrive.link_copied_whoever_has_the", name = item.name));
            }
            Ok(None) => s.dialog = Some(Dialog::OneDriveLink(Box::new(MakeLink { server: *server, path, item }))),
            Err(e) => crate::fail(s, e),
        },
        Answer::Linked { name, result } => match result {
            Ok(Some(link)) => {
                crate::actions::copy_and_say(s, tx, link, tr!("onedrive.link_made_and_copied_whoever", name));
            }
            Ok(None) => s.status = tr!("common.link_removed_name_no_longer", name),
            Err(e) => crate::fail(s, e),
        },
        Answer::BinGranted { id, result } => match result {
            Ok(()) => {
                s.status = t!("onedrive.recycle_bin_authorized").into();
                for p in 0..s.panes.len() {
                    if matches!(&s.panes[p].loc, Location::Server { server, .. } if server.id == id) {
                        crate::load(s, p);
                    }
                }
            }
            Err(e) => crate::fail(s, e),
        },
    }
}

// ---------------------------------------------------------------------------------------------
// Signing in and removing an account

/// Picking OneDrive in Adicionar conta: whether an app registration is set up was read once.
pub fn prepare(f: &mut Form) {
    f.custom_oauth = od::ClientConfig::load().is_err();
    f.client_id = TextEdit::new("");
    f.client_id.focused = f.custom_oauth;
}

fn client_field(s: &mut State) -> &mut TextEdit {
    match &mut s.account_form {
        Some(f) => &mut f.client_id,
        None => &mut s.name_edit,
    }
}

/// Conectar no navegador: the registration typed (kept for next time) or saved, then the
/// browser opens Microsoft's sign-in and a thread waits for it to come back.
pub fn submit(s: &mut State, tx: &mut Tx) {
    let Some(f) = &mut s.account_form else { return };
    f.error = None;
    let typed = f.client_id.text.trim().to_string();
    // Pessoal or For Business picks who signs in, also with a Client ID typed here; a
    // registration that names its own tenant keeps it.
    let tenant_override = f.onedrive_tenant;
    let mut cfg = if !typed.is_empty() {
        match od::ClientConfig::parse(&typed).and_then(|c| c.save().map(|_| c)) {
            Ok(c) => c,
            Err(e) => {
                f.error = Some(e);
                return;
            }
        }
    } else {
        match od::ClientConfig::load() {
            Ok(c) => c,
            Err(e) => {
                f.custom_oauth = true;
                f.client_id.focused = true;
                f.error = Some(e);
                return;
            }
        }
    };
    if let Some(tenant) = tenant_override
        && cfg.tenant == "common"
    {
        cfg.tenant = tenant.into();
    }
    let pending = match od::oauth::begin(&cfg, &od::graph::Endpoints::default()) {
        Ok(p) => p,
        Err(e) => {
            f.error = Some(e.text);
            return;
        }
    };
    if let Err(e) = tx.open_url(&pending.url) {
        f.error = Some(tr!("common.couldnt_open_the_browser_error", error = format!("{:?}", e)));
        return;
    }
    s.servers.attempts += 1;
    let attempt = s.servers.attempts;
    s.servers.onedrive.login = Some(attempt);
    s.close_account_form();
    s.status = t!("onedrive.sign_in_in_the_browser").into();
    s.notify_main();
    background(s, move |emit| {
        let result = catch_panic(t!("onedrive.connect_to_onedrive"), || {
            let a = od::connect(&pending)?;
            Ok(StoredAccount { id: a.meta.id.clone(), email: a.meta.email.clone(), name: a.meta.name.clone(), business: a.meta.kind == Kind::Business })
        });
        emit(Msg::OneDrive(Answer::Connected { attempt, result }));
    });
}

fn connected(s: &mut State, attempt: u64, result: Result<StoredAccount, String>) {
    if s.servers.onedrive.login == Some(attempt) {
        s.servers.onedrive.login = None;
        s.notify_account();
    }
    let account = match result {
        Ok(a) => a,
        Err(e) => {
            openexplorer_gdrive::log(&format!("falha ao conectar OneDrive: {e}"));
            return crate::fail(s, e);
        }
    };
    if let Err(e) = s.servers.onedrive.store.add(account.clone()) {
        od::disconnect(&account.id);
        return crate::fail(s, e);
    }
    s.servers.onedrive.accounts = s.servers.onedrive.store.accounts();
    openexplorer_gdrive::log(&format!("conta OneDrive conectada: {} ({})", account.email, if account.business { "corporativa" } else { "pessoal" }));
    let server = server_of(&account);
    match s.servers.list.iter_mut().find(|sv| sv.id == server.id) {
        Some(sv) => *sv = server.clone(),
        None => s.servers.list.push(server.clone()),
    }
    s.servers.pool.forget(&server.id);
    s.servers.onedrive.quotas.remove(&server.id);
    s.tree.server_changed(&server.id);
    s.tree.server_opened(&server.id);
    s.status = tr!("onedrive.onedrive_account_connected_email", email = account.email);
    let p = s.active;
    crate::navigate(s, p, files(&server));
}

/// Remover conta: its tokens leave the credential store and its kept tree goes. Whether the
/// account left the list.
pub fn remove(s: &mut State, server: &Server) -> bool {
    if let Err(e) = s.servers.onedrive.store.remove(&server.user) {
        crate::fail(s, e);
        return false;
    }
    od::disconnect(&server.user);
    s.servers.onedrive.accounts.retain(|a| a.id != server.user);
    s.servers.onedrive.quotas.remove(&server.id);
    s.servers.onedrive.watch.remove(&server.id);
    true
}

/// The OneDrive step of Registrar conta: what's needed, then the browser.
/// What connecting a OneDrive account does, for the account kind chosen, behind the (i) of its
/// banner.
pub fn intro(f: &Form) -> &'static str {
    match f.onedrive_tenant {
        Some("consumers") => t!("onedrive.when_you_continue_the_browser"),
        Some("organizations") => t!("onedrive.when_you_continue_the_browser_opens_microsofts"),
        _ => t!("onedrive.when_you_continue_the_browser_opens_microsofts_page_so_you"),
    }
}

pub fn configure(s: &State, k: &Kit, f: &Form, banner: El, close: fn(&mut State, &mut Tx), layer: &mut Vec<El>) -> (El, El) {
    let mut inner = col().key("onedrive-content").w_full().gap(16.0).child(banner);
    let connected: Vec<&str> = s.servers.onedrive.accounts.iter().map(|a| a.email.as_str()).collect();
    if !connected.is_empty() {
        inner = inner.child(acct_connected(k, "connected-onedrive", &connected));
    }
    if f.custom_oauth {
        let input = rune_kit::TextInput::new(&f.client_id)
            .width(None)
            .label(t!("onedrive.application_client_id"))
            .placeholder("00000000-0000-0000-0000-000000000000")
            .on_edit(client_field)
            .on_submit(|s: &mut State, tx: &mut Tx| submit(s, tx));
        let how = crate::tips::Body::new(t!("onedrive.register_the_app"))
            .wide()
            .step(t!("onedrive.in_the_microsoft_entra_portal_open"))
            .step(t!("onedrive.account_types_accounts_in_any_organizational"))
            .step(t!("onedrive.add_the_platform_mobile_and_desktop"))
            .codes(["http://localhost"])
            .step(t!("onedrive.turn_on_allow_public_client_flows"))
            .step(t!("onedrive.add_these_microsoft_graph_delegated_permissions"))
            .codes(["Files.ReadWrite.All", "offline_access", "User.Read"])
            .step(t!("onedrive.for_work_or_school_accounts_recycle"))
            .codes(["AllSites.Write"])
            .step(t!("onedrive.copy_the_application_client_id_here"))
            .link(t!("onedrive.open_the_entra_portal"), PORTAL);
        let tip = crate::tips::tip(k, f.tip.as_ref(), crate::ui::account_tip, "od-app", how, layer);
        let card = opt_card(k, "onedrive-client").child(acct_line(k, "od-client-id", t!("onedrive.application_id"), input.build(k)));
        inner = inner.child(acct_group(k, t!("onedrive.app_registration"), Some(tip), card));
    }
    if let Some(e) = &f.error {
        inner = inner.child(text(e.clone()).key("error").font(k.ty.text_small).color(k.c.danger.fg).wrap().w_full().min_w(0.0));
    }
    let actions = row()
        .key("actions")
        .w_full()
        .gap(8.0)
        .center_y()
        .child(rune::el().grow(1.0))
        .child(Button::new(t!("common.cancel")).variant(ButtonVariant::Neutral).on_press_tx(close).build(k).cursor(rune::Cursor::Pointer))
        .child(Button::new(t!("common.connect_in_browser")).variant(ButtonVariant::Submit).on_press_tx(submit).build(k).cursor(rune::Cursor::Pointer).default_button());
    (inner, actions)
}

// ---------------------------------------------------------------------------------------------
// The recycle bin

fn is_business(s: &State, server: &Server) -> bool {
    s.servers.onedrive.accounts.iter().any(|a| a.id == server.user && a.business)
}

/// Excluir: the items go to OneDrive's recycle bin, from where Desfazer brings them back where
/// they were (on a work or school account, through the Lixeira's SharePoint permission).
pub fn trash(s: &mut State, loc: &Location, items: Vec<Entry>, gone: crate::encrypted::Gone) {
    let Some((server, _)) = at(loc) else { return };
    let server = server.clone();
    let reload = panes_on(s, &server.id);
    let paths: Vec<String> = items.iter().filter_map(|e| path_of(loc, e)).collect();
    let n = paths.len();
    let (id, all_gone) = (server.user.clone(), gone);
    undo::local_job(s, reload, move |n| tr!("onedrive.move_items_to_the_onedrive", items = crate::actions::count(n)), move |rec| {
        let a = od::reach(&id)?;
        let (gone, err) = a.trash_many(&paths);
        // Only what can come back is undone: on a work account, what was found in the bin.
        let back: Vec<&(String, String)> = gone.iter().filter(|(item, _)| a.can_restore(item)).collect();
        for (item, name) in &back {
            rec.add([Step::OneDriveRestore { server: server.clone(), id: item.clone(), name: name.clone() }]);
        }
        let stuck = gone.len() - back.len();
        if err.is_none() {
            all_gone.all();
        }
        match err {
            Some(e) if gone.is_empty() => Err(e),
            Some(e) => Err(tr!("onedrive.error_already_in_the_recycle", error = e, gone = gone.len())),
            None if stuck > 0 => Ok(tr!("onedrive.moved_to_the_onedrive_recycle_bin_items", items = crate::actions::count(n), stuck = crate::actions::count(stuck))),
            None => Ok(tr!("onedrive.moved_to_the_onedrive_recycle", items = crate::actions::count(n))),
        }
    });
}

/// The names the selected items have in the Lixeira (the names shown: twins have their own).
fn bin_names(items: &[Entry]) -> Vec<String> {
    items.iter().map(|e| e.name.clone()).collect()
}

/// Restaurar in the Lixeira: each item goes back to the folder it was deleted from.
pub fn restore(s: &mut State, p: usize) {
    let loc = s.panes[p].loc.clone();
    let items = selected(s, p);
    let (Some((server, _)), false) = (at(&loc), items.is_empty()) else { return };
    let server = server.clone();
    let reload = panes_on(s, &server.id);
    let names = bin_names(&items);
    let n = names.len();
    task(
        s,
        &server,
        t!("onedrive.restore_from_the_onedrive_recycle"),
        move |a| match a.bin_restore(&names) {
            (done, None) => Ok(tr!("common.restored_items", items = crate::actions::count(done.len()))),
            (done, Some(e)) if done.is_empty() => Err(e),
            (done, Some(e)) => Err(tr!("onedrive.error_already_restored_done", error = e, done = done.len())),
        },
        move |result| Msg::Done { reload, result },
    );
    s.status = tr!("common.restoring_items", items = crate::actions::count(n));
}

/// Excluir permanentemente in the Lixeira, confirmed: the items are deleted for good.
pub fn purge(s: &mut State, loc: &Location, items: Vec<Entry>) {
    let Some((server, _)) = at(loc) else { return };
    if !in_bin(loc) {
        return;
    }
    let server = server.clone();
    let reload = panes_on(s, &server.id);
    let names = bin_names(&items);
    task(
        s,
        &server,
        t!("onedrive.delete_from_the_onedrive_recycle"),
        move |a| match a.bin_purge(&names) {
            (done, None) => Ok(tr!("common.deleted_forever_items", items = crate::actions::count(done.len()))),
            (done, Some(e)) if done.is_empty() => Err(e),
            (done, Some(e)) => Err(tr!("onedrive.error_already_deleted_forever_done", error = e, done = done.len())),
        },
        move |result| Msg::Done { reload, result },
    );
}

/// Esvaziar lixeira, confirmed: everything in it, as read now, deleted for good.
pub fn empty_bin(s: &mut State, id: &str) {
    let Some(server) = s.servers.list.iter().find(|sv| sv.id == id).cloned() else { return };
    let reload = panes_on(s, &server.id);
    task(
        s,
        &server,
        t!("onedrive.empty_the_onedrive_recycle_bin"),
        |a| a.bin_empty().map(|n| tr!("onedrive.onedrive_recycle_bin_emptied_items", items = crate::actions::count(n))),
        move |result| Msg::Done { reload, result },
    );
    s.status = t!("onedrive.emptying_the_onedrive_recycle_bin").into();
}

/// Autorizar no navegador: the sign-in that grants the app SharePoint for the account (what
/// the registration lists for it), then the Lixeira read again.
pub fn authorize_bin(s: &mut State, p: usize, tx: &mut Tx) {
    let Some((server, _)) = at(&s.panes[p].loc).map(|(sv, path)| (sv.clone(), path.to_vec())) else { return };
    // The account is open: the Lixeira just asked SharePoint, and found the site.
    let Some(account) = od::cached(&server.user) else { return };
    let login = match account.bin_grant() {
        Ok(l) => l,
        Err(e) => return crate::fail(s, e),
    };
    if let Err(e) = tx.open_url(&login.url) {
        return crate::fail(s, tr!("common.couldnt_open_the_browser_error", error = format!("{:?}", e)));
    }
    s.status = t!("onedrive.authorize_in_the_browser_that").into();
    let id = server.id.clone();
    background(s, move |emit| {
        let result = catch_panic(t!("onedrive.authorize_the_onedrive_recycle_bin"), || account.bin_granted(&login));
        emit(Msg::OneDrive(Answer::BinGranted { id, result }));
    });
}

/// What the Lixeira shows when SharePoint's permission is missing, in place of the error: what to
/// add to the registration, Microsoft's own words, and the button that grants it.
pub fn bin_notice(s: &State, k: &Kit, p: usize) -> Option<El> {
    let loc = &s.panes[p].loc;
    let (server, _) = at(loc)?;
    if !bin_top(loc) || s.panes[p].error.is_none() {
        return None;
    }
    let od::BinAccess::NeedsConsent(why) = od::bin::access(&server.user) else { return None };
    let small = |words: String, color| text(words).font(k.ty.text_small).color(color).wrap().w_full().min_w(0.0);
    let portal = Button::new(t!("onedrive.open_the_entra_portal")).icon(&crate::icons::EXTERNAL_LINK).variant(ButtonVariant::Neutral).on_press_tx(|s: &mut State, tx: &mut Tx| {
        if let Err(e) = tx.open_url(PORTAL) {
            crate::fail(s, tr!("common.couldnt_open_the_browser_error", error = format!("{:?}", e)));
        }
    });
    let grant = Button::new(t!("onedrive.authorize_in_browser")).variant(ButtonVariant::Submit).on_press_tx(move |s: &mut State, tx: &mut Tx| authorize_bin(s, p, tx));
    // A round lock by the title, as the app's small dialogs badge theirs.
    let badge = row()
        .size(28.0, 28.0)
        .center()
        .radius(14.0)
        .fill(k.alpha(k.c.text_accent, if k.dark { 0.18 } else { 0.10 }))
        .child(icon(k.glyph.lock, 14.0).color(k.c.text_accent));
    let head = row()
        .w_full()
        .gap(12.0)
        .center_y()
        .child(badge)
        .child(text(t!("onedrive.this_accounts_recycle_bin_needs")).font(k.ty.text_small_medium).color(k.c.text_base).wrap().grow(1.0).w(0.0).min_w(0.0));
    let mut card = crate::ui::opt_surface(k, col().key("onedrive-bin-consent-card").w_full())
        .padding(16.0)
        .gap(12.0)
        .child(head)
        .child(small(od::bin::consent_help(), k.c.text_muted));
    // Microsoft's own words, quieter, in a box of their own.
    if !why.is_empty() {
        card = card.child(
            col()
                .w_full()
                .px(10.0)
                .py(8.0)
                .radius(7.0)
                .fill(k.alpha(k.c.text_base, if k.dark { 0.05 } else { 0.035 }))
                .child(text(tr!("onedrive.microsoft_said_why", why)).font(k.ty.text_xsmall).color(k.c.text_muted).wrap().selectable(true).w_full().min_w(0.0)),
        );
    }
    card = card.child(row().gap(8.0).pt(2.0).child(grant.build(k).cursor(rune::Cursor::Pointer)).child(portal.build(k).cursor(rune::Cursor::Pointer)));
    // As wide as the pane shows, not the columns (which may run past it): the words wrap.
    let shown_w = s.views[p].rect[2];
    Some(col().key("onedrive-bin-consent").w_full().max_w(if shown_w > 0.0 { shown_w.max(320.0) } else { 460.0 }).grow(1.0).padding(16.0).child(card))
}

/// The Lixeira's Data and Tipo columns: when each item was deleted, and where from.
pub fn bin_columns(loc: &Location) -> Option<(&'static str, &'static str)> {
    bin_top(loc).then(|| (t!("onedrive.date_deleted"), t!("onedrive.original_location")))
}

/// Where a Lixeira item was deleted from, for its Local original column.
pub fn origin_of(loc: &Location, e: &Entry) -> Option<String> {
    let (server, _) = at(loc)?;
    if !bin_top(loc) {
        return None;
    }
    let b = od::bin::shown_item(&server.user, &e.name)?;
    Some(if b.second_stage { tr!("onedrive.origin_second_stage", origin = b.origin) } else { b.origin })
}

/// Desfazer's steps: item `id` of the account `server` stands for, back from the recycle bin
/// or into it again.
pub fn restore_id(server: &Server, id: &str) -> Result<(), String> {
    od::reach(&server.user)?.restore(id)
}

pub fn trash_id(server: &Server, id: &str) -> Result<(), String> {
    od::reach(&server.user)?.trash_id(id)
}

/// What the delete question says happens to the items.
pub fn delete_note(s: &State, loc: &Location) -> Option<&'static str> {
    let (server, _) = at(loc)?;
    Some(if is_business(s, server) {
        t!("onedrive.the_items_go_to_the_onedrive_recycle")
    } else {
        t!("onedrive.the_items_go_to_the")
    })
}

// ---------------------------------------------------------------------------------------------
// Sharing links

/// Copiar link, asked before a link is made: the item opens to anyone with it.
pub struct MakeLink {
    pub server: Server,
    pub path: String,
    pub item: Entry,
}

fn one_item(s: &mut State, p: usize) -> Option<(Server, String, Entry)> {
    let loc = s.panes[p].loc.clone();
    let items = selected(s, p);
    let (Some((server, _)), [item]) = (at(&loc), items.as_slice()) else {
        if items.len() > 1 {
            s.status = t!("common.select_just_one_item").into();
        }
        return None;
    };
    let path = path_of(&loc, item)?;
    Some((server.clone(), path, item.clone()))
}

/// Copiar link: the item's link to the clipboard; with none yet, asks before making one.
pub fn copy_link(s: &mut State, p: usize, _: &mut Tx) {
    let Some((server, path, item)) = one_item(s, p) else { return };
    s.status = tr!("common.getting_the_link_for_name", name = item.name);
    let (sv, at_path, it) = (server.clone(), path.clone(), item.clone());
    task(s, &server, t!("common.copy_the_link"), move |a| a.link_of(&path), move |result| Msg::OneDrive(Answer::Link { server: Box::new(sv), path: at_path, item: it, result }));
}

pub fn make_link(s: &mut State) {
    let Some(Dialog::OneDriveLink(m)) = s.dialog.take() else { return };
    let MakeLink { server, path, item } = *m;
    s.status = tr!("common.making_the_link_for_name", name = item.name);
    let name = item.name.clone();
    task(s, &server, t!("common.make_the_link"), move |a| a.create_link(&path).map(Some), move |result| Msg::OneDrive(Answer::Linked { name, result }));
}

/// Remover link: whoever has a link to the item can't open it any more.
pub fn remove_link(s: &mut State, p: usize, _: &mut Tx) {
    let Some((server, path, item)) = one_item(s, p) else { return };
    let name = item.name.clone();
    task(s, &server, t!("common.remove_the_link"), move |a| a.remove_link(&path).map(|_| None), move |result| Msg::OneDrive(Answer::Linked { name, result }));
}

pub fn link_dialog(k: &Kit, m: &MakeLink, layer: &mut Vec<El>) {
    let note = tr!("onedrive.name_has_no_link_yet", name = m.item.name);
    let close = |s: &mut State| s.dialog = None;
    let cancel = Button::new(t!("common.cancel")).variant(ButtonVariant::Neutral).on_press(close).build(k).cursor(rune::Cursor::Pointer);
    let make = Button::new(t!("common.make_link_and_copy")).variant(ButtonVariant::Submit).on_press(make_link).build(k).cursor(rune::Cursor::Pointer).default_button();
    crate::ui::small_dialog(k, "onedrive-link", t!("onedrive.make_a_sharing_link"), &note, &crate::icons::M_LINK, k.c.text_accent, Vec::new(), rune::el(), vec![cancel, make], 420.0, close, layer);
}

// ---------------------------------------------------------------------------------------------
// Storage

/// Asks for the account's storage (unless the first answer is still on its way).
pub fn ask_quota(s: &mut State, server: &Server) {
    match s.servers.onedrive.quotas.get(&server.id) {
        Some(None) => return,
        Some(Some(_)) => {}
        None => {
            s.servers.onedrive.quotas.insert(server.id.clone(), None);
        }
    }
    let id = server.id.clone();
    task(s, server, t!("common.read_the_storage_quota"), |a| a.quota(), move |result| Msg::OneDrive(Answer::Quota { id, result }));
}

/// What the status bar shows beside a OneDrive location: the words, how full, the details.
pub fn quota_bar(s: &State, loc: &Location) -> Option<(String, Option<f64>, String)> {
    let (server, _) = at(loc)?;
    let q = s.servers.onedrive.quotas.get(&server.id).cloned().flatten()?;
    let label = tr!("common.free_free_of_total", free = crate::model::format_size(q.remaining.min(q.total.saturating_sub(q.used))), total = crate::ui::whole_size(q.total));
    let help = tr!("onedrive.used_used_of_total_in", used = crate::model::format_size(q.used), total = crate::ui::whole_size(q.total), deleted = crate::model::format_size(q.deleted));
    Some((label, (q.total > 0).then(|| q.used as f64 / q.total as f64), help))
}

// ---------------------------------------------------------------------------------------------
// Changes made elsewhere

/// How often an account a pane shows is asked what changed, in seconds.
pub const EVERY: f64 = 15.0;
const RETRY: f64 = 60.0;

#[derive(Default)]
pub struct Watch {
    next: f64,
    busy: bool,
}

/// Asks each OneDrive account a pane shows what changed (one delta request), once its time
/// has come.
pub fn tick(s: &mut State, now: f64) {
    if s.servers.onedrive.watch.is_empty() && !s.panes.iter().any(|p| at(&p.loc).is_some()) {
        return;
    }
    let mut shown: Vec<Server> = s.panes.iter().filter_map(|p| at(&p.loc).map(|(sv, _)| sv.clone())).collect();
    shown.dedup_by(|a, b| a.id == b.id);
    s.servers.onedrive.watch.retain(|id, _| shown.iter().any(|sv| sv.id == *id));
    for server in shown {
        // Only an account already open: opening one is the listing's job.
        if od::cached(&server.user).is_none() {
            continue;
        }
        let w = s.servers.onedrive.watch.entry(server.id.clone()).or_insert(Watch { next: now + EVERY, busy: false });
        if w.busy || now < w.next {
            continue;
        }
        w.busy = true;
        let id = server.id.clone();
        task(s, &server, t!("onedrive.see_what_changed_on_onedrive"), |a| a.poll(), move |result| Msg::OneDrive(Answer::Changes { id, result }));
    }
}

/// The system woke: each account on screen asks at `at`, once the network is back; one due
/// sooner would fail and wait a minute or more.
pub fn catch_up(s: &mut State, at: f64) {
    for w in s.servers.onedrive.watch.values_mut().filter(|w| !w.busy) {
        w.next = at;
    }
}

/// When the next ask is due, for the frame loop to wake then.
pub fn next_ask(s: &State) -> Option<f64> {
    s.servers.onedrive.watch.values().filter(|w| !w.busy).map(|w| w.next).reduce(f64::min)
}

fn changes_arrived(s: &mut State, id: String, result: Result<Changes, String>, now: f64) {
    let Some(w) = s.servers.onedrive.watch.get_mut(&id) else { return };
    w.busy = false;
    let changes = match result {
        Ok(c) => {
            w.next = now + EVERY;
            c
        }
        Err(e) => {
            w.next = now + RETRY;
            openexplorer_gdrive::log(&format!("mudanças do OneDrive {id}: {e}"));
            return;
        }
    };
    if changes.is_empty() {
        return;
    }
    let Some(server) = s.servers.list.iter().find(|sv| sv.id == id).cloned() else { return };
    let Some(account) = od::cached(&server.user) else { return };
    let stale = |path: &[String]| match account.folder_id(&server.path(path)) {
        Some(f) => changes.touches(&f),
        None => changes.all,
    };
    for p in 0..crate::layout::MAX_PANES {
        let reload = matches!(&s.panes[p].loc, Location::Server { server: sv, path, find: None } if sv.id == id && stale(path));
        if reload && !s.panes[p].loading {
            crate::load(s, p);
        }
    }
    crate::tree::server_folders_changed(s, &id, &stale);
    ask_quota(s, &server);
}

/// The scenes `onedrive-bin` (`granted`) and `onedrive-bin-consent`: a work account's Lixeira
/// in the right pane, without a network.
pub fn scene_bin(s: &mut State, granted: bool) {
    let drive = "b!trabalho";
    let account = StoredAccount { id: drive.into(), email: "voce@contoso.com".into(), name: "Você".into(), business: true };
    let sv = server_of(&account);
    s.servers.onedrive.accounts.push(account);
    s.servers.list.push(sv.clone());
    s.servers.onedrive.quotas.insert(sv.id.clone(), Some(Quota { total: 1_099_511_627_776, used: 214_748_364_800, remaining: 884_763_262_976, deleted: 52_428_800, state: "normal".into() }));
    s.panes[1].go(folder(&sv, vec![od::Area::Bin.label().to_string()]));
    s.active = 1;
    // Narrow columns, so Excluído em and Local original show beside the tree.
    s.layout.columns[1] = [190.0, 70.0, 120.0, 210.0];
    s.layout.tree[1] = 120.0;
    if !granted {
        od::bin::show(drive, Vec::new(), od::BinAccess::NeedsConsent("AADSTS65001: The user or administrator has not consented to use the application with ID '0b1c2d3e-4f50-6172-8394-a5b6c7d8e9f0'.".into()));
        s.panes[1].set_entries(Err(od::bin::consent_help()));
        return;
    }
    let day = 86_400;
    let now = 1_795_000_000;
    let item = |name: &str, origin: &str, ago: i64, size: u64, is_dir: bool, second_stage: bool| od::BinItem {
        id: format!("{:08x}-0000-4000-8000-000000000000", ago),
        name: name.into(),
        leaf: name.into(),
        dir: String::new(),
        origin: origin.into(),
        deleted: now - ago,
        size,
        is_dir,
        second_stage,
    };
    let items = vec![
        item("Relatório trimestral.docx", "Meus arquivos/Trabalho", 3_600, 284_311, false, false),
        item("Fotos do evento", "Meus arquivos", day, 0, true, false),
        item("orçamento.xlsx", "Meus arquivos/Trabalho/2026", 2 * day, 51_200, false, false),
        item("orçamento (2).xlsx", "Meus arquivos/Trabalho", 9 * day, 48_930, false, false),
        item("notas.txt", "Meus arquivos/Pessoal", 40 * day, 1_204, false, true),
    ];
    let entries = items
        .iter()
        .map(|b| Entry {
            id: b.name.clone(),
            name: b.name.clone(),
            is_dir: b.is_dir,
            size: (!b.is_dir).then_some(b.size),
            modified: Some(std::time::UNIX_EPOCH + std::time::Duration::from_secs(b.deleted as u64)),
            target: None,
            mime: None,
            md5: None,
            starred: false,
            drive_origin: None,
        })
        .collect();
    od::bin::show(drive, items, od::BinAccess::Ready);
    s.panes[1].set_entries(Ok(entries));
}

/// A OneDrive address (`onedrive://ana@exemplo.com/Meus arquivos/…`): the e-mail is the whole
/// authority, and only reaches an account already connected.
pub fn address(rest: &str) -> Option<(String, String)> {
    let (email, path) = rest.split_once('/').map_or((rest, ""), |(e, p)| (e, p));
    let email = email.trim().to_lowercase();
    (!email.is_empty()).then(|| (email, format!("/{}", path.trim_start_matches('/'))))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at_path(path: &[&str]) -> Location {
        folder(&Server::onedrive("d1", "ana@exemplo.com"), path.iter().map(|s| s.to_string()).collect())
    }

    #[test]
    fn the_top_takes_nothing_and_my_files_does() {
        assert!(why_not(&at_path(&[])).is_some() && items_fixed(&at_path(&[])));
        assert!(why_not(&at_path(&["Meus arquivos"])).is_none() && !items_fixed(&at_path(&["Meus arquivos"])));
        assert!(why_not(&Location::home()).is_none() && at(&Location::home()).is_none());
    }

    #[test]
    fn the_lixeira_restores_and_purges_but_takes_nothing() {
        assert!(bin_top(&at_path(&["Lixeira"])) && bin_top(&at_path(&["Recycle bin"])));
        assert!(!bin_top(&at_path(&["Lixeira", "Fotos"])) && in_bin(&at_path(&["Lixeira", "Fotos"])));
        assert!(!in_bin(&at_path(&["Meus arquivos", "Lixeira"])));
        assert!(why_not(&at_path(&["Lixeira"])).is_some() && why_not(&at_path(&["Lixeira", "Fotos"])).is_some());
        assert!(!items_fixed(&at_path(&["Lixeira"])));
        assert!(bin_columns(&at_path(&["Lixeira"])).is_some() && bin_columns(&at_path(&["Meus arquivos"])).is_none());
        let sv = Server::onedrive("d1", "ana@exemplo.com");
        assert!(bin_node(&sv, &["Lixeira".into()]) && !bin_node(&sv, &["Meus arquivos".into()]) && !bin_node(&Server::mega("a@b.c"), &["Lixeira".into()]));
    }

    #[test]
    fn accounts_show_as_servers_by_their_email() {
        let sv = Server::onedrive("b!Xyz", "ana@exemplo.com");
        assert!(sv.is_onedrive() && !sv.is_mega());
        assert_eq!(sv.id, "onedrive:b!Xyz");
        assert_eq!(sv.address(), "onedrive://ana@exemplo.com");
        assert_eq!(files(&sv), folder(&sv, vec!["Meus arquivos".into()]));
        assert_eq!(address("Ana@Exemplo.com/Meus arquivos/Fotos"), Some(("ana@exemplo.com".into(), "/Meus arquivos/Fotos".into())));
        assert_eq!(address("ana@exemplo.com"), Some(("ana@exemplo.com".into(), "/".into())));
    }
}
