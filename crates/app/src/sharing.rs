//! Sharing a Drive item: Copiar link, which first asks before opening a private item to anyone
//! with the link, and Compartilhar, where people are added, changed and removed and link access
//! turns on and off. Drive calls run in the background; their answers land in `update` and
//! `link_answer`.

use openexplorer_gdrive::share::valid_email;
use openexplorer_gdrive::{Access, Drive, Role, Sharing};
use openexplorer_i18n::{t, tr};
use rune::{Cursor, El, Tx, col, el, icon, row, text};
use rune_kit::{Button, ButtonVariant, Kit};

use crate::actions::{Dialog, selected};
use crate::model::{Entry, Location, Space};
use crate::ui::{Dropdown, OptChoice, opt_card, opt_divider, opt_group};
use crate::{Msg, State, drive_task};

/// The open Compartilhar dialog.
pub struct Share {
    /// The account the item is in.
    pub email: String,
    pub item: Entry,
    /// `None` while the first answer is on its way.
    pub sharing: Option<Result<Sharing, String>>,
    /// A change on its way: controls wait for it.
    pub busy: bool,
    /// Why the last change failed, in Google's words.
    pub error: Option<String>,
    /// The role a person added gets.
    pub role: Role,
    /// Whether Google e-mails a person added.
    pub notify: bool,
    /// The role menu open: `role-new` for the one added, `role-{id}` for a person's.
    pub menu: Option<String>,
}

impl Share {
    fn loaded(&self) -> Option<&Sharing> {
        self.sharing.as_ref().and_then(|r| r.as_ref().ok())
    }

    /// Whether changes can be made now: loaded, this account may share, nothing on its way.
    pub fn can_change(&self) -> bool {
        !self.busy && self.loaded().is_some_and(|s| s.can_share)
    }
}

/// Copiar link on an item only people with access can open.
pub struct MakePublic {
    pub email: String,
    pub item: Entry,
    pub link: Option<String>,
}

/// What a background call for Compartilhar found.
pub enum Update {
    /// The first listing.
    Loaded(Result<Sharing, String>),
    /// A change went through (the access as it is now) or failed (Google's reason). `added`:
    /// a person was added, so the e-mail field empties.
    Saved { result: Result<Sharing, String>, added: bool },
}

/// What Copiar link found: the item's access, read before (`opened` false) or after opening it
/// to anyone with the link.
pub struct LinkAnswer {
    /// The account the item is in.
    pub email: String,
    pub item: Entry,
    pub opened: bool,
    pub result: Result<Sharing, String>,
}

/// The account and item sharing acts on: one item selected in a Drive folder.
fn target(s: &mut State, p: usize) -> Option<(String, Entry)> {
    let items = selected(s, p);
    let loc = &s.panes[p].loc;
    let [item] = items.as_slice() else {
        if items.len() > 1 {
            s.status = t("Selecione um item só para compartilhar.", "Select just one item to share.").into();
        }
        return None;
    };
    match loc {
        Location::Drive { email, space, path } => match space {
            Space::SharedDrives if path.is_empty() => {
                s.status = t("Os drives compartilhados são compartilhados no site do Google Drive.", "Shared drives are shared on the Google Drive website.").into();
                None
            }
            Space::Trash => {
                s.status = t("Restaure o item da Lixeira antes de compartilhar.", "Restore the item from the Trash before sharing it.").into();
                None
            }
            _ => Some((email.clone(), item.clone())),
        },
        Location::DriveSearch(_) => crate::actions::item_account(loc, item).map(|e| (e.to_string(), item.clone())),
        _ => None,
    }
}


// ---------------------------------------------------------------------------------------------
// Copiar link

/// Copiar link: reads the item's access first, to know whether anyone with the link can open it.
pub fn copy_link(s: &mut State, p: usize, _: &mut Tx) {
    let Some((email, item)) = target(s, p) else { return };
    let (id, account) = (item.id.clone(), email.clone());
    s.status = tr!("Buscando o link de \"{}\"…", "Getting the link for \"{}\"…", item.name);
    drive_task(s, &email, t("compartilhar", "share"), move |d| d.sharing(&id), move |result| Msg::Link(LinkAnswer { email: account, item, opened: false, result }));
}

/// An open item's link goes to the clipboard; a private one first asks (when this account may
/// open it), else its link is copied as it is.
pub fn link_answer(s: &mut State, a: LinkAnswer, tx: &mut Tx) {
    let sharing = match a.result {
        Ok(sh) => sh,
        Err(e) => {
            crate::fail(s, e);
            return;
        }
    };
    let Some(link) = sharing.link.clone() else {
        s.status = tr!("O Google não informou o link de \"{}\".", "Google didn't give the link for \"{}\".", a.item.name);
        return;
    };
    if sharing.anyone().is_some() {
        crate::actions::copy_and_say(s, tx, link, tr!("Link copiado: qualquer pessoa com o link pode abrir \"{}\".", "Link copied: anyone with the link can open \"{}\".", a.item.name));
    } else if a.opened || !sharing.can_share {
        crate::actions::copy_and_say(s, tx, link, t("Link copiado. Só quem já tem acesso consegue abrir (esta conta não pode mudar o compartilhamento).", "Link copied. Only people who already have access can open it (this account can't change sharing)."));
    } else {
        s.dialog = Some(Dialog::MakePublic(Box::new(MakePublic { email: a.email, item: a.item, link: Some(link) })));
    }
}

/// Permitir e copiar: opens the item to anyone with the link, then copies it.
pub fn make_public(s: &mut State) {
    let Some(Dialog::MakePublic(m)) = s.dialog.take() else { return };
    let MakePublic { email, item, .. } = *m;
    let (id, account) = (item.id.clone(), email.clone());
    s.status = tr!("Liberando o link de \"{}\"…", "Turning on the link for \"{}\"…", item.name);
    drive_task(s, &email, t("compartilhar", "share"), move |d| d.set_link_access(&id, true).and_then(|_| d.sharing(&id)), move |result| Msg::Link(LinkAnswer { email: account, item, opened: true, result }));
}

/// Copiar sem mudar o acesso.
pub fn copy_as_is(s: &mut State, tx: &mut Tx) {
    let Some(Dialog::MakePublic(m)) = s.dialog.take() else { return };
    if let Some(link) = m.link {
        crate::actions::copy_and_say(s, tx, link, t("Link copiado. Só quem já tem acesso consegue abrir.", "Link copied. Only people who already have access can open it."));
    }
}

// ---------------------------------------------------------------------------------------------
// Compartilhar

pub fn ask_share(s: &mut State, p: usize, _: &mut Tx) {
    let Some((email, item)) = target(s, p) else { return };
    s.name_edit = rune::TextEdit::new("");
    let id = item.id.clone();
    let key = item.id.clone();
    drive_task(s, &email, t("compartilhar", "share"), move |d| d.sharing(&id), move |r| Msg::Share { item: key, update: Update::Loaded(r) });
    s.dialog = Some(Dialog::Share(Box::new(Share { email, item, sharing: None, busy: false, error: None, role: Role::Reader, notify: true, menu: None })));
}

fn share_mut(s: &mut State) -> Option<&mut Share> {
    match &mut s.dialog {
        Some(Dialog::Share(sh)) => Some(sh),
        _ => None,
    }
}

/// An answer for the Compartilhar of item `item`; dropped if that dialog closed since.
pub fn update(s: &mut State, item: &str, update: Update) {
    let Some(sh) = share_mut(s).filter(|sh| sh.item.id == item) else { return };
    match update {
        Update::Loaded(r) => sh.sharing = Some(r),
        Update::Saved { result, added } => {
            sh.busy = false;
            match result {
                Ok(now) => {
                    sh.sharing = Some(Ok(now));
                    sh.error = None;
                    if added {
                        s.name_edit = rune::TextEdit::new("");
                    }
                }
                Err(e) => sh.error = Some(e),
            }
        }
    }
}

/// Runs a change for the open Compartilhar, then reads the access again.
fn change(s: &mut State, added: bool, work: impl FnOnce(&Drive, &str) -> Result<(), String> + Send + 'static) {
    let Some(sh) = share_mut(s).filter(|sh| sh.can_change()) else { return };
    sh.busy = true;
    sh.error = None;
    let (email, id) = (sh.email.clone(), sh.item.id.clone());
    let key = id.clone();
    drive_task(s, &email, t("compartilhar", "share"), move |d| work(d, &id).and_then(|_| d.sharing(&id)), move |result| Msg::Share { item: key, update: Update::Saved { result, added } });
}

/// Compartilhar: gives the e-mail typed the role picked.
pub fn add_person(s: &mut State) {
    let typed = s.name_edit.text.trim().to_string();
    let Some(sh) = share_mut(s) else { return };
    if !valid_email(&typed) {
        sh.error = Some(if typed.is_empty() { t("Digite o e-mail de uma pessoa ou de um grupo.", "Type the email of a person or a group.").into() } else { tr!("E-mail inválido: {typed}", "Invalid email: {typed}") });
        return;
    }
    let (role, notify) = (sh.role, sh.notify);
    change(s, true, move |d, id| d.share_with(id, &typed, role, notify));
}

pub fn set_role(s: &mut State, permission: String, role: Role) {
    change(s, false, move |d, id| d.set_role(id, &permission, role));
}

pub fn remove(s: &mut State, permission: String) {
    change(s, false, move |d, id| d.unshare(id, &permission));
}

pub fn set_link(s: &mut State, on: bool) {
    change(s, false, move |d, id| d.set_link_access(id, on));
}

// ---------------------------------------------------------------------------------------------
// Views

fn close(s: &mut State) {
    s.dialog = None;
}

/// Esc, the X or a press outside: an open role menu closes first.
fn close_or_menu(s: &mut State) {
    match share_mut(s) {
        Some(sh) if sh.menu.is_some() => sh.menu = None,
        _ => close(s),
    }
}

fn toggle_menu(s: &mut State, key: &str) {
    if let Some(sh) = share_mut(s) {
        sh.menu = if sh.menu.as_deref() == Some(key) { None } else { Some(key.to_string()) };
    }
}

fn close_menu(s: &mut State) {
    if let Some(sh) = share_mut(s) {
        sh.menu = None;
    }
}

/// A role menu: Leitor, Comentarista, Editor, and Remover acesso under them for a person.
#[allow(clippy::too_many_arguments)]
fn roles(k: &Kit, sh: &Share, key: String, current: Role, enabled: bool, pick: impl Fn(&mut State, Role) + Clone + 'static, remove: Option<String>, menus: &mut Vec<El>) -> El {
    let mut choices: Vec<OptChoice> = Role::GRANTED
        .iter()
        .map(|&r| {
            let pick = pick.clone();
            OptChoice::new(format!("{key}-{r:?}"), r.label(), r == current, move |s: &mut State, _: &mut Tx| pick(s, r))
        })
        .collect();
    if let Some(id) = remove {
        choices.push(OptChoice::new(format!("remove-{id}"), t("Remover acesso", "Remove access"), false, move |s: &mut State, _: &mut Tx| crate::sharing::remove(s, id.clone())).danger());
    }
    let open = sh.menu.as_deref() == Some(key.as_str());
    let toggle_key = key.clone();
    Dropdown::new(key, t("Papel", "Role"), open, choices, move |s| toggle_menu(s, &toggle_key), close_menu).disabled(!enabled).build(k, menus)
}

/// A person's initials on a tint of its own, picked from the name.
fn avatar(k: &Kit, name: &str) -> El {
    let initials: String = name
        .split(|c: char| c.is_whitespace() || c == '.' || c == '@' || c == '_')
        .filter(|w| !w.is_empty())
        .take(2)
        .filter_map(|w| w.chars().next())
        .flat_map(char::to_uppercase)
        .collect();
    let hue = name.bytes().fold(0u32, |h, b| h.wrapping_mul(31).wrapping_add(b as u32)) % 360;
    let hue = hue as f32;
    row()
        .size(28.0, 28.0)
        .center()
        .radius(14.0)
        .fill(rune::oklch(if k.dark { 0.34 } else { 0.93 }, 0.06, hue))
        .child(text(initials).font(k.ty.text_xsmall_medium).color(rune::oklch(if k.dark { 0.88 } else { 0.42 }, 0.12, hue)))
}

/// One person, group or domain with access, and what can be done about it.
fn person_row(k: &Kit, sh: &Share, p: &openexplorer_gdrive::Permission, menus: &mut Vec<El>) -> El {
    let me = p.email.as_deref().is_some_and(|e| e.eq_ignore_ascii_case(&sh.email));
    let (name, sub) = match (p.access, &p.name, &p.email) {
        (Access::Domain, ..) => (p.who(), t("Domínio", "Domain").to_string()),
        (Access::Group, n, e) => (n.clone().or_else(|| e.clone()).unwrap_or_default(), tr!("Grupo · {}", "Group · {}", e.as_deref().unwrap_or(""))),
        (_, Some(n), Some(e)) if n != e => (n.clone(), e.clone()),
        _ => (p.who(), String::new()),
    };
    let face = avatar(k, &name);
    let name = if me { tr!("{name} (você)", "{name} (you)") } else { name };
    let sub = if p.deleted { t("Conta excluída", "Deleted account").to_string() } else { sub };
    let mut who = col().w(0.0).grow(1.0).min_w(0.0).gap(1.0).child(text(name).font(k.ty.text_small).color(k.c.text_base).truncate().min_w(0.0));
    if !sub.is_empty() {
        who = who.child(text(sub).font(k.ty.text_xsmall).color(k.c.text_muted).truncate().min_w(0.0));
    }
    let fixed = p.role == Role::Owner || p.inherited || me || role_index(p.role).is_none();
    let mut line = row().key(format!("perm-{}", p.id)).w_full().min_h(50.0).px(14.0).py(8.0).gap(10.0).center_y().child(face).child(who);
    if fixed {
        let mut label = p.role.label().to_string();
        if p.inherited {
            label.push_str(t(" · herdado", " · inherited"));
        }
        line = line.child(text(label).font(k.ty.text_small).color(k.c.text_muted));
    } else {
        let id = p.id.clone();
        line = line.child(roles(k, sh, format!("role-{}", p.id), p.role, sh.can_change(), move |s, r| set_role(s, id.clone(), r), Some(p.id.clone()), menus));
    }
    line
}

fn role_index(r: Role) -> Option<usize> {
    Role::GRANTED.iter().position(|g| *g == r)
}

pub fn share_dialog(s: &State, k: &Kit, sh: &Share, layer: &mut Vec<El>) {
    let can = sh.can_change();
    let mut menus: Vec<El> = Vec::new();
    let muted = |t: &str| text(t.to_string()).font(k.ty.text_small).color(k.c.text_muted).wrap().w_full().min_w(0.0);

    // Add a person: e-mail, role, notify.
    let field = rune_kit::TextInput::new(&s.name_edit)
        .width(None)
        .label(t("E-mail", "Email"))
        .placeholder(t("E-mail de uma pessoa ou grupo", "Email of a person or group"))
        .on_edit(|s: &mut State| &mut s.name_edit)
        .on_submit(|s: &mut State, _: &mut Tx| add_person(s))
        .build(k)
        .key("share-email");
    let add = row()
        .key("add")
        .w_full()
        .gap(8.0)
        .center_y()
        .child(row().grow(1.0).w(0.0).min_w(0.0).child(field))
        .child(roles(k, sh, "role-new".into(), sh.role, !sh.busy, |s, r| {
            if let Some(sh) = share_mut(s) {
                sh.role = r;
            }
        }, None, &mut menus))
        .child(Button::new(t("Compartilhar", "Share")).variant(ButtonVariant::Submit).disabled(!can).on_press(add_person).build(k).cursor(Cursor::Pointer).key("share-add"));
    let flip_notify = |s: &mut State| {
        if let Some(sh) = share_mut(s) {
            sh.notify = !sh.notify;
        }
    };
    let notify = row()
        .key("notify")
        .px(2.0)
        .gap(8.0)
        .center_y()
        .cursor(Cursor::Pointer)
        .on_press(flip_notify)
        .child(crate::ui::opt_switch(k, "sw-notify".into(), t("Avisar por e-mail", "Notify by email"), sh.notify, flip_notify))
        .child(text(t("Avisar por e-mail", "Notify by email")).font(k.ty.text_small).color(k.c.text_base));
    let mut content = col().w_full().px(20.0).pt(8.0).pb(18.0).gap(12.0).child(add).child(notify);

    match &sh.sharing {
        None => content = content.child(muted(t("Carregando quem tem acesso…", "Loading who has access…"))),
        Some(Err(e)) => content = content.child(text(e.clone()).font(k.ty.text_small).color(k.c.danger.fg).wrap().w_full().min_w(0.0)),
        Some(Ok(sharing)) => {
            if !sharing.can_share {
                content = content.child(muted(t("Esta conta não pode mudar o compartilhamento deste item.", "This account can't change this item's sharing.")));
            }
            let mut people = col().key("people").w_full();
            for (i, p) in sharing.permissions.iter().filter(|p| p.access != Access::Anyone).enumerate() {
                if i > 0 {
                    people = people.child(opt_divider(k));
                }
                people = people.child(person_row(k, sh, p, &mut menus));
            }
            let people = opt_card(k, "people-card").child(col().w_full().max_h(230.0).scroll(rune::ScrollSpec { stick_bottom: false }).child(people));
            content = content.child(opt_group(k, Some(t("Pessoas com acesso", "People with access")), people, None));

            // Anyone with the link.
            let anyone = sharing.anyone();
            let open = anyone.is_some();
            let note = match anyone {
                Some(p) => tr!("Pode abrir sem fazer login, como {}.", "Can open it without signing in, as {}.", p.role.label().to_lowercase()),
                None => t("Desativado: só as pessoas acima podem abrir.", "Off: only the people above can open it.").into(),
            };
            let flip = move |s: &mut State| set_link(s, !open);
            let mut switch = crate::ui::opt_switch(k, "link-switch".into(), t("Qualquer pessoa com o link", "Anyone with the link"), open, flip);
            if !can {
                switch = switch.opacity(0.5);
            }
            let link_head = row()
                .key("link")
                .w_full()
                .px(14.0)
                .py(10.0)
                .gap(12.0)
                .center_y()
                .child(row().size(30.0, 30.0).center().radius(8.0).fill(crate::ui::opt_page_color(k)).child(icon(&crate::icons::M_LINK, 15.0).color(k.c.icon_muted)))
                .child(
                    col()
                        .w(0.0)
                        .grow(1.0)
                        .min_w(0.0)
                        .gap(1.0)
                        .child(text(t("Qualquer pessoa com o link", "Anyone with the link")).font(k.ty.text_small).color(k.c.text_base))
                        .child(text(note).font(k.ty.text_xsmall).color(k.c.text_muted).truncate().min_w(0.0)),
                )
                .child(switch);
            let mut link_card = opt_card(k, "link-card").child(link_head);
            if let Some(url) = sharing.link.clone() {
                let shown = url.trim_start_matches("https://").to_string();
                link_card = link_card.child(opt_divider(k)).child(
                    row()
                        .w_full()
                        .px(14.0)
                        .py(8.0)
                        .gap(10.0)
                        .center_y()
                        .child(text(shown).font(k.ty.text_xsmall).color(k.c.text_muted).truncate().grow(1.0).w(0.0).min_w(0.0))
                        .child(
                            Button::new(t("Copiar link", "Copy link"))
                                .icon(&crate::icons::M_COPY)
                                .variant(ButtonVariant::Neutral)
                                .on_press_tx(move |s: &mut State, tx: &mut Tx| {
                                    crate::actions::copy_and_say(s, tx, url.clone(), t("Link copiado.", "Link copied."));
                                })
                                .build(k)
                                .cursor(Cursor::Pointer)
                                .key("copy-link"),
                        ),
                );
            }
            content = content.child(opt_group(k, Some(t("Acesso pelo link", "Link access")), link_card, None));
        }
    }
    if let Some(e) = &sh.error {
        content = content.child(text(e.clone()).font(k.ty.text_small).color(k.c.danger.fg).wrap().w_full().min_w(0.0).key("share-error"));
    }
    let status = if sh.busy { t("Salvando…", "Saving…") } else { "" };
    let foot = crate::ui::dialog_foot(
        text(status).font(k.ty.text_small).color(k.c.text_muted),
        vec![Button::new(t("Concluído", "Done")).variant(ButtonVariant::Submit).on_press(close).build(k).cursor(Cursor::Pointer).key("share-done")],
        k,
    );
    // With a menu open, a press anywhere else in the dialog only closes it.
    let mut content = content;
    if sh.menu.is_some() {
        content = content.child(rune_kit::scrim("share-menu-scrim", close_menu));
    }
    let title = tr!("Compartilhar \u{201c}{}\u{201d}", "Share \u{201c}{}\u{201d}", sh.item.name);
    crate::ui::page_dialog(k, "share", &title, 600.0, crate::ui::dialog_head(k, &title, close), content, foot, close_or_menu, layer);
    layer.extend(menus);
}

pub fn public_dialog(k: &Kit, m: &MakePublic, layer: &mut Vec<El>) {
    let note = tr!(
        "Só quem já tem acesso consegue abrir \"{}\" pelo link. Para copiar um link que qualquer pessoa possa abrir, o item passa a ser visível para qualquer pessoa com o link (somente leitura). Dá para desfazer em Compartilhar…",
        "Only people who already have access can open \"{}\" from the link. To copy a link anyone can open, the item becomes visible to anyone with the link (view only). You can undo this in Share…",
        m.item.name
    );
    let content = col().w_full().px(20.0).pt(6.0).pb(18.0).child(text(note).font(k.ty.text_small).color(k.c.text_muted).wrap().w_full().min_w(0.0));
    let foot = crate::ui::dialog_foot(
        el(),
        vec![
            Button::new(t("Cancelar", "Cancel")).variant(ButtonVariant::Neutral).on_press(close).build(k).cursor(Cursor::Pointer),
            Button::new(t("Copiar sem mudar", "Copy without changing")).variant(ButtonVariant::Neutral).on_press_tx(|s: &mut State, tx: &mut Tx| copy_as_is(s, tx)).build(k).cursor(Cursor::Pointer),
            Button::new(t("Permitir e copiar", "Allow and copy")).variant(ButtonVariant::Submit).on_press(make_public).build(k).cursor(Cursor::Pointer).default_button(),
        ],
        k,
    );
    let title = t("Liberar o link?", "Turn on the link?");
    crate::ui::page_dialog(k, "make-public", title, 480.0, crate::ui::dialog_head(k, title, close), content, foot, close, layer);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::Space;

    fn sharing(anyone: bool, can_share: bool) -> Sharing {
        let mut perms = vec![serde_json::json!({"id": "1", "type": "user", "role": "owner", "emailAddress": "voce@gmail.com"})];
        if anyone {
            perms.push(serde_json::json!({"id": "anyoneWithLink", "type": "anyone", "role": "reader"}));
        }
        let file = serde_json::json!({"webViewLink": "https://drive.google.com/file/d/f1/view", "capabilities": {"canShare": can_share}});
        Sharing::parse(&file, &serde_json::json!({ "permissions": perms })).unwrap()
    }

    fn state() -> State {
        let mut s = crate::init();
        s.panes[1].go(Location::drive("voce@gmail.com", Space::MyDrive));
        s
    }

    fn item() -> Entry {
        Entry { id: "f1".into(), name: "nota.txt".into(), is_dir: false, size: Some(2), modified: None, target: None, mime: None, md5: None, starred: false, drive_origin: None }
    }

    #[test]
    fn copy_link_asks_before_opening_a_private_item() {
        let mut s = state();
        let mut tx = Tx::default();
        link_answer(&mut s, LinkAnswer { email: "voce@gmail.com".into(), item: item(), opened: false, result: Ok(sharing(false, true)) }, &mut tx);
        assert!(matches!(&s.dialog, Some(Dialog::MakePublic(m)) if m.item.id == "f1" && m.email == "voce@gmail.com"));

        // Already open: copied at once, no question.
        let mut s = state();
        link_answer(&mut s, LinkAnswer { email: "voce@gmail.com".into(), item: item(), opened: false, result: Ok(sharing(true, true)) }, &mut tx);
        assert!(s.dialog.is_none());
        assert!(s.status.starts_with("Link copiado"), "{}", s.status);

        // An account that can't share copies the link as it is.
        let mut s = state();
        link_answer(&mut s, LinkAnswer { email: "voce@gmail.com".into(), item: item(), opened: false, result: Ok(sharing(false, false)) }, &mut tx);
        assert!(s.dialog.is_none() && s.status.contains("Só quem já tem acesso"), "{}", s.status);
    }

    #[test]
    fn a_bad_email_is_refused_before_any_call() {
        let mut s = state();
        s.dialog = Some(Dialog::Share(Box::new(Share { email: "voce@gmail.com".into(), item: item(), sharing: Some(Ok(sharing(false, true))), busy: false, error: None, role: Role::Reader, notify: true, menu: None })));
        s.name_edit = rune::TextEdit::new("ana@");
        add_person(&mut s);
        let Some(Dialog::Share(sh)) = &s.dialog else { panic!() };
        assert!(!sh.busy && sh.error.as_deref().is_some_and(|e| e.contains("inválido")), "{:?}", sh.error);
    }

    #[test]
    fn a_failed_change_keeps_the_list_and_shows_googles_reason() {
        let mut s = state();
        let before = sharing(false, true);
        s.dialog = Some(Dialog::Share(Box::new(Share { email: "voce@gmail.com".into(), item: item(), sharing: Some(Ok(before.clone())), busy: true, error: None, role: Role::Reader, notify: true, menu: None })));
        s.name_edit = rune::TextEdit::new("ana@exemplo.com");
        update(&mut s, "f1", Update::Saved { result: Err("Compartilhar: HTTP 403: Sharing is restricted".into()), added: true });
        let Some(Dialog::Share(sh)) = &s.dialog else { panic!() };
        assert!(!sh.busy && sh.error.as_deref() == Some("Compartilhar: HTTP 403: Sharing is restricted"));
        assert_eq!(sh.loaded(), Some(&before));
        assert_eq!(s.name_edit.text, "ana@exemplo.com", "the e-mail stays to fix");

        // An answer for another item is dropped.
        update(&mut s, "other", Update::Loaded(Err("x".into())));
        let Some(Dialog::Share(sh)) = &s.dialog else { panic!() };
        assert_eq!(sh.loaded(), Some(&before));

        update(&mut s, "f1", Update::Saved { result: Ok(sharing(true, true)), added: true });
        let Some(Dialog::Share(sh)) = &s.dialog else { panic!() };
        assert!(sh.error.is_none() && sh.loaded().unwrap().anyone().is_some());
        assert_eq!(s.name_edit.text, "");
    }
}

#[cfg(test)]
mod quota_tests {
    use crate::ui::quota_label;
    use openexplorer_gdrive::Quota;

    #[test]
    fn the_status_bar_says_whats_free_of_the_plan() {
        let q = |limit, usage| Quota { limit, usage, in_drive: 0, in_trash: 0 };
        assert_eq!(quota_label(&q(Some(16_106_127_360), 2_898_000_000)), "12,3 GB livres de 15 GB");
        assert_eq!(quota_label(&q(Some(5_497_558_138_880), 1_507_019_203_121)), "3,6 TB livres de 5 TB");
        assert_eq!(quota_label(&q(Some(1_649_267_441_664), 0)), "1,5 TB livres de 1,5 TB");
        assert_eq!(quota_label(&q(None, 734_003_200)), "700,0 MB usados · Ilimitado");
    }
}
