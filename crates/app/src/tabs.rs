//! Per-pane browser-style tabs and the "+" new-tab picker (quick local folders,
//! registered cloud accounts & servers, and "Registrar conta").
//!
//! Each side (`p` in `0..2`) keeps its currently active tab's [`Pane`] live in
//! `State::panes[p]` so every existing operation, shortcut, drag/drop and listing
//! handler works on `s.panes[p]` unchanged. Inactive tabs hold their own [`Pane`]
//! (preserving location, entries, back/forward history, selection and sort) here.
//! When `active` is `None`, the "+" new-tab picker is shown for that pane and all
//! open tabs live in `items`.

use std::sync::atomic::Ordering;

use openexplorer_i18n::t;
use rune::Icon;

use crate::icons;
use crate::model::{Location, Pane};
use crate::servers::Provider;
use crate::sysicons::IconKey;
use crate::State;

/// One open tab inside a pane.
pub struct TabSlot {
    pub id: u64,
    /// `None` while this tab is active (its `Pane` lives in `s.panes[p]`).
    /// `Some(pane)` while this tab is inactive or while the "+" picker is active.
    pub pane: Option<Pane>,
    /// The search box text saved when leaving this tab.
    pub search: String,
    /// What that text last searched (see `State::searched`), so coming back doesn't search
    /// again, and leaving doesn't search the next tab with this text.
    pub searched: String,
    /// Selected Google Drive search scope for this tab.
    pub search_scope: crate::model::DriveSearchScope,
    /// The name given to this tab (Rename tab), shown instead of its folder's wherever it goes,
    /// until cleared. Kept while the app is open: tabs aren't saved between runs.
    pub name: Option<String>,
}

impl TabSlot {
    fn new(id: u64, pane: Option<Pane>, search_scope: crate::model::DriveSearchScope) -> Self {
        Self { id, pane, search: String::new(), searched: String::new(), search_scope, name: None }
    }
}

/// A tab closed in this window, which Ctrl+Shift+T (Reopen closed tab) opens again: its folder,
/// its name and where it was. Its history and search don't come back.
pub struct ClosedTab {
    pub loc: Location,
    pub name: Option<String>,
    pub at: usize,
}

/// How many closed tabs Reopen closed tab keeps, newest last.
const CLOSED_KEPT: usize = 20;

/// A tab being dragged along its strip or to another pane's: an arrangement of the window, never
/// a drag of files (nothing leaves the app, nothing is copied).
pub struct TabDrag {
    pub from: usize,
    pub id: u64,
    /// How far the pointer went since the press, in points.
    pub dx: f32,
    pub dy: f32,
    /// Past the slop: a press that didn't go that far is a click.
    pub moved: bool,
    /// Where the tab would land if let go now: a pane and its place in that pane's strip,
    /// counted without the tab itself.
    pub to: Option<(usize, usize)>,
    /// The tabs' and strips' places as the press began, so the tab's own movement and its
    /// neighbours' sliding don't move the marks it's measured against.
    pub rects: std::collections::HashMap<(usize, u64), [f32; 4]>,
    pub strips: [[f32; 4]; crate::layout::MAX_PANES],
    /// Each strip's "+", whose right edge is where the strip's free room starts.
    pub pluses: [[f32; 4]; crate::layout::MAX_PANES],
    /// In file explorer mode, the title bar's ends the tab never covers: the window's buttons
    /// on the leading side (macOS) and Visualizar, ⋯ and the window's buttons on the trailing
    /// side. Empty (zero width) otherwise.
    pub keep_clear: [[f32; 4]; 2],
}

/// How far above or below a strip a dragged tab still lands in it, in points.
const STRIP_SLACK: f32 = 14.0;

impl TabDrag {
    /// The dragged tab's centre now.
    fn centre(&self) -> Option<[f32; 2]> {
        let r = self.rects.get(&(self.from, self.id))?;
        Some([r[0] + r[2] / 2.0 + self.dx, r[1] + r[3] / 2.0 + self.dy])
    }

    /// Where the tab lands if let go now, in the first `shown` panes' strips: the pane whose
    /// strip its centre is over, and how many of that strip's other tabs are left of it.
    pub fn landing(&self, tabs: &[PaneTabs], shown: usize) -> Option<(usize, usize)> {
        let [x, y] = self.centre()?;
        (0..shown.min(tabs.len())).find_map(|q| {
            let [left, top, w, h] = self.strips[q];
            let over = w > 0.0 && x >= left && x <= left + w && y >= top - STRIP_SLACK && y <= top + h + STRIP_SLACK;
            over.then(|| {
                let before = tabs[q]
                    .items
                    .iter()
                    .filter(|t| !(q == self.from && t.id == self.id))
                    .filter(|t| self.rects.get(&(q, t.id)).is_some_and(|r| r[0] + r[2] / 2.0 < x))
                    .count();
                (q, before)
            })
        })
    }

    /// The room the tab makes in pane `p`'s strip, in points: its width in its own strip; in
    /// another's, no more than the strip has free after its "+", so nothing slides out of view
    /// (in the title bar a strip ends at the window's buttons).
    pub fn room(&self, p: usize) -> f32 {
        let w = self.rects.get(&(self.from, self.id)).map_or(0.0, |r| r[2]);
        if p == self.from {
            return w;
        }
        let (strip, plus) = (self.strips[p], self.pluses[p]);
        let free = strip[0] + strip[2] - (plus[0] + plus[2]);
        w.min(free.max(0.0))
    }

    /// Where the dragged tab shows now, `[x, y, w, h]` in window points: under the pointer,
    /// level with the strip it would land in, and never over the title bar's ends it keeps
    /// clear of (see `keep_clear`).
    pub fn ghost(&self) -> Option<[f32; 4]> {
        let r = *self.rects.get(&(self.from, self.id))?;
        let mut x = r[0] + self.dx;
        let y = match self.to {
            Some((q, _)) => self.strips[q][1] + self.strips[q][3] - r[3],
            None => r[1] + self.dy,
        };
        let beside = |c: [f32; 4]| c[2] > 0.0 && y < c[1] + c[3] && y + r[3] > c[1];
        let [lead, trail] = self.keep_clear;
        if beside(trail) {
            x = x.min(trail[0] - r[2]);
        }
        if beside(lead) {
            x = x.max(lead[0] + lead[2]);
        }
        Some([x, y, r[2], r[3]])
    }

    /// How far tab `id` of pane `p` slides aside to make room, in points: the dragged tab's
    /// width, toward where it left, for the tabs between its place and where it would land in
    /// its own strip; in another pane's strip, right by its `room`, for the tabs from where it
    /// would land.
    pub fn slide(&self, tabs: &PaneTabs, p: usize, id: u64) -> f32 {
        let Some((_, at)) = self.to.filter(|&(q, _)| q == p && self.moved) else { return 0.0 };
        let Some(i) = tabs.index_of(id) else { return 0.0 };
        let w = self.rects.get(&(self.from, self.id)).map_or(0.0, |r| r[2]);
        if p != self.from {
            return if i >= at { self.room(p) } else { 0.0 };
        }
        let Some(from) = tabs.index_of(self.id) else { return 0.0 };
        if from < i && i <= at {
            -w
        } else if at <= i && i < from {
            w
        } else {
            0.0
        }
    }
}

/// Lets go of the tab dragged in `drag`: moved where it landed, or copied there with Ctrl held
/// over another pane's strip; anywhere else it stays where it was.
pub fn drop_tab(s: &mut State, drag: TabDrag, copy: bool) {
    let Some((to, at)) = drag.to.filter(|_| drag.moved) else { return };
    let Some(idx) = s.tabs[drag.from].index_of(drag.id) else { return };
    if copy && to != drag.from {
        let loc = s.tabs[drag.from].location_of(&s.panes[drag.from], idx).clone();
        let name = s.tabs[drag.from].items[idx].name.clone();
        open_tab_at(s, to, loc, at);
        if let Some(i) = s.tabs[to].active {
            s.tabs[to].items[i].name = name;
        }
    } else {
        move_tab_to_pane(s, drag.from, idx, to, at);
    }
}

/// State of the "+" new-tab picker inside a pane.
pub struct PickerState {
    pub filter: Option<Provider>,
    pub filter_open: bool,
    pub search: rune::TextEdit,
    pub accounts_open: bool,
}

impl Default for PickerState {
    fn default() -> Self {
        Self {
            filter: None,
            filter_open: false,
            search: rune::TextEdit::new(""),
            accounts_open: true,
        }
    }
}

/// All tabs belonging to one side (left = 0, right = 1).
pub struct PaneTabs {
    pub items: Vec<TabSlot>,
    /// Index into `items` of the active explorer tab, or `None` when the "+"
    /// new-tab picker is active.
    pub active: Option<usize>,
    /// The tab that was active right before opening the "+" picker, so Escape
    /// can return to it if it still exists.
    pub last_active: Option<usize>,
    pub picker: PickerState,
    next_id: u64,
}

impl PaneTabs {
    /// Starts with a single active tab whose `Pane` lives in `s.panes[p]`.
    pub fn initial() -> Self {
        Self {
            items: vec![TabSlot::new(1, None, crate::model::DriveSearchScope::Here)],
            active: Some(0),
            last_active: Some(0),
            picker: PickerState::default(),
            next_id: 2,
        }
    }

    pub fn is_picker(&self) -> bool {
        self.active.is_none()
    }

    fn alloc_id(&mut self) -> u64 {
        let id = self.next_id;
        self.next_id += 1;
        id
    }

    /// Where the tab `id` is in this pane's strip.
    pub fn index_of(&self, id: u64) -> Option<usize> {
        self.items.iter().position(|t| t.id == id)
    }

    /// The [`Location`] of tab `idx` in pane `p`.
    pub fn location_of<'a>(&'a self, live: &'a Pane, idx: usize) -> &'a Location {
        match self.items[idx].pane.as_ref() {
            Some(pane) => &pane.loc,
            None => &live.loc,
        }
    }
}

/// What a tab shows in the tab strip: optional Windows shell icon key, fallback vector icon,
/// and display label, derived from what is open in that tab.
pub fn tab_header(s: &State, loc: &Location) -> (Option<IconKey>, &'static Icon, String) {
    match loc {
        // A folder on the computer by its name and icon as the tree shows it ("Documentos",
        // "Disco Local (C:)"); a search by the folder it looks in.
        Location::Local(_) | Location::Found(_) => match crate::tree::node_of(s, loc) {
            Some(node) => (node.icon, node.fallback, node.label),
            None => (Some(IconKey::Computer), &icons::COMPUTER, t!("common.this_pc").into()),
        },
        Location::Computer => (Some(IconKey::Computer), &icons::COMPUTER, t!("common.this_pc").into()),
        Location::Mock(_) => (None, &icons::LAB, t!("common.simulated_drive").into()),
        Location::Drive { email, .. } => {
            let label = s
                .accounts
                .iter()
                .find(|a| a.email.eq_ignore_ascii_case(email))
                .map(|a| a.name.trim())
                .filter(|n| !n.is_empty())
                .unwrap_or(email.as_str())
                .to_string();
            (None, &icons::PROVIDER_GDRIVE, label)
        }
        Location::DriveSearch(_) => (None, &icons::PROVIDER_GDRIVE, t!("tabs.all_accounts").into()),
        // An encrypted folder by its name and padlock, wherever in it the tab is.
        Location::Server { server, .. } if crate::ui::is_encrypted(server) => (None, &icons::FOLDER_LOCK, server.name.clone()),
        Location::Server { server, .. } => {
            let provider = Provider::of_server(server);
            let label = match provider {
                Provider::OneDrive => s
                    .servers
                    .onedrive
                    .accounts
                    .iter()
                    .find(|a| a.id == server.user)
                    .map(|a| {
                        let n = a.name.trim();
                        if !n.is_empty() { n } else { a.email.as_str() }
                    })
                    .filter(|n| !n.is_empty())
                    .unwrap_or_else(|| if !server.name.trim().is_empty() { server.name.as_str() } else { "OneDrive" })
                    .to_string(),
                Provider::Dropbox => s
                    .servers
                    .dropbox_accounts
                    .iter()
                    .find(|a| a.email.eq_ignore_ascii_case(&server.user))
                    .map(|a| {
                        let n = a.name.trim();
                        if !n.is_empty() { n } else { a.email.as_str() }
                    })
                    .filter(|n| !n.is_empty())
                    .unwrap_or(if !server.user.is_empty() { server.user.as_str() } else { server.name.as_str() })
                    .to_string(),
                _ => {
                    if !server.name.trim().is_empty() {
                        server.name.clone()
                    } else if !server.user.is_empty() {
                        server.user.clone()
                    } else if !server.host.is_empty() {
                        server.host.clone()
                    } else {
                        provider.label().to_string()
                    }
                }
            };
            (None, provider.icon(), label)
        }
    }
}

/// Clears transient per-pane UI states (in-place rename, address edit, open filter menus)
/// before switching tabs on pane `p`.
fn reset_transient(s: &mut State, p: usize) {
    if s.renaming.as_ref().is_some_and(|(rp, _)| *rp == p) {
        s.renaming = None;
    }
    s.address[p] = None;
    s.search_scope_menu = None;
    s.tabs[p].picker.filter_open = false;
    s.live[p].fetch_add(1, Ordering::Relaxed);
}

/// Stashes the currently active `s.panes[p]` back into its `TabSlot`.
fn stash_active(s: &mut State, p: usize) {
    if let Some(cur) = s.tabs[p].active {
        let placeholder = Pane::new(Location::Mock(Vec::new()));
        let live = std::mem::replace(&mut s.panes[p], placeholder);
        let search = std::mem::take(&mut s.search[p].text);
        let searched = std::mem::take(&mut s.searched[p]);
        let search_scope = std::mem::take(&mut s.search_scope[p]);
        set_search(s, p, String::new(), String::new());
        if let Some(slot) = s.tabs[p].items.get_mut(cur) {
            slot.pane = Some(live);
            slot.search = search;
            slot.searched = searched;
            slot.search_scope = search_scope;
        }
        s.tabs[p].last_active = Some(cur);
        s.tabs[p].active = None;
    }
}

/// Puts `text` in pane `p`'s search box, with `searched` as what it last searched. Text already
/// searched starts nothing; text typed but not searched yet (the tab was left within the typing
/// pause) is due at once, and `poll` runs it at the start of the next frame.
fn set_search(s: &mut State, p: usize, text: String, searched: String) {
    let due = if text != searched { f64::MIN_POSITIVE } else { 0.0 };
    s.typed[p] = (text.clone(), due);
    s.searched[p] = searched;
    s.found_again[p] = 0.0;
    s.search[p] = rune::TextEdit::new(text);
}

/// Takes tab `idx`'s pane and search state into `s.panes[p]` and makes it the active tab.
fn bring_in(s: &mut State, p: usize, idx: usize) {
    let (pane, search, searched, search_scope) = {
        let slot = &mut s.tabs[p].items[idx];
        (slot.pane.take(), std::mem::take(&mut slot.search), std::mem::take(&mut slot.searched), slot.search_scope)
    };
    if let Some(pane) = pane {
        s.panes[p] = pane;
    }
    s.search_scope[p] = search_scope;
    set_search(s, p, search, searched);
    s.tabs[p].active = Some(idx);
    s.tabs[p].last_active = Some(idx);
    s.icons_for[p] = u64::MAX;
    // If the tab was still loading when left, kick off a fresh listing.
    // Este Computador lists the disks as they are now: some may have come or gone meanwhile.
    if s.panes[p].loading || s.panes[p].loc == Location::Computer {
        crate::list(s, p, false);
    }
    crate::tree::follow(s, p);
}

/// Switches pane `p` to the existing tab at `idx`.
pub fn select_tab(s: &mut State, p: usize, idx: usize) {
    s.active = p;
    if idx >= s.tabs[p].items.len() {
        return;
    }
    if s.tabs[p].active == Some(idx) {
        s.tabs[p].picker.filter_open = false;
        return;
    }
    reset_transient(s, p);
    stash_active(s, p);
    bring_in(s, p, idx);
    crate::sync_plugin_roots(s);
}

/// Opens the "+" new-tab picker on pane `p`.
pub fn open_picker(s: &mut State, p: usize) {
    s.active = p;
    if s.tabs[p].is_picker() {
        return;
    }
    reset_transient(s, p);
    stash_active(s, p);
    s.tabs[p].picker.filter_open = false;
    s.tabs[p].picker.search = rune::TextEdit::new("");
    crate::sync_plugin_roots(s);
}

/// Returns from the "+" picker to the previously active tab (if any).
pub fn cancel_picker(s: &mut State, p: usize) {
    if !s.tabs[p].is_picker() {
        return;
    }
    if let Some(idx) = s.tabs[p].last_active.filter(|&i| i < s.tabs[p].items.len()) {
        select_tab(s, p, idx);
    } else if !s.tabs[p].items.is_empty() {
        select_tab(s, p, 0);
    }
}

/// Opens `loc` in a brand-new tab on pane `p` and makes it active.
pub fn open_new_tab(s: &mut State, p: usize, loc: Location) {
    let at = s.tabs[p].items.len();
    open_tab_at(s, p, loc, at);
}

/// Opens `loc` in a brand-new tab at place `idx` of pane `p`'s strip and makes it active.
fn open_tab_at(s: &mut State, p: usize, loc: Location, idx: usize) {
    s.active = p;
    reset_transient(s, p);
    stash_active(s, p);
    let id = s.tabs[p].alloc_id();
    let idx = idx.min(s.tabs[p].items.len());
    let scope = match &loc {
        Location::DriveSearch(_) => crate::model::DriveSearchScope::AllAccounts,
        Location::Drive { space: crate::model::Space::Search(q), path, .. } if path.is_empty() => {
            if q.within == openexplorer_gdrive::search::Within::Everything {
                crate::model::DriveSearchScope::Account
            } else {
                crate::model::DriveSearchScope::Here
            }
        }
        _ => crate::model::DriveSearchScope::Here,
    };
    s.tabs[p].items.insert(idx, TabSlot::new(id, None, scope));
    s.tabs[p].active = Some(idx);
    s.tabs[p].last_active = Some(idx);
    s.tabs[p].picker.filter_open = false;
    s.tabs[p].picker.search = rune::TextEdit::new("");
    s.panes[p] = Pane::new(loc);
    s.search_scope[p] = scope;
    set_search(s, p, String::new(), String::new());
    s.icons_for[p] = u64::MAX;
    crate::list(s, p, false);
    crate::tree::follow(s, p);
    crate::sync_plugin_roots(s);
}

/// Opens `loc` in a new tab after pane `p`'s others, staying on the tab in view: a folder's
/// middle click, as in Explorer. It lists once brought in, as a tab left loading does.
pub fn open_tab_behind(s: &mut State, p: usize, loc: Location) {
    let id = s.tabs[p].alloc_id();
    let mut pane = Pane::new(loc);
    pane.loading = true;
    s.tabs[p].items.push(TabSlot::new(id, Some(pane), crate::model::DriveSearchScope::Here));
}

/// Goes `by` tabs along pane `p`'s, round from the last to the first (Ctrl+Tab, Ctrl+Shift+Tab).
/// From the "+" picker, forward goes to the first tab and back to the last.
pub fn step_tab(s: &mut State, p: usize, by: isize) {
    let n = s.tabs[p].items.len();
    if n == 0 {
        return;
    }
    let to = match s.tabs[p].active {
        Some(i) => (i as isize + by).rem_euclid(n as isize) as usize,
        None if by > 0 => 0,
        None => n - 1,
    };
    select_tab(s, p, to);
}

/// Closes tab `idx` on pane `p`, which Reopen closed tab can bring back.
/// If it was the last tab, the pane switches to the "+" new-tab picker.
pub fn close_tab(s: &mut State, p: usize, idx: usize) {
    s.active = p;
    let Some(slot) = take_tab(s, p, idx) else { return };
    let Some(pane) = slot.pane else { return };
    s.closed_tabs.push(ClosedTab { loc: pane.loc, name: slot.name, at: idx });
    if s.closed_tabs.len() > CLOSED_KEPT {
        s.closed_tabs.remove(0);
    }
}

/// Takes tab `idx` out of pane `p`'s strip, its pane with it, as closing it does: the next tab
/// comes into view, or the "+" picker when it was the last.
fn take_tab(s: &mut State, p: usize, idx: usize) -> Option<TabSlot> {
    if idx >= s.tabs[p].items.len() {
        return None;
    }
    let was_active = s.tabs[p].active == Some(idx);
    if was_active {
        reset_transient(s, p);
        stash_active(s, p);
        let slot = s.tabs[p].items.remove(idx);
        if s.tabs[p].items.is_empty() {
            s.tabs[p].last_active = None;
            s.search_scope[p] = crate::model::DriveSearchScope::Here;
            crate::sync_plugin_roots(s);
            return Some(slot);
        }
        let next = idx.min(s.tabs[p].items.len() - 1);
        bring_in(s, p, next);
        crate::sync_plugin_roots(s);
        Some(slot)
    } else {
        let slot = s.tabs[p].items.remove(idx);
        if let Some(active) = s.tabs[p].active
            && idx < active
        {
            s.tabs[p].active = Some(active - 1);
        }
        if let Some(last) = s.tabs[p].last_active {
            if last == idx {
                s.tabs[p].last_active = s.tabs[p].items.len().checked_sub(1).map(|m| idx.min(m));
            } else if idx < last {
                s.tabs[p].last_active = Some(last - 1);
            }
        }
        Some(slot)
    }
}

/// Moves pane `p`'s tab `from` to place `to` of the same strip (counted once it's out of its
/// own), the tab in view staying in view.
pub fn move_tab(s: &mut State, p: usize, from: usize, to: usize) {
    let tabs = &mut s.tabs[p];
    if from >= tabs.items.len() {
        return;
    }
    let to = to.min(tabs.items.len() - 1);
    if from == to {
        return;
    }
    let id = |tabs: &PaneTabs, i: Option<usize>| i.and_then(|i| tabs.items.get(i)).map(|t| t.id);
    let (active, last) = (id(tabs, tabs.active), id(tabs, tabs.last_active));
    let slot = tabs.items.remove(from);
    tabs.items.insert(to, slot);
    tabs.active = active.and_then(|id| tabs.index_of(id));
    tabs.last_active = last.and_then(|id| tabs.index_of(id));
}

/// Moves pane `from`'s tab `idx` to place `at` of pane `to`'s strip, where it comes into view
/// with its folder, history, search and name, as Explorer moves a tab between windows. Pane
/// `from` shows its next tab, or the "+" picker when that was its last. The same pane is
/// [`move_tab`].
pub fn move_tab_to_pane(s: &mut State, from: usize, idx: usize, to: usize, at: usize) {
    if from == to {
        return move_tab(s, from, idx, at);
    }
    let Some(mut slot) = take_tab(s, from, idx) else { return };
    // Ids count per pane: the tab takes one of its new pane's.
    slot.id = s.tabs[to].alloc_id();
    s.active = to;
    reset_transient(s, to);
    stash_active(s, to);
    let at = at.min(s.tabs[to].items.len());
    s.tabs[to].items.insert(at, slot);
    bring_in(s, to, at);
    crate::sync_plugin_roots(s);
}

/// Opens tab `idx`'s folder again in a new tab right after it, with its name, and shows it, as
/// Explorer's Duplicate tab. It starts with no history.
pub fn duplicate_tab(s: &mut State, p: usize, idx: usize) {
    if idx >= s.tabs[p].items.len() {
        return;
    }
    let loc = s.tabs[p].location_of(&s.panes[p], idx).clone();
    let name = s.tabs[p].items[idx].name.clone();
    open_tab_at(s, p, loc, idx + 1);
    if let Some(slot) = s.tabs[p].items.get_mut(idx + 1) {
        slot.name = name;
    }
}

/// Which of pane `p`'s tabs Close other tabs, Close tabs to the left and Close tabs to the right
/// close, from tab `idx`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Others {
    All,
    Left,
    Right,
}

/// Closes pane `p`'s tabs but `idx` on the side `which` says, leaving tab `idx` in view. Each
/// can be reopened, the nearest first.
pub fn close_others(s: &mut State, p: usize, idx: usize, which: Others) {
    let n = s.tabs[p].items.len();
    if idx >= n {
        return;
    }
    select_tab(s, p, idx);
    // From the far ends in, so the tabs next to the kept one are the last closed, the first
    // back, each where it was.
    let (left, right) = match which {
        Others::All => (idx, n - idx - 1),
        Others::Left => (idx, 0),
        Others::Right => (0, n - idx - 1),
    };
    for _ in 0..left {
        close_tab(s, p, 0);
    }
    let keep = idx - left;
    for i in (keep + 1..keep + 1 + right).rev() {
        close_tab(s, p, i);
    }
}

/// Ctrl+Shift+T: the tab closed last in this window opens again in pane `p`, where it was in
/// the strip, with its name.
pub fn reopen_closed(s: &mut State, p: usize) {
    let Some(closed) = s.closed_tabs.pop() else { return };
    open_tab_at(s, p, closed.loc, closed.at);
    if let Some(i) = s.tabs[p].active {
        s.tabs[p].items[i].name = closed.name;
    }
}

/// Turns tab `id` of pane `p`'s name into a field (Rename tab, F2 after a press on the tab),
/// holding the name it shows, all selected.
pub fn start_rename(s: &mut State, p: usize, id: u64) {
    let Some(idx) = s.tabs[p].index_of(id) else { return };
    let label = match &s.tabs[p].items[idx].name {
        Some(name) => name.clone(),
        None => tab_header(s, s.tabs[p].location_of(&s.panes[p], idx)).2,
    };
    s.tab_menu = None;
    let mut edit = rune::TextEdit::new(label.clone());
    edit.set_selection(0, label.len());
    s.tab_rename = Some((p, id, edit));
}

/// Enter in the tab's name field, or a press outside it: the tab takes the name typed.
pub fn commit_rename(s: &mut State) {
    let Some((p, id, edit)) = s.tab_rename.take() else { return };
    // The folder's own name, left as it was, gives the tab no name of its own.
    let Some(idx) = s.tabs[p].index_of(id) else { return };
    let own = tab_header(s, s.tabs[p].location_of(&s.panes[p], idx)).2;
    let typed = edit.text.trim();
    if s.tabs[p].items[idx].name.is_none() && typed == own {
        return;
    }
    rename_tab(s, p, idx, typed);
}

/// Gives pane `p`'s tab `idx` the name `name`, shown instead of its folder's; an empty one
/// (only spaces) clears it, and the tab shows its folder's name again.
pub fn rename_tab(s: &mut State, p: usize, idx: usize, name: &str) {
    if let Some(slot) = s.tabs[p].items.get_mut(idx) {
        let name = name.trim();
        slot.name = (!name.is_empty()).then(|| name.to_string());
    }
}

/// Closes the currently active tab on pane `p` (for `Ctrl+W`).
pub fn close_active_tab(s: &mut State, p: usize) {
    if let Some(idx) = s.tabs[p].active {
        close_tab(s, p, idx);
    }
}

/// Cleans up inactive tabs whose location or history references a removed account or server.
pub fn purge_locations(s: &mut State, gone: impl Fn(&Location) -> bool, fallback: &Location) {
    for p in 0..crate::layout::MAX_PANES {
        for slot in &mut s.tabs[p].items {
            if let Some(pane) = &mut slot.pane {
                pane.back.retain(|l| !gone(l));
                pane.forward.retain(|l| !gone(l));
                if gone(&pane.loc) {
                    pane.go(fallback.clone());
                    pane.loading = true;
                }
            }
        }
    }
    s.closed_tabs.retain(|c| !gone(&c.loc));
}

/// Where `loc` goes when folder `from` is renamed to `to`, or deleted (`to` is `None`: up to the
/// folder `from` was in). `None` when `loc` isn't `from` or a folder inside it.
pub fn moved(loc: &Location, from: &Location, to: Option<&Location>) -> Option<Location> {
    match (loc, from) {
        (Location::Local(at), Location::Local(f)) => {
            let rest = at.strip_prefix(f).ok()?;
            match to {
                Some(Location::Local(t)) => Some(Location::Local(t.join(rest))),
                Some(_) => None,
                None => Some(Location::Local(f.parent()?.to_path_buf())),
            }
        }
        (Location::Server { server, path, find: None }, Location::Server { server: fs, path: fp, .. }) if !fp.is_empty() && server.id == fs.id && path.starts_with(fp) => match to {
            Some(Location::Server { path: tp, .. }) => Some(Location::Server { server: server.clone(), path: tp.iter().chain(&path[fp.len()..]).cloned().collect(), find: None }),
            Some(_) => None,
            None => Some(Location::Server { server: server.clone(), path: fp[..fp.len() - 1].to_vec(), find: None }),
        },
        // Drive's folders by id: a renamed one keeps its id and changes its name.
        (Location::Drive { email, space, path }, Location::Drive { email: fe, space: fs, path: fp })
            if !fp.is_empty() && email == fe && space == fs && fp.len() <= path.len() && path.iter().zip(fp).all(|(a, b)| a.0 == b.0) =>
        {
            match to {
                Some(Location::Drive { path: tp, .. }) => Some(Location::Drive { email: email.clone(), space: space.clone(), path: tp.iter().chain(&path[fp.len()..]).cloned().collect() }),
                Some(_) => None,
                None => Some(Location::Drive { email: email.clone(), space: space.clone(), path: fp[..fp.len() - 1].to_vec() }),
            }
        }
        _ => None,
    }
}

/// Whether a pane or a tab shows folder `from` or a folder inside it.
pub fn any_inside(s: &State, from: &Location) -> bool {
    let inside = |pane: &Pane| pane.back.iter().chain(&pane.forward).chain([&pane.loc]).any(|l| moved(l, from, None).is_some());
    (0..crate::layout::MAX_PANES).any(|p| (!s.tabs[p].is_picker() && inside(&s.panes[p])) || s.tabs[p].items.iter().filter_map(|slot| slot.pane.as_ref()).any(inside))
}

/// Voltar's and Avançar's steps inside folder `from` follow it to `to`, or go when it's
/// deleted (`to` is `None`), so neither leads to a folder that's gone.
fn remap_history(pane: &mut Pane, from: &Location, to: Option<&Location>) {
    for steps in [&mut pane.back, &mut pane.forward] {
        match to {
            Some(_) => {
                for l in steps.iter_mut() {
                    if let Some(new) = moved(l, from, to) {
                        *l = new;
                    }
                }
            }
            None => steps.retain(|l| moved(l, from, None).is_none()),
        }
    }
}

/// Moves the panes and tabs inside folder `from` to where [`moved`] says, and their history
/// with them, so none shows or goes back to a folder that was renamed or deleted.
pub fn repoint(s: &mut State, from: &Location, to: Option<&Location>) {
    for p in 0..crate::layout::MAX_PANES {
        remap_history(&mut s.panes[p], from, to);
        for pane in s.tabs[p].items.iter_mut().filter_map(|slot| slot.pane.as_mut()) {
            remap_history(pane, from, to);
        }
        if !s.tabs[p].is_picker()
            && let Some(loc) = moved(&s.panes[p].loc, from, to)
        {
            if s.renaming.as_ref().is_some_and(|(rp, _)| *rp == p) {
                s.renaming = None;
            }
            s.panes[p].go(loc);
            crate::list(s, p, false);
            crate::tree::follow(s, p);
        }
        for slot in &mut s.tabs[p].items {
            if let Some(pane) = &mut slot.pane
                && let Some(loc) = moved(&pane.loc, from, to)
            {
                pane.go(loc);
                pane.loading = true;
            }
        }
    }
    for closed in &mut s.closed_tabs {
        if let Some(loc) = moved(&closed.loc, from, to) {
            closed.loc = loc;
        }
    }
    crate::sync_plugin_roots(s);
}

/// Tabs left showing a folder in `reload`, which an operation changed, list it again when
/// they come back.
pub fn changed(s: &mut State, reload: &[Location]) {
    for slot in s.tabs.iter_mut().flat_map(|t| t.items.iter_mut()) {
        if let Some(pane) = &mut slot.pane
            && reload.contains(&pane.loc)
        {
            pane.loading = true;
        }
    }
}

/// Closes any open provider filter dropdown in the "+" picker.
pub fn close_picker_filter(s: &mut State) {
    for p in 0..crate::layout::MAX_PANES {
        s.tabs[p].picker.filter_open = false;
    }
}

/// Default local location when clicking "Este Computador" in the "+" picker.
pub fn computer_location(s: &State) -> Location {
    s.places
        .desktop
        .as_ref()
        .map_or_else(Location::home, |(dir, _)| Location::Local(dir.clone()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn open_switch_and_close_tabs_preserves_state() {
        let mut s = State::placeholder();
        let home_a = Location::Mock(vec!["A".into()]);
        let home_b = Location::Mock(vec!["B".into()]);
        s.panes[0] = Pane::new(home_a.clone());
        s.tabs[0] = PaneTabs::initial();

        // Opening picker stashes tab 0 and marks picker active.
        open_picker(&mut s, 0);
        assert!(s.tabs[0].is_picker());
        assert_eq!(s.tabs[0].items.len(), 1);
        assert_eq!(s.tabs[0].items[0].pane.as_ref().unwrap().loc, home_a);

        // Opening a new tab creates tab 1 and activates it.
        open_new_tab(&mut s, 0, home_b.clone());
        assert!(!s.tabs[0].is_picker());
        assert_eq!(s.tabs[0].active, Some(1));
        assert_eq!(s.tabs[0].items.len(), 2);
        assert_eq!(s.panes[0].loc, home_b);

        // Switching back to tab 0 restores home_a and stashes home_b.
        select_tab(&mut s, 0, 0);
        assert_eq!(s.tabs[0].active, Some(0));
        assert_eq!(s.panes[0].loc, home_a);
        assert_eq!(s.tabs[0].items[1].pane.as_ref().unwrap().loc, home_b);

        // Closing active tab 0 activates tab 1 (now index 0).
        close_tab(&mut s, 0, 0);
        assert_eq!(s.tabs[0].active, Some(0));
        assert_eq!(s.tabs[0].items.len(), 1);
        assert_eq!(s.panes[0].loc, home_b);

        // Closing the last tab enters the "+" picker with 0 tabs.
        close_tab(&mut s, 0, 0);
        assert!(s.tabs[0].is_picker());
        assert!(s.tabs[0].items.is_empty());
    }

    #[test]
    fn closing_inactive_tab_updates_active_index() {
        let mut s = State::placeholder();
        s.panes[0] = Pane::new(Location::Mock(vec!["0".into()]));
        s.tabs[0] = PaneTabs::initial();
        open_new_tab(&mut s, 0, Location::Mock(vec!["1".into()]));
        open_new_tab(&mut s, 0, Location::Mock(vec!["2".into()]));
        assert_eq!(s.tabs[0].active, Some(2));

        // Close tab 0 (before active): active shifts from 2 to 1.
        close_tab(&mut s, 0, 0);
        assert_eq!(s.tabs[0].active, Some(1));
        assert_eq!(s.panes[0].loc, Location::Mock(vec!["2".into()]));
    }

    #[test]
    fn a_tab_keeps_its_search_and_switching_starts_none() {
        let mut s = State::placeholder();
        s.panes[0] = Pane::new(Location::Mock(vec!["A".into()]));
        s.tabs[0] = PaneTabs::initial();
        s.search[0] = rune::TextEdit::new("fotos");
        s.typed[0] = ("fotos".into(), 0.0);
        s.searched[0] = "fotos".into();
        open_new_tab(&mut s, 0, Location::Mock(vec!["B".into()]));
        // The new tab's box is empty and already seen: nothing waits to search there.
        assert_eq!(s.search[0].text, "");
        assert_eq!(s.typed[0], (String::new(), 0.0));
        assert_eq!(s.searched[0], "");
        select_tab(&mut s, 0, 0);
        assert_eq!(s.search[0].text, "fotos");
        assert_eq!(s.typed[0], ("fotos".to_string(), 0.0));
        assert_eq!(s.searched[0], "fotos");

        // Text typed and left within the typing pause is searched once its tab is back.
        s.search[0] = rune::TextEdit::new("fotos 2024");
        select_tab(&mut s, 0, 1);
        assert_eq!(s.typed[0], (String::new(), 0.0));
        select_tab(&mut s, 0, 0);
        assert_eq!(s.search[0].text, "fotos 2024");
        assert_eq!(s.searched[0], "fotos");
        assert!(s.typed[0].0 == "fotos 2024" && s.typed[0].1 > 0.0, "due at once: {:?}", s.typed[0]);
    }

    fn mock(name: &str) -> Location {
        Location::Mock(vec![name.into()])
    }

    /// Pane 0 with tabs A, B, C (ids 1, 2, 3) and B in view; pane 1 with tab D (id 1).
    fn three_tabs() -> State {
        let mut s = State::placeholder();
        s.tabs = std::array::from_fn(|_| PaneTabs::initial());
        s.panes[0] = Pane::new(mock("A"));
        s.panes[1] = Pane::new(mock("D"));
        open_new_tab(&mut s, 0, mock("B"));
        open_new_tab(&mut s, 0, mock("C"));
        select_tab(&mut s, 0, 1);
        s
    }

    fn order(s: &State, p: usize) -> Vec<Location> {
        (0..s.tabs[p].items.len()).map(|i| s.tabs[p].location_of(&s.panes[p], i).clone()).collect()
    }

    #[test]
    fn a_tab_moved_along_its_strip_keeps_the_one_in_view() {
        // The tab in view after, at and before the one moved; and the "+" picker showing.
        for (from, to, want) in [(0, 2, ["B", "C", "A"]), (1, 0, ["B", "A", "C"]), (2, 0, ["C", "A", "B"]), (1, 2, ["A", "C", "B"])] {
            let mut s = three_tabs();
            move_tab(&mut s, 0, from, to);
            assert_eq!(order(&s, 0), want.map(mock), "{from} to {to}");
            assert_eq!(s.panes[0].loc, mock("B"), "{from} to {to}: B stays in view");
            assert_eq!(s.tabs[0].location_of(&s.panes[0], s.tabs[0].active.unwrap()), &mock("B"));
        }
        let mut s = three_tabs();
        open_picker(&mut s, 0);
        move_tab(&mut s, 0, 1, 0);
        assert!(s.tabs[0].is_picker());
        // Esc goes back to B, wherever it is now.
        cancel_picker(&mut s, 0);
        assert_eq!(s.panes[0].loc, mock("B"));
        assert_eq!(s.tabs[0].active, Some(0));
    }

    #[test]
    fn a_tab_moved_to_another_pane_takes_its_folder_and_name() {
        let mut s = three_tabs();
        rename_tab(&mut s, 0, 1, "Relatórios");
        s.panes[0].back = vec![mock("Antes")];
        move_tab_to_pane(&mut s, 0, 1, 1, 0);
        assert_eq!(order(&s, 0), [mock("A"), mock("C")]);
        assert_eq!(order(&s, 1), [mock("B"), mock("D")]);
        assert_eq!((s.active, s.tabs[1].active), (1, Some(0)));
        let moved = &s.tabs[1].items[0];
        assert_eq!(moved.name.as_deref(), Some("Relatórios"));
        assert_eq!((s.panes[1].loc.clone(), s.panes[1].back.clone()), (mock("B"), vec![mock("Antes")]), "its history comes along");
        // Ids count per pane: it took a new one there.
        assert_ne!(moved.id, s.tabs[1].items[1].id);
        // The left pane shows its next tab.
        assert_eq!(s.panes[0].loc, mock("C"));
        // A pane's last tab moved away leaves it on the "+" picker.
        move_tab_to_pane(&mut s, 1, 1, 0, 2);
        move_tab_to_pane(&mut s, 1, 0, 0, 0);
        assert!(s.tabs[1].is_picker() && s.tabs[1].items.is_empty());
        assert_eq!(order(&s, 0), [mock("B"), mock("A"), mock("C"), mock("D")]);
        assert_eq!(s.panes[0].loc, mock("B"));
    }

    #[test]
    fn duplicate_close_others_and_reopen() {
        let mut s = three_tabs();
        rename_tab(&mut s, 0, 0, "Início");
        duplicate_tab(&mut s, 0, 0);
        assert_eq!(order(&s, 0), [mock("A"), mock("A"), mock("B"), mock("C")]);
        assert_eq!((s.tabs[0].active, s.tabs[0].items[1].name.as_deref()), (Some(1), Some("Início")));

        let mut s = three_tabs();
        close_others(&mut s, 0, 1, Others::Right);
        assert_eq!(order(&s, 0), [mock("A"), mock("B")]);
        close_others(&mut s, 0, 1, Others::Left);
        assert_eq!(order(&s, 0), [mock("B")]);
        // Each comes back where it was, the last closed first.
        reopen_closed(&mut s, 0);
        assert_eq!(order(&s, 0), [mock("A"), mock("B")]);
        assert_eq!(s.panes[0].loc, mock("A"));
        reopen_closed(&mut s, 0);
        assert_eq!(order(&s, 0), [mock("A"), mock("B"), mock("C")]);
        reopen_closed(&mut s, 0);
        assert_eq!(order(&s, 0).len(), 3, "nothing more to reopen");

        // Close other tabs keeps the one right-clicked, in view, though another was.
        let mut s = three_tabs();
        rename_tab(&mut s, 0, 2, "Fim");
        close_others(&mut s, 0, 2, Others::All);
        assert_eq!((order(&s, 0), s.panes[0].loc.clone()), (vec![mock("C")], mock("C")));
        close_tab(&mut s, 0, 0);
        reopen_closed(&mut s, 0);
        assert_eq!(s.tabs[0].items[0].name.as_deref(), Some("Fim"), "a reopened tab keeps its name");
    }

    #[test]
    fn a_tab_keeps_its_name_until_cleared() {
        let mut s = three_tabs();
        let id = s.tabs[0].items[1].id;
        start_rename(&mut s, 0, id);
        // The field starts on the folder's own name; left as it is, the tab takes no name.
        let shown = tab_header(&s, &s.panes[0].loc).2;
        assert_eq!(s.tab_rename.as_ref().map(|r| r.2.text.clone()), Some(shown));
        commit_rename(&mut s);
        assert_eq!((s.tab_rename.is_none(), s.tabs[0].items[1].name.clone()), (true, None));

        start_rename(&mut s, 0, id);
        s.tab_rename.as_mut().unwrap().2 = rune::TextEdit::new("  Relatórios ");
        commit_rename(&mut s);
        assert_eq!(s.tabs[0].items[1].name.as_deref(), Some("Relatórios"));
        // Kept wherever the tab goes, and when it's left and back.
        s.panes[0].go(mock("Outra"));
        select_tab(&mut s, 0, 0);
        select_tab(&mut s, 0, 1);
        assert_eq!(s.tabs[0].items[1].name.as_deref(), Some("Relatórios"));
        // Cleared by an empty name.
        start_rename(&mut s, 0, id);
        assert_eq!(s.tab_rename.as_ref().map(|r| r.2.text.as_str()), Some("Relatórios"));
        s.tab_rename.as_mut().unwrap().2 = rune::TextEdit::new(" ");
        commit_rename(&mut s);
        assert_eq!(s.tabs[0].items[1].name, None);
    }

    #[test]
    fn a_dragged_tab_lands_by_its_centre() {
        let s = three_tabs();
        // Tabs 100 wide from x 0 in pane 0's strip (y 0..30), pane 1's from x 600.
        let mut rects = std::collections::HashMap::new();
        for (i, t) in s.tabs[0].items.iter().enumerate() {
            rects.insert((0, t.id), [i as f32 * 100.0, 0.0, 100.0, 30.0]);
        }
        rects.insert((1, s.tabs[1].items[0].id), [600.0, 0.0, 100.0, 30.0]);
        let mut strips = [[0.0; 4]; crate::layout::MAX_PANES];
        strips[0] = [0.0, 0.0, 500.0, 30.0];
        strips[1] = [600.0, 0.0, 500.0, 30.0];
        let c = s.tabs[0].items[2].id;
        let drag = |dx: f32, dy: f32| TabDrag { from: 0, id: c, dx, dy, moved: true, to: None, rects: rects.clone(), strips, pluses: [[0.0; 4]; crate::layout::MAX_PANES], keep_clear: [[0.0; 4]; 2] };
        // C's centre is at 250: left past B's (150) it goes before B, past A's (50) first.
        assert_eq!(drag(-60.0, 0.0).landing(&s.tabs, 2), Some((0, 2)));
        assert_eq!(drag(-110.0, 0.0).landing(&s.tabs, 2), Some((0, 1)));
        assert_eq!(drag(-210.0, 4.0).landing(&s.tabs, 2), Some((0, 0)));
        // Over pane 1's strip, before or after its tab; a pane not shown takes nothing.
        assert_eq!(drag(380.0, 0.0).landing(&s.tabs, 2), Some((1, 0)));
        assert_eq!(drag(480.0, 10.0).landing(&s.tabs, 2), Some((1, 1)));
        assert_eq!(drag(480.0, 0.0).landing(&s.tabs, 1), None);
        // Well below the strips: nowhere.
        assert_eq!(drag(-110.0, 80.0).landing(&s.tabs, 2), None);

        // While C would go first, A and B slide one tab right; B alone when it goes before B.
        let mut d = drag(-210.0, 0.0);
        d.to = d.landing(&s.tabs, 2);
        let slides: Vec<f32> = s.tabs[0].items.iter().map(|t| d.slide(&s.tabs[0], 0, t.id)).collect();
        assert_eq!(slides, [100.0, 100.0, 0.0]);
        let mut d = drag(-110.0, 0.0);
        d.to = d.landing(&s.tabs, 2);
        let slides: Vec<f32> = s.tabs[0].items.iter().map(|t| d.slide(&s.tabs[0], 0, t.id)).collect();
        assert_eq!(slides, [0.0, 100.0, 0.0]);
        // Over another pane, nothing slides here; there, its tabs from where it lands slide right.
        let mut d = drag(380.0, 0.0);
        d.to = d.landing(&s.tabs, 2);
        assert!(s.tabs[0].items.iter().all(|t| d.slide(&s.tabs[0], 0, t.id) == 0.0));
        assert_eq!(d.slide(&s.tabs[1], 1, s.tabs[1].items[0].id), 100.0);
        let mut after = drag(480.0, 0.0);
        after.to = after.landing(&s.tabs, 2);
        assert_eq!(after.slide(&s.tabs[1], 1, s.tabs[1].items[0].id), 0.0);

        // Let go: moved there; with Ctrl over another pane, a copy, the tab staying.
        let mut s2 = three_tabs();
        drop_tab(&mut s2, d, false);
        assert_eq!((order(&s2, 0).len(), order(&s2, 1)), (2, vec![mock("C"), mock("D")]));
        let mut s3 = three_tabs();
        let mut d = drag(480.0, 0.0);
        d.to = d.landing(&s3.tabs, 2);
        drop_tab(&mut s3, d, true);
        assert_eq!((order(&s3, 0), order(&s3, 1)), (vec![mock("A"), mock("B"), mock("C")], vec![mock("D"), mock("C")]));
        // A press that never moved moves nothing.
        let mut s4 = three_tabs();
        let mut d = drag(-210.0, 0.0);
        d.to = d.landing(&s4.tabs, 2);
        d.moved = false;
        drop_tab(&mut s4, d, false);
        assert_eq!(order(&s4, 0), [mock("A"), mock("B"), mock("C")]);
    }

    #[test]
    fn panes_and_tabs_follow_a_folder_renamed_or_deleted() {
        let local = |p: &str| Location::Local(crate::test_path(p));
        let from = local("Fotos");
        assert_eq!(moved(&local("Fotos/2024"), &from, Some(&local("Imagens"))), Some(local("Imagens/2024")));
        assert_eq!(moved(&local("Fotos"), &from, None), Some(local("")));
        assert_eq!(moved(&local("Fotos 2"), &from, None), None);
        let drive = |path: &[(&str, &str)]| Location::Drive {
            email: "a@b".into(),
            space: crate::model::Space::MyDrive,
            path: path.iter().map(|(id, name)| (id.to_string(), name.to_string())).collect(),
        };
        let from = drive(&[("1", "Fotos")]);
        let inside = drive(&[("1", "Fotos"), ("2", "2024")]);
        assert_eq!(moved(&inside, &from, Some(&drive(&[("1", "Imagens")]))), Some(drive(&[("1", "Imagens"), ("2", "2024")])));
        assert_eq!(moved(&inside, &from, None), Some(drive(&[])));
        assert_eq!(moved(&drive(&[("3", "Fotos")]), &from, None), None);

        // A tab left in the folder, and the other pane in it, both move.
        let mut s = State::placeholder();
        s.tabs = std::array::from_fn(|_| PaneTabs::initial());
        s.panes[0] = Pane::new(local("Fotos/2024"));
        s.panes[0].back = vec![local(""), local("Fotos")];
        open_new_tab(&mut s, 0, Location::Mock(Vec::new()));
        s.panes[1] = Pane::new(local("Fotos"));
        assert!(any_inside(&s, &local("Fotos")));
        assert!(!any_inside(&s, &local("Outra")));
        repoint(&mut s, &local("Fotos"), Some(&local("Imagens")));
        let left = s.tabs[0].items[0].pane.as_ref().unwrap();
        assert_eq!(left.loc, local("Imagens/2024"));
        // Voltar follows the rename too.
        assert_eq!(left.back, vec![local(""), local("Imagens")]);
        assert_eq!(s.panes[1].loc, local("Imagens"));
        assert_eq!(s.panes[0].loc, Location::Mock(Vec::new()));

        // A folder only Voltar or Avançar leads to counts, and is dropped when deleted.
        s.panes[1] = Pane::new(local("Outra"));
        s.panes[1].back = vec![local(""), local("Imagens/2024")];
        s.panes[1].forward = vec![local("Imagens")];
        assert!(any_inside(&s, &local("Imagens/2024")));
        repoint(&mut s, &local("Imagens"), None);
        assert_eq!(s.panes[1].loc, local("Outra"));
        assert_eq!(s.panes[1].back, vec![local("")]);
        assert!(s.panes[1].forward.is_empty());
        let left = s.tabs[0].items[0].pane.as_ref().unwrap();
        assert_eq!((left.loc.clone(), left.back.clone()), (local(""), vec![local("")]));
    }
}
