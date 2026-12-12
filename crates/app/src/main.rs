//! Open Explorer: two panes side by side, each showing the local disk, a simulated drive or a
//! connected Google Drive account.
//!
//! Drive calls block, so they run on background threads that send a [`Msg`] back and wake the
//! window; `poll` applies it.

// A release build opens as a window alone on Windows, with no console behind it; a debug build
// keeps the console, for what it prints.
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod accounts;
mod actions;
mod address;
mod anim;
mod autoscroll;
mod b2;
mod batch_rename;
mod cache;
mod caches;
mod cli;
mod conflict;
mod downloads;
mod dropbox;
mod encrypted;
#[cfg(windows)]
mod dragout;
#[cfg(windows)]
mod dragwheel;
mod finder;
mod history;
mod icons;
mod keyboard;
mod keystore;
mod lasso;
mod layout;
mod licenses;
mod media_rename;
mod mega;
mod model;
mod mounts;
mod network;
mod onedrive;
mod ops;
mod settings;
mod showcase;
mod sharing;
mod places;
mod plugin_catalog;
mod plugins;
mod power;
mod preview;
mod preview_pdf;
mod preview_text;
mod relay;
mod rule_editor;
mod rules_meta;
mod rules_rename;
mod rules_script;
mod rules_ui;
mod scrollbars;
mod servers;
mod services;
mod sync;
mod sync_ui;
mod sysicons;
mod tabs;
mod tasks;
mod tasks_os;
mod tasks_ui;
mod tips;
mod telegram;
mod transfers;
mod tray;
mod tree;
mod undo;
mod updater;
mod uploads;
mod ui;
mod watch;
mod window_place;
mod work;

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::time::SystemTime;

use openexplorer_gdrive::store::{self, StoredAccount};
use openexplorer_gdrive::{ClientConfig, Drive, DriveFile, Quota, oauth};
use openexplorer_i18n::{t, tr};
use rune::{AppSpec, DragItem, Key, KeyEvent, LiveRegion, Mods, Tx, Waker};

use layout::{MAX_PANES, PICKER_PANE};
use model::{Entry, Location, MockDrive, Pane, SortCol, Space};

const ROW_H: f32 = 22.0;

enum Msg {
    /// Part of a folder listing. `at`, on a Drive listing's last part: where in the change log
    /// it's valid (see [`cache::Pos`]).
    Listed { pane: usize, request: u64, part: Part, result: Result<Vec<Entry>, String>, at: Option<cache::Pos> },
    /// The change log proved the cached listing pane `pane` shows still stands: no need to read
    /// the folder again. It's kept as `listing`, valid at its new position.
    Unchanged { pane: usize, request: u64, listing: cache::Listing },
    LoggedIn { pane: usize, attempt: u64, result: Result<(StoredAccount, Arc<Drive>), String> },
    /// An account a background job had to open, for `poll` to keep (see [`AccountRef::open`]).
    Opened { email: String, drive: Arc<Drive> },
    /// The folders of tree node `id`, read on a thread or from Drive.
    /// `hidden`: the Exibir arquivos ocultos the folders were read with, where it matters.
    TreeKids { id: tree::NodeId, hidden: Option<bool>, result: Result<Vec<tree::Node>, String> },
    /// The Adicionar servidor dialog's login check `attempt` ended; `secret` is the password to
    /// keep with the server (`None`: the one stored).
    ServerChecked { attempt: u64, result: Result<openexplorer_remote::Server, openexplorer_remote::Refusal>, secret: Option<String> },
    /// Computers for Rede; `done` once the network search ended.
    Servers { found: Vec<String>, done: bool },
    /// The system says a disk was mounted or removed (see [`mounts::watch`]).
    DrivesMoved,
    /// The disks' names, as the system shows them (see [`mounts::names`]).
    DriveNames(Vec<(PathBuf, String)>),
    /// A disk's size and free space, or `None` when it didn't say (see [`tree::read_space`]).
    DiskSpace(PathBuf, Option<mounts::DiskSpace>),
    /// A file operation finished: reload the panes showing `reload`, and say how it went.
    Done { reload: Vec<Location>, result: Result<String, String> },
    /// A Drive job moved, copied, replaced or renamed one item, as Google just answered: the panes
    /// showing those folders, and the listings kept of them, take it at once (see [`placed`]).
    Placed(Box<actions::Placed>),
    /// A Drive job's folders, every change of which the panes took as it happened (see
    /// [`placed`]): the [`Msg::Done`] that follows doesn't read them again.
    Settled(Vec<Location>),
    /// Something Propriedades number `id` was waiting for.
    Prop { id: u64, update: actions::PropUpdate },
    /// Windows' icon for a file type, a folder or a drive.
    Icon { key: sysicons::IconKey, rgba: Option<sysicons::IconBitmaps> },
    /// A transfer worker hit an existing destination item and is waiting for the user's choice.
    Conflict(Box<conflict::Prompt>),
    /// A community plugin requested a local move confirmation dialog.
    PluginMove(Box<plugins::MovePrompt>),
    /// An account's storage, for the status bar.
    Quota { email: String, result: Result<Quota, String> },
    /// What changed in `email`'s Drive since it was last asked (see [`watch`]).
    Changes { email: String, result: Result<watch::Fetched, String> },
    /// Something the Compartilhar dialog for Drive item `item` was waiting for.
    Share { item: String, update: sharing::Update },
    /// What Copiar link found out about an item's access.
    Link(sharing::LinkAnswer),
    /// The answer of a search of the computer for pane `pane`.
    Found { pane: usize, request: u64, result: Result<Vec<Entry>, String>, info: finder::Info },
    /// Where pane `pane` goes (Mostrar na pasta, the address), looked up when it had made
    /// `moves` moves (see [`model::Pane::moves`]).
    Reached { pane: usize, moves: u64, result: Result<address::Reached, String> },
    /// An action that can be undone ended, or an undo did (see [`undo::arrived`]).
    Undo(undo::Answer),
    /// The mouse wheel turned during a drag of files over a pane, 120 a notch, positive away
    /// from the user (see `dragwheel`).
    #[cfg(windows)]
    DragWheel { delta: i32 },
    /// Something background work on a MEGA account brought back.
    Mega(mega::Answer),
    Dropbox(dropbox::Answer),
    /// Something background work on a B2 key brought back.
    B2(b2::Answer),
    /// Something background work on a OneDrive account brought back.
    OneDrive(onedrive::Answer),
    /// Something background work on a Telegram account brought back.
    Telegram(telegram::Answer),
    /// Something background work on an encrypted folder brought back.
    Encrypted(encrypted::Answer),
    /// What the caches take, measured or cleared for Opções › Cache.
    Caches(caches::Answer),
    /// Background progress or result from folder synchronization.
    Sync(sync::Answer),
    /// Executar agora on a scheduled task (see [`tasks::run_now`]).
    RunTask { id: String },
    /// Parar on a scheduled task's run under way (see [`tasks::stop`]).
    StopTask { id: String },
    /// Progress or the end of a scheduled task's run.
    Task(tasks::Answer),
    /// Background TMDB / TVDB search, episode list or poster cover for batch rename.
    Media(media_rename::Answer),
    /// What the system said of opening the app at login, after Abrir com o sistema changed
    /// (`error` when the change failed) or as the app started.
    LoginItem { status: rune::LoginItemStatus, error: Option<String> },
    /// Installing the search service ended: search again in the panes `reload` shows.
    Installed { reload: Vec<Location>, result: Result<String, String> },
    /// A drag of Drive items `ids` out of pane `from` ended.
    #[cfg(windows)]
    DragEnded { from: usize, ids: Vec<String>, ended: dragout::Ended },
    /// A drag of Drive or server items moved over the main window to `at` (window points), or
    /// off it (`None`): what's under it scrolls with the wheel and near the edges.
    #[cfg(windows)]
    DriveDragAt { at: Option<(f32, f32)> },
    /// Built-in updater check, download progress or completion.
    Update(updater::Answer),
    /// Remote plugin catalog fetch or verified plugin install finished.
    PluginCatalog(plugin_catalog::Answer),
    /// Host navigate / open request emitted by `@openexplorer.navigate` or `@openexplorer.open`.
    PluginAction(Box<plugins::PluginAction>),
    /// Shared drive id -> name map learned when listing or searching a Drive account.
    /// An account's shared drives by id: their names, and what its role lets it do there.
    SharedDrives { email: String, names: HashMap<String, String>, roles: HashMap<String, openexplorer_gdrive::DriveCapabilities> },
    /// Partial account failures during a multi-account Google Drive search.
    DriveSearchWarnings { pane: usize, request: u64, warnings: Vec<(String, String)> },
    /// The bytes of image number `seq` for the preview (see [`preview::arrived`]), or why not.
    Preview { seq: u64, result: Result<Vec<u8>, String> },
    /// Text file number `seq` for the preview, read and ready (see [`preview::arrived_doc`]),
    /// or why not.
    PreviewDoc { seq: u64, result: Result<preview_text::Doc, String> },
    /// What PDF number `seq`'s thread brought for the preview: its pages, or one drawn (see
    /// [`preview::arrived_pdf`]).
    PreviewPdf { seq: u64, got: preview_pdf::Got },
}

/// Which part of a listing a [`Msg::Listed`] is.
#[derive(Clone, Copy, PartialEq)]
enum Part {
    /// A listing saved by an earlier run, shown while the fresh one loads.
    Cached,
    /// Fresh entries. `first` replaces what the pane shows, later pages add to it; `more` says
    /// another page is on its way.
    Page { first: bool, more: bool },
}

impl Part {
    const WHOLE: Part = Part::Page { first: true, more: false };
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum MainTab {
    #[default]
    Explore,
    Accounts,
    Sync,
    Tasks,
}

struct State {
    main_tab: MainTab,
    view_menu_open: bool,
    /// The title bar's ⋯ menu (Opções › Experimental › File explorer mode) is open.
    more_menu_open: bool,
    /// Which pane's view-mode dropdown menu is currently open, if any.
    view_mode_menu: Option<usize>,
    /// Which pane's Drive search scope dropdown is currently open, if any.
    search_scope_menu: Option<usize>,
    /// Selected Drive search scope per pane.
    search_scope: [model::DriveSearchScope; MAX_PANES],
    /// Partial account errors for a multi-account Drive search, per pane.
    drive_search_warnings: [Vec<(String, String)>; MAX_PANES],
    /// Cached shared drive `id -> name` per connected Google Drive account.
    shared_drive_names: HashMap<String, HashMap<String, String>>,
    /// What each account's role lets it do in each of its shared drives, for copies and moves
    /// between accounts done on Google's side (see `actions::drive_acting`).
    shared_drive_roles: HashMap<String, HashMap<String, openexplorer_gdrive::DriveCapabilities>>,
    /// Number of columns per pane in icon-grid view modes (updated from viewport width).
    grid_cols: [usize; MAX_PANES],
    /// Number of rows per column in multi-column List view mode (updated from viewport height).
    list_rows: [usize; MAX_PANES],
    accounts_filter: Option<servers::Provider>,
    /// The account card under the pointer in Contas, which shows its edit and remove buttons.
    accounts_hovered: Option<String>,
    accounts_search: rune::TextEdit,
    sync: sync::SyncState,
    /// Agendar: the scheduled tasks and the editor of one. Boxed: its fields' states are large,
    /// and the state is moved on the stack.
    tasks: Box<tasks_ui::TasksUi>,
    panes: [Pane; MAX_PANES],
    tabs: [tabs::PaneTabs; MAX_PANES],
    /// Whether each pane's left folder tree is shown.
    show_tree: [bool; MAX_PANES],
    /// The context menu: the pane it was opened in and where.
    menu: Option<(usize, rune::PointerPress)>,
    /// The tree's right-click menu: pane, node, whether it's open, whether it's empty, and where.
    tree_menu: Option<(usize, tree::Node, bool, bool, rune::PointerPress)>,
    /// Folders being renamed that a pane or a tab is in: the folder they're in, the folder and
    /// its new place. When the rename's reload of that folder comes back done, the panes and
    /// tabs inside move with it.
    renamed: Vec<(Location, Location, Location)>,
    /// A rectangle selection being dragged out in a file list.
    lasso: Option<lasso::Lasso>,
    /// Where each pane's file list viewport is and how far it's scrolled, for the rectangle
    /// selection and the menu the keyboard opens.
    views: [lasso::Viewport; MAX_PANES],
    /// Folders whose panes already show a Drive job's every change ([`Msg::Settled`]), until
    /// that job's [`Msg::Done`].
    settled: Vec<Location>,
    /// Folders a pane was still reading when a Drive job's change arrived ([`Msg::Placed`]):
    /// that reading may predate the change, so the next [`Msg::Done`] reads them again.
    relist: Vec<Location>,
    /// Where each pane is in the window, in points: a drag of Drive or server items, which
    /// Rune's drop routing doesn't see, is let go over the one it lands in.
    #[cfg_attr(not(windows), allow(dead_code))]
    pane_rects: [[f32; 4]; MAX_PANES],
    /// Smooth Ctrl+wheel / pinch zoom state for each pane's file list.
    zoom: [anim::ZoomState; MAX_PANES],
    /// Gliding keyboard selection highlight for each pane.
    kbd_sel: [anim::KeyboardSel; MAX_PANES],
    /// Fading marquee/lasso rectangle after mouse release.
    lasso_fade: Option<anim::LassoFade>,
    /// Smooth row reorder glide when sorting a pane's file list.
    row_reorder: [anim::RowReorder; MAX_PANES],
    /// Active header column drag-to-reorder state.
    col_drag: Option<anim::ColDrag>,
    /// A tab being dragged along its strip or to another pane's (see `tabs::TabDrag`).
    tab_drag: Option<tabs::TabDrag>,
    /// Where each pane's tabs and tab strip are, by pane and tab id, as their strips last laid
    /// out: what a dragged tab is measured against.
    tab_rects: HashMap<(usize, u64), [f32; 4]>,
    strip_rects: [[f32; 4]; MAX_PANES],
    /// Each strip's "+", and in file explorer mode the title bar's ends a dragged tab keeps
    /// clear of (see `tabs::TabDrag`). Only a drag reads them.
    plus_rects: [[f32; 4]; MAX_PANES],
    title_clear: [[f32; 4]; 2],
    /// Tabs closed in this window, newest last, for Reopen closed tab (Ctrl+Shift+T).
    closed_tabs: Vec<tabs::ClosedTab>,
    /// A tab's right-click menu: its pane, its id and where it opened.
    tab_menu: Option<(usize, u64, rune::PointerPress)>,
    /// The tab whose name is being typed (Rename tab): its pane, its id and the field.
    tab_rename: Option<(usize, u64, rune::TextEdit)>,
    /// The tab pressed last, until a press in its pane's list or tree: F2 then renames it, not
    /// the selected file.
    tab_armed: Option<(usize, u64)>,
    dialog: Option<actions::Dialog>,
    /// The window was asked to close while transfers ran: Fechar o Open Explorer? shows over
    /// everything, the dialog under it untouched (see [`actions::close_requested`]).
    quit_asked: bool,
    /// The question came from quitting the whole app (macOS: ⌘Q, Encerrar in the Dock, logging
    /// out), not from closing the window: Fechar mesmo assim then quits it.
    quit_app: bool,
    /// Linux: a menu Rune asks for (a text field's Recortar, Copiar, Colar), drawn in the window
    /// as the system draws none there.
    popup: Option<rune::PopupMenuRequest>,
    /// The same for the account window (Registrar conta), which shares this state.
    account_popup: Option<rune::PopupMenuRequest>,
    /// The window opened with the Acrylic background (Opções > Experimental): its page and the
    /// panes' folder trees show the material. Set at start, as the window's transparency is.
    acrylic: bool,
    /// Transfer conflict prompts waiting for the active dialog to close.
    conflict_waiting: std::collections::VecDeque<conflict::Prompt>,
    /// Plugin move confirmations waiting for the active dialog to close.
    plugin_move_waiting: std::collections::VecDeque<plugins::MovePrompt>,
    /// The name typed in Renomear or Nova pasta, or the e-mail typed in Compartilhar.
    name_edit: rune::TextEdit,
    /// The item being renamed in place, and its pane.
    renaming: Option<(usize, Entry)>,
    /// Each pane's search field.
    search: [rune::TextEdit; MAX_PANES],
    /// Each pane's path bar while it's a field to type an address in.
    address: [Option<rune::TextEdit>; MAX_PANES],
    /// The addresses reached and searches run, which ↑ and ↓ bring back in those fields.
    history: history::History,
    /// The path bar's right-click menu: the pane it was opened in and where.
    address_menu: Option<(usize, rune::PointerPress)>,
    /// The address field's right-click menu while it is edited (Recortar, Copiar, Colar…): the
    /// pane and where. The field stays open while it shows.
    address_field_menu: Option<(usize, rune::PointerPress)>,
    /// Each local pane's field as last seen, and when it may be searched: typing searches the
    /// computer once the keys stop for a moment.
    typed: [(String, f64); MAX_PANES],
    /// The words each pane last searched the computer for.
    searched: [String; MAX_PANES],
    /// What the index said with each pane's search results.
    found: [Option<finder::Info>; MAX_PANES],
    /// The search service is being installed.
    installing_finder: bool,
    /// When each pane's search of the computer is asked again, while a disk is still being read
    /// or the service is starting (0: not).
    found_again: [f64; MAX_PANES],
    /// Counts Propriedades dialogs, to tell their background answers apart.
    props_seq: u64,
    /// What Copiar or Recortar picked up.
    clip: Option<actions::Clip>,
    /// What Desfazer can take back, and Refazer do again.
    undo: undo::History,
    /// Each pane's tree width, which its splitter changes.
    layout: layout::Layout,
    /// The disks "Este Computador" lists, read at start and again when the system says one
    /// was mounted or removed, or the window gets the focus back.
    local_drives: Vec<(PathBuf, model::DriveKind)>,
    /// The disks' names as the system shows them ("AltMount (\\server) (X:)"), read in the
    /// background; a disk not in it shows by its kind (see [`mounts::names`]).
    drive_names: HashMap<PathBuf, String>,
    /// A names job runs, and another is due once it ends (see [`tree::read_drive_names`]).
    names_asking: bool,
    names_again: bool,
    /// Each disk's size and free space, read in the background (see [`tree::read_space`]); a
    /// disk not in it shows an empty bar.
    disk_space: HashMap<PathBuf, mounts::DiskSpace>,
    /// The disks whose space is being read: one at a time each, so a network disk whose server
    /// doesn't answer holds one thread, never more.
    space_asking: HashSet<PathBuf>,
    /// The cloud accounts the user left out of Este Computador's Clouds.
    drives_shown: tree::DrivesShown,
    /// The desktop and the user's folders, read at start.
    places: places::Places,
    /// What each pane's tree has open, and the folders read for it.
    tree: tree::Tree,
    /// Each pane's current listing request, bumped by every load: `poll` drops answers for an
    /// older one, and the listing thread stops fetching pages once the pane has moved on.
    live: [Arc<AtomicU64>; MAX_PANES],
    cache: cache::Cache,
    mock: MockDrive,
    accounts: Vec<StoredAccount>,
    /// The FTP, SFTP and WebDAV servers added.
    servers: servers::Servers,
    /// Connected accounts by e-mail, made on first use.
    drives: HashMap<String, Arc<Drive>>,
    /// Each account's storage, asked for when its pane first opens and again after changes
    /// there: `None` while the first answer is on its way, or when it failed.
    quotas: HashMap<String, Option<Quota>>,
    /// Each account's place in its Drive change log, which keeps the panes current.
    watch: HashMap<String, watch::Watch>,
    /// The login waiting for the browser, numbered from `logins`. Clicking again starts a new
    /// one; an older attempt's error is then dropped, its success still kept.
    login: Option<u64>,
    logins: u64,
    active: usize,
    /// The start of a name typed in a list, to reach it.
    typeahead: keyboard::Typeahead,
    /// How many rows each pane's list shows, for Page Up and Page Down (0 before its layout).
    page_rows: [usize; MAX_PANES],
    /// The pane a drag started in and the files it carried, so a drop back on the same pane
    /// is ignored (the drop can arrive after the drag's end).
    last_drag: Option<(usize, Vec<PathBuf>)>,
    /// Files dragged out of a pane that another program may still take away (Explorer moves what
    /// it takes itself, often after the drag ended, and says nothing moved): the pane, the files
    /// and until when they're looked for. Nothing here watches a folder, so the pane is read
    /// again once one is gone.
    drag_left: Option<(usize, Vec<PathBuf>, f64)>,
    /// The reason a pane gave the status bar for refusing a drag over it, taken back as the drag
    /// leaves.
    drop_note: Option<String>,
    /// The folder row a file drag is over and would land in, lit as a pane is when the drag
    /// is over its folder.
    drop_row: Option<DropRow>,
    /// The folder row under a drag's pointer after the list or tree last scrolled under it (see
    /// `drag_scrolled`).
    drag_under: Option<DropRow>,
    /// A drag of Drive or server items under way: the map its pointer reads, shared with the
    /// drag's loop and made again when what the panes show changes (see `refresh_drive_map`).
    drive_map: std::rc::Rc<std::cell::RefCell<Option<DriveMap>>>,
    /// A drag of files over a pane, which scrolls its list or tree near their edges, and where
    /// each pane's list and tree are and how far they've scrolled.
    autoscroll: Option<autoscroll::Drag>,
    edges: [autoscroll::Pane; MAX_PANES],
    /// Sleep, wake and the screen lock, as the system tells them (see `power.rs`).
    power: power::Power,
    /// What the last action said ("Copiado: 3 itens.", an error...), shown for a few seconds
    /// in a notice at the bottom right.
    status: String,
    /// The message the notice was last started for, and when it goes (app clock, seconds).
    status_seen: String,
    status_until: f64,
    /// The error `status` shows, when it shows one: a screen reader says it at once rather
    /// than when it's idle. Kept as the text, so a later message isn't taken for an error.
    status_alert: String,
    /// The app clock at the last frame.
    now: f64,
    temp: PathBuf,
    inbox: Receiver<Msg>,
    outbox: Sender<Msg>,
    waker: Option<Waker>,
    /// What the user picked in Opções.
    settings: settings::Settings,
    /// Shared concurrency caps across all upload and download batches.
    upload_slots: Arc<work::Slots>,
    download_slots: Arc<work::Slots>,
    /// Copies and moves under way, each with its bar.
    transfers: Vec<transfers::Transfer>,
    /// The transfer queue's right-click menu: the row it was opened on, and where.
    transfer_menu: Option<(Option<Arc<ops::Progress>>, rune::PointerPress)>,
    /// How many rows were still waiting or running at the last frame.
    transfers_live: usize,
    /// The looks the transfer queue was last built with: while they stay, its live values
    /// are enough (see [`transfers::refresh`]).
    queue_looks: Vec<transfers::Look>,
    /// The queue's foot, as live values.
    queue_totals: transfers::Totals,
    /// Windows' own icons, as Explorer shows them.
    icons: sysicons::SysIcons,
    /// Remote TMDB / TVDB poster covers decoded asynchronously for batch rename.
    posters: media_rename::PosterStore,
    /// The listing version each pane's icons were last asked for.
    icons_for: [u64; MAX_PANES],
    /// When the local folders the panes show are next checked for changes (see
    /// [`local_changed`]).
    local_check_at: f64,
    /// State of the independent "Registrar conta" window when open.
    account_form: Option<Box<servers::Form>>,
    account_win: Option<rune::AppHandle<State>>,
    main_win: Option<rune::AppHandle<State>>,
    tray: Option<rune::Tray>,
    /// What the system last said of opening the app at login (Opções › Geral › Abrir com o
    /// sistema); None before it answers.
    login_item: Option<rune::LoginItemStatus>,
    /// The last change of Abrir com o sistema failed (why is in the log).
    login_item_error: bool,
    account_dirty: bool,
    /// Whether the account window was last asked to show (and not closed since).
    account_shown: bool,
    /// Closes asked by [`State::close_account_form`] whose `on_close` hasn't run yet: that
    /// `on_close` leaves alone a form opened again in between.
    account_closes: u32,
    /// Whether the account window's title says Editar conta (`Some(true)`) or Registrar conta.
    account_titled: Option<bool>,
    main_dirty: bool,
    account_synced_font: Option<settings::TextFont>,
    account_synced_render: Option<settings::TextRender>,
    account_synced_wheel: Option<settings::WheelScroll>,
    /// State of the independent "Renomear em massa" window when open.
    batch_rename: Option<Box<batch_rename::BatchRename>>,
    batch_rename_win: Option<rune::AppHandle<State>>,
    batch_rename_dirty: bool,
    batch_rename_shown: bool,
    batch_rename_closes: u32,
    batch_rename_synced_font: Option<settings::TextFont>,
    batch_rename_synced_render: Option<settings::TextRender>,
    batch_rename_synced_wheel: Option<settings::WheelScroll>,
    rule_editor_win: Option<rune::AppHandle<State>>,
    rule_editor_dirty: bool,
    rule_editor_shown: bool,
    rule_editor_place_on_open: bool,
    rule_editor_closes: u32,
    rule_editor_synced_font: Option<settings::TextFont>,
    rule_editor_synced_render: Option<settings::TextRender>,
    rule_editor_synced_wheel: Option<settings::WheelScroll>,
    /// Sincronizar's Procurar pasta window, which shows pane [`layout::PICKER_PANE`].
    picker_win: Option<rune::AppHandle<State>>,
    picker_dirty: bool,
    picker_shown: bool,
    picker_place_on_open: bool,
    picker_closes: u32,
    picker_synced_font: Option<settings::TextFont>,
    picker_synced_render: Option<settings::TextRender>,
    picker_synced_wheel: Option<settings::WheelScroll>,
    /// The title Procurar pasta's window was given, which names the side it chooses for.
    picker_title: Option<&'static str>,
    /// The main window's active pane, given back when Procurar pasta's stops being the active one.
    main_active: usize,
    /// `dialog` was opened from Procurar pasta's window, which draws it.
    dialog_in_picker: bool,
    is_placeholder: bool,
    /// Built-in updater state (latest release, download progress, staged file).
    updater: updater::UpdateState,
    /// The image preview, open with Space on an image (see [`preview`]).
    preview: Option<preview::Lightbox>,
    /// Its zoom, which Rune's preview reads and changes.
    preview_zoom: rune_kit::ImageZoom,
    /// What every preview shares: the decoder and which image was asked for last.
    previews: preview::Previews,
    /// Opções' Licenças de terceiros, open over it (see [`licenses`]).
    licenses: Option<licenses::Licenses>,
    /// Loaded community JS plugins (`plugins/<id>/init.js`).
    plugins: plugins::Plugins,
    plugin_catalog: plugin_catalog::CatalogStore,
}

/// Receipt or error passed via `--update-receipt` / `--update-error` on relaunch after an update.
static STARTUP_UPDATE_NOTICE: std::sync::Mutex<Option<Result<String, String>>> = std::sync::Mutex::new(None);

/// A release's body as GitHub serves it, for the `update-available` scene: part of 0.7.0's
/// changelog, then the list GitHub adds, which the update window leaves out.
const SCENE_RELEASE_BODY: &str = "Open Explorer 0.7.0 adds folder sync and batch rename, and drag and drop now works like Windows Explorer.

### Before you update

- On Windows, if your user name has letters like ã, é or ç, the automatic update from 0.6.0 or older fails. Download the 0.7.0 installer from this release's page and run it once; your settings and accounts stay. From then on, updates install on their own.

### Folder sync

- New Sync tab: compare two folders and make them match.
- Each side can be a folder on your computer, in a cloud or on a server.
- Mirror one side, sync both ways, or set your own rules.

### Fixes

- Switching folders no longer shows the old folder fading out over the new one.
- Bug fixes and other minor improvements.

## What's Changed
* Merge folder synchronization by @orezraey in https://github.com/orezraey/OpenExplorer/pull/30

**Full Changelog**: https://github.com/orezraey/OpenExplorer/compare/v0.6.0...v0.7.0
";

/// Whether the main window was created for Mica (Opções, Experimental): only then can Windows
/// show it, and Opções says whether it did.
pub(crate) static STARTED_WITH_MICA: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
/// Whether Windows has shown Mica behind the main window at least once: then a moment without it
/// is a request still on its way, not a refusal.
pub(crate) static MICA_SEEN: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
/// Reiniciar (Opções): once the app has ended, it opens again (see `relaunch`).
pub(crate) static RESTART: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// The argument the system opens the app with at login (Opções › Geral › Abrir com o sistema).
pub(crate) const AUTOSTART: &str = "--autostart";
/// The system opened the app at login (`--autostart`): its tasks at login run once.
static AUTOSTARTED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
/// The app shows a scene (`--scene NAME`), also opened in a window: its sample data stands in for
/// the user's, so nothing runs their tasks, takes the tasks' lock or registers the app at login.
static IN_SCENE: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Whether the app shows a scene (see [`IN_SCENE`]).
pub(crate) fn in_scene() -> bool {
    IN_SCENE.load(Ordering::Relaxed)
}

/// The command line without [`AUTOSTART`], and whether it had it: Rune doesn't read it.
fn take_autostart(args: Vec<String>) -> (Vec<String>, bool) {
    let had = args.iter().any(|a| a == AUTOSTART);
    (args.into_iter().filter(|a| a != AUTOSTART).collect(), had)
}

/// The argument Ctrl+N opens another window of the app with, followed by the folder it shows
/// when that's one on this computer.
pub(crate) const NEW_WINDOW: &str = "--new-window";
/// This copy is a window Ctrl+N opened ([`NEW_WINDOW`]), on that folder if it had one: it is
/// another copy of the program, as opening it twice is, which leaves the first copy's own to
/// it: no tray icon, no update installed at its start (the installer would close the first
/// copy), its window's place not kept nor taken (it would land on the first window).
static NEW_WINDOW_AT: std::sync::OnceLock<Option<PathBuf>> = std::sync::OnceLock::new();

/// Whether this copy is a window Ctrl+N opened (see [`NEW_WINDOW_AT`]).
pub(crate) fn new_window() -> bool {
    NEW_WINDOW_AT.get().is_some()
}

/// A window opened by Ctrl+N: every pane on the folder it was opened on, the active pane kept
/// (switch() makes each pane the active one, and the last may not be shown).
fn open_panes_on(s: &mut State, dir: &std::path::Path) {
    let active = s.active;
    for p in (0..MAX_PANES).filter(|&p| p != PICKER_PANE) {
        switch(s, p, Location::Local(dir.to_path_buf()));
    }
    s.active = active;
}

/// The command line without [`NEW_WINDOW`] and the folder after it, and, when it had it, that
/// folder if it is one: Rune doesn't read them.
fn take_new_window(args: Vec<String>) -> (Vec<String>, Option<Option<PathBuf>>) {
    let Some(at) = args.iter().position(|a| a == NEW_WINDOW) else { return (args, None) };
    let mut rest = args;
    rest.remove(at);
    let folder = (at < rest.len() && !rest[at].starts_with("--")).then(|| PathBuf::from(rest.remove(at)));
    (rest, Some(folder.filter(|dir| dir.is_dir())))
}

/// What Ctrl+N starts this program with, for a window on `loc`: on the folder when it's one on
/// this computer whose name the command line can carry, else where the app starts.
fn new_window_args(loc: &Location) -> Vec<std::ffi::OsString> {
    let mut args = vec![NEW_WINDOW.into()];
    if let Location::Local(dir) = loc
        && dir.to_str().is_some_and(|d| !d.starts_with("--"))
    {
        args.push(dir.clone().into_os_string());
    }
    args
}

#[cfg(test)]
thread_local! {
    /// The windows Ctrl+N opened in a test, by their arguments: a test starts no program.
    static OPENED_WINDOWS: std::cell::RefCell<Vec<Vec<std::ffi::OsString>>> = const { std::cell::RefCell::new(Vec::new()) };
}

/// Ctrl+N: another window of the app on pane `p`'s folder, as Explorer's Ctrl+N opens one on
/// the folder in view (see [`NEW_WINDOW_AT`]). Couldn't it start, the window says why.
fn open_new_window(s: &mut State, p: usize) {
    let loc = s.panes[p].loc.clone();
    open_window_on(s, &loc);
}

/// Another window of the app on `loc` (Ctrl+N, a tab's Open in new window): on the folder when
/// it's one on this computer, else where the app starts.
pub(crate) fn open_window_on(s: &mut State, loc: &Location) {
    let args = new_window_args(loc);
    #[cfg(test)]
    let started: std::io::Result<()> = {
        OPENED_WINDOWS.with(|w| w.borrow_mut().push(args));
        Ok(())
    };
    #[cfg(not(test))]
    let started = std::env::current_exe().and_then(|exe| std::process::Command::new(exe).args(args).spawn()).map(drop);
    if let Err(e) = started {
        s.status = tr!("main.couldnt_open_a_new_window", error = e);
    }
}

/// Opens this same program again, with the same arguments, for Reiniciar. Called as the app ends,
/// after the caches are saved, so the new copy starts from them. Not as opened at login: the
/// window shows, and the tasks at login, which ran, don't run again. A window Ctrl+N opened comes
/// back as one, on its folder (see `NEW_WINDOW_AT`).
fn relaunch() {
    let args = std::env::args_os().skip(1).filter(|a| a != AUTOSTART);
    let started = std::env::current_exe().and_then(|exe| std::process::Command::new(exe).args(args).spawn());
    if let Err(e) = started {
        openexplorer_gdrive::log(&format!("erro: reiniciar o Open Explorer: {e}"));
    }
}

/// How long the window's background takes to fade in over Mica before Mica goes, in seconds:
/// longer than the colour spring takes to settle.
const MICA_FADE: f64 = 0.4;
thread_local! {
    /// When Mica, turned off in Opções, leaves the main window.
    static MICA_OFF_AT: std::cell::Cell<Option<f64>> = const { std::cell::Cell::new(None) };
    /// The material last asked for on the main window, so `poll` asks again only when Opções
    /// changes it.
    static MICA_ASKED: std::cell::Cell<Option<settings::Material>> = const { std::cell::Cell::new(None) };
}
static ACCOUNT_WAKER: std::sync::LazyLock<std::sync::Mutex<Option<Waker>>> = std::sync::LazyLock::new(|| std::sync::Mutex::new(None));
static BATCH_RENAME_WAKER: std::sync::LazyLock<std::sync::Mutex<Option<Waker>>> = std::sync::LazyLock::new(|| std::sync::Mutex::new(None));
static RULE_EDITOR_WAKER: std::sync::LazyLock<std::sync::Mutex<Option<Waker>>> = std::sync::LazyLock::new(|| std::sync::Mutex::new(None));

thread_local! {
    static SHARED_STATE: std::cell::RefCell<Option<State>> = const { std::cell::RefCell::new(None) };
    static PENDING_MAIN_FOCUS: std::cell::Cell<Option<bool>> = const { std::cell::Cell::new(None) };
    /// Sleep, wake, lock and user switch events that came before the window's state was made.
    static PENDING_POWER: std::cell::RefCell<Vec<rune::PowerEvent>> = const { std::cell::RefCell::new(Vec::new()) };
    static RULE_EDITOR_NATIVE: std::cell::RefCell<Option<rune::WindowHandle>> = const { std::cell::RefCell::new(None) };
    static RULE_EDITOR_LAST_SIZE: std::cell::Cell<Option<(u32, u32)>> = const { std::cell::Cell::new(None) };
    static PICKER_NATIVE: std::cell::RefCell<Option<rune::WindowHandle>> = const { std::cell::RefCell::new(None) };
    /// Procurar pasta's window size as last laid out, in points, kept as it closes.
    static PICKER_LAST_SIZE: std::cell::Cell<Option<[f32; 2]>> = const { std::cell::Cell::new(None) };
    /// Whether `State::dialog` was open as the turn started: one opened during a turn belongs to
    /// that turn's window (see [`note_dialog_host`]).
    static DIALOG_BEFORE_TURN: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Procurar pasta's window: choosing a folder for a scheduled task, or for a pair of Sincronizar.
fn picker_window_view(s: &State, cx: &mut rune::Cx<State>) -> rune::El {
    if s.tasks.browse.is_some() { tasks_ui::picker_window_view(s, cx) } else { sync_ui::picker_window_view(s, cx) }
}

fn picker_window_created(window: &rune::WindowHandle) {
    PICKER_NATIVE.with(|cell| *cell.borrow_mut() = Some(window.clone()));
}

fn picker_geometry_changed() {
    let Some(p) = PICKER_NATIVE.with(|cell| cell.borrow().as_ref().and_then(rune::WindowHandle::placement)) else { return };
    let size = if p.maximized || p.minimized {
        p.restore.map(|(_, s)| s)
    } else if p.full_screen {
        None
    } else {
        Some(p.content_size)
    };
    if let Some((pw, ph)) = size
        && pw > 0
        && ph > 0
        && p.scale > 0.0
    {
        let scale = p.scale as f32;
        PICKER_LAST_SIZE.with(|c| c.set(Some([(pw as f32 / scale).round(), (ph as f32 / scale).round()])));
    }
}

fn rule_editor_window_created(window: &rune::WindowHandle) {
    RULE_EDITOR_NATIVE.with(|cell| *cell.borrow_mut() = Some(window.clone()));
}

fn rule_editor_geometry_changed() {
    let Some(p) = RULE_EDITOR_NATIVE.with(|cell| cell.borrow().as_ref().and_then(rune::WindowHandle::placement)) else {
        return;
    };
    let size = if p.maximized || p.minimized {
        p.restore.map(|(_, s)| s)
    } else if p.full_screen {
        None
    } else {
        Some(p.content_size)
    };
    if let Some((pw, ph)) = size
        && pw > 0
        && ph > 0
        && p.scale > 0.0
    {
        let lw = (pw as f32 / p.scale as f32).round().max(700.0) as u32;
        let lh = (ph as f32 / p.scale as f32).round().max(440.0) as u32;
        RULE_EDITOR_LAST_SIZE.with(|c| c.set(Some((lw, lh))));
    }
}

impl State {
    /// Zero-IO stand-in swapped into the idle window host between turns (`App::turn_scope`).
    fn placeholder() -> State {
        let (outbox, inbox) = channel();
        let loc = Location::Mock(Vec::new());
        State {
            main_tab: MainTab::Explore,
            view_menu_open: false,
            more_menu_open: false,
            view_mode_menu: None,
            search_scope_menu: None,
            search_scope: [model::DriveSearchScope::Here; MAX_PANES],
            drive_search_warnings: Default::default(),
            shared_drive_names: HashMap::new(),
            shared_drive_roles: HashMap::new(),
            grid_cols: [1; MAX_PANES],
            list_rows: [1; MAX_PANES],
            accounts_filter: None,
            accounts_hovered: None,
            accounts_search: rune::TextEdit::new(""),
            sync: sync::SyncState::load(),
            tasks: Box::default(),
            panes: std::array::from_fn(|_| Pane::new(loc.clone())),
            tabs: std::array::from_fn(|_| tabs::PaneTabs::initial()),
            show_tree: [true; MAX_PANES],
            menu: None,
            tree_menu: None,
            renamed: Vec::new(),
            lasso: None,
            views: Default::default(),
            settled: Vec::new(),
            relist: Vec::new(),
            pane_rects: Default::default(),
            zoom: Default::default(),
            kbd_sel: Default::default(),
            lasso_fade: None,
            row_reorder: Default::default(),
            col_drag: None,
            tab_drag: None,
            tab_rects: HashMap::new(),
            strip_rects: Default::default(),
            plus_rects: Default::default(),
            title_clear: Default::default(),
            closed_tabs: Vec::new(),
            tab_menu: None,
            tab_rename: None,
            tab_armed: None,
            dialog: None,
            quit_asked: false,
            quit_app: false,
            popup: None,
            account_popup: None,
            acrylic: false,
            conflict_waiting: Default::default(),
            plugin_move_waiting: Default::default(),
            name_edit: rune::TextEdit::new(""),
            renaming: None,
            search: std::array::from_fn(|_| rune::TextEdit::new("")),
            address: Default::default(),
            history: Default::default(),
            address_menu: None,
            address_field_menu: None,
            typed: Default::default(),
            searched: Default::default(),
            found: Default::default(),
            installing_finder: false,
            found_again: [0.0; MAX_PANES],
            props_seq: 0,
            clip: None,
            undo: Default::default(),
            local_drives: Vec::new(),
            drive_names: HashMap::new(),
            names_asking: false,
            names_again: false,
            disk_space: HashMap::new(),
            space_asking: HashSet::new(),
            drives_shown: Default::default(),
            places: Default::default(),
            tree: tree::Tree::new(std::iter::empty()),
            layout: Default::default(),
            live: Default::default(),
            cache: cache::Cache::memory_only(),
            mock: MockDrive::empty(),
            accounts: Vec::new(),
            servers: servers::Servers::empty(),
            drives: HashMap::new(),
            quotas: HashMap::new(),
            watch: HashMap::new(),
            login: None,
            logins: 0,
            active: 0,
            typeahead: Default::default(),
            page_rows: [0; MAX_PANES],
            last_drag: None,
            drag_left: None,
            drop_note: None,
            drop_row: None,
            drag_under: None,
            drive_map: Default::default(),
            autoscroll: None,
            edges: Default::default(),
            power: Default::default(),
            status: String::new(),
            status_seen: String::new(),
            status_until: 0.0,
            status_alert: String::new(),
            now: 0.0,
            temp: PathBuf::new(),
            inbox,
            outbox,
            waker: None,
            settings: Default::default(),
            upload_slots: Arc::new(work::Slots::new(usize::from(settings::Settings::default().uploads))),
            download_slots: Arc::new(work::Slots::new(usize::from(settings::Settings::default().downloads))),
            transfers: Vec::new(),
            transfer_menu: None,
            transfers_live: 0,
            queue_looks: Vec::new(),
            queue_totals: Default::default(),
            icons: Default::default(),
            posters: Default::default(),
            icons_for: [u64::MAX; MAX_PANES],
            local_check_at: 0.0,
            account_form: None,
            account_win: None,
            main_win: None,
            tray: None,
            login_item: None,
            login_item_error: false,
            account_dirty: false,
            account_shown: false,
            account_closes: 0,
            account_titled: None,
            main_dirty: false,
            account_synced_font: None,
            account_synced_render: None,
            account_synced_wheel: None,
            batch_rename: None,
            batch_rename_win: None,
            batch_rename_dirty: false,
            batch_rename_shown: false,
            batch_rename_closes: 0,
            batch_rename_synced_font: None,
            batch_rename_synced_render: None,
            batch_rename_synced_wheel: None,
            rule_editor_win: None,
            rule_editor_dirty: false,
            rule_editor_shown: false,
            rule_editor_place_on_open: false,
            rule_editor_closes: 0,
            rule_editor_synced_font: None,
            rule_editor_synced_render: None,
            rule_editor_synced_wheel: None,
            picker_win: None,
            picker_dirty: false,
            picker_shown: false,
            picker_place_on_open: false,
            picker_closes: 0,
            picker_synced_font: None,
            picker_synced_render: None,
            picker_synced_wheel: None,
            picker_title: None,
            main_active: 0,
            dialog_in_picker: false,
            is_placeholder: true,
            updater: updater::UpdateState::idle(),
            preview: None,
            preview_zoom: Default::default(),
            previews: Default::default(),
            licenses: None,
            plugins: Default::default(),
            plugin_catalog: Default::default(),
        }
    }

    /// Shows `form` in the account window, unless a login or check is under way there: its answer
    /// is matched to that form, so the window only comes to the front.
    pub fn open_account_form(&mut self, form: servers::Form) {
        if !self.account_form.as_ref().is_some_and(|f| f.checking.is_some()) {
            self.account_form = Some(Box::new(form));
        }
        self.show_account_form();
    }

    /// Brings the account window to the front with the form it holds.
    pub fn show_account_form(&mut self) {
        self.account_dirty = true;
        if let Some(w) = &self.account_win {
            self.account_shown = true;
            w.open();
            w.wake();
        }
    }

    /// Drops the form and closes the account window. The window's `on_close` runs later, maybe
    /// after Adicionar conta opened a new form, so it's told this close was already handled.
    pub fn close_account_form(&mut self) {
        self.account_form = None;
        self.account_dirty = true;
        if let Some(w) = &self.account_win
            && std::mem::take(&mut self.account_shown)
        {
            self.account_closes += 1;
            w.close();
        }
    }

    /// The account window's `on_close`: a close the window's own button asked for drops the
    /// form (and a Telegram login waiting on it); one [`State::close_account_form`] asked for
    /// already did, and a form opened since is kept.
    fn account_window_closed(&mut self) {
        if self.account_closes > 0 {
            self.account_closes -= 1;
            return;
        }
        self.account_shown = false;
        telegram::abort_pending();
        self.account_form = None;
    }

    pub fn notify_main(&mut self) {
        self.main_dirty = true;
        if let Some(w) = &self.main_win {
            w.wake();
        }
    }

    pub fn notify_account(&mut self) {
        self.account_dirty = true;
        if let Some(w) = &self.account_win {
            w.wake();
        }
    }

    /// Shows `br` in the independent "Renomear em massa" window (movable and resizable).
    pub fn open_batch_rename(&mut self, br: batch_rename::BatchRename) {
        // The meta tags read for the batch shown before are of other files.
        rules_meta::forget();
        self.batch_rename = Some(Box::new(br));
        self.batch_rename_dirty = true;
        if let Some(w) = &self.batch_rename_win {
            self.batch_rename_shown = true;
            w.open();
            w.wake();
        }
    }

    /// Drops the batch rename state and closes its window (plus any open rule editor window).
    pub fn close_batch_rename(&mut self) {
        self.close_rule_editor();
        rules_meta::forget();
        self.batch_rename = None;
        self.batch_rename_dirty = true;
        if let Some(w) = &self.batch_rename_win
            && std::mem::take(&mut self.batch_rename_shown)
        {
            self.batch_rename_closes += 1;
            w.close();
        }
    }

    pub fn notify_batch_rename(&mut self) {
        self.batch_rename_dirty = true;
        if let Some(w) = &self.batch_rename_win {
            w.wake();
        }
    }

    fn batch_rename_window_closed(&mut self) {
        if self.batch_rename_closes > 0 {
            self.batch_rename_closes -= 1;
            return;
        }
        self.close_rule_editor();
        rules_meta::forget();
        self.batch_rename_shown = false;
        self.batch_rename = None;
    }

    /// Opens the independent, resizable "Adicionar Regra" / "Editar Regra" window.
    pub fn open_rule_editor(&mut self, edit_index: Option<usize>) {
        self.open_rule_editor_at(edit_index, None);
    }

    /// Opens the independent Rule Editor window, optionally inserting a new rule at `insert_at`.
    pub fn open_rule_editor_at(&mut self, edit_index: Option<usize>, insert_at: Option<usize>) {
        if let Some(br) = &mut self.batch_rename {
            match edit_index {
                Some(i) => br.rules.open_edit(i),
                None => br.rules.open_add_at(insert_at),
            }
        } else {
            return;
        }
        self.rule_editor_dirty = true;
        if let Some(w) = &self.rule_editor_win {
            let was_shown = self.rule_editor_shown;
            self.rule_editor_shown = true;
            if !was_shown {
                self.rule_editor_place_on_open = true;
            }
            w.open();
            w.wake();
        }
    }

    fn save_rule_editor_size(&mut self) {
        rule_editor_geometry_changed();
        if let Some(sz) = RULE_EDITOR_LAST_SIZE.with(std::cell::Cell::get)
            && self.settings.rule_editor_size != Some(sz)
        {
            self.settings.rule_editor_size = Some(sz);
            self.settings.save();
        }
    }

    /// Closes the independent Rule Editor window without discarding `batch_rename`.
    pub fn close_rule_editor(&mut self) {
        self.save_rule_editor_size();
        if let Some(br) = &mut self.batch_rename {
            br.rules.editor.meta_target = None;
            br.rules.tag_cat_open = false;
        }
        self.rule_editor_dirty = true;
        if let Some(w) = &self.rule_editor_win
            && std::mem::take(&mut self.rule_editor_shown)
        {
            self.rule_editor_closes += 1;
            w.close();
        }
    }

    fn rule_editor_window_closed(&mut self) {
        self.save_rule_editor_size();
        if self.rule_editor_closes > 0 {
            self.rule_editor_closes -= 1;
            return;
        }
        self.rule_editor_shown = false;
        if let Some(br) = &mut self.batch_rename {
            br.rules.editor.meta_target = None;
            br.rules.tag_cat_open = false;
        }
    }

    /// Shows Sincronizar's Procurar pasta window, its pane (a pane like the main window's) at
    /// `loc` with no history behind it.
    pub fn open_picker(&mut self, loc: Location) {
        let p = PICKER_PANE;
        if self.active != p {
            self.main_active = self.active;
        }
        let pane = &mut self.panes[p];
        pane.back.clear();
        pane.forward.clear();
        self.search[p] = rune::TextEdit::new("");
        self.typed[p] = Default::default();
        self.searched[p].clear();
        switch(self, p, loc);
        // The main window's pane stays the active one until the picker's window is in front
        // (its `on_focus`): its toolbar and keys still act there.
        self.active = self.main_active;
        self.picker_dirty = true;
        if let Some(w) = &self.picker_win {
            if !self.picker_shown {
                self.picker_place_on_open = true;
            }
            self.picker_shown = true;
            w.open();
            w.wake();
        }
    }

    pub fn notify_picker(&mut self) {
        self.picker_dirty = true;
        if self.picker_shown
            && let Some(w) = &self.picker_win
        {
            w.wake();
        }
    }

    /// Closes Procurar pasta's window from the app (Selecionar, Cancelar).
    pub fn close_picker(&mut self) {
        self.picker_left();
        if let Some(w) = &self.picker_win
            && std::mem::take(&mut self.picker_shown)
        {
            self.picker_closes += 1;
            w.close();
        }
    }

    /// The picker window's `on_close`: its own close button, or a close [`State::close_picker`]
    /// already handled.
    fn picker_window_closed(&mut self) {
        if self.picker_closes > 0 {
            self.picker_closes -= 1;
            return;
        }
        self.picker_shown = false;
        self.picker_left();
    }

    /// What Procurar pasta leaves as it closes: nothing of its own that no window would draw
    /// (its menus, a dialog opened there, a rename), its pane parked on Este Computador so no
    /// account is watched for it, the main window's pane active again, and its size kept.
    fn picker_left(&mut self) {
        let p = PICKER_PANE;
        self.sync.browse = None;
        self.tasks.browse = None;
        if self.menu.as_ref().is_some_and(|(mp, _)| *mp == p) {
            self.menu = None;
        }
        if self.tree_menu.as_ref().is_some_and(|m| m.0 == p) {
            self.tree_menu = None;
        }
        if self.address_menu.as_ref().is_some_and(|(ap, _)| *ap == p) {
            self.address_menu = None;
        }
        if self.address_field_menu.as_ref().is_some_and(|(ap, _)| *ap == p) {
            self.address_field_menu = None;
        }
        if self.view_mode_menu == Some(p) {
            self.view_mode_menu = None;
        }
        if self.search_scope_menu == Some(p) {
            self.search_scope_menu = None;
        }
        if self.renaming.as_ref().is_some_and(|(rp, _)| *rp == p) {
            self.renaming = None;
        }
        if std::mem::take(&mut self.dialog_in_picker) {
            if matches!(self.dialog, Some(actions::Dialog::Properties(_))) {
                actions::close_properties(self);
            }
            self.dialog = None;
        }
        self.address[p] = None;
        // A search typed and not run yet (the keys' pause) would run on the hidden pane and
        // make it the active one again: it goes, with what it searched.
        self.search[p] = rune::TextEdit::new("");
        self.typed[p] = Default::default();
        self.searched[p].clear();
        self.found_again[p] = 0.0;
        // A listing still on its way is of the folder left: it no longer counts.
        self.live[p].fetch_add(1, Ordering::Relaxed);
        self.panes[p].go(Location::Computer);
        if self.active == p {
            self.active = self.main_active;
        }
        if let Some(size) = PICKER_LAST_SIZE.with(std::cell::Cell::take)
            && self.layout.picker != size
        {
            self.layout.picker = size;
            self.layout.save();
        }
        self.notify_main();
    }
}

thread_local! {
    /// The stand-in the window whose turn it is gave up, handed to the next `leave_turn`. Rune
    /// runs a turn for every event-loop callback of each window, so building a fresh stand-in
    /// each time cost more than a frame.
    static SPARE_PLACEHOLDER: std::cell::RefCell<Option<State>> = const { std::cell::RefCell::new(None) };
}

fn enter_turn(s: &mut State) {
    SHARED_STATE.with(|cell| {
        if let Some(shared) = cell.borrow_mut().take() {
            let stand_in = std::mem::replace(s, shared);
            SPARE_PLACEHOLDER.with(|spare| *spare.borrow_mut() = Some(stand_in));
        }
    });
}

/// The main window's turns: [`enter_turn`], noting whether a dialog was open.
fn enter_main_turn(s: &mut State) {
    enter_turn(s);
    DIALOG_BEFORE_TURN.with(|c| c.set(s.dialog.is_some()));
}

fn leave_main_turn(s: &mut State) {
    note_dialog_host(s, false);
    leave_turn(s);
}

/// Procurar pasta's turns, as the main window's.
fn enter_picker_turn(s: &mut State) {
    enter_turn(s);
    DIALOG_BEFORE_TURN.with(|c| c.set(s.dialog.is_some()));
}

fn leave_picker_turn(s: &mut State) {
    note_dialog_host(s, true);
    leave_turn(s);
}

/// A dialog opened during a turn is drawn by that turn's window: Procurar pasta's for one its
/// pane opened (Nova pasta, Propriedades…), the main window's for any other.
fn note_dialog_host(s: &mut State, picker: bool) {
    if s.is_placeholder {
        return;
    }
    if s.dialog.is_none() {
        s.dialog_in_picker = false;
    } else if !DIALOG_BEFORE_TURN.with(std::cell::Cell::get) {
        s.dialog_in_picker = picker;
        // Rune runs a press's handler and draws the window in the same turn, so Procurar pasta
        // drew this turn's frame before the dialog was known to be its own: it draws again now,
        // not at whatever next wakes it.
        if picker {
            s.notify_picker();
        }
    }
}

fn leave_turn(s: &mut State) {
    if !s.is_placeholder {
        let stand_in = SPARE_PLACEHOLDER.with(|spare| spare.borrow_mut().take()).unwrap_or_else(State::placeholder);
        SHARED_STATE.with(|cell| {
            *cell.borrow_mut() = Some(std::mem::replace(s, stand_in));
        });
    }
}

fn init() -> State {
    let (outbox, inbox) = channel();
    let settings = settings::Settings::load();
    // Tests read the Portuguese words, whatever the machine's language.
    if !cfg!(test) {
        settings.language.apply();
    }
    let mock = MockDrive::new();
    // Both panes open on the Desktop, at the top, as a first run does: nothing of where the last
    // run was is kept. The simulated drive stays in the tree, for trying things out.
    let places = places::places();
    let start = places.desktop.as_ref().map_or_else(Location::home, |(dir, _)| Location::Local(dir.clone()));
    // The folder is read once: every pane, shown or not, starts with that listing.
    let mut first = Pane::new(start.clone());
    first.load_now(&mock, settings.show_hidden);
    let mut panes: [Pane; MAX_PANES] = std::array::from_fn(|_| {
        let mut pane = Pane::new(start.clone());
        pane.free = first.free;
        pane.folder_time = first.folder_time.clone();
        pane.set_entries(first.error.clone().map_or_else(|| Ok(first.entries.clone()), Err));
        pane
    });
    panes[0] = first;
    // Tests see none of the Google accounts of whoever runs them (nor their servers, settings,
    // layout or syncs: see each `load`), so the tree they lay out is the same on every machine.
    let accounts = if cfg!(test) { Vec::new() } else { store::accounts() };
    let tree = tree::Tree::new(accounts.iter().map(|a| a.email.clone()));
    let mut state = State {
        main_tab: MainTab::Explore,
        view_menu_open: false,
        more_menu_open: false,
        view_mode_menu: None,
        search_scope_menu: None,
        search_scope: [model::DriveSearchScope::Here; MAX_PANES],
        drive_search_warnings: Default::default(),
        shared_drive_names: HashMap::new(),
        shared_drive_roles: HashMap::new(),
        grid_cols: [1; MAX_PANES],
        list_rows: [1; MAX_PANES],
        accounts_filter: None,
        accounts_hovered: None,
        accounts_search: rune::TextEdit::new(""),
        sync: sync::SyncState::load(),
        // Opened at login, the app runs the tasks at login only where no job of the system's
        // scheduler does (a build of the source; on macOS, where the app isn't told it opened at
        // login, only that job runs them); where one does, that job hands them to the app when
        // the app holds the lock. Asked only when opened at login: a scene sets what `registers`
        // says, once.
        tasks: Box::new(tasks_ui::TasksUi::load(AUTOSTARTED.load(Ordering::Relaxed), AUTOSTARTED.load(Ordering::Relaxed) && tasks_os::registers())),
        panes,
        tabs: std::array::from_fn(|_| tabs::PaneTabs::initial()),
        show_tree: [true; MAX_PANES],
        menu: None,
        tree_menu: None,
        renamed: Vec::new(),
        lasso: None,
        views: Default::default(),
        settled: Vec::new(),
        relist: Vec::new(),
        pane_rects: Default::default(),
        zoom: Default::default(),
        kbd_sel: Default::default(),
        lasso_fade: None,
        row_reorder: Default::default(),
        col_drag: None,
        tab_drag: None,
        tab_rects: HashMap::new(),
        strip_rects: Default::default(),
        plus_rects: Default::default(),
        title_clear: Default::default(),
        closed_tabs: Vec::new(),
        tab_menu: None,
        tab_rename: None,
        tab_armed: None,
        dialog: None,
        quit_asked: false,
        quit_app: false,
        popup: None,
        account_popup: None,
        acrylic: settings.acrylic_window(),
        conflict_waiting: Default::default(),
        plugin_move_waiting: Default::default(),
        name_edit: rune::TextEdit::new(""),
        renaming: None,
        search: std::array::from_fn(|_| rune::TextEdit::new("")),
        address: Default::default(),
        history: history::History::load(),
        address_menu: None,
        address_field_menu: None,
        typed: Default::default(),
        searched: Default::default(),
        found: Default::default(),
        installing_finder: false,
        found_again: [0.0; MAX_PANES],
        props_seq: 0,
        clip: None,
        undo: Default::default(),
        local_drives: mounts::list(),
        drive_names: HashMap::new(),
        names_asking: false,
        names_again: false,
        disk_space: HashMap::new(),
        space_asking: HashSet::new(),
        drives_shown: tree::DrivesShown::load(),
        places,
        tree,
        layout: layout::Layout::load(),
        live: Default::default(),
        cache: Default::default(),
        mock,
        accounts,
        servers: servers::Servers::load(),
        drives: HashMap::new(),
        quotas: HashMap::new(),
        watch: HashMap::new(),
        login: None,
        logins: 0,
        active: 0,
        typeahead: Default::default(),
        page_rows: [0; MAX_PANES],
        last_drag: None,
        drag_left: None,
        drop_note: None,
        drop_row: None,
        drag_under: None,
        drive_map: Default::default(),
        autoscroll: None,
        edges: Default::default(),
        power: Default::default(),
        status: String::new(),
        status_seen: String::new(),
        status_until: 0.0,
        status_alert: String::new(),
        now: 0.0,
        temp: std::env::temp_dir().join("OpenExplorer-drag"),
        inbox,
        outbox,
        waker: None,
        upload_slots: Arc::new(work::Slots::new(usize::from(settings.uploads))),
        download_slots: Arc::new(work::Slots::new(usize::from(settings.downloads))),
        settings,
        transfers: Vec::new(),
        transfer_menu: None,
        transfers_live: 0,
        queue_looks: Vec::new(),
        queue_totals: Default::default(),
        icons: Default::default(),
        posters: Default::default(),
        icons_for: [u64::MAX; MAX_PANES],
        local_check_at: 0.0,
        account_form: None,
        account_win: None,
        main_win: None,
        tray: None,
        login_item: None,
        login_item_error: false,
        account_dirty: false,
        account_shown: false,
        account_closes: 0,
        account_titled: None,
        main_dirty: false,
        account_synced_font: None,
        account_synced_render: None,
        account_synced_wheel: None,
        batch_rename: None,
        batch_rename_win: None,
        batch_rename_dirty: false,
        batch_rename_shown: false,
        batch_rename_closes: 0,
        batch_rename_synced_font: None,
        batch_rename_synced_render: None,
        batch_rename_synced_wheel: None,
        rule_editor_win: None,
        rule_editor_dirty: false,
        rule_editor_shown: false,
        rule_editor_place_on_open: false,
        rule_editor_closes: 0,
        rule_editor_synced_font: None,
        rule_editor_synced_render: None,
        rule_editor_synced_wheel: None,
        picker_win: None,
        picker_dirty: false,
        picker_shown: false,
        picker_place_on_open: false,
        picker_closes: 0,
        picker_synced_font: None,
        picker_synced_render: None,
        picker_synced_wheel: None,
        picker_title: None,
        main_active: 0,
        dialog_in_picker: false,
        is_placeholder: false,
        updater: updater::UpdateState::new(),
        preview: None,
        preview_zoom: Default::default(),
        previews: Default::default(),
        licenses: None,
        plugins: Default::default(),
        plugin_catalog: Default::default(),
    };
    if let Some(notice) = STARTUP_UPDATE_NOTICE.lock().unwrap_or_else(|e| e.into_inner()).take() {
        match notice {
            Ok(ver) => {
                updater::clear_staged();
                openexplorer_gdrive::log(&format!("atualização concluída: v{ver}"));
                state.status = tr!("main.open_explorer_updated_to_version", version = ver);
            }
            Err(code) => {
                openexplorer_gdrive::log(&format!("erro atualização: {code}"));
                fail(&mut state, updater::error_text(&code));
            }
        }
    }
    state
}

fn setup(s: &mut State, waker: Waker) {
    let fixed = tree::fixed_icons(&s.places, &s.local_drives).into_iter().chain(sysicons::home_key());
    s.icons.start(rune::ImageCache::new(waker.clone()), s.outbox.clone(), waker.clone(), fixed);
    s.previews.start(rune::ImageCache::new(waker.clone()));
    let combined: Waker = Arc::new(move || {
        waker();
        if let Some(aw) = ACCOUNT_WAKER.lock().unwrap_or_else(|e| e.into_inner()).as_ref() {
            aw();
        }
        if let Some(bw) = BATCH_RENAME_WAKER.lock().unwrap_or_else(|e| e.into_inner()).as_ref() {
            bw();
        }
        if let Some(rw) = RULE_EDITOR_WAKER.lock().unwrap_or_else(|e| e.into_inner()).as_ref() {
            rw();
        }
    });
    s.posters.start(rune::ImageCache::new(combined.clone()));
    s.waker = Some(combined.clone());
    if !rune::is_headless() || s.plugins.has_pending_dir() {
        let plugin_images = std::rc::Rc::new(rune::ImageCache::new(combined.clone()));
        s.plugins.start_with_default(
            openexplorer_gdrive::config_dir().join("plugins"),
            plugin_images,
            combined.clone(),
            Some(s.outbox.clone()),
        );
        if s.panes[0].has_active_plugin_view()
            && let Some(gi) = s.plugins.index_of("games")
        {
            s.panes[0].plugin_view = Some((gi, 0, s.panes[0].moves));
        }
        sync_plugin_roots(s);
    }
    // A preview a scene opened, before there was a decoder.
    if s.preview.is_some() {
        preview::start(s);
    }
    // Disks mounted or removed while the app runs show in Este Computador at once.
    if !rune::is_headless() {
        tree::read_drive_names(s);
        tree::read_space(s);
        // The bars of the cloud accounts in the tree.
        ensure_all_quotas(s);
        let (out, wake) = (s.outbox.clone(), s.waker.clone());
        mounts::watch(move || {
            if out.send(Msg::DrivesMoved).is_ok()
                && let Some(wake) = &wake
            {
                wake();
            }
        });
    }
    // A window Ctrl+N opened shows its folder, once the window shows (a network folder may
    // take a while to list).
    if let Some(Some(dir)) = NEW_WINDOW_AT.get() {
        open_panes_on(s, dir);
    }
    // Each tree opens down to the folder its pane starts in.
    for p in 0..MAX_PANES {
        tree::follow(s, p);
    }
    // Check for updates in the background (at most once per 24 h automatically).
    if !rune::is_headless() && s.updater.should_auto_check(updater::now_unix()) {
        actions::check_updates(s, false);
    }
    // Whether the system opens the app at login, for Opções › Geral.
    settings::read_login_item(s);
}

fn init_account_window() -> State {
    if rune::is_headless() {
        let mut s = init();
        servers::ask_add(&mut s);
        s
    } else {
        State::placeholder()
    }
}

fn setup_account_window(_: &mut State, waker: Waker) {
    *ACCOUNT_WAKER.lock().unwrap_or_else(|e| e.into_inner()) = Some(waker);
}

fn poll_account_window(s: &mut State, now: f64, tx: &mut Tx) -> bool {
    if s.is_placeholder {
        return false;
    }
    if s.account_synced_font != Some(s.settings.font) {
        s.account_synced_font = Some(s.settings.font);
        let (sans, mono) = s.settings.font.families();
        tx.set_font_families(sans, mono);
    }
    if s.account_synced_render != Some(s.settings.text_render) {
        s.account_synced_render = Some(s.settings.text_render);
        tx.set_font_smoothing(s.settings.text_render.smoothing());
    }
    sync_wheel(&mut s.account_synced_wheel, s.settings.wheel_scroll, tx);
    // The title the taskbar and Alt+Tab show follows the one drawn in the window.
    let editing = s.account_form.as_ref().is_some_and(|f| f.editing.is_some());
    if s.account_titled != Some(editing) {
        s.account_titled = Some(editing);
        tx.set_title(ui::account_window_title(editing));
    }
    let tipped = s.account_form.as_mut().is_some_and(|f| tips::poll(&mut f.tip, now, tx));
    std::mem::take(&mut s.account_dirty) || tipped
}

fn account_window_key(s: &mut State, ev: &KeyEvent, _: &mut Tx) -> bool {
    if s.is_placeholder {
        return false;
    }
    if ev.key == Key::Escape && ev.mods == Mods::default() {
        if let Some(f) = &mut s.account_form {
            // An open tip goes first, pinned or not.
            if f.tip.is_some() {
                f.tip = None;
                return true;
            }
            if f.open_group.is_some() {
                f.open_group = None;
                return true;
            }
            if f.step == servers::Step::Configure && f.editing.is_none() && f.checking.is_none() {
                servers::back_to_pick(s);
                return true;
            }
        }
        telegram::abort_pending();
        s.close_account_form();
        return true;
    }
    false
}

fn init_batch_rename_window() -> State {
    State::placeholder()
}

/// A scene of the Renomear window in `mode`, over a few made-up files with a search typed.
fn batch_rename_scene(s: &mut State, mode: batch_rename::Mode) {
    *s = init();
    let file = |name: &str| Entry {
        id: name.into(),
        name: name.into(),
        is_dir: false,
        size: Some(1024),
        modified: None,
        mime: None,
        target: None,
        starred: false,
        md5: None,
        drive_origin: None,
    };
    let items = ["PAD-Relatório-Parte I.pdf", "PAD-Relatório-Parte II.pdf", "Foto 2026-01-03.jpg", "notas.txt"].map(file).to_vec();
    let mut br = batch_rename::BatchRename::new(Location::Local(PathBuf::from("C:/tmp")), items, Vec::new());
    br.mode = mode;
    br.search = rune::TextEdit::new("PAD-");
    if mode == batch_rename::Mode::Rules {
        use rules_rename::{Rule, RuleConfig, RuleKind};
        br.rules.rules = [RuleKind::Replace, RuleKind::Serialize, RuleKind::Case].map(|kind| Rule::new(RuleConfig::default_for(kind))).to_vec();
        br.rules.selected = Some(1);
    }
    s.batch_rename = Some(Box::new(br));
}

fn setup_batch_rename_window(_: &mut State, waker: Waker) {
    rules_meta::set_waker(waker.clone());
    *BATCH_RENAME_WAKER.lock().unwrap_or_else(|e| e.into_inner()) = Some(waker);
}

fn poll_batch_rename_window(s: &mut State, _now: f64, tx: &mut Tx) -> bool {
    if s.is_placeholder {
        return false;
    }
    if s.batch_rename_synced_font != Some(s.settings.font) {
        s.batch_rename_synced_font = Some(s.settings.font);
        let (sans, mono) = s.settings.font.families();
        tx.set_font_families(sans, mono);
    }
    if s.batch_rename_synced_render != Some(s.settings.text_render) {
        s.batch_rename_synced_render = Some(s.settings.text_render);
        tx.set_font_smoothing(s.settings.text_render.smoothing());
    }
    sync_wheel(&mut s.batch_rename_synced_wheel, s.settings.wheel_scroll, tx);
    // Posters decode for this window's screen.
    s.posters.set_scale(tx.scale());
    // A meta tag computed in the background changes the preview.
    let tags = rules_meta::take_changed();
    std::mem::take(&mut s.batch_rename_dirty) || tags
}

fn batch_rename_window_key(s: &mut State, ev: &KeyEvent, _: &mut Tx) -> bool {
    if s.is_placeholder {
        return false;
    }
    if ev.key == Key::Escape && ev.mods == Mods::default() {
        if let Some(br) = &mut s.batch_rename {
            if br.simple_analyze_open {
                br.simple_analyze_open = false;
                return true;
            }
            if br.media.open_dropdown.is_some() {
                br.media.open_dropdown = None;
                return true;
            }
            if br.media.popup.is_some() {
                // As the popup's own Cancel does.
                batch_rename::close_popup(s);
                return true;
            }
            if br.rules.stack_menu.is_some() {
                br.rules.stack_menu = None;
                return true;
            }
            if br.rules.popup.is_some() {
                br.rules.popup = None;
                return true;
            }
        }
        s.close_batch_rename();
        return true;
    }
    if let Some(br) = &mut s.batch_rename
        && br.mode == batch_rename::Mode::Rules
        && br.rules.popup.is_none()
        && br.rules.stack_menu.is_none()
    {
        let plain = ev.mods == Mods::default();
        let shift_only = ev.mods.shift && !ev.mods.ctrl && !ev.mods.cmd && !ev.mods.alt;
        let cmd_only = (ev.mods.ctrl || ev.mods.cmd) && !ev.mods.shift && !ev.mods.alt;
        let sel = br.rules.selected.filter(|&i| i < br.rules.rules.len());
        match &ev.key {
            Key::Insert if plain => {
                s.open_rule_editor(None);
                return true;
            }
            Key::Insert if shift_only => {
                br.rules.duplicate_selected();
                return true;
            }
            Key::Enter if plain => {
                if let Some(i) = sel {
                    s.open_rule_editor(Some(i));
                    return true;
                }
            }
            Key::Enter if shift_only => {
                if let Some(i) = sel {
                    br.rules.open_comment(i);
                    return true;
                }
            }
            Key::Delete if plain => {
                br.rules.remove_selected();
                return true;
            }
            Key::Delete if shift_only => {
                br.rules.clear_all();
                return true;
            }
            Key::Up if cmd_only => {
                br.rules.move_selected(-1);
                return true;
            }
            Key::Down if cmd_only => {
                br.rules.move_selected(1);
                return true;
            }
            _ if ev.is_command('a') => {
                br.rules.select_all();
                return true;
            }
            Key::Text(ch) if shift_only && ch.eq_ignore_ascii_case("m") => {
                br.rules.set_all_enabled(true);
                return true;
            }
            Key::Text(ch) if shift_only && ch.eq_ignore_ascii_case("u") => {
                br.rules.set_all_enabled(false);
                return true;
            }
            _ => {}
        }
    }
    false
}

fn init_rule_editor_window() -> State {
    State::placeholder()
}

/// A scene of the rule editor: adding a rule of `kind`, in Renomear's Avançado.
/// Compartilhar on a file shared with a few people and the link, without a network.
fn share_scene(s: &mut State) {
    s.accounts.push(StoredAccount { email: "voce@gmail.com".into(), name: "Você".into(), client_id: String::new() });
    s.quotas.insert("voce@gmail.com".into(), Some(Quota { limit: None, usage: 734_003_200, in_drive: 600_000_000, in_trash: 0 }));
    s.panes[1].go(Location::drive("voce@gmail.com", Space::MyDrive));
    s.panes[1].set_entries(Ok(MockDrive::new().list(&["Documentos".into()])));
    let item = s.panes[1].entries.iter().find(|e| !e.is_dir).cloned().unwrap_or_else(|| s.panes[1].entries[0].clone());
    let file = serde_json::json!({"webViewLink": "https://drive.google.com/file/d/x/view", "capabilities": {"canShare": true}});
    let perms = serde_json::json!({"permissions": [
        {"id": "1", "type": "user", "role": "owner", "emailAddress": "voce@gmail.com", "displayName": "Você"},
        {"id": "2", "type": "user", "role": "writer", "emailAddress": "ana@exemplo.com", "displayName": "Ana Souza"},
        {"id": "3", "type": "user", "role": "commenter", "emailAddress": "bruno@exemplo.com"},
        {"id": "4", "type": "group", "role": "reader", "emailAddress": "equipe@exemplo.com", "displayName": "Equipe"},
        {"id": "anyoneWithLink", "type": "anyone", "role": "reader"}
    ]});
    s.name_edit = rune::TextEdit::new("carla@exemplo.com");
    s.dialog = Some(actions::Dialog::Share(Box::new(sharing::Share {
        email: "voce@gmail.com".into(),
        item,
        sharing: Some(openexplorer_gdrive::Sharing::parse(&file, &perms)),
        busy: false,
        error: Some("Compartilhar: HTTP 403: Sharing is restricted to members of this organization.".into()),
        role: openexplorer_gdrive::Role::Writer,
        notify: true,
        menu: None,
    })));
}

fn rule_editor_scene(s: &mut State, kind: rules_rename::RuleKind) {
    // The window's own state stands in for the main window's until it opens: a scene draws
    // from a whole one.
    *s = init();
    let mut br = batch_rename::BatchRename::new(Location::Local(PathBuf::from("C:/tmp")), Vec::new(), Vec::new());
    br.mode = batch_rename::Mode::Rules;
    br.rules.editor = rules_rename::RuleEditorState::from_config(rules_rename::RuleConfig::default_for(kind));
    s.batch_rename = Some(Box::new(br));
}

fn setup_rule_editor_window(_: &mut State, waker: Waker) {
    *RULE_EDITOR_WAKER.lock().unwrap_or_else(|e| e.into_inner()) = Some(waker);
}

fn poll_rule_editor_window(s: &mut State, _now: f64, tx: &mut Tx) -> bool {
    if s.is_placeholder {
        return false;
    }
    if std::mem::take(&mut s.rule_editor_place_on_open) {
        if let Some((rw, rh)) = s.settings.rule_editor_size {
            tx.resize_window_instant(((rw as f32).max(720.0), (rh as f32).max(460.0)));
        }
        tx.center_window();
    }
    if s.rule_editor_synced_font != Some(s.settings.font) {
        s.rule_editor_synced_font = Some(s.settings.font);
        let (sans, mono) = s.settings.font.families();
        tx.set_font_families(sans, mono);
    }
    if s.rule_editor_synced_render != Some(s.settings.text_render) {
        s.rule_editor_synced_render = Some(s.settings.text_render);
        tx.set_font_smoothing(s.settings.text_render.smoothing());
    }
    sync_wheel(&mut s.rule_editor_synced_wheel, s.settings.wheel_scroll, tx);
    std::mem::take(&mut s.rule_editor_dirty)
}

fn rule_editor_window_key(s: &mut State, ev: &KeyEvent, _: &mut Tx) -> bool {
    if s.is_placeholder {
        return false;
    }
    if ev.key == Key::Escape && ev.mods == Mods::default() {
        if let Some(br) = &mut s.batch_rename {
            if br.rules.tag_cat_open {
                br.rules.tag_cat_open = false;
                return true;
            }
            if br.rules.editor.show_scripts_menu || br.rules.editor.show_date_find_dd || br.rules.editor.show_date_rep_dd || br.rules.editor.menu.is_some() {
                br.rules.editor.show_scripts_menu = false;
                br.rules.editor.show_date_find_dd = false;
                br.rules.editor.show_date_rep_dd = false;
                br.rules.editor.menu = None;
                return true;
            }
            if br.rules.editor.meta_target.is_some() {
                br.rules.editor.meta_target = None;
                return true;
            }
        }
        s.close_rule_editor();
        return true;
    }
    false
}

/// Runs `f`, turning a panic into an error that names it (and logging it), so background work
/// that hits a bug still ends with a message instead of never answering. `doing` says what it
/// was ("listar", "conectar").
fn catch_panic<T>(doing: &str, f: impl FnOnce() -> Result<T, String>) -> Result<T, String> {
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(f)).unwrap_or_else(|p| {
        let what = p.downcast_ref::<&str>().map(|s| s.to_string()).or_else(|| p.downcast_ref::<String>().cloned()).unwrap_or_default();
        openexplorer_gdrive::log(&format!("pânico ao {doing}: {what}"));
        Err(tr!("main.internal_error_trying_to_doing", doing, what))
    })
}

/// Runs `work` on a new thread. Each message it emits reaches `poll` at once.
fn background(s: &State, work: impl FnOnce(&dyn Fn(Msg)) + Send + 'static) {
    let (out, wake) = (s.outbox.clone(), s.waker.clone());
    std::thread::spawn(move || {
        work(&|msg| {
            let _ = out.send(msg);
            if let Some(w) = &wake {
                w();
            }
        })
    });
}

/// Starts the notice for a new message, and takes it away when its time is up; a wake is
/// set for then, as nothing else may draw a frame. The same message said again later shows
/// again, as the expired one is cleared.
///
/// Each message the notice starts for is handed to `say` once, for a screen reader: at once
/// (assertive) when it's the error [`State::status_alert`] names, else when the reader is idle.
/// The notice itself isn't a live region (see `ui::view`), so nothing says it twice.
fn notice(s: &mut State, now: f64, say: &mut dyn FnMut(String, LiveRegion)) -> bool {
    s.now = now;
    if s.status != s.status_seen {
        s.status_seen = s.status.clone();
        s.status_until = now + NOTICE_SECS;
        if !s.status.is_empty() {
            let alert = s.status == s.status_alert;
            say(s.status.clone(), if alert { LiveRegion::Assertive } else { LiveRegion::Polite });
        }
        s.status_alert.clear();
        if let Some(wake) = s.waker.clone() {
            std::thread::spawn(move || {
                std::thread::sleep(std::time::Duration::from_secs_f64(NOTICE_SECS + 0.1));
                wake();
            });
        }
        return true;
    }
    if !s.status.is_empty() && now >= s.status_until {
        s.status.clear();
        s.status_seen.clear();
        return true;
    }
    false
}

/// Shows `msg` in the notice as an error (see [`State::status_alert`]).
fn fail(s: &mut State, msg: String) {
    s.status_alert = msg.clone();
    s.status = msg;
}

/// Seconds a message stays on screen.
const NOTICE_SECS: f64 = 5.0;

/// How long the keys must pause before what's typed is searched, in seconds.
const TYPING_PAUSE: f64 = 0.12;
/// How often a search is asked again while a disk is still being read, in seconds.
const FOUND_AGAIN: f64 = 1.5;

/// The main window got or lost the focus.
fn main_focus(s: &mut State, focused: bool, tx: &mut Tx) {
    accounts::window_focus(s, focused, tx);
    // Back from Procurar pasta: the toolbar and F5 act on the main window's pane again.
    if focused && s.active == PICKER_PANE {
        s.active = s.main_active;
    }
    // A mount the system doesn't tell about (`subst`) shows once the user is back.
    if focused {
        s.main_dirty |= tree::read_drives(s);
        tree::read_space(s);
    }
}

/// The system slept, woke, locked or unlocked the screen, or switched user (`App::on_power`). Before the
/// window's state is made, it waits for the first frame.
fn main_power(s: &mut State, event: rune::PowerEvent, tx: &mut Tx) {
    if s.is_placeholder {
        PENDING_POWER.with(|c| c.borrow_mut().push(event));
    } else {
        power::event(s, event, tx);
    }
}

fn poll(s: &mut State, now: f64, tx: &mut Tx) -> bool {
    if s.is_placeholder {
        return false;
    }
    if let Some(focused) = PENDING_MAIN_FOCUS.with(|c| c.take()) {
        main_focus(s, focused, tx);
    }
    for event in PENDING_POWER.with(|c| std::mem::take(&mut *c.borrow_mut())) {
        power::event(s, event, tx);
    }
    window_place::write_when_rested(s, tx);
    // Mica follows Opções while the window lives; turned on again, it comes back only in a window
    // made for it (only its creation makes a window transparent). Turned off, the view paints the
    // window's own background at once and fades it in over Mica, and Mica goes once that's done:
    // taking it away first left a frame with nothing behind the window, a flash.
    // Another material takes the old one's place at once: the view stays transparent meanwhile.
    let want = (s.settings.mica && STARTED_WITH_MICA.load(Ordering::Relaxed)).then_some(s.settings.material);
    let asked = MICA_ASKED.with(std::cell::Cell::get);
    if let Some(material) = want {
        MICA_OFF_AT.with(|t| t.set(None));
        if asked != Some(material) {
            MICA_ASKED.with(|a| a.set(Some(material)));
            tx.set_window_backdrop(material.backdrop());
        }
    } else if asked.is_some() {
        let at = MICA_OFF_AT.with(|t| {
            let at = t.get().unwrap_or(now + MICA_FADE);
            t.set(Some(at));
            at
        });
        if now >= at {
            MICA_OFF_AT.with(|t| t.set(None));
            MICA_ASKED.with(|a| a.set(None));
            tx.set_window_backdrop(rune::WindowBackdrop::None);
        } else {
            tx.wake_at(at);
        }
    }
    // Each listing's file types get their icons asked for once.
    let versions = s.panes.each_ref().map(|p| p.version);
    if s.icons_for != versions {
        let relisted: Vec<usize> = (0..MAX_PANES).filter(|&p| s.icons_for[p] != versions[p]).collect();
        s.icons_for = versions;
        let keys = s.panes.iter().flat_map(|p| sysicons::keys_of(&p.entries, &p.loc)).collect();
        s.icons.show(keys);
        // The trees take in the folders a new listing shows.
        for p in relisted {
            tree::learn(s, p);
        }
    }
    // The 256 px icons only while a pane in view draws its icons past 64 pt: Large or Extra
    // large icons, or Medium ones zoomed by the system's text size.
    let picker = s.picker_shown.then(|| &s.panes[PICKER_PANE]);
    let big = s.panes[..s.settings.pane_layout.count()].iter().chain(picker).any(|p| p.shown_mode().tile_metrics().2 * ui::text_zoom() > 64.0);
    s.icons.set_big(big);
    let icons_came = s.icons.settle();
    let mut changed = std::mem::take(&mut s.main_dirty) | icons_came;
    sync_plugin_roots(s);
    changed |= s.plugins.poll(now, tx);
    if let Some(err) = s.plugins.take_error() {
        fail(s, err);
        changed = true;
    }
    // What came for Procurar pasta's window (its pane's listing, its tree's folders, icons) is
    // taken in here: it's woken to draw it.
    let mut for_picker = icons_came;
    // List scrolled sideways to columns its view didn't build.
    for view in &s.views {
        changed |= view.columns_stale.replace(false);
    }
    // A viewport's content became wider or narrower than it: its bottom scroll bar comes or goes.
    changed |= scrollbars::take_stale();
    changed |= notice(s, now, &mut |text, how| tx.announce(text, how));
    // The task editor's tip opens and closes on its own time.
    if s.tasks.editor.is_some() {
        changed |= tips::poll(&mut s.tasks.tip, now, tx);
    }
    // Smooth Ctrl+wheel / pinch zoom, keyboard selection glide, and sort row reorder animations.
    let mut anim_wake = false;
    for p in 0..MAX_PANES {
        if s.zoom[p].tick(now) {
            changed = true;
            if s.zoom[p].is_animating() {
                anim_wake = true;
            }
        }
        if s.kbd_sel[p].tick(now) {
            changed = true;
            if s.kbd_sel[p].is_active() {
                anim_wake = true;
            }
        }
        if s.row_reorder[p].tick(now) {
            changed = true;
            if s.row_reorder[p].is_active() {
                anim_wake = true;
            }
        }
    }
    if let Some(fade) = s.lasso_fade {
        changed = true;
        if fade.done(now) {
            s.lasso_fade = None;
        } else {
            anim_wake = true;
        }
    }
    // Clipboard Copy/Cut icon wiggle: it runs for a moment after the pick-up, and wakes only
    // while copied/cut items are visible in an open pane. A copy stays picked up after Colar,
    // so a wiggle without an end would redraw the window for as long as it shows them.
    if s.main_tab == MainTab::Explore
        && s.settings.clipboard_animated()
        && let Some(clip) = &s.clip
        && !clip.items.is_empty()
        && now - clip.picked_at < anim::WIGGLE_TOTAL
        && {
            let ids: std::collections::HashSet<&str> = clip.items.iter().map(|c| c.id.as_str()).collect();
            (0..s.settings.pane_layout.count()).any(|p| !s.tabs[p].is_picker() && s.panes[p].loc == clip.from && s.panes[p].entries.iter().any(|e| ids.contains(e.id.as_str())))
        }
    {
        changed = true;
        anim_wake = true;
    }
    if anim_wake {
        tx.wake_at(now + 1.0 / 60.0);
    }
    // A rectangle selection held past the list's edge scrolls it.
    if s.lasso.as_ref().is_some_and(|l| l.pane != PICKER_PANE) {
        changed |= lasso::step(s, now, tx);
    }
    // A local pane searches the computer as its field is typed in, once the keys pause.
    for p in 0..MAX_PANES {
        if s.search[p].text != s.typed[p].0 {
            s.typed[p] = (s.search[p].text.clone(), now + TYPING_PAUSE);
            tx.wake_at(now + TYPING_PAUSE);
        } else if s.typed[p].1 > 0.0 && now >= s.typed[p].1 {
            s.typed[p].1 = 0.0;
            if s.search[p].text != s.searched[p] {
                if s.panes[p].loc.is_local() || s.panes[p].loc == Location::Computer {
                    actions::search_computer(s, p);
                    changed = true;
                } else if let Location::Server { .. } = s.panes[p].loc {
                    actions::search_server(s, p);
                    changed = true;
                }
            }
        }
        if s.found_again[p] > 0.0 && now >= s.found_again[p] {
            s.found_again[p] = 0.0;
            if matches!(s.panes[p].loc, Location::Found(_)) && !s.panes[p].loading {
                load(s, p);
            }
        }
    }
    // Rows done leave the queue when Opções says so (the status line says how the job went);
    // cancelled and failed ones stay to be seen. While any runs, its thread wakes the window a few times a second.
    // A redraw is due while any row moves, and once more when the last one stops.
    let rows = s.transfers.len();
    if s.settings.clear_completed {
        s.transfers.retain(|t| !matches!(t.progress.stage(), ops::Stage::Done | ops::Stage::Skipped));
    }
    // The queue's menu goes with its row, and with the queue when that empties and hides.
    let gone = match &s.transfer_menu {
        Some((Some(row), _)) => !s.transfers.iter().any(|t| Arc::ptr_eq(&t.progress, row)),
        Some((None, _)) => s.transfers.is_empty(),
        None => false,
    };
    if gone {
        s.transfer_menu = None;
    }
    // Rows moving on change only their live values; the queue is built again when a row comes,
    // goes or changes stage.
    let live = s.transfers.iter().filter(|t| !t.progress.over()).count();
    let looks = transfers::looks(&s.transfers);
    transfers::refresh(&s.transfers, &s.queue_totals, transfers::bar_width(s.layout.queue_cols[5]));
    changed |= looks != s.queue_looks || live != s.transfers_live || s.transfers.len() != rows;
    s.queue_looks = looks;
    s.transfers_live = live;
    changed |= actions::quit_question_done(s);
    while let Ok(msg) = s.inbox.try_recv() {
        changed = true;
        for_picker = true;
        match msg {
            Msg::Opened { email, drive } => keep_drive(s, email, drive),
            Msg::TreeKids { id, hidden, result } => tree::arrived(s, id, hidden, result),
            Msg::Servers { found, done } => tree::servers_found(s, found, done),
            Msg::DrivesMoved => changed |= tree::read_drives(s),
            Msg::DriveNames(names) => {
                tree::drive_names(s, names);
                changed = true;
            }
            Msg::DiskSpace(disk, space) => changed |= tree::space_read(s, disk, space),
            Msg::ServerChecked { attempt, result, secret } => servers::checked(s, attempt, result, secret),
            Msg::Encrypted(answer) => encrypted::arrived(s, answer),
            Msg::Listed { pane, request, part, result, at } => {
                if s.live[pane].load(Ordering::Relaxed) != request {
                    continue;
                }
                let (first, more) = match part {
                    Part::Cached => (true, true),
                    Part::Page { first, more } => (first, more),
                };
                let ok = result.is_ok();
                let locked = match &result {
                    Err(e) if first => Some(e.clone()),
                    _ => None,
                };
                let p = &mut s.panes[pane];
                // The selection (the folder just left, say) may be on a page still to come, and
                // so may the cursor's item.
                let held = (p.selected.clone(), p.cursor.clone(), p.anchor.clone());
                match result {
                    r if first => p.set_entries(r),
                    Ok(page) => p.append_entries(page),
                    // A later page, or the refresh of a cached listing, failed: keep what the pane
                    // shows and say so.
                    Err(e) => fail(s, tr!("main.couldnt_finish_the_listing_showing", error = e)),
                }
                let p = &mut s.panes[pane];
                p.loading = ok && more;
                if p.loading {
                    (p.selected, p.cursor, p.anchor) = held;
                } else {
                    p.prune_selection();
                }
                drop_stale_rename(s, pane);
                // An encrypted folder whose password isn't here asks for it.
                if let Some(e) = locked {
                    encrypted::listing_failed(s, pane, &e);
                }
                // A complete fresh listing replaces the cached one.
                if ok
                    && !more
                    && part != Part::Cached
                    && let Some(k) = cache::key(&s.panes[pane].loc)
                {
                    let entries = Arc::new(s.panes[pane].entries.clone());
                    s.cache.put(k, entries, at);
                }
            }
            Msg::Unchanged { pane, request, listing } => {
                if s.live[pane].load(Ordering::Relaxed) != request {
                    continue;
                }
                // The pane already shows the cached listing: it only stops loading.
                let p = &mut s.panes[pane];
                p.loading = false;
                p.prune_selection();
                drop_stale_rename(s, pane);
                if let Some(k) = cache::key(&s.panes[pane].loc) {
                    s.cache.keep(k, listing);
                }
            }
            Msg::Placed(what) => placed(s, *what),
            Msg::Settled(folders) => s.settled.extend(folders),
            Msg::Done { reload, result } => {
                changed_here(s, &reload);
                let ok = result.is_ok();
                match &result {
                    Ok(msg) => openexplorer_gdrive::log(&format!("operação: {msg}")),
                    Err(msg) => openexplorer_gdrive::log(&format!("erro: {msg}")),
                }
                if let Some(actions::Dialog::Options(opt)) = &mut s.dialog {
                    opt.refresh_logs();
                }
                match result {
                    Ok(msg) => s.status = msg,
                    Err(msg) => fail(s, msg),
                }
                for (parent, from, to) in std::mem::take(&mut s.renamed) {
                    if !reload.contains(&parent) {
                        s.renamed.push((parent, from, to));
                    } else if ok {
                        tabs::repoint(s, &from, Some(&to));
                    }
                }
                for p in 0..MAX_PANES {
                    // A folder whose panes took every change as Google answered it isn't read
                    // again, unless a listing of it was still coming in (it may predate them).
                    let loc = &s.panes[p].loc;
                    if reload.contains(loc) && (s.panes[p].loading || !s.settled.contains(loc)) || s.relist.contains(loc) {
                        load(s, p);
                    }
                }
                s.settled.retain(|l| !reload.contains(l));
                s.relist.clear();
                tabs::changed(s, &reload);
                // A folder no pane shows (one changed from the tree's menu) is read again for
                // the tree; a pane's listing tells the tree itself.
                for l in &reload {
                    if !s.panes.iter().any(|p| &p.loc == l) {
                        tree::reread(s, l);
                    }
                }
                // An upload, a copy or a delete there changes what the account uses.
                let mut touched: Vec<&String> = reload.iter().filter_map(|l| if let Location::Drive { email, .. } = l { Some(email) } else { None }).collect();
                touched.dedup();
                for email in touched {
                    ask_quota(s, email);
                }
                // So does one in a cloud account: each asked once.
                let mut seen = std::collections::HashSet::new();
                let clouds: Vec<openexplorer_remote::Server> = reload
                    .iter()
                    .filter_map(|l| match l {
                        Location::Server { server, .. } if accounts::Account::of(server).is_some() && seen.insert(server.id.clone()) => Some((**server).clone()),
                        _ => None,
                    })
                    .collect();
                for sv in clouds {
                    accounts::ask_quota(s, &sv);
                }
                // And one on a disk changes its free space.
                if reload.iter().any(Location::is_local) {
                    tree::read_space(s);
                }
            }
            Msg::Undo(answer) => undo::arrived(s, answer),
            #[cfg(windows)]
            Msg::DragWheel { delta } => {
                if autoscroll::wheel(&s.autoscroll, &s.edges, |p| (ui::list_key(p), ui::tree_key(p)), delta, ROW_H, tx) {
                    drag_scrolled(s);
                }
            }
            Msg::Mega(answer) => mega::arrived(s, answer, tx, now),
            Msg::Dropbox(answer) => dropbox::arrived(s, answer, tx, now),
            Msg::B2(answer) => b2::arrived(s, answer),
            Msg::OneDrive(answer) => onedrive::arrived(s, answer, tx, now),
            Msg::Telegram(answer) => telegram::arrived(s, answer),
            Msg::Caches(answer) => caches::arrived(s, answer),
            Msg::Sync(answer) => {
                changed |= sync::arrived(s, answer);
            }
            Msg::Media(answer) => media_rename::arrived(s, answer),
            Msg::LoginItem { status, error } => {
                if let Some(e) = &error {
                    openexplorer_gdrive::log(&format!("erro: abrir com o sistema: {e}"));
                }
                s.login_item = Some(status);
                s.login_item_error = error.is_some();
                changed = true;
            }
            Msg::RunTask { id } => tasks::run_now(s, &id),
            Msg::StopTask { id } => tasks::stop(s, &id),
            Msg::Task(answer) => changed |= tasks::arrived(s, answer),
            Msg::Changes { email, result } => watch::arrived(s, email, result, now),
            Msg::Quota { email, result } => {
                if s.accounts.iter().any(|a| a.email == email) {
                    match result {
                        Ok(q) => {
                            s.quotas.insert(email, Some(q));
                            // Its bar under Contas in the tree.
                            s.tree.version += 1;
                        }
                        // Only the status bar misses it: logged, not shown.
                        Err(e) => openexplorer_gdrive::log(&format!("cota de {email}: {e}")),
                    }
                }
            }
            Msg::Share { item, update } => sharing::update(s, &item, update),
            Msg::Link(answer) => sharing::link_answer(s, answer, tx),
            #[cfg(windows)]
            Msg::DragEnded { from, ids, ended } => drive_drag_ended(s, from, ids, ended),
            #[cfg(windows)]
            Msg::DriveDragAt { at } => drive_drag_at(s, at, tx),
            Msg::SharedDrives { email, names, roles } => {
                if s.accounts.iter().any(|a| a.email == email) {
                    s.shared_drive_names.insert(email.clone(), names);
                    s.shared_drive_roles.insert(email.clone(), roles);
                    name_shared_drives(s, &email);
                }
            }
            Msg::DriveSearchWarnings { pane, request, warnings } => {
                if s.live[pane].load(Ordering::Relaxed) == request {
                    s.drive_search_warnings[pane] = warnings;
                }
            }
            Msg::Preview { seq, result } => preview::arrived(s, seq, result),
            Msg::PreviewDoc { seq, result } => preview::arrived_doc(s, seq, result),
            Msg::PreviewPdf { seq, got } => preview::arrived_pdf(s, seq, got),
            Msg::Found { pane, request, result, info } => {
                if s.live[pane].load(Ordering::Relaxed) != request {
                    continue;
                }
                s.panes[pane].set_entries(result);
                // Partial: asked again until every disk is read.
                if !info.indexing.is_empty() || info.service == finder::Service::Starting {
                    s.found_again[pane] = now + FOUND_AGAIN;
                    tx.wake_at(s.found_again[pane]);
                }
                s.found[pane] = Some(info);
                drop_stale_rename(s, pane);
            }
            Msg::Installed { reload, result } => {
                s.installing_finder = false;
                match result {
                    Ok(m) => s.status = m,
                    Err(m) => fail(s, m),
                }
                for p in 0..MAX_PANES {
                    if reload.contains(&s.panes[p].loc) {
                        load(s, p);
                    }
                }
            }
            Msg::Prop { id, update } => actions::props_update(s, id, update),
            Msg::Icon { key, rgba } => s.icons.arrived(key, rgba),
            Msg::Conflict(prompt) => actions::enqueue_conflict(s, *prompt),
            Msg::PluginMove(prompt) => actions::enqueue_plugin_move(s, *prompt),
            Msg::PluginCatalog(answer) => plugin_catalog::arrived(s, answer),
            Msg::PluginAction(action) => handle_plugin_action(s, *action),
            Msg::LoggedIn { pane, attempt, result } => {
                let current = s.login == Some(attempt);
                if current {
                    s.login = None;
                    s.notify_account();
                } else if result.is_err() {
                    continue;
                }
                match result {
                    Ok((account, drive)) => {
                        openexplorer_gdrive::log(&format!("conta Google conectada: {}", account.email));
                        s.status = tr!("main.account_connected_email", email = account.email);
                        s.drives.insert(account.email.clone(), drive);
                        s.tree.account_added(&account.email);
                        let email = account.email.clone();
                        match s.accounts.iter_mut().find(|a| a.email == account.email) {
                            Some(a) => *a = account,
                            None => s.accounts.push(account),
                        }
                        navigate(s, pane, Location::drive(email, Space::MyDrive));
                    }
                    Err(e) => {
                        openexplorer_gdrive::log(&format!("erro login Google: {e}"));
                        fail(s, e);
                    }
                }
            }
            Msg::Reached { pane, moves, result } => {
                // The pane moved on while the place was looked for.
                if s.panes[pane].moves != moves {
                    continue;
                }
                s.history.reached(pane, moves, result.is_ok());
                match result {
                    Ok(to) => {
                        s.status.clear();
                        actions::arrive(s, pane, to);
                    }
                    Err(e) => fail(s, e),
                }
            }
            Msg::Update(ans) => match ans {
                updater::Answer::Checked { manual, result } => {
                    s.updater.checking = false;
                    s.updater.checked_once = true;
                    let now_unix = updater::now_unix();
                    s.updater.last_checked = Some(now_unix);
                    updater::record_check(now_unix);
                    match result {
                        Ok(Some(rel)) => {
                            openexplorer_gdrive::log(&format!("atualização disponível: v{}", rel.version));
                            let already_staged_same = matches!(
                                &s.updater.download,
                                updater::DownloadState::Ready(st) if st.version == rel.version
                            );
                            // A download or install under way stays: a second one would write
                            // the same file.
                            let busy = matches!(s.updater.download, updater::DownloadState::Downloading { .. } | updater::DownloadState::Installing);
                            s.updater.release = Some(rel);
                            if !already_staged_same && !busy {
                                s.updater.download = updater::DownloadState::Idle;
                                if s.updater.support.is_ok()
                                    && s.updater.offer(s.settings.auto_update) == Some(updater::Offer::Automatic)
                                {
                                    actions::download_update(s);
                                }
                            }
                        }
                        Ok(None) => {
                            s.updater.check_error = None;
                            if manual {
                                s.status = tr!("main.youre_already_on_the_latest", version = updater::VERSION);
                            }
                        }
                        Err(e) => {
                            openexplorer_gdrive::log(&format!("erro verificar atualizações: {e}"));
                            s.updater.check_error = Some(e.clone());
                            if manual {
                                fail(s, e);
                            }
                        }
                    }
                }
                updater::Answer::Progress { received, total } => {
                    s.updater.download = updater::DownloadState::Downloading { received, total };
                }
                updater::Answer::Downloaded(result) => match result {
                    Ok(staged) => {
                        openexplorer_gdrive::log(&format!("atualização baixada e verificada: v{}", staged.version));
                        s.updater.download = updater::DownloadState::Ready(staged);
                    }
                    Err(e) => {
                        openexplorer_gdrive::log(&format!("erro baixar atualização: {e}"));
                        s.updater.download = updater::DownloadState::Failed(e);
                    }
                },
            },
        }
    }
    // Accounts on screen are asked what changed elsewhere, every few seconds; after the
    // messages, so a listing that just ended is read again here if changes came during it.
    if let Some(at) = power::poll(s, now) {
        tx.wake_at(at);
    }
    changed |= watch::tick(s, now);
    // Scheduled tasks whose time came start, after the messages: a run that just ended frees
    // the way for the next.
    changed |= tasks::tick(s, tx, now);
    accounts::tick(s, now);
    if let Some(at) = accounts::next_ask(s) {
        tx.wake_at(at);
    }
    changed |= local_changed(s, now, tx);
    // Procurar pasta's pane scrolls in its own window (see `poll_picker_window`).
    for p in (0..MAX_PANES).filter(|&p| p != PICKER_PANE) {
        changed |= bring_into_view(s, p, tx);
    }
    changed |= dragged_away(s, now, tx);
    changed |= preview::tick(s, now, tx);
    refresh_drive_map(s);
    // A drag of files held near the edge of a list or tree scrolls it.
    if autoscroll::tick(&mut s.autoscroll, &s.edges, |p| (ui::list_key(p), ui::tree_key(p)), ui::HEADER_H, now, tx) {
        changed |= drag_scrolled(s);
    }
    // Dismiss a conflict or plugin move dialog if its worker/script was cancelled externally.
    if matches!(&s.dialog, Some(actions::Dialog::Conflict(p)) if p.is_stale())
        || matches!(&s.dialog, Some(actions::Dialog::PluginMove(p)) if p.is_stale())
    {
        s.dialog = None;
        changed = true;
    }
    // A transfer conflict or plugin move prompt waiting for another dialog to close.
    if s.dialog.is_none() && !s.conflict_waiting.is_empty() {
        actions::next_conflict(s);
        changed = true;
    }
    if s.dialog.is_none() && !s.plugin_move_waiting.is_empty() {
        actions::next_plugin_move(s);
        changed = true;
    }
    if for_picker && s.picker_shown {
        s.notify_picker();
    }
    changed
}

/// What pane `p` brings into view once it shows it, in the window `tx` draws (the main
/// window's, or Procurar pasta's for its pane): the item of Mostrar na pasta once its folder
/// lists it, and the tree's node of the folder shown. Also closes the address field the
/// keyboard left. Whether anything changed.
fn bring_into_view(s: &mut State, p: usize, tx: &mut Tx) -> bool {
    let mut changed = false;
    // The address field closes when the keyboard leaves it (a click elsewhere), not for its own
    // right-click menu, which holds the keyboard while it shows.
    let its_menu = s.address_field_menu.is_some_and(|(mp, _)| mp == p);
    if !its_menu && s.address[p].as_ref().is_some_and(|a| !a.focused) {
        s.address[p] = None;
        changed = true;
    }
    // Mostrar na pasta: the item is selected and brought into view once its folder lists it.
    let pane = &mut s.panes[p];
    if let Some((id, name)) = pane.reveal.clone() {
        if let Some(i) = pane.index_of(&id) {
            pane.reveal = None;
            pane.selected = [id.clone()].into();
            pane.cursor = Some(id.clone());
            pane.anchor = Some(id.clone());
            reveal(s, p, i, &id, tx);
            changed = true;
        } else if !pane.loading {
            pane.reveal = None;
            if pane.error.is_none() {
                s.status = tr!("main.name_is_no_longer_in", name);
                changed = true;
            }
        }
    }
    // The tree brings the folder its pane shows into view, once that's in the tree.
    if tree::following(s, p) {
        let lines = tree::lines(s, p);
        if let Some(key) = tree::to_reveal(s, p, &lines) {
            tx.scroll_into_view_in(ui::tree_key(p), format!("t:{key}"));
            changed = true;
        }
    }
    changed
}

/// Sincronizar's Procurar pasta window: placed and sized as it opens, its pane's views kept in
/// view as the main window's are, and drawn again when something came for it.
fn poll_picker_window(s: &mut State, now: f64, tx: &mut Tx) -> bool {
    if s.is_placeholder {
        return false;
    }
    if std::mem::take(&mut s.picker_place_on_open) {
        let [w, h] = s.layout.picker;
        tx.resize_window_instant((w.max(layout::BROWSE_MIN[0]), h.max(layout::BROWSE_MIN[1])));
        tx.center_window();
    }
    let title = if s.tasks.browse.is_some() { tasks_ui::picker_title(s) } else { sync_ui::picker_title(s) };
    if s.picker_title != Some(title) {
        s.picker_title = Some(title);
        tx.set_title(title);
    }
    if s.picker_synced_font != Some(s.settings.font) {
        s.picker_synced_font = Some(s.settings.font);
        let (sans, mono) = s.settings.font.families();
        tx.set_font_families(sans, mono);
    }
    if s.picker_synced_render != Some(s.settings.text_render) {
        s.picker_synced_render = Some(s.settings.text_render);
        tx.set_font_smoothing(s.settings.text_render.smoothing());
    }
    sync_wheel(&mut s.picker_synced_wheel, s.settings.wheel_scroll, tx);
    let mut changed = std::mem::take(&mut s.picker_dirty);
    // What its actions say shows here too, and goes when its time is up.
    changed |= notice(s, now, &mut |text, how| tx.announce(text, how));
    if !s.status.is_empty() && now < s.status_until {
        tx.wake_at(s.status_until);
    }
    changed |= bring_into_view(s, PICKER_PANE, tx);
    if s.lasso.as_ref().is_some_and(|l| l.pane == PICKER_PANE) {
        changed |= lasso::step(s, now, tx);
    }
    changed
}

/// Procurar pasta's keys the pane leaves: F5 lists its folder again, Esc closes the window.
fn picker_window_key(s: &mut State, ev: &KeyEvent, _: &mut Tx) -> bool {
    if s.is_placeholder || ev.mods != Mods::default() {
        return false;
    }
    match ev.key {
        Key::Function(5) => {
            refresh(s, PICKER_PANE);
            true
        }
        // A menu of the view mode or of the search's scope closes first.
        Key::Escape if s.view_mode_menu.is_some() || s.search_scope_menu.is_some() => {
            s.view_mode_menu = None;
            s.search_scope_menu = None;
            true
        }
        Key::Escape if s.dialog.is_none() && s.menu.is_none() && s.tree_menu.is_none() && s.address_menu.is_none() && s.address_field_menu.is_none() && s.renaming.is_none() => {
            crate::sync::browse_close(s);
            true
        }
        _ => false,
    }
}

fn entry_of(f: DriveFile) -> Entry {
    Entry { id: f.id, name: f.name, is_dir: f.is_dir, size: f.size, modified: f.modified, target: f.target, mime: Some(f.mime), md5: f.md5, starred: f.starred, drive_origin: None }
}

/// Builds the column-4 origin metadata for a Google Drive search hit.
pub(crate) fn make_drive_origin(email: &str, f: &DriveFile, sd_names: &HashMap<String, String>, include_account: bool) -> model::DriveOrigin {
    let (shared_drive, place) = if let Some(sd_id) = &f.drive_id {
        let raw_name = sd_names.get(sd_id).cloned().unwrap_or_else(|| t!("main.shared_drive").into());
        let shown_name = model::shown(&raw_name);
        (Some((sd_id.clone(), raw_name)), shown_name)
    } else if f.owned_by_me == Some(true) {
        (None, t!("common.my_drive").into())
    } else {
        (None, t!("common.shared_with_me").into())
    };
    let label = if include_account { format!("{email} · {place}") } else { place };
    model::DriveOrigin {
        email: email.to_string(),
        shared_drive,
        owned_by_me: f.owned_by_me.unwrap_or(false),
        label,
    }
}

/// Lists `email`'s shared drives on a thread of their own and sends their names
/// ([`Msg::SharedDrives`]), so a search's results don't wait for them: they show "Drive
/// compartilhado" until the names come, then take them ([`name_shared_drives`]).
fn learn_shared_drives(drive: &Arc<Drive>, email: &str, out: &Sender<Msg>, wake: &Option<Waker>) {
    let (drive, email, out, wake) = (drive.clone(), email.to_string(), out.clone(), wake.clone());
    std::thread::spawn(move || {
        if let Ok(list) = drive.shared_drives() {
            let roles = list.iter().map(|d| (d.id.clone(), d.capabilities.clone())).collect();
            let names = list.into_iter().map(|d| (d.id, d.name)).collect();
            let _ = out.send(Msg::SharedDrives { email, names, roles });
            if let Some(w) = wake {
                w();
            }
        }
    });
}

/// The results of Drive searches on screen take `email`'s shared drives' names, now known.
fn name_shared_drives(s: &mut State, email: &str) {
    let Some(names) = s.shared_drive_names.get(email) else { return };
    for pane in &mut s.panes {
        if !pane.loc.is_drive_search() {
            continue;
        }
        let every_account = matches!(pane.loc, Location::DriveSearch(_));
        let mut renamed = false;
        for e in &mut pane.entries {
            let Some(o) = e.drive_origin.as_deref_mut() else { continue };
            let Some((id, name)) = o.shared_drive.as_mut() else { continue };
            let Some(real) = names.get(id.as_str()) else { continue };
            if o.email != email || name == real {
                continue;
            }
            name.clone_from(real);
            let place = model::shown(real);
            o.label = if every_account { format!("{email} · {place}") } else { place };
            renamed = true;
        }
        if renamed {
            pane.sort_entries();
            pane.version += 1;
        }
    }
}

fn entry_of_search(email: &str, f: DriveFile, sd_names: &HashMap<String, String>, include_account: bool) -> Entry {
    let origin = make_drive_origin(email, &f, sd_names, include_account);
    Entry { drive_origin: Some(Box::new(origin)), ..entry_of(f) }
}

fn pane_key(p: usize) -> String {
    format!("pane-{p}")
}

/// Whether the focused element (its key, as [`rune::Tx::focused`] names it) is the name field
/// of a rename in place (see `ui::rename_field`).
fn rename_focused(focused: &str) -> bool {
    focused == "rename-input" || focused.ends_with("/rename-input")
}

fn row_key(id: &str) -> String {
    format!("r:{id}")
}

// ---------------------------------------------------------------------------------------------
// Accounts

/// Opens a stored account: reads the client file and the credential store, so it runs off the
/// UI thread.
fn open_drive(email: &str) -> Result<Arc<Drive>, String> {
    // The client it signed in with: its refresh token is that client's.
    let cfg = ClientConfig::for_account(&store::client_of(email))?;
    let token = store::refresh_token(email)?;
    Ok(Arc::new(Drive::new(cfg, token)))
}

/// An account as a background job reaches it: by e-mail, with the [`Drive`] the app already
/// keeps for it, if any. Taken on the UI thread, opened on the job's.
struct AccountRef {
    email: String,
    kept: Option<Arc<Drive>>,
}

impl AccountRef {
    fn of(s: &State, email: &str) -> AccountRef {
        AccountRef { email: email.to_string(), kept: s.drives.get(email).cloned() }
    }

    /// The account's Drive: the one kept, or one opened now and handed to `poll` through
    /// `emit` to keep, so the next job finds it.
    fn open(self, emit: &dyn Fn(Msg)) -> Result<Arc<Drive>, String> {
        if let Some(drive) = self.kept {
            return Ok(drive);
        }
        let drive = open_drive(&self.email)?;
        emit(Msg::Opened { email: self.email, drive: drive.clone() });
        Ok(drive)
    }
}

/// Keeps an account a background job had to open, if it's still connected.
fn keep_drive(s: &mut State, email: String, drive: Arc<Drive>) {
    if s.accounts.iter().any(|a| a.email == email) {
        s.drives.entry(email).or_insert(drive);
    }
}

/// [`drive_task`] with two accounts' Drives: `work` gets `a`'s, then `b`'s.
fn drive_task_two<T>(
    s: &State,
    a: &str,
    b: &str,
    doing: &'static str,
    work: impl FnOnce(&Drive, &Drive) -> Result<T, String> + Send + 'static,
    done: impl FnOnce(Result<T, String>) -> Msg + Send + 'static,
) {
    let (first, second) = (AccountRef::of(s, a), AccountRef::of(s, b));
    background(s, move |emit| {
        let result = first.open(emit).and_then(|da| second.open(emit).and_then(|db| catch_panic(doing, || work(&da, &db))));
        emit(done(result));
    });
}

/// Runs `work` with `email`'s Drive on a background thread, then emits the message `done`
/// makes of what it gave. `doing` names the work in the error a panic in it ends with ("ler a
/// cota").
fn drive_task<T>(
    s: &State,
    email: &str,
    doing: &'static str,
    work: impl FnOnce(&Drive) -> Result<T, String> + Send + 'static,
    done: impl FnOnce(Result<T, String>) -> Msg + Send + 'static,
) {
    let account = AccountRef::of(s, email);
    background(s, move |emit| {
        let result = account.open(emit).and_then(|drive| catch_panic(doing, || work(&drive)));
        emit(done(result));
    });
}

pub(crate) fn connect_with(s: &mut State, p: usize, cfg: ClientConfig, tx: &mut Tx) -> Result<(), String> {
    let pending = oauth::begin(&cfg)?;
    tx.open_url(&pending.url).map_err(|e| tr!("common.couldnt_open_the_browser_error", error = format!("{:?}", e)))?;
    s.logins += 1;
    let attempt = s.logins;
    s.login = Some(attempt);
    s.status = t!("main.sign_in_in_the_browser").into();
    background(s, move |emit| {
        let result = catch_panic(t!("main.connect"), || {
            let tokens = pending.finish(&cfg)?;
            let client_id = cfg.client_id.clone();
            let drive = Drive::from_login(cfg, &tokens)?;
            let who = drive.about()?;
            let account = StoredAccount { email: who.email, name: who.name, client_id };
            store::save(account.clone(), drive.refresh_token())?;
            Ok((account, Arc::new(drive)))
        });
        emit(Msg::LoggedIn { pane: p, attempt, result });
    });
    Ok(())
}

fn disconnect(s: &mut State, email: &str) {
    if let Err(e) = store::remove(email) {
        fail(s, e);
        return;
    }
    s.drives.remove(email);
    s.shared_drive_names.remove(email);
    s.shared_drive_roles.remove(email);
    s.quotas.remove(email);
    s.cache.forget(email);
    s.tree.forget(email);
    s.watch.remove(email);
    s.accounts.retain(|a| a.email != email);
    for p in 0..MAX_PANES {
        let gone = |l: &Location| matches!(l, Location::Drive { email: e, .. } if e == email);
        s.panes[p].back.retain(|l| !gone(l));
        s.panes[p].forward.retain(|l| !gone(l));
        if !s.tabs[p].is_picker() {
            if matches!(&s.panes[p].loc, Location::Drive { email: e, .. } if e == email) {
                switch(s, p, Location::Mock(Vec::new()));
            } else if matches!(&s.panes[p].loc, Location::DriveSearch(_)) {
                if s.accounts.is_empty() {
                    switch(s, p, Location::Mock(Vec::new()));
                } else {
                    load(s, p);
                }
            }
        }
    }
    tabs::purge_locations(s, |l| matches!(l, Location::Drive { email: e, .. } if e == email), &Location::Mock(Vec::new()));
    if s.accounts.is_empty() {
        tabs::purge_locations(s, |l| matches!(l, Location::DriveSearch(_)), &Location::Mock(Vec::new()));
    }
    s.status = tr!("main.account_disconnected_email", email);
}

/// Asks Drive how much of `email`'s storage is used, on a background thread; the status bar
/// keeps showing the last answer meanwhile.
fn ask_quota(s: &mut State, email: &str) {
    if !s.accounts.iter().any(|a| a.email == email) {
        return;
    }
    s.quotas.entry(email.to_string()).or_insert(None);
    let who = email.to_string();
    drive_task(s, email, t!("common.read_the_storage_quota"), |d| d.quota(), move |result| Msg::Quota { email: who, result });
}

/// Ensures every connected cloud account has requested its storage quota at least once.
pub(crate) fn ensure_all_quotas(s: &mut State) {
    let emails: Vec<String> = s.accounts.iter().filter(|a| !s.quotas.contains_key(&a.email)).map(|a| a.email.clone()).collect();
    for email in emails {
        ask_quota(s, &email);
    }
    let pending: Vec<openexplorer_remote::Server> = s.servers.list.iter().filter(|sv| accounts::quota_unasked(s, sv)).cloned().collect();
    for sv in pending {
        accounts::ask_quota(s, &sv);
    }
}

/// Refreshes storage quotas for all connected cloud accounts.
pub(crate) fn refresh_all_quotas(s: &mut State) {
    let emails: Vec<String> = s.accounts.iter().map(|a| a.email.clone()).collect();
    for email in emails {
        ask_quota(s, &email);
    }
    let clouds: Vec<openexplorer_remote::Server> = s.servers.list.iter().filter(|sv| accounts::Account::of(sv).is_some()).cloned().collect();
    for sv in clouds {
        accounts::ask_quota(s, &sv);
    }
}

pub(crate) fn set_main_tab(s: &mut State, tab: MainTab) {
    s.main_tab = tab;
    s.view_menu_open = false;
    s.more_menu_open = false;
    s.view_mode_menu = None;
    s.search_scope_menu = None;
    if tab == MainTab::Accounts {
        ensure_all_quotas(s);
    }
}

/// Switches between 1, 2, and 4 visible panes in `Explorar`, persisting the choice.
pub(crate) fn set_pane_layout(s: &mut State, layout: settings::PaneLayout) {
    let before = s.settings.pane_layout.count();
    s.settings.pane_layout = layout;
    s.settings.save();
    s.view_menu_open = false;
    s.view_mode_menu = None;
    s.search_scope_menu = None;
    s.menu = None;
    s.tree_menu = None;
    s.address_menu = None;
    s.tab_menu = None;
    s.address_field_menu = None;
    let count = layout.count();
    if s.active >= count {
        s.active = 0;
    }
    // A pane shown again is read again: while hidden it wasn't watched (B2's polling skips it).
    for p in before..count {
        if !s.tabs[p].is_picker() {
            load(s, p);
        }
    }
    if s.renaming.as_ref().is_some_and(|(p, _)| *p >= count) {
        s.renaming = None;
    }
    if s.lasso.as_ref().is_some_and(|l| l.pane >= count) {
        s.lasso = None;
    }
    s.main_tab = MainTab::Explore;
    sync_plugin_roots(s);
}

/// Keeps plugin filesystem confinement aligned with the local folders whose plugin views are
/// currently visible on screen.
pub(crate) fn sync_plugin_roots(s: &State) {
    let (view_roots, open_local_roots) = if s.main_tab == MainTab::Explore {
        let count = s.settings.pane_layout.count();
        let mut views = Vec::new();
        let mut locals = Vec::new();
        for p in 0..count {
            if !s.tabs[p].is_picker()
                && let Location::Local(dir) = &s.panes[p].loc
            {
                locals.push(dir.clone());
                if s.panes[p].has_active_plugin_view() {
                    views.push(dir.clone());
                }
            }
        }
        (views, locals)
    } else {
        (Vec::new(), Vec::new())
    };
    s.plugins.sync_roots(view_roots, &open_local_roots);
}

/// Sets the file display mode (Extra large / Large / Medium icons, List, Details) for pane `p`.
pub(crate) fn set_view_mode(s: &mut State, p: usize, mode: model::ViewMode) {
    s.active = p;
    s.view_mode_menu = None;
    // Este Computador always shows tiles: its folders keep the mode the user picked.
    if s.panes[p].loc == Location::Computer {
        return;
    }
    s.panes[p].view_mode = mode;
    s.panes[p].plugin_view = None;
    sync_plugin_roots(s);
    if s.lasso.as_ref().is_some_and(|l| l.pane == p) {
        s.lasso = None;
    }
}

/// Cycles pane `p` directly to the next file display mode.
pub(crate) fn cycle_view_mode(s: &mut State, p: usize) {
    let next = s.panes[p].view_mode.next();
    set_view_mode(s, p, next);
}

/// Opens `loc` in pane `p` (0 = left, 1 = right) and switches to `Explorar`.
pub(crate) fn open_account_in_pane(s: &mut State, p: usize, loc: Location) {
    s.main_tab = MainTab::Explore;
    if s.tabs[p].is_picker() {
        tabs::open_new_tab(s, p, loc);
    } else {
        navigate(s, p, loc);
    }
}

// ---------------------------------------------------------------------------------------------
// Navigation

/// Lists the pane's current folder again, whole: Atualizar, and every reload after a change.
fn load(s: &mut State, p: usize) {
    list(s, p, true);
}

/// Once a second, lists again each local folder shown whose modified time moved since its
/// listing was read: another program added, renamed or deleted something in it. Only the time
/// is asked, never a watch kept open on the folder: an open watch on `a\b` makes renaming `a`
/// fail with "Access denied" and keeps a USB disk from being ejected. A folder a server answers
/// for has no time recorded when it's listed (see [`mounts::on_local_disk`]) and keeps Atualizar
/// only, since asking a computer that's off would hold the window. Whether a pane's listing was
/// read again.
fn local_changed(s: &mut State, now: f64, tx: &mut Tx) -> bool {
    let shown = 0..s.settings.pane_layout.count();
    if !shown.clone().any(|p| s.panes[p].folder_time.is_some()) {
        return false;
    }
    if now < s.local_check_at {
        tx.wake_at(s.local_check_at);
        return false;
    }
    s.local_check_at = now + 1.0;
    tx.wake_at(s.local_check_at);
    let mut changed = false;
    for p in shown {
        let pane = &s.panes[p];
        let (Location::Local(dir), Some((read, time))) = (&pane.loc, &pane.folder_time) else { continue };
        if read != dir || pane.loading || s.tabs[p].is_picker() {
            continue;
        }
        // Different, not newer: a folder put back from a copy can carry an older time. A folder
        // gone reads as no time, listed once (showing the error) and then left alone.
        if model::folder_time(dir) == *time {
            continue;
        }
        load(s, p);
        changed = true;
    }
    changed
}

/// The disks or their names changed: the panes showing Este Computador list them again.
pub(crate) fn computer_changed(s: &mut State) {
    for p in 0..MAX_PANES {
        if s.panes[p].loc == Location::Computer {
            load(s, p);
        }
    }
}

/// Este Computador's rows: the disks the app keeps, by the names the system gave.
fn computer_entries(s: &State) -> Vec<Entry> {
    s.local_drives
        .iter()
        .map(|(root, kind)| {
            let id = mounts::disk_id(root);
            Entry { id, name: tree::disk_name(s, root, *kind), is_dir: true, size: None, modified: None, target: None, mime: None, md5: None, starred: false, drive_origin: None }
        })
        .collect()
}

/// Atualizar: [`load`], with a Dropbox or OneDrive folder read whole rather than from its kept
/// listing.
fn refresh(s: &mut State, p: usize) {
    // Este Computador: the disks read again, a `subst` the system didn't tell about too.
    if s.panes[p].loc == Location::Computer {
        tree::read_drives(s);
        tree::read_drive_names(s);
        tree::read_space(s);
    }
    dropbox::forget_shown(s, p);
    onedrive::forget_shown(s, p);
    load(s, p);
}

/// The app changed the folders at `reload` itself, and Drive's change log may not show it yet:
/// their cached listings aren't trusted on the log's word until read again.
fn changed_here(s: &mut State, reload: &[Location]) {
    for k in reload.iter().filter_map(cache::key) {
        s.cache.unverify(&k);
    }
}

/// [`Msg::Placed`]: an item leaves the folder it was moved out of, or replaced in, and arrives
/// where Google put it, in the panes showing those folders and in the listings kept of them, as
/// soon as Google or the server answered, without reading the folders again. A renamed item's
/// new row takes the place of its old one: on Drive under the same id, on a server under its
/// new name, still selected and focused if the old one was. A folder moving also changes
/// the tree's folders there. A pane still reading that folder may get an answer from before
/// the change: it's read again at the job's end (see [`State::relist`]).
fn placed(s: &mut State, what: actions::Placed) {
    let mut folders = Vec::new();
    // The panes where what left was selected, or had the keyboard: a renamed server item
    // arrives under another id in the same pane, and keeps both.
    let mut held: Vec<(usize, bool, bool)> = Vec::new();
    if let Some((loc, id)) = what.left {
        let mut was_dir = false;
        let at = places_showing(s, &loc);
        for &p in &at {
            let pane = &mut s.panes[p];
            held.push((p, pane.selected.contains(&id), pane.cursor.as_deref() == Some(id.as_str())));
            was_dir |= pane.entry(&id).is_some_and(|e| e.is_dir);
            pane.entries.retain(|e| e.id != id);
            pane.version += 1;
            pane.prune_selection();
        }
        keep_placed(s, &loc, &at, |entries| entries.retain(|e| e.id != id));
        if was_dir {
            folders.push(loc);
        }
    }
    if let Some((loc, entry)) = what.arrived {
        let at = places_showing(s, &loc);
        for &p in &at {
            let pane = &mut s.panes[p];
            pane.entries.retain(|e| e.id != entry.id);
            pane.append_entries(vec![entry.clone()]);
            if let Some(&(_, selected, cursor)) = held.iter().find(|h| h.0 == p) {
                if selected {
                    pane.selected.insert(entry.id.clone());
                }
                if cursor {
                    pane.cursor = Some(entry.id.clone());
                }
            }
        }
        keep_placed(s, &loc, &at, |entries| {
            entries.retain(|e| e.id != entry.id);
            entries.push(entry.clone());
        });
        if entry.is_dir {
            folders.push(loc);
        }
    }
    for loc in folders {
        tree::reread(s, &loc);
    }
}

/// The panes showing the folder `loc` names: that place, or for Drive, the same folder of the
/// same account reached another way (as Drive names a moved item's folder, by its id alone).
/// Those still reading it are noted, to be read again (see [`State::relist`]).
fn places_showing(s: &mut State, loc: &Location) -> Vec<usize> {
    let folder = actions::drive_folder(loc);
    let at: Vec<usize> = (0..MAX_PANES).filter(|&p| s.panes[p].loc == *loc || (folder.is_some() && actions::drive_folder(&s.panes[p].loc) == folder)).collect();
    for &p in &at {
        if s.panes[p].loading && !s.relist.contains(&s.panes[p].loc) {
            s.relist.push(s.panes[p].loc.clone());
        }
    }
    at
}

/// The listings kept of `loc` and of the panes `at` showing its folder, if any, changed by
/// `change`; known valid at no point in the change log, so they're read again on opening.
fn keep_placed(s: &mut State, loc: &Location, at: &[usize], change: impl Fn(&mut Vec<Entry>)) {
    let mut keys: Vec<cache::Key> = std::iter::once(loc).chain(at.iter().map(|&p| &s.panes[p].loc)).filter_map(cache::key).collect();
    keys.dedup();
    for k in keys {
        let Some(listing) = s.cache.get(&k) else { continue };
        let mut entries = (*listing.entries).clone();
        change(&mut entries);
        s.cache.put(k, Arc::new(entries), None);
    }
}

/// For a Drive folder at `loc`: whether its cached listing may be kept on the change log's word
/// (only on opening it, not `fresh`), and whether a fresh listing of it records where in the
/// log it's valid (any [`watch::Provable`] folder).
fn checks(s: &State, loc: &Location, fresh: bool) -> (Option<watch::Provable>, Option<watch::Provable>) {
    let provable = watch::provable(&s.cache, loc);
    (provable.clone().filter(|_| !fresh), provable)
}

/// Seconds since 1970 by the system clock.
fn now_secs() -> u64 {
    SystemTime::now().duration_since(SystemTime::UNIX_EPOCH).map_or(0, |d| d.as_secs())
}

/// Lists the pane's current folder: in place for local and simulated folders, in the
/// background for Drive. Unless `fresh`, a Drive folder whose cached listing the change log
/// proves unchanged keeps it instead of being read again.
fn list(s: &mut State, p: usize, fresh: bool) {
    // Every load gets a new number, so a Drive answer for a folder left since is dropped,
    // whatever the pane shows now.
    let request = s.live[p].fetch_add(1, Ordering::Relaxed) + 1;
    s.drive_search_warnings[p].clear();
    if s.panes[p].loc == Location::Computer {
        let entries = computer_entries(s);
        let pane = &mut s.panes[p];
        pane.free = None;
        pane.set_entries(Ok(entries));
        return;
    }
    // Multi-account Google Drive search across every connected account.
    if let Location::DriveSearch(q) = &s.panes[p].loc {
        let text = q.text.clone();
        if s.accounts.is_empty() {
            let pane = &mut s.panes[p];
            pane.loading = false;
            pane.error = Some(t!("main.connect_at_least_one_google").into());
            pane.entries.clear();
            pane.version += 1;
            return;
        }
        let targets: Vec<(AccountRef, Option<HashMap<String, String>>)> = s
            .accounts
            .iter()
            .map(|a| (AccountRef::of(s, &a.email), s.shared_drive_names.get(&a.email).cloned()))
            .collect();
        let pane = &mut s.panes[p];
        pane.loading = true;
        pane.error = None;
        pane.free = None;
        let live = s.live[p].clone();
        let (out, wake) = (s.outbox.clone(), s.waker.clone());
        let per_account_workers = 16usize.div_ceil(targets.len().max(1)).clamp(4, 16);
        std::thread::spawn(move || {
            let send = |out: &Sender<Msg>, wake: &Option<Waker>, msg: Msg| {
                let _ = out.send(msg);
                if let Some(w) = wake {
                    w();
                }
            };
            let seen = std::sync::Mutex::new(std::collections::HashSet::<String>::new());
            let sent_first = std::sync::Mutex::new(false);
            let warnings = std::sync::Mutex::new(Vec::<(String, String)>::new());
            let succeeded = std::sync::atomic::AtomicUsize::new(0);
            std::thread::scope(|scope| {
                for (account, cached_sd) in targets {
                    let email = account.email.clone();
                    let text = text.as_str();
                    let (out, wake) = (out.clone(), wake.clone());
                    let (live, seen, sent_first, warnings, succeeded) = (&live, &seen, &sent_first, &warnings, &succeeded);
                    scope.spawn(move || {
                        let emit = |msg: Msg| send(&out, &wake, msg);
                        let drive = match catch_panic(t!("main.open_account"), || account.open(&emit)) {
                            Ok(d) => d,
                            Err(e) => {
                                warnings.lock().unwrap().push((email, e));
                                return;
                            }
                        };
                        // The shared drives' names come alongside, not ahead of the search;
                        // asked again once a result names a drive not known yet.
                        let mut asked = cached_sd.is_none();
                        if asked {
                            learn_shared_drives(&drive, &email, &out, &wake);
                        }
                        let sd_names = cached_sd.unwrap_or_default();
                        let res = catch_panic(t!("common.search_task"), || {
                            drive.search_with_workers(text, &openexplorer_gdrive::search::Within::Everything, per_account_workers, |files, _more| {
                                if !asked && files.iter().any(|f| f.drive_id.as_ref().is_some_and(|id| !sd_names.contains_key(id))) {
                                    asked = true;
                                    learn_shared_drives(&drive, &email, &out, &wake);
                                }
                                let entries: Vec<Entry> = {
                                    let mut guard = seen.lock().unwrap();
                                    files
                                        .into_iter()
                                        .filter(|f| guard.insert(f.id.clone()))
                                        .map(|f| entry_of_search(&email, f, &sd_names, true))
                                        .collect()
                                };
                                if !entries.is_empty() {
                                    // Hold `sent_first` across `emit` so the `first: true` page strictly precedes any `first: false` page.
                                    let mut first_guard = sent_first.lock().unwrap();
                                    let first = !*first_guard;
                                    *first_guard = true;
                                    emit(Msg::Listed { pane: p, request, part: Part::Page { first, more: true }, result: Ok(entries), at: None });
                                }
                                live.load(Ordering::Relaxed) == request
                            })
                        });
                        match res {
                            Ok(()) => {
                                succeeded.fetch_add(1, Ordering::Relaxed);
                            }
                            Err(e) => warnings.lock().unwrap().push((email, e)),
                        }
                    });
                }
            });
            if live.load(Ordering::Relaxed) != request {
                return;
            }
            let warns = warnings.into_inner().unwrap();
            let ok_count = succeeded.into_inner();
            let first = !*sent_first.lock().unwrap();
            if ok_count == 0 && !warns.is_empty() {
                let combined = warns.iter().map(|(e, msg)| format!("{e}: {msg}")).collect::<Vec<_>>().join(" · ");
                send(&out, &wake, Msg::Listed { pane: p, request, part: Part::Page { first, more: false }, result: Err(combined), at: None });
            } else {
                if !warns.is_empty() {
                    send(&out, &wake, Msg::DriveSearchWarnings { pane: p, request, warnings: warns });
                }
                send(&out, &wake, Msg::Listed { pane: p, request, part: Part::Page { first, more: false }, result: Ok(Vec::new()), at: None });
            }
        });
        return;
    }
    // A search of the computer asks the index service, on a thread: milliseconds.
    if let Location::Found(f) = &s.panes[p].loc {
        let (f, show_hidden) = ((**f).clone(), s.settings.show_hidden);
        let pane = &mut s.panes[p];
        pane.loading = true;
        pane.error = None;
        pane.free = None;
        // In WSL or on the network, where the index has nothing: read there, the results
        // coming in pages as they're found.
        if f.within.as_deref().is_some_and(finder::elsewhere) {
            s.found[p] = None;
            let live = s.live[p].clone();
            background(s, move |emit| {
                let alive = || live.load(Ordering::Relaxed) == request;                let mut first = true;
                let result = catch_panic(t!("common.search_task"), || {
                    finder::search_elsewhere(&f, show_hidden, &alive, &mut |entries, more| {                        emit(Msg::Listed { pane: p, request, part: Part::Page { first, more }, result: Ok(entries), at: None });                        first = false;
                    })
                });
                if let Err(e) = result {
                    emit(Msg::Listed { pane: p, request, part: Part::Page { first, more: false }, result: Err(e), at: None });
                }
            });
            return;
        }
        background(s, move |emit| {
            let (result, info) = finder::search(&f, show_hidden);
            emit(Msg::Found { pane: p, request, result, info });
        });
        return;
    }
    // The network's folders on a thread: a computer that's off, or a distribution starting,
    // would hold the window for seconds.
    if let Location::Local(dir) = &s.panes[p].loc
        && network::is_remote(dir)
    {
        let (dir, show_hidden) = (dir.clone(), s.settings.show_hidden);
        let pane = &mut s.panes[p];
        pane.loading = true;
        pane.error = None;
        pane.free = None;
        background(s, move |emit| {
            let result = catch_panic(t!("common.list"), || model::read_local(&dir, show_hidden).map_err(|e| format!("{}: {e}", dir.display())));
            emit(Msg::Listed { pane: p, request, part: Part::WHOLE, result, at: None });
        });
        return;
    }
    // A cloud account's storage, the first time one of its folders opens.
    if let Location::Server { server, .. } = &s.panes[p].loc
        && accounts::quota_unasked(s, server)
    {
        let sv = (**server).clone();
        accounts::ask_quota(s, &sv);
    }
    if accounts::load(s, p, request, fresh) {
        return;
    }
    if let Location::Server { .. } = &s.panes[p].loc {
        return servers::load(s, p, request);
    }
    let Location::Drive { email, space, path } = s.panes[p].loc.clone() else {
        let show_hidden = s.settings.show_hidden;
        let State { panes, mock, .. } = s;
        panes[p].load_now(mock, show_hidden);
        drop_stale_rename(s, p);
        return;
    };
    // The account's storage, the first time one of its folders opens.
    if !s.quotas.contains_key(&email) {
        ask_quota(s, &email);
    }
    let account = AccountRef::of(s, &email);
    let cached_sd = s.shared_drive_names.get(&email).cloned();
    let (names_out, names_wake) = (s.outbox.clone(), s.waker.clone());
    let key = cache::key(&s.panes[p].loc);
    // A folder seen this session shows at once; the fresh listing then replaces it whole.
    let in_memory = key.as_ref().and_then(|k| s.cache.get(k)).cloned();
    // A folder in My Drive can keep its cached listing when the change log proves it unchanged
    // (see [`watch::verdict`]); such a listing then records where in the log it's valid. Atualizar
    // and every reload after a change read it whole all the same.
    let (check, provable) = checks(s, &s.panes[p].loc, fresh);
    let watched = provable.as_ref().and_then(|_| watch::token(s, &email));
    let pane = &mut s.panes[p];
    let mut quiet = in_memory.is_some();
    if let Some(listing) = &in_memory {
        pane.set_entries(Ok(listing.entries.to_vec()));
    }
    pane.loading = true;
    pane.error = None;
    let live = s.live[p].clone();
    let folder = path.last().map(|(id, _)| id.clone());
    background(s, move |emit| {
        let listed = |part, result| Msg::Listed { pane: p, request, part, result, at: None };
        // Else one from an earlier run, read here off the UI thread.
        let mut cached = in_memory;
        if !quiet && let Some(listing) = key.as_ref().and_then(cache::load_disk) {
            emit(listed(Part::Cached, Ok(listing.entries.to_vec())));
            quiet = true;
            cached = Some(listing);
        }
        let drive = match account.open(emit) {
            Ok(d) => d,
            Err(e) => return emit(listed(Part::Page { first: !quiet, more: false }, Err(e))),
        };
        let started = now_secs();
        let mut token = None;
        if let Some(check) = &check {
            let verdict = catch_panic(t!("common.read_the_changes_in_drive"), || {
                Ok(watch::verdict(cached.as_ref(), check, started, |token, pages| drive.changes_within(token, pages), || drive.root_id()))
            });
            match (verdict, cached.take()) {
                (Ok(watch::Verdict::Unchanged(pos)), Some(listing)) => {
                    openexplorer_gdrive::log(&format!("  sem mudanças: {} itens mantidos do cache", listing.entries.len()));
                    return emit(Msg::Unchanged { pane: p, request, listing: cache::Listing { pos: Some(pos), ..listing } });
                }
                (Ok(watch::Verdict::Fetch(t)), _) => token = t,
                _ => {}
            }
        }
        drop(cached);
        // Where the listing about to be read is valid: a point in the log from before its first
        // page, so whatever changes while it's read is still ahead of it in the log.
        if provable.is_some() {
            token = token.or(watched).or_else(|| drive.start_page_token().ok());
        }
        let at = token.map(|token| cache::Pos { token, fetched: started });
        // Without a cached listing each page shows as soon as it lands, so a big folder fills
        // in instead of staying blank. With one, pages are gathered and replace it in one go,
        // so the list doesn't shrink to the first page and grow back.
        let mut first = true;
        let mut gathered = Vec::new();
        let mut page = |files: Vec<DriveFile>, more: bool| {
            let entries = files.into_iter().map(entry_of);
            if quiet {
                gathered.extend(entries);
                if !more {
                    emit(Msg::Listed { pane: p, request, part: Part::WHOLE, result: Ok(std::mem::take(&mut gathered)), at: at.clone() });
                }
            } else {
                emit(Msg::Listed { pane: p, request, part: Part::Page { first, more }, result: Ok(entries.collect()), at: if more { None } else { at.clone() } });
                first = false;
            }
            live.load(Ordering::Relaxed) == request
        };
        // A panic here (a bad value from Drive, say) must not leave the pane loading forever.
        let result = catch_panic(t!("common.list"), || match (&space, folder.as_deref()) {
            (Space::MyDrive, f) => drive.list(f.unwrap_or("root"), None, &mut page),
            (Space::Shared { id, .. }, f) => drive.list(f.unwrap_or(id), Some(id), &mut page),
            (Space::Trash, Some(f)) => drive.list_trashed(f, &mut page),
            // A folder opened from Compartilhados comigo, Com estrela or Recentes lists as any
            // folder, in whichever drive it sits.
            (Space::SharedWithMe | Space::Starred | Space::Recent | Space::Search(_), Some(f)) => drive.list(f, None, &mut page),
            (Space::Search(q), None) => {
                // The shared drives' names come alongside, not ahead of the search; asked again
                // once a result names a drive not known yet.
                let mut asked = cached_sd.is_none();
                if asked {
                    learn_shared_drives(&drive, &email, &names_out, &names_wake);
                }
                let sd_names = cached_sd.unwrap_or_default();
                let mut first_search = true;
                let mut search_page = |files: Vec<DriveFile>, more: bool| {
                    if !asked && files.iter().any(|f| f.drive_id.as_ref().is_some_and(|id| !sd_names.contains_key(id))) {
                        asked = true;
                        learn_shared_drives(&drive, &email, &names_out, &names_wake);
                    }
                    let entries: Vec<Entry> = files.into_iter().map(|f| entry_of_search(&email, f, &sd_names, false)).collect();
                    emit(Msg::Listed { pane: p, request, part: Part::Page { first: first_search, more }, result: Ok(entries), at: None });
                    first_search = false;
                    live.load(Ordering::Relaxed) == request
                };
                drive.search(&q.text, &q.within, &mut search_page)
            }
            (Space::SharedWithMe | Space::Starred | Space::Recent | Space::Trash, None) => match space.view() {
                Some(v) => drive.view(v, &mut page),
                None => Ok(()),
            },
            // The shared drives show as folders.
            (Space::SharedDrives, _) => drive.shared_drives().map(|list| {
                let map: HashMap<String, String> = list.iter().map(|d| (d.id.clone(), d.name.clone())).collect();
                let roles = list.iter().map(|d| (d.id.clone(), d.capabilities.clone())).collect();
                emit(Msg::SharedDrives { email: email.clone(), names: map, roles });
                list.into_iter()
                    .map(|d| Entry {
                        name: if d.hidden { tr!("main.name_hidden", name = d.name) } else { d.name },
                        id: d.id,
                        is_dir: true,
                        size: None,
                        modified: None,
                        target: None,
                        mime: None,
                        md5: None,
                        starred: false,
                        drive_origin: None,
                    })
                    .collect::<Vec<_>>()
            }).map(|entries| emit(listed(Part::WHOLE, Ok(entries)))),
        });
        if let Err(e) = result {
            // Over a cached or partly shown listing, keep it and only report the error.
            emit(listed(Part::Page { first: first && !quiet, more: false }, Err(e)));
        }
    });
}

fn switch(s: &mut State, p: usize, loc: Location) {
    s.active = p;
    s.search_scope_menu = None;
    s.search_scope[p] = match &loc {
        Location::DriveSearch(_) => model::DriveSearchScope::AllAccounts,
        Location::Drive { space: Space::Search(q), path, .. } if path.is_empty() => {
            if q.within == openexplorer_gdrive::search::Within::Everything {
                model::DriveSearchScope::Account
            } else {
                model::DriveSearchScope::Here
            }
        }
        _ => model::DriveSearchScope::Here,
    };
    if s.renaming.as_ref().is_some_and(|(rp, _)| *rp == p) {
        s.renaming = None;
    }
    // A keyboard glide or a sort's reorder from the folder left doesn't carry into the next one.
    s.kbd_sel[p].stop();
    s.row_reorder[p].clear();
    s.panes[p].go(loc);
    sync_plugin_roots(s);
    list(s, p, false);
    tree::follow(s, p);
}

/// Ends a rename whose item a reload took out of pane `p` (deleted or moved by another
/// operation): its field is gone, and the pane's keys would otherwise stay with it.
fn drop_stale_rename(s: &mut State, p: usize) {
    if let Some((rp, item)) = &s.renaming
        && *rp == p
        && s.panes[p].entry(&item.id).is_none()
        && !s.panes[p].loading
    {
        s.renaming = None;
    }
}

/// Goes to `loc` as a step the reader can take back with Voltar.
fn navigate(s: &mut State, p: usize, loc: Location) {
    // The folder holding an encrypted folder opens it, once its password is known.
    let loc = encrypted::opened(s, loc);
    if encrypted::asks(s, p, &loc) {
        return;
    }
    let pane = &mut s.panes[p];
    if pane.loc == loc {
        s.active = p;
        return;
    }
    let from = std::mem::replace(&mut pane.loc, loc.clone());
    pane.back.push(from);
    pane.forward.clear();
    switch(s, p, loc);
}

fn handle_plugin_action(s: &mut State, mut action: plugins::PluginAction) {
    if !action.is_live() {
        action.settle_err("cancelled");
        return;
    }
    if s.dialog.is_some() {
        action.settle_err("a dialog is open");
        return;
    }
    let plugin_id = action.plugin_id().to_string();
    if !s.plugins.is_plugin_enabled(&plugin_id) {
        action.settle_err("plugin is disabled");
        return;
    }
    let roots = s.plugins.roots_for_plugin(&plugin_id);
    match &action {
        plugins::PluginAction::Navigate { path, .. } => {
            let clean = match plugins::check_action_confined_path(path, &roots, true) {
                Ok(p) => p,
                Err(e) => {
                    action.settle_err(&e);
                    return;
                }
            };
            let Ok(canon_target) = std::fs::canonicalize(&clean) else {
                action.settle_err("folder unavailable");
                return;
            };
            let pane_count = s.settings.pane_layout.count().min(MAX_PANES);
            let visible = |p: usize| p < pane_count && !s.tabs[p].is_picker();
            let matches_pane = |p: usize| {
                if let Location::Local(cur) = &s.panes[p].loc
                    && let Ok(canon_cur) = std::fs::canonicalize(cur)
                {
                    canon_target.starts_with(&canon_cur)
                } else {
                    false
                }
            };
            let target_pane = (visible(s.active)
                && s.panes[s.active].has_active_plugin_view()
                && matches_pane(s.active))
            .then_some(s.active)
            .or_else(|| {
                (0..pane_count).find(|&p| visible(p) && s.panes[p].has_active_plugin_view() && matches_pane(p))
            })
            .or_else(|| (visible(s.active) && matches_pane(s.active)).then_some(s.active));
            let Some(p) = target_pane else {
                action.settle_err("target folder is no longer open");
                return;
            };
            let expected = Location::Local(clean.clone());
            navigate(s, p, Location::Local(clean));
            if s.panes[p].loc == expected {
                s.panes[p].plugin_view = None;
                sync_plugin_roots(s);
                action.settle_ok();
            } else {
                action.settle_err("navigation blocked");
            }
        }
        plugins::PluginAction::Open { path, .. } => {
            if !s.plugins.plugin_allows_open(&plugin_id) {
                action.settle_err("permission required: openFiles");
                return;
            }
            let clean = match plugins::check_action_confined_path(path, &roots, false) {
                Ok(p) => p,
                Err(e) => {
                    action.settle_err(&e);
                    return;
                }
            };
            match crate::ops::open(&clean) {
                Ok(()) => action.settle_ok(),
                Err(e) => action.settle_err(&e),
            }
        }
    }
}

fn go_back(s: &mut State, p: usize) {
    let pane = &mut s.panes[p];
    if let Some(loc) = pane.back.pop() {
        pane.forward.push(pane.loc.clone());
        switch(s, p, loc);
    }
}

fn go_forward(s: &mut State, p: usize) {
    let pane = &mut s.panes[p];
    if let Some(loc) = pane.forward.pop() {
        pane.back.push(pane.loc.clone());
        switch(s, p, loc);
    }
}

/// The mouse's side buttons over pane `p`: Voltar and Avançar, as in Explorer. Other extra
/// buttons (the wheel's press) are left to the system.
fn side_button(s: &mut State, p: usize, button: rune::PointerButton) -> bool {
    let side = matches!(button, rune::PointerButton::Back | rune::PointerButton::Forward);
    if s.tabs[p].is_picker() {
        return side;
    }
    match button {
        rune::PointerButton::Back => go_back(s, p),
        rune::PointerButton::Forward => go_forward(s, p),
        _ => return false,
    }
    true
}

/// The side buttons anywhere else in the window: the active pane's, while Explorar shows.
fn side_button_in_window(s: &mut State, button: rune::PointerButton) -> bool {
    let p = s.active;
    s.main_tab == MainTab::Explore && side_button(s, p, button)
}

/// The keyboard's Voltar and Avançar keys with the focus outside the panes (the toolbar, or
/// nothing focused): like the mouse's side buttons, the active pane's. Not while a new name is
/// typed in a list: the pane stays where the name goes.
fn browser_key_in_window(s: &mut State, key: &Key, tx: &Tx) -> bool {
    if s.renaming.is_some() && tx.focused().is_some_and(rename_focused) {
        return false;
    }
    match key {
        Key::BrowserBack => side_button_in_window(s, rune::PointerButton::Back),
        Key::BrowserForward => side_button_in_window(s, rune::PointerButton::Forward),
        _ => false,
    }
}

fn open(s: &mut State, p: usize, id: &str) {
    actions::remember_search(s, p);
    let pane = &mut s.panes[p];
    let Some(e) = pane.entry(id).cloned() else { return };
    if !e.is_dir {
        return actions::open_file(s, p, &e);
    }
    if actions::found_folder(&pane.loc, &e).is_some() {
        return actions::open_found_folder(s, p, &e);
    }
    let loc = folder_in(&pane.loc, &e);
    navigate(s, p, loc);
}

/// A middle click on item `id` of pane `p`: a folder opens in a new tab behind the one in view,
/// as in Explorer; a file, nothing. Procurar pasta has no tabs.
fn open_behind(s: &mut State, p: usize, id: &str) {
    let Some(e) = s.panes[p].entry(id) else { return };
    if p == PICKER_PANE || !e.is_dir {
        return;
    }
    let loc = encrypted::opened(s, folder_in(&s.panes[p].loc, e));
    tabs::open_tab_behind(s, p, loc);
}

/// Where folder `e` of `at` opens.
pub(crate) fn folder_in(at: &Location, e: &Entry) -> Location {
    let mut loc = at.clone();
    match &mut loc {
        // A folder found opens where it is.
        Location::Found(_) => loc = Location::Local(PathBuf::from(&e.id)),
        // A disk opens at its root.
        Location::Computer => loc = Location::Local(PathBuf::from(&e.id)),
        Location::Local(dir) => dir.push(&e.name),
        Location::Mock(segs) => segs.push(e.name.clone()),
        Location::Drive { space: space @ Space::SharedDrives, .. } => *space = Space::Shared { id: e.id.clone(), name: e.name.clone() },
        Location::Drive { path, .. } => path.push((e.target.clone().unwrap_or_else(|| e.id.clone()), e.name.clone())),
        // A folder found in every account opens where it sits (`actions::open_found_folder`).
        // Here is where it opens when that can't be found: as one found in its own account
        // does, under that account's search for the same words, so the address says where it
        // came from and Up goes back to the results.
        Location::DriveSearch(q) => {
            if let Some(o) = e.drive_origin.as_deref() {
                let target_id = e.target.clone().unwrap_or_else(|| e.id.clone());
                let search = model::Search { text: q.text.clone(), within: openexplorer_gdrive::search::Within::Everything, place: actions::all_of_drive() };
                loc = Location::Drive { email: o.email.clone(), space: Space::Search(Box::new(search)), path: vec![(target_id, e.name.clone())] };
            }
        }
        // A folder found opens where it is.
        Location::Server { server, .. } => {
            let segs = servers::segs_of(at, e);
            loc = servers::folder(server, segs);
        }
    }
    loc
}

fn go_up(s: &mut State, p: usize) {
    let mut loc = s.panes[p].loc.clone();
    // From a disk's top up to Este Computador, landing on the disk.
    if let Location::Local(dir) = &loc
        && mounts::is_disk_root(dir, &s.local_drives)
    {
        let id = mounts::disk_id(dir);
        navigate(s, p, Location::Computer);
        let pane = &mut s.panes[p];
        pane.selected = [id.clone()].into();
        pane.cursor = Some(id.clone());
        pane.anchor = Some(id);
        return;
    }
    // From the top of an encrypted folder up to the folder it's kept in, landing on it.
    if let Some((parent, name)) = encrypted::up(&loc) {
        navigate(s, p, parent);
        let pane = &mut s.panes[p];
        pane.selected = [name.clone()].into();
        pane.cursor = Some(name.clone());
        pane.anchor = Some(name);
        return;
    }
    // The folder we come out of, to land on it.
    let from = match &mut loc {
        Location::Local(dir) => {
            // From a shared folder up to its computer too, which `PathBuf::pop` doesn't do.
            let Some(up) = network::parent(dir) else { return };
            let name = network::name(dir);
            *dir = up;
            name
        }
        Location::Mock(segs) => segs.pop(),
        Location::Computer | Location::Found(_) | Location::DriveSearch(_) => None,
        // From a search's results back to the folder searched.
        Location::Server { find: find @ Some(_), .. } => {
            *find = None;
            return navigate(s, p, loc);
        }
        Location::Server { path, .. } => path.pop(),
        Location::Drive { space, path, .. } => match (path.pop(), &*space) {
            (Some((id, _)), _) => Some(id),
            // From the top of a shared drive up to the list of shared drives.
            (None, Space::Shared { id, .. }) => {
                let id = id.clone();
                *space = Space::SharedDrives;
                Some(id)
            }
            (None, _) => None,
        },
    };
    if from.is_none() {
        return;
    }
    navigate(s, p, loc);
    if let Some(id) = from {
        let pane = &mut s.panes[p];
        pane.selected = [id.clone()].into();
        pane.cursor = Some(id.clone());
        pane.anchor = Some(id);
    }
}

// ---------------------------------------------------------------------------------------------
// Selection and keys

fn click(s: &mut State, p: usize, id: &str, mods: Mods) {
    // A click on another row ends a rename in place, as leaving the field does in Explorer: the
    // name typed is kept (a name that can't be taken keeps the field open, and the click waits).
    if s.renaming.is_some() {
        actions::commit_rename(s);
        if s.renaming.is_some() {
            return;
        }
    }
    s.active = p;
    s.kbd_sel[p].stop();
    let pane = &mut s.panes[p];
    if mods.cmd {
        if !pane.selected.remove(id) {
            pane.selected.insert(id.to_string());
        }
        pane.anchor = Some(id.to_string());
    } else if mods.shift && pane.anchor.is_some() {
        let a = pane.anchor.as_deref().and_then(|a| pane.index_of(a));
        let b = pane.index_of(id);
        if let (Some(a), Some(b)) = (a, b) {
            let (lo, hi) = if a <= b { (a, b) } else { (b, a) };
            pane.selected = pane.entries[lo..=hi].iter().map(|e| e.id.clone()).collect();
        }
    } else {
        pane.selected = [id.to_string()].into();
        pane.anchor = Some(id.to_string());
    }
    pane.cursor = Some(id.to_string());
}

/// The digit 1 to 9 a Ctrl (Cmd) chord's key sits on in the keyboard's top row, wherever the
/// layout and Shift move its character (Ctrl+Shift+6 types no "6", AZERTY's 1 key types "&"):
/// its place, or for a key with no place (a script's) the digit itself.
fn digit_key(ev: &KeyEvent, tx: &Tx) -> Option<usize> {
    use rune::PhysicalKeyCode as K;
    let Key::Command(c) = ev.key else { return None };
    let n = match tx.physical_key() {
        None => c.to_digit(10)? as usize,
        Some(code) => [K::Digit1, K::Digit2, K::Digit3, K::Digit4, K::Digit5, K::Digit6, K::Digit7, K::Digit8, K::Digit9].iter().position(|&d| d == code)? + 1,
    };
    (1..=9).contains(&n).then_some(n)
}

/// The main window's own keys, before whatever has the focus (a text field, the tree, a
/// button) takes them, as Explorer's and browsers' work wherever the focus is: the tabs' and
/// windows' (`tab_keys`) and the pane's own that Explorer takes anywhere in its window
/// (`pane_keys_anywhere`), while Explorar shows with nothing over it. They go to the pane the
/// focus is in (its tree, its tabs, its bars), else the active one (a toolbar button, nothing).
fn main_key_capture(s: &mut State, ev: &KeyEvent, tx: &mut Tx) -> bool {
    // A menu or a question showing acts on the pane under it: its keys come first.
    let covered = s.dialog.is_some() || s.preview.is_some() || s.licenses.is_some() || s.quit_asked
        || s.menu.is_some() || s.tree_menu.is_some() || s.address_menu.is_some() || s.address_field_menu.is_some()
        || s.popup.is_some() || s.transfer_menu.is_some() || s.more_menu_open || s.tab_menu.is_some()
        // A tab's name being typed keeps every key.
        || s.tab_rename.is_some();
    if s.is_placeholder || s.main_tab != MainTab::Explore || s.active == PICKER_PANE || covered {
        return false;
    }
    let p = (0..s.settings.pane_layout.count()).find(|&q| tx.focus_within(&format!("pane-wrap-{q}"))).unwrap_or(s.active);
    let text = tx.text_focused();
    tab_keys(s, p, ev, tx) || pane_keys_anywhere(s, p, ev, tx, text)
}

/// The pane's keys that work wherever the focus is, as in Explorer: new tab (Ctrl+T), close it
/// (Ctrl+W), reload (F5, Ctrl+R), the search box (Ctrl+F, Ctrl+E, F3), the address (Ctrl+L, F4,
/// Alt+D) and Back, Forward and Up (Alt+arrows). They go to `key()`, as from inside the pane.
/// A focused text field (`text`) keeps what it types or moves with: Alt+D and Option+arrows on
/// macOS, Ctrl+Alt (AltGr) chords, the address's own half-typed text, and every key while a name
/// is typed in place.
fn pane_keys_anywhere(s: &mut State, p: usize, ev: &KeyEvent, tx: &mut Tx, text: bool) -> bool {
    let m = ev.mods;
    let chord = |c: char| ev.is_command(c) && !m.alt;
    // F3, F4 and F5 alone: Alt+F4 closes the window.
    let plain = !(m.alt || m.cmd || m.ctrl || m.shift);
    let ours = match &ev.key {
        _ if chord('t') || chord('w') || chord('r') || chord('f') || chord('e') => true,
        Key::Function(3 | 5) => plain,
        // The address field takes them for itself: they'd put back the folder's own address.
        _ if chord('l') => s.address[p].is_none(),
        Key::Function(4) => plain && s.address[p].is_none(),
        Key::Text(t) if m.alt && !m.cmd && !m.ctrl && t.eq_ignore_ascii_case("d") => !text,
        Key::Left | Key::Right | Key::Up if m.alt && !m.cmd && !m.ctrl && !m.shift => !text,
        _ => false,
    };
    if !ours || (text && s.renaming.is_some()) {
        return false;
    }
    // A name being typed in place is kept, as a click elsewhere keeps it; one that can't be
    // taken keeps the field, and the key does nothing.
    if s.renaming.is_some() {
        actions::commit_rename(s);
        if s.renaming.is_some() {
            return true;
        }
    }
    key(s, p, ev, tx)
}

/// The tabs' and windows' keys, as in Explorer and browsers: Ctrl+Tab and Ctrl+Shift+Tab step
/// through pane `p`'s tabs, Ctrl+1 to Ctrl+9 go to that tab, Ctrl+N opens another window on its
/// folder. Ctrl+Tab is the Control key on macOS too (Cmd+Tab is the system's).
fn tab_keys(s: &mut State, p: usize, ev: &KeyEvent, tx: &Tx) -> bool {
    // Ctrl+Shift+N is New folder. One window for a key held down, not one per repeat.
    if ev.is_command('n') && !ev.mods.shift && !ev.mods.alt {
        if !tx.key_repeat() {
            open_new_window(s, p);
        }
        return true;
    }
    let step = (ev.key == Key::Tab && ev.mods.ctrl && !ev.mods.alt).then_some(if ev.mods.shift { -1 } else { 1 });
    let pick = (ev.mods.cmd && !ev.mods.shift && !ev.mods.alt).then(|| digit_key(ev, tx)).flatten();
    if step.is_none() && pick.is_none() {
        return false;
    }
    // A name being typed in place is kept, as a click elsewhere keeps it; one that can't be
    // taken keeps the field, and the tab stays.
    if s.renaming.is_some() {
        actions::commit_rename(s);
        if s.renaming.is_some() {
            return true;
        }
    }
    match (step, pick) {
        (Some(by), _) => tabs::step_tab(s, p, by),
        (_, Some(n)) => tabs::select_tab(s, p, n - 1),
        _ => {}
    }
    true
}

/// Ctrl+T, and a tab's New tab. File explorer mode opens the new tab on the folder in view, as
/// the system's file manager does; a search, or the "+" picker, still asks where to go. A folder
/// opened from a Drive search's results is a folder like any other.
pub(crate) fn new_tab(s: &mut State, p: usize) {
    let here = &s.panes[p].loc;
    let search = match here {
        Location::Found(_) | Location::DriveSearch(_) | Location::Server { find: Some(_), .. } => true,
        Location::Drive { space: Space::Search(_), path, .. } => path.is_empty(),
        _ => false,
    };
    let folder = !s.tabs[p].is_picker() && !search;
    if s.settings.explorer_mode && folder {
        tabs::open_new_tab(s, p, here.clone());
    } else {
        tabs::open_picker(s, p);
    }
}

/// Ctrl+Shift+1 to Ctrl+Shift+9's view, as Explorer numbers them: 1 extra large icons, 2 large,
/// 3 medium, 5 list, 6 details. Small icons (4), tiles (7) and content (8) aren't views here.
fn view_of_digit(n: usize) -> Option<model::ViewMode> {
    use model::ViewMode as V;
    Some(match n {
        1 => V::ExtraLargeIcons,
        2 => V::LargeIcons,
        3 => V::MediumIcons,
        5 => V::List,
        6 => V::Details,
        _ => return None,
    })
}

fn key(s: &mut State, p: usize, ev: &KeyEvent, tx: &mut Tx) -> bool {
    // F2 renames a tab only right after a press on it: any other key (an arrow to a file, say)
    // gives F2 back to the files.
    if !matches!(ev.key, Key::Function(2)) {
        s.tab_armed = None;
    }
    // Procurar pasta's pane has no tabs to open or close.
    if p == PICKER_PANE && (ev.is_command('t') || ev.is_command('w')) {
        return true;
    }
    // One tab for a key held down, not one per repeat.
    if ev.is_command('t') && ev.mods.shift {
        if !tx.key_repeat() {
            tabs::reopen_closed(s, p);
        }
        return true;
    }
    if ev.is_command('t') {
        new_tab(s, p);
        return true;
    }
    if ev.is_command('w') && !s.tabs[p].is_picker() {
        tabs::close_active_tab(s, p);
        return true;
    }
    if s.tabs[p].is_picker() {
        if matches!(ev.key, Key::Escape) {
            if s.tabs[p].picker.filter_open {
                s.tabs[p].picker.filter_open = false;
            } else {
                tabs::cancel_picker(s, p);
            }
            return true;
        }
        return false;
    }
    // Keys belong to the name field while renaming. Once the focus left it (a click in a row,
    // in the other pane), the rename ends as leaving the field does, and the key goes on: else
    // both panes' keys would stay with a field no one is typing in.
    if s.renaming.is_some() {
        if tx.focused().is_some_and(rename_focused) {
            return false;
        }
        actions::commit_rename(s);
        if s.renaming.is_some() {
            return false;
        }
    }
    let n = s.panes[p].entries.len();
    let at = s.panes[p].cursor.as_deref().and_then(|c| s.panes[p].index_of(c));
    let step = |d: isize| -> Option<usize> {
        if n == 0 {
            return None;
        }
        Some(match at {
            None => 0,
            Some(i) => (i as isize + d).clamp(0, n as isize - 1) as usize,
        })
    };
    let page = keyboard::page(s.page_rows[p]) as isize;
    let flow = s.views[p].flow.get();
    let (across, down) = flow.steps();
    let owns = keyboard::list_has_keys(s, p, tx.focused());
    // Any other key ends a name being typed: Enter into a folder and a letter starts anew.
    let plain = !(ev.mods.cmd || ev.mods.ctrl || ev.mods.alt);
    if !(plain && matches!(ev.key, Key::Text(_))) {
        s.typeahead.clear();
    }
    if ev.mods.cmd && ev.mods.shift && !ev.mods.alt
        && let Some(view) = digit_key(ev, tx).and_then(view_of_digit)
    {
        set_view_mode(s, p, view);
        return true;
    }
    // While a plugin view replaces the file list, keep pane-level shortcuts working and never act
    // on the hidden list selection.
    if s.panes[p].has_active_plugin_view() {
        return match &ev.key {
            Key::ContextMenu | Key::Function(10) if menu_key(ev) => {
                menu_from_keys(s, p, tx);
                true
            }
            _ if ev.is_command('v') => {
                actions::paste(s, p);
                true
            }
            _ if ev.is_command('y') || (ev.is_command('z') && ev.mods.shift) => {
                undo::undo(s, true);
                true
            }
            _ if ev.is_command('z') => {
                undo::undo(s, false);
                true
            }
            _ if ev.is_command('n') && ev.mods.shift => {
                actions::ask_new_folder(s, p, tx);
                true
            }
            Key::Function(2) => {
                let in_view = s.tabs[p].active.and_then(|i| s.tabs[p].items.get(i)).map(|t| t.id);
                if let Some((_, id)) = s.tab_armed.filter(|&(q, id)| q == p && in_view == Some(id)) {
                    tabs::start_rename(s, p, id);
                    true
                } else {
                    false
                }
            }
            Key::Function(4) if !ev.mods.alt => {
                actions::edit_address(s, p);
                true
            }
            Key::Function(5) => {
                refresh(s, p);
                true
            }
            _ if ev.is_command('l') => {
                actions::edit_address(s, p);
                true
            }
            Key::Text(t) if ev.mods.alt && t.eq_ignore_ascii_case("d") => {
                actions::edit_address(s, p);
                true
            }
            Key::BrowserBack => {
                go_back(s, p);
                true
            }
            Key::BrowserForward => {
                go_forward(s, p);
                true
            }
            Key::Left if ev.mods.alt => {
                go_back(s, p);
                true
            }
            Key::Right if ev.mods.alt => {
                go_forward(s, p);
                true
            }
            Key::Up if ev.mods.alt => {
                go_up(s, p);
                true
            }
            Key::Backspace => {
                go_back(s, p);
                true
            }
            Key::Tab if ev.mods.shift => {
                tx.focus(ui::tree_key(p), true);
                true
            }
            Key::Tab if p == PICKER_PANE => false,
            Key::Tab => {
                let count = s.settings.pane_layout.count();
                if count > 1 {
                    let next = (p + 1) % count;
                    s.active = next;
                    tx.focus(pane_key(next), true);
                }
                true
            }
            _ if (ev.is_command('f') || ev.is_command('e') || ev.key == Key::Function(3)) && !matches!(s.panes[p].loc, Location::Mock(_)) => {
                tx.focus(ui::search_key(p), true);
                true
            }
            _ if ev.is_command('r') => {
                refresh(s, p);
                true
            }
            _ => false,
        };
    }
    let to = match &ev.key {
        Key::ContextMenu | Key::Function(10) if menu_key(ev) => {
            menu_from_keys(s, p, tx);
            return true;
        }
        _ if ev.is_command('c') => {
            actions::pick_up(s, p, actions::ClipMode::Copy);
            return true;
        }
        _ if ev.is_command('x') => {
            actions::pick_up(s, p, actions::ClipMode::Cut);
            return true;
        }
        _ if ev.is_command('v') => {
            actions::paste(s, p);
            return true;
        }
        // Ctrl+Shift+Z first: `is_command` matches whatever else is held.
        _ if ev.is_command('y') || (ev.is_command('z') && ev.mods.shift) => {
            undo::undo(s, true);
            return true;
        }
        _ if ev.is_command('z') => {
            undo::undo(s, false);
            return true;
        }
        _ if ev.is_command('n') && ev.mods.shift => {
            actions::ask_new_folder(s, p, tx);
            return true;
        }
        // Not from the search box or the address: a field may not take these, and they'd reach
        // the files.
        Key::Delete if ev.mods.shift => {
            if owns {
                actions::ask_delete_forever(s, p);
            }
            return owns;
        }
        Key::Delete => {
            actions::ask_delete(s, p);
            return true;
        }
        _ if ev.is_command('d') => {
            if owns {
                actions::ask_delete(s, p);
            }
            return owns;
        }
        // Right after a press on a tab, F2 renames that tab while it's the one in view, not the
        // file selected in the list.
        Key::Function(2) => {
            let in_view = s.tabs[p].active.and_then(|i| s.tabs[p].items.get(i)).map(|t| t.id);
            match s.tab_armed.filter(|&(q, id)| q == p && in_view == Some(id)) {
                Some((_, id)) => tabs::start_rename(s, p, id),
                None => {
                    s.tab_armed = None;
                    actions::ask_rename(s, p, tx);
                }
            }
            return true;
        }
        // The address, to edit, as in Explorer. Alt+F4 stays the window's close: Rune hands it
        // to the focused element first.
        Key::Function(4) if !ev.mods.alt => {
            actions::edit_address(s, p);
            return true;
        }
        // F5 reloads the focused pane's current folder, as in Explorer.
        Key::Function(5) => {
            refresh(s, p);
            return true;
        }
        _ if ev.is_command('l') => {
            actions::edit_address(s, p);
            return true;
        }
        Key::Text(t) if ev.mods.alt && t.eq_ignore_ascii_case("d") => {
            actions::edit_address(s, p);
            return true;
        }
        // Ctrl+Space adds the cursor's item to the selection or takes it away, as in Explorer.
        _ if ev.is_command(' ') => {
            let pane = &mut s.panes[p];
            if let Some(c) = pane.cursor.clone()
                && pane.index_of(&c).is_some()
            {
                if !pane.selected.remove(&c) {
                    pane.selected.insert(c.clone());
                }
                pane.anchor = Some(c);
            }
            return true;
        }
        // Space on an image or a text file shows it over the window, unless it's part of a name being typed.
        Key::Text(t) if t == " " && plain && !ev.mods.shift && owns && !s.typeahead.typing(p, s.now) && preview::open(s, p) => {
            tx.focus(rune_kit::image_zoom::KEY, false);
            return true;
        }
        // Typing a name's start goes to it.
        Key::Text(t) if plain && owns => {
            let Some(query) = s.typeahead.push(p, t, s.now) else { return false };
            if let Some(i) = keyboard::find(&s.panes[p].entries, at, query) {
                let id = s.panes[p].entries[i].id.clone();
                click(s, p, &id, Mods::default());
                reveal(s, p, i, &id, tx);
            }
            return true;
        }
        // Ctrl+0 resets list zoom; Ctrl+= / Ctrl++ zooms in; Ctrl+- zooms out.
        _ if ev.is_command('0') => {
            if s.zoom[p].reset(s.now, s.settings.zoom_animated()) && s.zoom[p].is_animating() {
                tx.wake_at(s.now + 1.0 / 60.0);
            }
            return true;
        }
        _ if ev.is_command('=') || ev.is_command('+') => {
            if s.zoom[p].step_by(1.0, s.now, s.settings.zoom_animated()) && s.zoom[p].is_animating() {
                tx.wake_at(s.now + 1.0 / 60.0);
            }
            return true;
        }
        _ if ev.is_command('-') => {
            if s.zoom[p].step_by(-1.0, s.now, s.settings.zoom_animated()) && s.zoom[p].is_animating() {
                tx.wake_at(s.now + 1.0 / 60.0);
            }
            return true;
        }
        // Esc lets go of the selection (the cursor stays), or clears a pending copy/cut.
        Key::Escape if owns && !s.panes[p].selected.is_empty() => {
            s.panes[p].selected.clear();
            return true;
        }
        Key::Escape if owns && s.clip.is_some() => {
            s.clip = None;
            return true;
        }
        Key::Enter if ev.mods.alt => {
            actions::properties(s, p);
            return true;
        }
        // The keyboard's own Voltar and Avançar keys (multimedia keyboards, some laptops) too.
        Key::BrowserBack => {
            go_back(s, p);
            return true;
        }
        Key::BrowserForward => {
            go_forward(s, p);
            return true;
        }
        Key::Left if ev.mods.alt => {
            go_back(s, p);
            return true;
        }
        Key::Right if ev.mods.alt => {
            go_forward(s, p);
            return true;
        }
        Key::Up if ev.mods.alt => {
            go_up(s, p);
            return true;
        }
        // The arrows follow the items as the view laid them out: tiles in rows, List's
        // columns, Details' rows (where Left and Right don't move).
        Key::Left if flow.sideways() => step(-across),
        Key::Right if flow.sideways() => step(across),
        Key::Up => step(-down),
        Key::Down => step(down),
        Key::PageUp => step(-page),
        Key::PageDown => step(page),
        Key::Home => step(-(n as isize)),
        Key::End => step(n as isize),
        Key::Enter => {
            actions::open(s, p, tx);
            return true;
        }
        // Voltar, as in Explorer; Alt+Up goes up.
        Key::Backspace => {
            go_back(s, p);
            return true;
        }
        // Back to the tree beside the files, as in Explorer. Its ring comes on once focus lands
        // there (`on_focus_change`), so a hidden tree shows none.
        Key::Tab if ev.mods.shift => {
            tx.focus(ui::tree_key(p), true);
            return true;
        }
        // Procurar pasta has no other pane: Tab goes on to its buttons.
        Key::Tab if p == PICKER_PANE => return false,
        Key::Tab => {
            let count = s.settings.pane_layout.count();
            if count > 1 {
                let next = (p + 1) % count;
                s.active = next;
                tx.focus(pane_key(next), true);
            }
            return true;
        }
        _ if ev.is_command('a') => {
            let pane = &mut s.panes[p];
            pane.selected = pane.entries.iter().map(|e| e.id.clone()).collect();
            return true;
        }
        // Ctrl+F, Ctrl+E and F3 go to the search box, as in Explorer.
        _ if (ev.is_command('f') || ev.is_command('e') || ev.key == Key::Function(3)) && !matches!(s.panes[p].loc, Location::Mock(_)) => {
            tx.focus(ui::search_key(p), true);
            return true;
        }
        _ if ev.is_command('r') => {
            refresh(s, p);
            return true;
        }
        _ => return false,
    };
    if let Some(i) = to {
        let prev_single = (!ev.mods.cmd && !ev.mods.shift && s.panes[p].selected.len() == 1)
            .then_some(at)
            .flatten();
        let id = s.panes[p].entries[i].id.clone();
        // With Ctrl the cursor moves alone and the selection stays, as in Explorer.
        if ev.mods.cmd && !ev.mods.shift {
            s.active = p;
            s.kbd_sel[p].stop();
            s.panes[p].cursor = Some(id.clone());
        } else {
            click(s, p, &id, Mods { shift: ev.mods.shift, ..Mods::default() });
            if let Some(from_i) = prev_single
                && from_i != i
                && s.settings.selection_animated()
            {
                s.kbd_sel[p].start(from_i, i, s.now);
                tx.wake_at(s.now + 1.0 / 60.0);
            }
        }
        reveal(s, p, i, &id, tx);
    }
    true
}

/// Brings item `i` (id `id`) of pane `p` into view. List builds only the columns in sight, so its
/// items are reached by scrolling to where they sit; the other views reveal the row (or the
/// virtual line) that holds them.
fn reveal(s: &State, p: usize, i: usize, id: &str, tx: &mut Tx) {
    let flow = s.views[p].flow.get();
    if flow.rows {
        tx.scroll_into_view_in(pane_key(p), flow.reveal_key(i, row_key(id)));
    } else if let (_, Some([x, y])) = lasso::menu_point(&s.views[p], Some(i)) {
        tx.scroll_to_instant(ui::list_key(p), x, y);
    }
}

/// The Menu key, or Shift+F10, with nothing else held: the context menu from the keyboard.
fn menu_key(ev: &KeyEvent) -> bool {
    let m = ev.mods;
    let plain = !m.cmd && !m.ctrl && !m.alt && !m.logo;
    plain && (ev.key == Key::ContextMenu || (ev.key == Key::Function(10) && m.shift))
}

/// Opens pane `p`'s context menu as a right click would: on the selection, under the cursor's
/// row (or the first selected row, when the cursor is elsewhere), or on the folder at the top
/// of the list when nothing is selected. The pane's focus is a parent of the list, so Rune's
/// own handling of these keys never reaches the list's right-click handler.
fn menu_from_keys(s: &mut State, p: usize, tx: &mut Tx) {
    s.active = p;
    if s.panes[p].has_active_plugin_view() {
        s.panes[p].selected.clear();
    }
    let pane = &s.panes[p];
    let row = if pane.selected.is_empty() {
        None
    } else {
        let cursor = pane.cursor.as_deref().filter(|c| pane.selected.contains(*c)).and_then(|c| pane.index_of(c));
        cursor.or_else(|| pane.entries.iter().position(|e| pane.selected.contains(&e.id)))
    };
    let (at, scroll) = lasso::menu_point(&s.views[p], row);
    if let Some([x, y]) = scroll {
        tx.scroll_to_instant(ui::list_key(p), x, y);
    }
    s.menu = Some((p, at));
}

fn set_sort(s: &mut State, p: usize, col: SortCol) {
    s.kbd_sel[p].stop();
    let animate = s.settings.selection_animated() && !s.panes[p].entries.is_empty();
    let (old_indices, vis_start, vis_end) = if animate {
        let scroll = s.views[p].scroll.get();
        let row_h = s.zoom[p].row_height().max(1.0);
        let first = (scroll.y / row_h).floor().max(0.0) as usize;
        let vis_count = ((scroll.h / row_h).ceil().max(24.0) as usize).min(120);
        let len = s.panes[p].entries.len();
        let win_start = first.saturating_sub(40);
        let win_end = (first + vis_count + 40).min(len);
        let mut map = HashMap::with_capacity(win_end.saturating_sub(win_start));
        for (i, e) in s.panes[p].entries[win_start..win_end].iter().enumerate() {
            map.insert(e.id.clone(), win_start + i);
        }
        (map, win_start, win_end)
    } else {
        (HashMap::new(), 0, 0)
    };
    let pane = &mut s.panes[p];
    pane.sort = if pane.sort.0 == col { (col, !pane.sort.1) } else { (col, true) };
    pane.sort_entries();
    if animate && !old_indices.is_empty() {
        let end = vis_end.min(pane.entries.len());
        let mut deltas = HashMap::new();
        for (offset, e) in pane.entries[vis_start..end].iter().enumerate() {
            let new_i = vis_start + offset;
            if let Some(&old_i) = old_indices.get(&e.id)
                && old_i != new_i
            {
                let d = (old_i as f32 - new_i as f32).clamp(-24.0, 24.0);
                deltas.insert(e.id.clone(), d);
            }
        }
        s.row_reorder[p].start(deltas, s.now);
    } else {
        s.row_reorder[p].clear();
    }
}

// ---------------------------------------------------------------------------------------------
// Drag and drop

/// The ids a drag that started on `id` carries: the selection if `id` is in it, else `id`.
fn dragged_ids(pane: &Pane, id: &str) -> Vec<String> {
    if pane.selected.contains(id) {
        pane.entries.iter().filter(|e| pane.selected.contains(&e.id)).map(|e| e.id.clone()).collect()
    } else {
        vec![id.to_string()]
    }
}

fn drag_item(s: &State, p: usize, id: &str) -> Option<DragItem> {
    // Drive and server items go out as virtual files through a drag of our own; Rune's needs
    // files on disk.
    #[cfg(windows)]
    if matches!(s.panes[p].loc, Location::Drive { .. } | Location::Server { .. }) {
        start_drive_drag(s, p, dragged_ids(&s.panes[p], id));
        return None;
    }
    let paths = paths_for(s, p, &dragged_ids(&s.panes[p], id), true);
    if paths.is_empty() {
        return None;
    }
    let item = paths.into_iter().fold(DragItem::new(), DragItem::file).within_app();
    // Real files may move: with Shift into the other pane, or as Explorer decides (into the
    // Recycle Bin, a folder on the same disk). The simulated drive's placeholders only copy.
    Some(if matches!(s.panes[p].loc, Location::Local(_) | Location::Found(_)) { item.allow_move() } else { item })
}

/// Files on disk for the dragged entries, written first when `materialize` is set; without it
/// this only names the paths. Simulated files become small placeholder files in the temp
/// folder. Drive items have none: they're dragged as virtual files (see [`start_drive_drag`]).
fn paths_for(s: &State, p: usize, ids: &[String], materialize: bool) -> Vec<PathBuf> {
    let pane = &s.panes[p];
    match &pane.loc {
        Location::Local(_) | Location::Found(_) => ids.iter().filter_map(|id| pane.entry(id)).filter_map(|e| pane.loc.local_path(e)).collect(),
        // The disks themselves don't drag.
        Location::Computer | Location::Drive { .. } | Location::DriveSearch(_) | Location::Server { .. } => Vec::new(),
        Location::Mock(segs) => {
            let dir = s.temp.join(if segs.is_empty() { "Meu Drive".to_string() } else { segs.join("_") });
            if materialize && std::fs::create_dir_all(&dir).is_err() {
                return Vec::new();
            }
            ids.iter()
                .filter_map(|id| {
                    let e = pane.entry(id)?;
                    let path = dir.join(&e.name);
                    let ok = if !materialize {
                        true
                    } else if e.is_dir {
                        std::fs::create_dir_all(&path).is_ok()
                    } else {
                        path.exists() || std::fs::write(&path, format!("Arquivo simulado: {}/{}\n", pane.title(), e.name)).is_ok()
                    };
                    ok.then_some(path)
                })
                .collect()
        }
    }
}

/// Starts dragging the Drive (or server) items `ids` of pane `p` out as virtual files (see
/// [`dragout`]): nothing is fetched until the drop, so any number and size of files and folders
/// go.
#[cfg(windows)]
fn start_drive_drag(s: &State, p: usize, ids: Vec<String>) {
    let pane = &s.panes[p];
    let items: Vec<&Entry> = ids.iter().filter_map(|id| pane.entry(id)).collect();
    if items.is_empty() {
        return;
    }
    let source: Arc<dyn dragout::Files> = match &pane.loc {
        Location::Drive { email, .. } => {
            let Some(drive) = s.drives.get(email).cloned() else { return };
            Arc::new(dragout::DriveSource { drive, files: items.iter().map(|e| actions::drive_file(e)).collect() })
        }
        Location::DriveSearch(_) => {
            let Some(first_email) = items.first().and_then(|e| actions::item_account(&pane.loc, e)) else { return };
            if !items.iter().all(|e| actions::item_account(&pane.loc, e) == Some(first_email)) {
                return;
            }
            let Some(drive) = s.drives.get(first_email).cloned() else { return };
            Arc::new(dragout::DriveSource { drive, files: items.iter().map(|e| actions::drive_file(e)).collect() })
        }
        Location::Server { server, .. } => {
            let top = items.iter().filter_map(|e| servers::path_of(&pane.loc, e).map(|path| (path, (*e).clone()))).collect();
            Arc::new(relay::ServerFiles { pool: s.servers.pool.clone(), server: (**server).clone(), top })
        }
        _ => return,
    };
    // SAFETY: plain Win32 queries; the window pressed on is in front, and is this process's.
    let hwnd = unsafe {
        let w = windows_sys::Win32::UI::WindowsAndMessaging::GetForegroundWindow();
        let mut pid = 0;
        windows_sys::Win32::UI::WindowsAndMessaging::GetWindowThreadProcessId(w, &mut pid);
        if pid == std::process::id() { w as isize } else { 0 }
    };
    if hwnd == 0 {
        return;
    }
    let (out, wake) = (s.outbox.clone(), s.waker.clone());
    // Over this window the pointer says what a drop there would do (Windows would show "can't"
    // everywhere: Rune's drop target takes no drag without files on disk), and the app hears
    // where the drag is, to scroll what's under it.
    let pointing = (p != PICKER_PANE).then(|| {
        *s.drive_map.borrow_mut() = Some(DriveMap { from: p, ids: ids.clone(), shown: shown_key(s), map: drop_map(s, p, &ids) });
        let map = s.drive_map.clone();
        let (out, wake, last) = (s.outbox.clone(), s.waker.clone(), std::cell::Cell::new(None));
        Box::new(move |at: Option<(f32, f32)>, copy| {
            if last.replace(at) != at
                && out.send(Msg::DriveDragAt { at }).is_ok()
                && let Some(w) = &wake
            {
                w();
            }
            let landing = map.try_borrow().ok()?.as_ref()?.map.at(at?, copy);
            Some(match landing {
                Landing::Stay | Landing::Refused(_) => dragout::Pointer::No,
                Landing::Into { moves: true, .. } => dragout::Pointer::Move,
                Landing::Into { .. } => dragout::Pointer::Copy,
            })
        }) as dragout::Pointing
    });
    dragout::start(
        hwnd,
        source,
        pointing,
        Box::new(move |ended| {
            let _ = out.send(Msg::DragEnded { from: p, ids, ended });
            if let Some(w) = &wake {
                w();
            }
        }),
    );
}

/// A drag of Drive or server items ended: let go over a pane, or a folder of a pane's tree or
/// list (its own pane's included), they land where [`drop_map`] says, as the pointer said:
/// moved within one place (see [`actions::moves_in_place`]) as Recortar + Colar would, copied
/// between places or with Ctrl, as the arrows between the panes copy. Let go over another
/// app, that app is pulling them.
#[cfg(windows)]
fn drive_drag_ended(s: &mut State, from: usize, ids: Vec<String>, ended: dragout::Ended) {
    // What it scrolled stops with it, and the map its pointer read.
    s.autoscroll = None;
    dragwheel::stop();
    s.drive_map.borrow_mut().take();
    match ended {
        dragout::Ended::InApp { at, copy } => {
            // Procurar pasta's window has a pane of its own; let go there, the point is in that
            // window, not over the main window's panes.
            if from == PICKER_PANE {
                return;
            }
            match drop_map(s, from, &ids).at(at, copy) {
                Landing::Stay => {}
                Landing::Refused(why) => {
                    if let Some(why) = why {
                        s.status = why;
                    }
                }
                Landing::Into { pane, to, moves } => {
                    s.panes[from].selected = ids.into_iter().collect();
                    s.active = pane;
                    if moves {
                        actions::move_into(s, from, to)
                    } else {
                        actions::copy_into(s, from, to)
                    }
                }
            }
        }
        dragout::Ended::Outside => s.status = t!("main.downloading_to_where_the_items").into(),
        dragout::Ended::Cancelled => {}
    }
}

/// A drag of Drive or server items moved over the main window to `at` (window points), or off
/// it: over a pane, the list or tree under it scrolls near their edges and with the wheel, as
/// for a drag of files (Rune's drop events, which start that for those, don't come for these).
#[cfg(windows)]
fn drive_drag_at(s: &mut State, at: Option<(f32, f32)>, tx: &mut Tx) {
    match at.and_then(|at| Some((pane_at(s, at)?, at))) {
        Some((p, at)) => {
            autoscroll::moved(&mut s.autoscroll, p, at, tx.clock(), tx);
            if let Some(waker) = &s.waker {
                dragwheel::start(&s.outbox, waker);
            }
        }
        None => {
            s.autoscroll = None;
            dragwheel::stop();
        }
    }
}

/// The shown pane at `at` (main window points) showing a folder, if any: a hidden pane keeps
/// the place it last had, and a pane on the "+" picker shows no folder.
#[cfg_attr(not(windows), allow(dead_code))]
fn pane_at(s: &State, (x, y): (f32, f32)) -> Option<usize> {
    (0..s.settings.pane_layout.count())
        .find(|&p| {
            let [left, top, w, h] = s.pane_rects[p];
            x >= left && x < left + w && y >= top && y < top + h
        })
        .filter(|&p| !s.tabs[p].is_picker())
}

/// Where a drag of Drive or server items lands. Rune's drop routing doesn't see those drags
/// (they carry no files on disk), so the app works it out from where the pointer is, for the
/// pointer as the drag goes (`dragout`) and for the drop: the same answer for both. Only
/// Windows drags Drive items out (`dragout`), so elsewhere only tests read the map.
#[derive(Clone, Debug, PartialEq)]
#[cfg_attr(not(windows), allow(dead_code))]
pub(crate) enum Landing {
    /// Nothing happens, and nothing to say why: over the list the items came from, or moved
    /// into the folder they're in. The pointer says "can't drop", as where nothing can.
    Stay,
    /// It can't land here; the reason, where there's one to say.
    Refused(Option<String>),
    /// Into folder `to`, of pane `pane`; moved, or copied.
    Into { pane: usize, to: Location, moves: bool },
}

/// What letting go over one place does, before Ctrl is counted.
#[derive(Clone, Debug)]
#[cfg_attr(not(windows), allow(dead_code))]
enum Spot {
    Stay,
    Refused(Option<String>),
    /// `same`: the folder the items are in, where only a copy (Ctrl) does something.
    Into { to: Location, moves: bool, same: bool },
}

/// Where a drag of Drive or server items of pane `from` lands, for each shown pane (a pane on
/// the "+" picker shows no folder): its folder (the tabs and bars too), its tree's lines and
/// its list's folders, decided once as the drag starts. Where the pointer is on the tree and
/// the list is read with their scroll as it is then.
#[cfg_attr(not(windows), allow(dead_code))]
pub(crate) struct DropMap {
    panes: Vec<PaneSpots>,
}

#[cfg_attr(not(windows), allow(dead_code))]
struct PaneSpots {
    p: usize,
    /// The pane, its tabs included unless file explorer mode puts them in the title bar, in main
    /// window points.
    rect: [f32; 4],
    folder: Spot,
    /// The tree's viewport and each line's spot (`Refused(None)` for headings and notes).
    /// Each row's bottom edge, down the tree, and where a drop on it lands.
    tree: Option<(autoscroll::Watch, Vec<(f32, Spot)>)>,
    /// The list's viewport, how it lays its items out, its rows' width in Details, and each
    /// item's spot: `None` for files and for the items dragged, which leave it to the pane.
    list: (autoscroll::Watch, lasso::Flow, f32, Vec<Option<Spot>>),
}

impl DropMap {
    /// Where letting go at `at` (main window points) lands, with Ctrl held if `copy`.
    #[cfg_attr(not(windows), allow(dead_code))]
    pub(crate) fn at(&self, at: (f32, f32), copy: bool) -> Landing {
        let (x, y) = at;
        let Some(pane) = self.panes.iter().find(|q| {
            let [left, top, w, h] = q.rect;
            x >= left && x < left + w && y >= top && y < top + h
        }) else {
            return Landing::Refused(None);
        };
        const OFF: Spot = Spot::Refused(None);
        let on_tree = pane.tree.as_ref().and_then(|(watch, lines)| {
            let (_, y) = watch.content_at(at)?;
            Some(lines.iter().find(|(bottom, _)| y < *bottom).map_or(&OFF, |(_, spot)| spot))
        });
        let on_list = || {
            let (watch, flow, width, items) = &pane.list;
            let (x, y) = watch.content_at(at)?;
            items.get(flow.item_at([x, y - flow.header], items.len(), *width)?)?.as_ref()
        };
        match on_tree.or_else(on_list).unwrap_or(&pane.folder) {
            Spot::Stay => Landing::Stay,
            Spot::Refused(why) => Landing::Refused(why.clone()),
            Spot::Into { same: true, .. } if !copy => Landing::Stay,
            Spot::Into { to, moves, .. } => Landing::Into { pane: pane.p, to: to.clone(), moves: *moves && !copy },
        }
    }
}

/// The map a drag of Drive or server items under way reads (see `State::drive_map`), and what
/// the panes showed when it was made.
pub(crate) struct DriveMap {
    from: usize,
    ids: Vec<String>,
    shown: ShownKey,
    map: DropMap,
}

/// What the drop map depends on: the tree's lines and, for each shown pane, its folder, its
/// listing, its view and whether its tree shows.
#[derive(Clone, Debug, PartialEq)]
struct ShownKey {
    tree: u64,
    panes: Vec<(u64, u64, model::ViewMode, bool, bool)>,
}

fn shown_key(s: &State) -> ShownKey {
    let panes = (0..s.settings.pane_layout.count()).map(|q| (s.panes[q].moves, s.panes[q].version, s.panes[q].view_mode, s.show_tree[q], s.tabs[q].is_picker())).collect();
    ShownKey { tree: s.tree.version, panes }
}

/// `poll`, during a drag of Drive or server items: its map made again once a pane or the tree
/// shows something else (a listing or a tree's folders arrived), so the pointer keeps saying
/// what a drop does where it is.
fn refresh_drive_map(s: &State) {
    let Ok(mut held) = s.drive_map.try_borrow_mut() else { return };
    let Some(drag) = held.as_mut() else { return };
    let shown = shown_key(s);
    if drag.shown != shown {
        drag.map = drop_map(s, drag.from, &drag.ids);
        drag.shown = shown;
    }
}

/// [`DropMap`] for a drag of the items `ids` of pane `from`.
#[cfg_attr(not(windows), allow(dead_code))]
pub(crate) fn drop_map(s: &State, from: usize, ids: &[String]) -> DropMap {
    let source = &s.panes[from].loc;
    let ids: std::collections::HashSet<&str> = ids.iter().map(String::as_str).collect();
    let spot = |to: &Location| -> Spot {
        // Lixeira's items, the shared drives themselves: nothing copies them (`copy_into`).
        if !actions::items_editable(source) {
            return Spot::Refused(Some(t!("actions.cant_copy_from_here").into()));
        }
        if !actions::editable(to) {
            return Spot::Refused(Some(actions::why_not(to)));
        }
        if into_itself(s, from, &ids, to) {
            return Spot::Refused(Some(format!("{}.", t!("main.a_folder_cant_go_into"))));
        }
        let moves = actions::cuttable(source) && actions::moves_in_place(s, source, to);
        Spot::Into { to: to.clone(), moves, same: same_folder(source, to) }
    };
    let panes = (0..s.settings.pane_layout.count())
        .filter(|&q| !s.tabs[q].is_picker())
        .map(|q| {
            let pane = &s.panes[q];
            let folder = if q == from { Spot::Stay } else { spot(&pane.loc) };
            let tree = s.show_tree[q].then(|| {
                let mut bottom = 0.0;
                let lines = tree::lines(s, q)
                    .iter()
                    .map(|line| {
                        bottom += line.height();
                        let spot = match line {
                            tree::Line::Node { node, .. } => match &node.to {
                                Some(to) => spot(to),
                                // Rede, which lists the computers.
                                None => Spot::Refused(Some(format!("{}.", t!("main.drop_in_one_of_the")))),
                            },
                            _ => Spot::Refused(None),
                        };
                        (bottom, spot)
                    })
                    .collect();
                (s.edges[q].tree.clone(), lines)
            });
            let items = pane.entries.iter().map(|e| (e.is_dir && !(q == from && ids.contains(e.id.as_str()))).then(|| spot(&encrypted::opened(s, folder_in(&pane.loc, e))))).collect();
            let list = (s.edges[q].list.clone(), s.views[q].flow.get(), s.layout.columns[q].iter().sum(), items);
            PaneSpots { p: q, rect: s.pane_rects[q], folder, tree, list }
        })
        .collect();
    DropMap { panes }
}

/// Whether `dest` is one of the items `ids` of pane `from`, or inside one: a folder dragged
/// onto its own row of the tree, or a row under it.
#[cfg_attr(not(windows), allow(dead_code))]
fn into_itself(s: &State, from: usize, ids: &std::collections::HashSet<&str>, dest: &Location) -> bool {
    let pane = &s.panes[from];
    match dest {
        Location::Drive { space, path, .. } => {
            let shared = match space {
                Space::Shared { id, .. } => Some(id),
                _ => None,
            };
            shared.into_iter().chain(path.iter().map(|(id, _)| id)).any(|id| ids.contains(id.as_str()))
        }
        Location::Server { server, path, .. } => match &pane.loc {
            Location::Server { server: source, .. } if source.id == server.id => {
                ids.iter().filter_map(|id| pane.entry(id)).any(|e| path.starts_with(&servers::segs_of(&pane.loc, e)))
            }
            _ => false,
        },
        _ => false,
    }
}

/// The list or tree under a file drag scrolled, its pointer maybe held still: the folder lit
/// is unlit unless it's still the one under the pointer, for Rune hears the drag again only once
/// it moves. On Windows, once another folder comes under it, the pointer is moved a point so it
/// does (see `dragwheel::nudge`). True when the view changed.
fn drag_scrolled(s: &mut State) -> bool {
    let under = s.autoscroll.as_ref().and_then(|d| row_at(s, d.pane, d.at));
    if s.drag_under != under {
        s.drag_under = under.clone();
        #[cfg(windows)]
        dragwheel::nudge();
    }
    if s.drop_row.is_some() && s.drop_row != under {
        s.drop_row = None;
        return true;
    }
    false
}

/// The folder row at `at` (window points) in pane `p`: a line of its tree, or a folder of its
/// list.
fn row_at(s: &State, p: usize, at: (f32, f32)) -> Option<DropRow> {
    if s.show_tree[p]
        && let Some((_, y)) = s.edges[p].tree.content_at(at)
    {
        let lines = tree::lines(s, p);
        return match tree::line_at(&lines, y) {
            Some(line @ tree::Line::Node { .. }) => Some(DropRow::Tree(p, line.key())),
            _ => None,
        };
    }
    let e = &s.panes[p].entries[list_item_at(s, p, at)?];
    e.is_dir.then(|| DropRow::List(p, e.id.clone()))
}

/// The item of pane `p`'s list at `at` (window points), as its view lays them out.
fn list_item_at(s: &State, p: usize, at: (f32, f32)) -> Option<usize> {
    let (x, y) = s.edges[p].list.content_at(at)?;
    let flow = s.views[p].flow.get();
    flow.item_at([x, y - flow.header], s.panes[p].entries.len(), s.layout.columns[p].iter().sum())
}

/// Whether `a` and `b` are the same folder: for Drive, by its account and id, whatever path
/// reached it.
#[cfg_attr(not(windows), allow(dead_code))]
fn same_folder(a: &Location, b: &Location) -> bool {
    match (actions::drive_folder(a), actions::drive_folder(b)) {
        (Some(x), Some(y)) => x == y,
        _ => a == b,
    }
}

fn found_scene(s: &mut State, installed: bool) {
    let f = finder::found("relatorio", Some(PathBuf::from(r"C:\Users\voce")));
    s.search[0] = rune::TextEdit::new("relatorio");
    s.typed[0] = ("relatorio".into(), 0.0);
    s.searched[0] = "relatorio".into();
    s.panes[0].go(Location::Found(Box::new(f)));
    if installed {
        s.panes[0].set_entries(Ok(finder::sample()));
        s.found[0] = Some(finder::Info { total: 1234, shown: 4, indexing: vec![r"D:\".into()], service: finder::Service::Running });
    } else {
        s.panes[0].set_entries(Err(finder::missing().into()));
        s.found[0] = Some(finder::Info { total: 0, shown: 0, indexing: Vec::new(), service: finder::Service::Missing });
    }
}

/// What a file drag let go over pane `p` would do there, decided while it hovers so the cursor
/// and the words under the drag's picture say it before the drop (see [`drop_feedback`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum DropPlan {
    /// Nothing; the words say why (`None`: the files are in this folder already).
    Refuse(Option<&'static str>),
    Copy,
    Move,
    /// Up to the cloud or server folder the pane shows; `remove` deletes the originals once
    /// they are there, as Recortar + Colar does.
    Upload { remove: bool },
}

/// Explorer's rule: a folder on the same disk moves, another disk or a cloud copies, Shift
/// moves and Ctrl copies. Only a drag that started in this app may move: Rune answers another
/// app's drag that its files moved, and that app may then delete them at once, before the move
/// here has run. Another app's files are copied, Shift or not.
pub(crate) fn drop_plan(s: &State, p: usize, files: &[PathBuf], mods: Mods, offered: rune::DragOperations) -> DropPlan {
    // Back onto the pane it came from: nothing. Onto a folder of that pane's tree it goes.
    if s.last_drag.as_ref().is_some_and(|(from, paths)| *from == p && paths.as_slice() == files) {
        return DropPlan::Refuse(None);
    }
    drop_plan_to(s, &s.panes[p].loc, files, mods, offered)
}

/// [`drop_plan`] for a drop into the folder `to`, wherever the pane it's dropped on shows.
pub(crate) fn drop_plan_to(s: &State, to: &Location, files: &[PathBuf], mods: Mods, offered: rune::DragOperations) -> DropPlan {
    plan_into(s, to, files, mods, offered, false)
}

/// The plan as files land in `to` (`None`: the tree's Rede), `op` being the operation the drag
/// reported. A reported move is counted as this app's own drag (the only kind offered one) even
/// when the drag's end came first and forgot it (`State::last_drag`).
pub(crate) fn landing_plan(s: &State, to: Option<&Location>, files: &[PathBuf], mods: Mods, offered: rune::DragOperations, op: Option<rune::DragOperation>) -> DropPlan {
    match to {
        Some(to) => plan_into(s, to, files, mods, offered, op == Some(rune::DragOperation::Move)),
        None => folder_drop_plan(s, None, files, mods, offered),
    }
}

/// [`drop_plan_to`]; `moving_drag`: this app's own drag that may move, whatever `last_drag` says.
fn plan_into(s: &State, to: &Location, files: &[PathBuf], mods: Mods, offered: rune::DragOperations, moving_drag: bool) -> DropPlan {
    let dragged = s.last_drag.as_ref().filter(|(_, paths)| paths.as_slice() == files);
    // Ours, and free to move: started in a pane showing a folder on disk (only those drags
    // offer a move, see `drag_item`).
    let ours = dragged.filter(|(from, _)| matches!(s.panes[*from].loc, Location::Local(_) | Location::Found(_)));
    let may_move = (ours.is_some() || moving_drag) && offered.contains(rune::DragOperation::Move);
    let may_copy = offered.contains(rune::DragOperation::Copy);
    let one_disk = match to {
        Location::Local(dir) => files.first().is_some_and(|f| same_disk(f, dir)),
        _ => false,
    };
    let wanted_move = match (mods.shift, mods.ctrl) {
        (true, false) => true,
        (false, true) => false,
        _ => one_disk,
    };
    let moving = may_move && (wanted_move || !may_copy);
    if !moving && !may_copy {
        return DropPlan::Refuse(None);
    }
    match to {
        Location::Found(_) | Location::DriveSearch(_) | Location::Server { find: Some(_), .. } => {
            DropPlan::Refuse(Some(t!("main.search_results_arent_a_folder")))
        }
        Location::Local(dir) if network::is_server(dir) => DropPlan::Refuse(Some(t!("main.drop_in_one_of_the"))),
        Location::Computer => DropPlan::Refuse(Some(t!("main.drop_in_a_folder_on"))),
        Location::Server { .. } | Location::Drive { .. } if files.iter().all(|f| f.starts_with(&s.temp)) => {
            DropPlan::Refuse(Some(t!("main.items_of_the_simulated_drive")))
        }
        // Drive's views (Recentes, Com estrela, Lixeira, the shared drives' list) aren't folders.
        Location::Drive { .. } if actions::drive_folder(to).is_none() => DropPlan::Refuse(Some(t!("main.open_a_drive_folder_to"))),
        // A bin, a MEGA account's top, B2's list of buckets.
        Location::Server { .. } if !actions::editable(to) => DropPlan::Refuse(Some(t!("main.this_folder_takes_no_items"))),
        Location::Server { .. } | Location::Drive { .. } => DropPlan::Upload { remove: moving },
        Location::Local(dir) if files.iter().any(|f| dir.starts_with(f)) => {
            DropPlan::Refuse(Some(t!("main.a_folder_cant_go_into")))
        }
        Location::Local(dir) if files.iter().all(|f| f.parent() == Some(dir.as_path())) => DropPlan::Refuse(None),
        Location::Local(_) if moving => DropPlan::Move,
        Location::Local(_) | Location::Mock(_) => DropPlan::Copy,
    }
}

/// Whether `a` and `b` are on one disk, where Explorer moves what's dragged between them:
/// the same volume on Windows (a folder where another disk is mounted is that disk), the same
/// device elsewhere (the folder followed through a link, the item itself not).
fn same_disk(a: &std::path::Path, b: &std::path::Path) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::ffi::OsStrExt;
        use windows_sys::Win32::Storage::FileSystem::GetVolumePathNameW;
        let volume = |p: &std::path::Path| -> Option<String> {
            let wide: Vec<u16> = p.as_os_str().encode_wide().chain([0]).collect();
            let mut out = [0u16; 1024];
            // SAFETY: `wide` ends in a NUL and `out` holds the length passed.
            let ok = unsafe { GetVolumePathNameW(wide.as_ptr(), out.as_mut_ptr(), out.len() as u32) };
            let len = out.iter().position(|&c| c == 0)?;
            (ok != 0).then(|| String::from_utf16_lossy(&out[..len]).to_lowercase())
        };
        volume(a).is_some_and(|v| volume(b) == Some(v))
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let (item, folder) = (std::fs::symlink_metadata(a).ok().map(|m| m.dev()), std::fs::metadata(b).ok().map(|m| m.dev()));
        item.is_some_and(|d| folder == Some(d))
    }
    #[cfg(not(any(windows, unix)))]
    {
        let _ = (a, b);
        false
    }
}

/// How long files dragged out of a pane are looked for, in seconds (see `State::drag_left`).
const DRAG_LEFT_WATCH: f64 = 4.0;

/// A drag that started in pane `p` ended: its files are looked for a while.
pub(crate) fn watch_dragged(s: &mut State, p: usize, paths: Vec<PathBuf>, tx: &mut Tx) {
    if paths.is_empty() {
        return;
    }
    let now = tx.clock();
    s.drag_left = Some((p, paths, now + DRAG_LEFT_WATCH));
    tx.wake_at(now);
}

/// `poll`: files dragged out of a pane that are gone (moved by Explorer, into the Recycle Bin)
/// have the pane read again.
fn dragged_away(s: &mut State, now: f64, tx: &mut Tx) -> bool {
    let Some((p, paths, until)) = &s.drag_left else { return false };
    let (p, until) = (*p, *until);
    if paths.iter().any(|f| !f.exists()) {
        s.drag_left = None;
        load(s, p);
        s.status = t!("common.drag_ended_moved").into();
        return true;
    }
    if now >= until {
        s.drag_left = None;
    } else {
        tx.wake_at(now + 0.25);
    }
    false
}

/// `El::drop_feedback` of pane `p`: the cursor's badge and, on Windows, the words the system
/// writes under the drag's picture ("Copiar para Documentos"), as Explorer's own windows do.
pub(crate) fn drop_feedback(s: &State, p: usize, info: &rune::DropInfo<'_>) -> rune::DropFeedback {
    feedback_of(drop_plan(s, p, info.paths(), info.mods(), info.allowed()), || drop_place_name(s, p))
}

/// The cursor's badge and the words under the drag's picture for `plan`, into the folder
/// `name` gives the name of.
fn feedback_of(plan: DropPlan, name: impl FnOnce() -> String) -> rune::DropFeedback {
    use rune::{DropDescription, DropDescriptionKind as Kind, DropFeedback};
    let to = |kind, words: &str| DropDescription::new(kind, words).insert(name());
    match plan {
        DropPlan::Refuse(None) => DropFeedback::none(),
        DropPlan::Refuse(Some(why)) => DropFeedback::none().description(DropDescription::none(why)),
        DropPlan::Copy => DropFeedback::copy().description(to(Kind::Copy, t!("main.drop_copy_to"))),
        DropPlan::Upload { remove: false } => DropFeedback::copy().description(to(Kind::Copy, t!("main.drop_upload_to"))),
        DropPlan::Move | DropPlan::Upload { remove: true } => DropFeedback::move_files().description(to(Kind::Move, t!("main.drop_move_to"))),
    }
}

/// The status bar while a file drag is over a drop target that planned `plan` (`None`: it
/// left): why it can't land there, taken back as it moves on. Only Windows writes it under the
/// drag's picture.
pub(crate) fn drop_note(s: &mut State, plan: Option<DropPlan>) {
    if let Some(DropPlan::Refuse(Some(why))) = plan {
        s.status = format!("{why}.");
        s.drop_note = Some(s.status.clone());
    } else if let Some(note) = s.drop_note.take()
        && s.status == note
    {
        s.status.clear();
    }
}

/// A folder row that takes file drops of its own: a line of pane `p`'s tree, by its key, or a
/// folder of its list, by its id.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum DropRow {
    Tree(usize, String),
    List(usize, String),
}

/// [`drop_plan_to`] for a folder row going to `to` (`None` for the tree's Rede, which lists the
/// computers).
pub(crate) fn folder_drop_plan(s: &State, to: Option<&Location>, files: &[PathBuf], mods: Mods, offered: rune::DragOperations) -> DropPlan {
    match to {
        Some(to) => drop_plan_to(s, to, files, mods, offered),
        None => DropPlan::Refuse(Some(t!("main.drop_in_one_of_the"))),
    }
}

/// `El::drop_feedback` of the folder row `name`, going to `to`.
pub(crate) fn folder_drop_feedback(s: &State, to: Option<&Location>, name: &str, info: &rune::DropInfo<'_>) -> rune::DropFeedback {
    feedback_of(folder_drop_plan(s, to, info.paths(), info.mods(), info.allowed()), || name.to_string())
}

/// A file drag came over (`over`) or left the folder row `row`, going to `to`: lit where the
/// drop would do something, as a pane is.
pub(crate) fn folder_drop_hover(s: &mut State, row: DropRow, to: Option<&Location>, over: bool, tx: &Tx) {
    let plan = over.then(|| folder_drop_plan(s, to, tx.drag_paths().unwrap_or_default(), tx.drag_mods(), tx.drag_operations()));
    if plan.is_some_and(|plan| !matches!(plan, DropPlan::Refuse(_))) {
        s.drop_row = Some(row);
    } else if s.drop_row.as_ref() == Some(&row) {
        s.drop_row = None;
    }
    drop_note(s, plan);
}

/// The key of the line of pane `p`'s tree, or the id of the folder of its list, that a file
/// drag is over: for the rows' version, so the lit row is drawn again.
pub(crate) fn drop_row_of(s: &State, p: usize, list: bool) -> Option<&str> {
    match &s.drop_row {
        Some(DropRow::Tree(q, key)) if *q == p && !list => Some(key),
        Some(DropRow::List(q, id)) if *q == p && list => Some(id),
        _ => None,
    }
}

/// The folder pane `p` shows, by the name the drop words give it: its last step.
fn drop_place_name(s: &State, p: usize) -> String {
    match &s.panes[p].loc {
        Location::Local(dir) => match dir.file_name() {
            Some(name) => name.to_string_lossy().into_owned(),
            None => s.drive_names.get(dir).cloned().unwrap_or_else(|| dir.display().to_string()),
        },
        Location::Drive { space, path, .. } => match (path.last(), space) {
            (Some((_, name)), _) => name.clone(),
            (None, Space::Shared { name, .. }) => name.clone(),
            (None, other) => other.label().to_string(),
        },
        Location::Server { server, path, .. } => path.last().cloned().unwrap_or_else(|| server.name.clone()),
        Location::Mock(segs) => segs.last().cloned().unwrap_or_else(|| t!("common.my_drive").into()),
        _ => s.panes[p].title(),
    }
}

/// `El::on_drop_files` of pane `p`, with the keys held as the files are let go, what their
/// source allows and the operation the drag reported: [`landing_plan`] for the pane's folder,
/// nothing back on the pane the drag came from.
fn dropped(s: &mut State, p: usize, files: &[PathBuf], mods: Mods, offered: rune::DragOperations, op: Option<rune::DragOperation>) {
    let back = s.last_drag.as_ref().is_some_and(|(from, paths)| *from == p && paths.as_slice() == files);
    let to = s.panes[p].loc.clone();
    let plan = if back { DropPlan::Refuse(None) } else { landing_plan(s, Some(&to), files, mods, offered, op) };
    dropped_into(s, p, to, files, plan);
}

/// Files let go over the folder `to` in pane `p`: the one it shows, or one of its tree's or
/// list's (the folder the drag came from included), doing what `plan` says for `to`. The plan
/// is made again as they land, not taken from the feedback offered: the list or tree may have
/// scrolled under a pointer held still since, bringing another folder under it.
pub(crate) fn dropped_into(s: &mut State, p: usize, to: Location, files: &[PathBuf], plan: DropPlan) {
    let ours = s.last_drag.take().filter(|(_, paths)| paths.as_slice() == files);
    let moving = match plan {
        DropPlan::Refuse(_) => {
            // The drag's end may have come first and said the files moved or were copied (see
            // `ui::wire_entry_interactions`): nothing was.
            if [t!("common.drag_ended_moved"), t!("ui.drag_ended_copied")].contains(&s.status.as_str()) {
                s.status.clear();
            }
            return;
        }
        DropPlan::Move | DropPlan::Upload { remove: true } => true,
        DropPlan::Copy | DropPlan::Upload { remove: false } => false,
    };
    // A move leaves the folders the files came from: they're read again with this one.
    let mut reload_from: Vec<Location> = ours.map(|(from, _)| s.panes[from].loc.clone()).into_iter().collect();
    if moving {
        for parent in files.iter().filter_map(|f| f.parent()) {
            let at = Location::Local(parent.to_path_buf());
            if !reload_from.contains(&at) {
                reload_from.push(at);
            }
        }
    }
    s.active = p;
    let loc = to;
    let reload = std::iter::once(loc.clone()).chain(reload_from.into_iter().filter(|l| moving && *l != loc)).collect::<Vec<_>>();
    let (mut done, mut skipped) = (0, 0);
    match &loc {
        Location::Found(_) | Location::DriveSearch(_) | Location::Server { find: Some(_), .. } => {
            s.status = t!("main.search_results_arent_a_folder_drop_the").into();
            return;
        }
        Location::Local(dir) if network::is_server(dir) => {
            s.status = t!("main.these_are_the_computers_shared").into();
            return;
        }
        Location::Computer => {
            s.status = t!("main.these_are_the_computers_disks").into();
            return;
        }
        Location::Server { .. } => {
            let real: Vec<PathBuf> = files.iter().filter(|f| !f.starts_with(&s.temp)).cloned().collect();
            if real.is_empty() {
                s.status = nothing_to_upload();
                return;
            }
            servers::upload(s, real, &loc, moving, reload);
            return;
        }
        Location::Drive { .. } => {
            // Files and folders from Explorer (or the other pane) go up to this Drive folder;
            // the simulated drive's items are placeholders in the temp folder and stay out.
            let real: Vec<PathBuf> = files.iter().filter(|f| !f.starts_with(&s.temp)).cloned().collect();
            if real.is_empty() {
                s.status = nothing_to_upload();
                return;
            }
            let left_out = files.len() - real.len();
            actions::upload(s, real, &loc, moving, reload);
            if left_out > 0 {
                s.status = tr!("main.items_of_the_simulated_drive_arent_uploaded", left_out);
            }
            return;
        }
        Location::Local(dir) => {
            // Files and folders from Explorer (or the other pane) copy, or move with Shift, in
            // the background with a bar; collisions prompt the user just like Copiar + Colar.
            let sources: Vec<PathBuf> = files.iter().filter(|f| f.parent() != Some(dir.as_path())).cloned().collect();
            if !sources.is_empty() {
                let op = if moving { transfers::Op::Move } else { transfers::Op::Copy };
                actions::local_transfer(s, op, sources, dir.clone(), reload, None);
            }
            return;
        }
        Location::Mock(segs) => {
            for f in files {
                let Some(name) = f.file_name() else { continue };
                let meta = std::fs::metadata(f).ok();
                let is_dir = meta.as_ref().is_some_and(|m| m.is_dir());
                let name = name.to_string_lossy().into_owned();
                let entry = Entry {
                    id: name.clone(),
                    name,
                    is_dir,
                    size: if is_dir { None } else { meta.as_ref().map(|m| m.len()) },
                    modified: Some(SystemTime::now()),
                    target: None,
                    mime: None,
                    md5: None,
                    starred: false,
                    drive_origin: None,
                };
                if s.mock.add(segs, entry) { done += 1 } else { skipped += 1 }
            }
        }
    }
    s.status = tr!("main.uploaded_simulated_done_skipped_already", done, skipped);
    for q in 0..MAX_PANES {
        if s.panes[q].loc == loc {
            load(s, q);
        }
    }
}

/// Files dropped on a server or Drive folder that are only the simulated drive's placeholders.
fn nothing_to_upload() -> String {
    t!("main.nothing_to_upload_drag_files").into()
}

/// The conflict dialog over a Drive-to-local download of a video file, matching the Air Explorer layout.
fn clash_scene(s: &mut State, many: bool) {
    let dir = std::env::temp_dir().join("openexplorer-clash-scene");
    let _ = std::fs::create_dir_all(&dir);
    let local_file = dir.join("100.Code.S01E12.1080p.AMZN.WEB-DL.DD2.0.H.264.DUAL-alfaHD-Dinho.mp4");
    let _ = std::fs::write(&local_file, "video");
    let to = Location::Drive {
        email: "voce@gmail.com".into(),
        space: Space::MyDrive,
        path: vec![("x".into(), "SERIES 0-G".into()), ("y".into(), "S01".into())],
    };
    s.accounts.push(StoredAccount { email: "voce@gmail.com".into(), name: "Você".into(), client_id: String::new() });
    switch(s, 0, Location::Local(dir.clone()));
    s.panes[1].go(to);
    let now = SystemTime::now();
    let older = now - std::time::Duration::from_secs(3 * 3600);
    let name = "100.Code.S01E12.1080p.AMZN.WEB-DL.DD2.0.H.264.DUAL-alfaHD-Dinho.mp4";
    let bytes = 846_544_896; // 807,33 MB
    let src = conflict::FileInfo {
        name: name.into(),
        place: "Drive [SERIES 0-G]\\SERIES\\0-9\\100 Code (2015)\\S01".into(),
        is_dir: false,
        size: Some(bytes),
        modified: Some(now),
        kind: model::Kind::Video,
    };
    let dst = conflict::FileInfo {
        name: name.into(),
        place: dir.display().to_string(),
        is_dir: false,
        size: Some(bytes),
        modified: Some(older),
        kind: model::Kind::Video,
    };
    s.dialog = Some(actions::Dialog::Conflict(Box::new(conflict::Prompt {
        op: transfers::Op::Download,
        src,
        dst,
        renamed: "100.Code.S01E12.1080p.AMZN.WEB-DL.DD2.0.H.264.DUAL-alfaHD-Dinho (2).mp4".into(),
        may_have_more: many,
        apply_all: false,
        reply: None,
        live: None,
    })));
}

/// Opções open on Cache, its sizes fixed, then `then` applied to the page.
fn cache_scene(s: &mut State, then: fn(&mut caches::Page)) {
    let mut v = settings::OptionsView::open(settings::OptionsTab::Cache, &s.settings);
    v.cache.usage = Some(caches::Usage { drive: 3_565_158, mega: 48_211_968, dropbox: 1_204_224, b2: 1_204_224, onedrive: 1_310_720, telegram: 524_288 });
    then(&mut v.cache);
    s.dialog = Some(actions::Dialog::Options(Box::new(v)));
}

/// The scenes of file explorer mode: `layout`'s panes on mock folders, the first with a second
/// tab, so no real folder shows.
fn explorer_mode_scene(s: &mut State, layout: settings::PaneLayout) {
    s.settings.explorer_mode = true;
    s.settings.pane_layout = layout;
    for p in 0..layout.count() {
        switch(s, p, Location::Mock(vec!["Teste 50.000 arquivos".into()]));
    }
    tabs::open_new_tab(s, 0, Location::Mock(vec!["Projetos".into()]));
}

/// A tab dragged in file explorer mode's title bar: the tabs of `tab_scene`, the third of the
/// left pane named "Relatórios", in `layout`. The drag itself is replayed with `--script` and
/// captured with `--at mark:mid`, as
/// `[{"t":0.5,"type":"drag","key":"tab-sel-0-3","to":"tab-plus-1","dur":2.0},{"t":2.45,"type":"mark","name":"mid"}]`
/// (to the other pane's "+"; `"to":"title-more"` toward the window's buttons, or `"dx":0,"dy":220`
/// down over the files).
fn tab_drag_scene(s: &mut State, layout: settings::PaneLayout) {
    tab_scene(s, true);
    s.settings.pane_layout = layout;
    s.tabs[0].items[2].name = Some("Relatórios".into());
}

/// The tabs' scenes: two panes on mock folders, three tabs on the left one and two on the right,
/// the second on the left in view; their strips in the title bar when `title` (file explorer
/// mode).
fn tab_scene(s: &mut State, title: bool) {
    s.settings.explorer_mode = title;
    s.settings.pane_layout = settings::PaneLayout::Two;
    for p in 0..2 {
        switch(s, p, Location::Mock(vec!["Teste 50.000 arquivos".into()]));
    }
    tabs::open_new_tab(s, 0, Location::Mock(vec!["Projetos".into()]));
    tabs::open_new_tab(s, 0, Location::Mock(vec!["Fotos".into()]));
    tabs::open_new_tab(s, 1, Location::Mock(vec!["Documentos".into()]));
    tabs::select_tab(s, 0, 1);
}

/// The scenes' server: `rclone serve webdav <folder> --addr 127.0.0.1:28095`.
fn server_scene(s: &mut State, find: Option<&str>) {
    let server = openexplorer_remote::Server {
        id: "cena".into(),
        name: "NAS de teste".into(),
        protocol: openexplorer_remote::Protocol::Dav,
        brand: None,
        host: "127.0.0.1".into(),
        port: 28095,
        user: String::new(),
        root: "/".into(),
        key: None,
        host_key: None,
        cert: None,
        connections: 4,
        implicit: false,
        base_id: String::new(), base_path: Vec::new(), base: None,
    };
    s.servers.list = vec![server.clone()];
    let loc = Location::Server { server: Box::new(server), path: Vec::new(), find: find.map(str::to_string) };
    if let Some(text) = find {
        s.search[0] = rune::TextEdit::new(text);
        s.searched[0] = text.to_string();
        s.typed[0] = (text.to_string(), 0.0);
    }
    switch(s, 0, loc);
}

/// The encrypted folders' scenes: a made-up pCloud account (nothing read, nothing saved) in one
/// pane at its top folder, the tree open on its folders, in the language `OE_SHOT_LANG` names.
/// `holds`: its folder "Private" is an encrypted folder (returned), not a plain one.
fn crypt_scene(s: &mut State, holds: bool) -> openexplorer_remote::Server {
    showcase::language(s);
    let account = openexplorer_remote::Server {
        id: "scene-pcloud".into(),
        name: "pCloud (you@example.com)".into(),
        protocol: openexplorer_remote::Protocol::Davs,
        brand: Some(openexplorer_remote::Brand::PCloud),
        host: "webdav.pcloud.com".into(),
        port: 443,
        user: "you@example.com".into(),
        root: "/".into(),
        key: None,
        host_key: None,
        cert: None,
        connections: 4,
        implicit: false,
        base_id: String::new(), base_path: Vec::new(), base: None,
    };
    let private = openexplorer_remote::Server { id: "scene-private".into(), ..encrypted::folder_on(&account, vec!["Private".into()], "Private".into()) };
    s.accounts.clear();
    s.servers.list = vec![account.clone()];
    if holds {
        s.servers.list.push(private.clone());
    }
    s.settings.pane_layout = settings::PaneLayout::One;
    let ago = |days: u64| Some(SystemTime::now() - std::time::Duration::from_secs(days * 86_400));
    let e = |name: &str, size: Option<u64>, days| Entry { id: name.into(), name: name.into(), is_dir: size.is_none(), size, modified: ago(days), target: None, mime: None, md5: None, starred: false, drive_origin: None };
    let top = servers::folder(&account, Vec::new());
    s.panes[0].go(top.clone());
    let mut listed = vec![e("Photos", None, 20), e("Private", None, 1), e("Work", None, 4), e("Contract.pdf", Some(1_204_330), 60), e("Notes.docx", Some(18_120), 13)];
    if !holds {
        listed.remove(1);
    }
    s.panes[0].set_entries(Ok(listed));
    s.panes[0].free = None;
    s.active = 0;
    s.layout.tree[0] = 220.0;
    tree::stage_server(s, 0, &top, if holds { &["Photos", "Private", "Work"] } else { &["Photos", "Work"] });
    private
}

/// New encrypted folder over [`crypt_scene`]'s account, "Private" typed, the passwords `typed`.
fn crypt_create_scene(s: &mut State, typed: [&str; 2]) {
    crypt_scene(s, false);
    let loc = s.panes[0].loc.clone();
    encrypted::ask_create(s, 0, loc);
    if let Some(actions::Dialog::NewEncrypted(c)) = &mut s.dialog {
        c.name = rune::TextEdit::new("Private");
        c.password = rune::TextEdit::new(typed[0]).secure();
        c.repeat = rune::TextEdit::new(typed[1]).secure();
    }
}

/// Going into [`crypt_scene`]'s encrypted folder without its password: Open "Private" asks.
fn crypt_unlock_scene(s: &mut State) {
    let private = crypt_scene(s, true);
    if let Some(base) = private.base.as_deref() {
        navigate(s, 0, servers::folder(base, private.base_path.clone()));
    }
}

/// A file of the preview's scenes, its id its name.
fn preview_entry(name: &str) -> Entry {
    Entry { id: name.into(), name: name.into(), is_dir: false, size: None, modified: None, target: None, mime: None, md5: None, starred: false, drive_origin: None }
}

/// The left pane on the simulated drive listing `list`, `at` selected and in the preview.
fn mock_scene(s: &mut State, list: Vec<Entry>, at: &str) {
    s.panes[0].go(Location::Mock(Vec::new()));
    s.panes[0].set_entries(Ok(list));
    click(s, 0, at, Mods::default());
    preview::open(s, 0);
}

/// A folder of sample pictures in %TEMP%, the left pane on it, and its landscape in the
/// preview (`setup` decodes it).
fn preview_scene(s: &mut State) {
    let dir = std::env::temp_dir().join("openexplorer-preview-scene");
    let _ = std::fs::remove_dir_all(&dir);
    let _ = std::fs::create_dir_all(dir.join("Plantas"));
    let landscape = concat!(
        r##"<svg xmlns="http://www.w3.org/2000/svg" width="1600" height="1200" viewBox="0 0 1600 1200">"##,
        r##"<defs><linearGradient id="sky" x1="0" y1="0" x2="0" y2="1"><stop offset="0" stop-color="#5b8fd6"/><stop offset="1" stop-color="#e8c9b0"/></linearGradient>"##,
        r##"<linearGradient id="lake" x1="0" y1="0" x2="0" y2="1"><stop offset="0" stop-color="#c7b3c0"/><stop offset="1" stop-color="#6d86a8"/></linearGradient></defs>"##,
        r##"<rect width="1600" height="700" fill="url(#sky)"/><circle cx="1090" cy="430" r="90" fill="#fff6dc"/>"##,
        r##"<path d="M0 540 Q200 430 420 500 T860 470 T1250 420 T1600 470 V700 H0Z" fill="#9aa0c8"/>"##,
        r##"<path d="M0 620 Q260 520 520 600 T1000 580 T1600 560 V700 H0Z" fill="#6f7fa8"/>"##,
        r##"<rect y="700" width="1600" height="230" fill="url(#lake)"/>"##,
        r##"<path d="M0 930 Q400 860 800 900 T1600 880 V1200 H0Z" fill="#4f8a3e"/>"##,
        r##"<rect x="680" y="860" width="170" height="110" fill="#efe4d0"/><path d="M660 865 L765 790 L870 865Z" fill="#b5483a"/><rect x="745" y="905" width="36" height="65" fill="#6b4a32"/>"##,
        r##"<path d="M120 1000 L190 760 L260 1000Z M300 1020 L370 700 L440 1020Z M1220 1010 L1300 720 L1380 1010Z M1400 1030 L1470 780 L1540 1030Z" fill="#244a33"/>"##,
        "</svg>"
    );
    let _ = std::fs::write(dir.join("fachada_render_final.svg"), landscape);
    let _ = std::fs::copy(std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("assets/icon.png"), dir.join("logo.png"));
    let _ = std::fs::write(dir.join("IMG_2041.HEIC"), "heic");
    let _ = std::fs::write(dir.join("notas da reunião.txt"), "txt");
    switch(s, 0, Location::Local(dir));
    click(s, 0, "fachada_render_final.svg", Mods::default());
    preview::open(s, 0);
}

/// Opções › Geral: at its end, where Sobre is, or at its top with Licenças de terceiros open
/// over it (`licenses`); in the dark theme when `dark`.
fn about_scene(s: &mut State, licenses: bool, dark: bool) {
    let mut view = settings::OptionsView::open(settings::OptionsTab::General, &s.settings);
    view.at_end = !licenses;
    s.dialog = Some(actions::Dialog::Options(Box::new(view)));
    if licenses {
        licenses::show(s);
    }
    if dark {
        s.settings.theme = settings::Theme::Dark;
    }
}

/// Community plugins prototype scene: the left pane shows a temp folder of mock games via
/// `plugins/games` (no real Desktop), and the right pane holds mock Drive from `showcase`.
fn plugins_options_scene(s: &mut State, subtab: plugin_catalog::SubTab) {
    showcase::main_scene(s);
    s.transfers.clear();
    s.plugins.set_preview_plugins(vec![
        plugins::PreviewPlugin {
            id: "games",
            name: "Games",
            version: Some("2.0"),
            description: Some("Mostra subpastas de jogos como grade de capas com busca automática na Steam e SteamGridDB"),
            permissions: plugins::PluginPermissions {
                read_files: false,
                open_files: false,
                network: vec![
                    "store.steampowered.com".into(),
                    "api.steampowered.com".into(),
                    "shared.fastly.steamstatic.com".into(),
                    "www.steamgriddb.com".into(),
                    "cdn2.steamgriddb.com".into(),
                ],
            },
            granted: plugins::PluginPermissions {
                read_files: false,
                open_files: false,
                network: vec![
                    "store.steampowered.com".into(),
                    "api.steampowered.com".into(),
                    "shared.fastly.steamstatic.com".into(),
                ],
            },
            settings: &[(
                "sgdbApiKey",
                "SteamGridDB API key",
                "Opcional para jogos fora da Steam (steamgriddb.com/profile/preferences/api)",
                true,
            )],
            enabled: true,
            error: None,
        },
        plugins::PreviewPlugin {
            id: "flatten",
            name: "Flatten",
            version: Some("1.0"),
            description: Some("Move os arquivos das subpastas para a pasta atual com confirmação"),
            permissions: Default::default(),
            granted: Default::default(),
            settings: &[],
            enabled: true,
            error: None,
        },
    ]);
    s.plugin_catalog.state = plugin_catalog::CatalogState::Ready(plugin_catalog::Catalog {
        schema: 1,
        site_url: Some("https://github.com/orezraey/OpenExplorer/tree/main/plugins".into()),
        plugins: vec![
            plugin_catalog::CatalogPlugin {
                id: "games".into(),
                name: "Games".into(),
                version: "2.0".into(),
                author: "Open Explorer".into(),
                official: true,
                kind: plugin_catalog::PluginKind::View,
                description: "Show game subfolders as a resizable cover grid with automatic Steam and optional SteamGridDB covers".into(),
                descriptions: std::collections::HashMap::from([(
                    "pt-BR".into(),
                    "Mostra subpastas de jogos como grade de capas com busca automática na Steam e opcional no SteamGridDB".into(),
                )]),
                size_bytes: 28_802,
                permissions: plugins::PluginPermissions {
                    read_files: false,
                    open_files: false,
                    network: vec![
                        "store.steampowered.com".into(),
                        "api.steampowered.com".into(),
                        "shared.fastly.steamstatic.com".into(),
                        "www.steamgriddb.com".into(),
                        "cdn2.steamgriddb.com".into(),
                    ],
                },
                files: Vec::new(),
            },
            plugin_catalog::CatalogPlugin {
                id: "flatten".into(),
                name: "Flatten".into(),
                version: "1.0".into(),
                author: "Open Explorer".into(),
                official: true,
                kind: plugin_catalog::PluginKind::Action,
                description: "Move files from subfolders into the current folder with confirmation".into(),
                descriptions: std::collections::HashMap::from([(
                    "pt-BR".into(),
                    "Move arquivos de subpastas para a pasta atual com diálogo de confirmação".into(),
                )]),
                size_bytes: 1_006,
                permissions: Default::default(),
                files: Vec::new(),
            },
            plugin_catalog::CatalogPlugin {
                id: "comic-reader".into(),
                name: "Comic Reader".into(),
                version: "1.2".into(),
                author: "Ana".into(),
                official: false,
                kind: plugin_catalog::PluginKind::View,
                description: "Display comic and manga folder covers with page counts".into(),
                descriptions: std::collections::HashMap::from([(
                    "pt-BR".into(),
                    "Visualização de pastas com capas de mangás/HQs e contagem de páginas".into(),
                )]),
                size_bytes: 4_200,
                permissions: plugins::PluginPermissions {
                    read_files: true,
                    open_files: false,
                    network: Vec::new(),
                },
                files: Vec::new(),
            },
            plugin_catalog::CatalogPlugin {
                id: "folder-notes".into(),
                name: "Folder Notes".into(),
                version: "0.9".into(),
                author: "Mikael".into(),
                official: false,
                kind: plugin_catalog::PluginKind::View,
                description: "Show README or quick folder notes at the top of a folder".into(),
                descriptions: std::collections::HashMap::from([(
                    "pt-BR".into(),
                    "Painel leve exibindo o README ou notas rápidas dentro da pasta".into(),
                )]),
                size_bytes: 3_150,
                permissions: plugins::PluginPermissions {
                    read_files: true,
                    open_files: false,
                    network: Vec::new(),
                },
                files: Vec::new(),
            },
        ],
    });
    let mut v = settings::OptionsView::open(settings::OptionsTab::Plugins, &s.settings);
    v.plugins.subtab = subtab;
    s.dialog = Some(actions::Dialog::Options(Box::new(v)));
}

pub(crate) fn plugins_permissions_scene(s: &mut State) {
    plugins_options_scene(s, plugin_catalog::SubTab::Installed);
    let steam_declared = plugins::PluginPermissions {
        read_files: true,
        open_files: true,
        network: vec![
            "store.steampowered.com".into(),
            "cdn.akamai.steamstatic.com".into(),
        ],
    };
    let steam_granted = plugins::PluginPermissions {
        read_files: true,
        open_files: false,
        network: vec!["store.steampowered.com".into()],
    };
    s.plugins.set_preview_plugins(vec![
        plugins::PreviewPlugin {
            id: "games",
            name: "Games",
            version: Some("2.0"),
            description: Some("Mostra subpastas de jogos como grade de capas ajustável e lembra o tamanho escolhido"),
            permissions: Default::default(),
            granted: Default::default(),
            settings: &[],
            enabled: true,
            error: None,
        },
        plugins::PreviewPlugin {
            id: "steam-covers",
            name: "Steam Covers",
            version: Some("1.0"),
            description: Some("Busca capas de jogos automaticamente na loja da Steam para subpastas sem imagem"),
            permissions: steam_declared.clone(),
            granted: steam_granted.clone(),
            settings: &[],
            enabled: true,
            error: None,
        },
    ]);
    if let Some(actions::Dialog::Options(opt)) = &mut s.dialog {
        opt.plugins.perm_dialog = Some(plugin_catalog::PermissionsDialog::for_installed(
            "steam-covers".into(),
            "Steam Covers".into(),
            steam_declared,
            steam_granted,
        ));
    }
}

pub(crate) fn plugins_settings_scene(s: &mut State) {
    plugins_options_scene(s, plugin_catalog::SubTab::Installed);
    let defs = s
        .plugins
        .iter()
        .find(|p| p.id == "games")
        .map(plugins::Plugin::settings_defs)
        .unwrap_or_default();
    let mut vals = std::collections::BTreeMap::new();
    vals.insert("sgdbApiKey".to_string(), "sgdb_sample_key_9f2a4c".to_string());
    if let Some(actions::Dialog::Options(opt)) = &mut s.dialog {
        opt.plugins.settings_dialog = Some(plugin_catalog::SettingsDialog::open(
            "games".into(),
            "Games".into(),
            defs,
            &vals,
        ));
    }
}

fn plugins_games_scene(s: &mut State) {
    fn write_rgb_png(path: &std::path::Path, w: u32, h: u32, top: [u8; 3], bot: [u8; 3], accent: [u8; 3]) {
        fn crc32(data: &[u8]) -> u32 {
            let mut crc = 0xFFFF_FFFFu32;
            for &b in data {
                crc ^= u32::from(b);
                for _ in 0..8 {
                    let mask = (crc & 1).wrapping_neg();
                    crc = (crc >> 1) ^ (0xEDB8_8320 & mask);
                }
            }
            !crc
        }
        fn chunk(out: &mut Vec<u8>, tag: &[u8; 4], body: &[u8]) {
            out.extend_from_slice(&(body.len() as u32).to_be_bytes());
            out.extend_from_slice(tag);
            out.extend_from_slice(body);
            let mut crc_buf = Vec::with_capacity(4 + body.len());
            crc_buf.extend_from_slice(tag);
            crc_buf.extend_from_slice(body);
            out.extend_from_slice(&crc32(&crc_buf).to_be_bytes());
        }
        let stride = 1 + (w as usize) * 3;
        let mut raw = Vec::with_capacity(stride * (h as usize));
        for y in 0..h {
            raw.push(0);
            let t = y as f32 / (h.saturating_sub(1).max(1) as f32);
            let r0 = (top[0] as f32 * (1.0 - t) + bot[0] as f32 * t) as u8;
            let g0 = (top[1] as f32 * (1.0 - t) + bot[1] as f32 * t) as u8;
            let b0 = (top[2] as f32 * (1.0 - t) + bot[2] as f32 * t) as u8;
            let band = y > h * 3 / 8 && y < h * 5 / 8;
            for x in 0..w {
                if band && x > w / 5 && x < w * 4 / 5 {
                    raw.extend_from_slice(&accent);
                } else {
                    raw.extend_from_slice(&[r0, g0, b0]);
                }
            }
        }
        let mut zlib = vec![0x78, 0x01];
        let mut pos = 0usize;
        while pos < raw.len() {
            let end = (pos + 65_535).min(raw.len());
            let block = &raw[pos..end];
            let last = u8::from(end == raw.len());
            zlib.push(last);
            let len = block.len() as u16;
            zlib.extend_from_slice(&len.to_le_bytes());
            zlib.extend_from_slice(&(!len).to_le_bytes());
            zlib.extend_from_slice(block);
            pos = end;
        }
        let (mut s1, mut s2) = (1u32, 0u32);
        for &b in &raw {
            s1 = (s1 + u32::from(b)) % 65_521;
            s2 = (s2 + s1) % 65_521;
        }
        zlib.extend_from_slice(&((s2 << 16) | s1).to_be_bytes());
        let mut png = vec![137, 80, 78, 71, 13, 10, 26, 10];
        let mut ihdr = Vec::with_capacity(13);
        ihdr.extend_from_slice(&w.to_be_bytes());
        ihdr.extend_from_slice(&h.to_be_bytes());
        ihdr.extend_from_slice(&[8, 2, 0, 0, 0]);
        chunk(&mut png, b"IHDR", &ihdr);
        chunk(&mut png, b"IDAT", &zlib);
        chunk(&mut png, b"IEND", &[]);
        let _ = std::fs::write(path, png);
    }

    showcase::main_scene(s);
    s.transfers.clear();
    s.show_tree[0] = false;

    let dir = std::env::temp_dir().join("openexplorer-plugins-games-scene");
    let _ = std::fs::remove_dir_all(&dir);
    type CoverPalette = ([u8; 3], [u8; 3], [u8; 3]);
    let games: [(&str, Option<CoverPalette>); 8] = [
        ("Ember Keep", Some(([224, 96, 32], [68, 20, 12], [250, 198, 92]))),
        ("Frostline", Some(([178, 222, 250], [64, 134, 210], [240, 248, 255]))),
        ("Hollow Peaks", Some(([36, 58, 98], [180, 132, 82], [236, 212, 168]))),
        ("Lantern Road", None),
        ("Moss & Iron", Some(([68, 106, 54], [28, 46, 24], [164, 186, 138]))),
        ("Neon Drift", Some(([38, 12, 68], [186, 36, 148], [64, 236, 224]))),
        ("Paper Knights", Some(([236, 224, 196], [198, 182, 146], [162, 36, 32]))),
        ("Quiet Orbit", Some(([18, 28, 52], [32, 60, 96], [220, 228, 242]))),
    ];
    let mut entries = Vec::new();
    for (name, palette) in games {
        let sub = dir.join(name);
        let _ = std::fs::create_dir_all(&sub);
        if let Some((top, bot, accent)) = palette {
            write_rgb_png(&sub.join("cover.png"), 232, 348, top, bot, accent);
        }
        entries.push(Entry {
            id: name.into(),
            name: name.into(),
            is_dir: true,
            size: None,
            modified: None,
            target: None,
            mime: None,
            md5: None,
            starred: false,
            drive_origin: None,
        });
    }
    s.panes[0].go(Location::Local(dir));
    s.panes[0].set_entries(Ok(entries));
    s.panes[0].free = Some(684_500_000_000);
    s.plugins.set_dir(PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../plugins"));
    s.panes[0].plugin_view = Some((0, 0, s.panes[0].moves));
}

fn plugins_flatten_confirm_scene(s: &mut State) {
    showcase::main_scene(s);
    s.transfers.clear();
    let folders = vec![
        ("Ember Keep".into(), 31),
        ("Hollow Peaks".into(), 24),
        ("Neon Drift".into(), 19),
        ("Tidebound".into(), 12),
        ("Frostline".into(), 9),
        ("Moss & Iron".into(), 8),
        ("Paper Knights".into(), 6),
        ("Quiet Orbit".into(), 5),
        ("Lantern Road".into(), 4),
        ("Cinder Vale".into(), 3),
        ("Copper Harbor".into(), 2),
        ("Starfall Watch".into(), 2),
        ("Echo Ridge".into(), 2),
        ("Ashwood".into(), 1),
    ];
    s.dialog = Some(actions::Dialog::PluginMove(Box::new(plugins::MovePrompt::preview(
        "Flatten".into(),
        PathBuf::from("Games"),
        128,
        folders,
    ))));
}

/// A folder of sample files in %TEMP% (a README, a Rust file, a spreadsheet as CSV, notes, a
/// picture, a 12-page manual and a PDF that needs a password), the left pane on it, and `name`
/// in the preview.
fn text_preview_scene(s: &mut State, name: &str) {
    let dir = std::env::temp_dir().join("openexplorer-text-preview-scene");
    let _ = std::fs::remove_dir_all(&dir);
    let _ = std::fs::create_dir_all(dir.join("Plantas"));
    let readme = "# Orçamento de obra

Ferramenta de linha de comando que lê as planilhas de custos de uma obra e gera o orçamento em PDF, com os totais por etapa e por fornecedor. Funciona sem internet e não altera as planilhas originais.

## Instalação

Baixe o código e instale com o Cargo. Veja [as notas de versão](https://exemplo.com/orcamento-obra/notas) antes de atualizar.

```sh
# Precisa do Rust 1.80 ou mais novo
git clone https://exemplo.com/orcamento-obra.git
cd orcamento-obra
cargo install --path .
```

## Uso

- `orcamento gerar custos.csv` cria o orçamento em PDF na pasta atual.
- `orcamento conferir` lista os itens sem preço ou sem fornecedor.
- Use `--moeda EUR` para outra moeda; o padrão é o real.

## Comandos

| Comando | O que faz | Tempo médio |
|---|---|---|
| gerar | Cria o PDF do orçamento | 0,8 s |
| conferir | Lista itens incompletos | 0,1 s |
| exportar | Salva em CSV ou JSON | 0,3 s |

## Licença

Livre para uso pessoal e comercial. Veja o arquivo LICENSE.
";
    let code = "//! Budget lines read from a cost spreadsheet, summed by stage and by supplier.

use std::collections::BTreeMap;

use crate::money::Money;

/// One line of the cost spreadsheet.
#[derive(Debug, Clone, PartialEq)]
pub struct Line {
    pub stage: String,
    pub supplier: Option<String>,
    pub quantity: f64,
    pub unit_price: Money,
}

impl Line {
    /// What this line costs: its quantity times its unit price.
    pub fn total(&self) -> Money {
        self.unit_price * self.quantity
    }
}

/// Lines with no supplier or no price: the report lists them first.
pub fn incomplete(lines: &[Line]) -> impl Iterator<Item = &Line> {
    lines.iter().filter(|l| l.supplier.is_none() || l.unit_price == Money::ZERO || l.quantity <= 0.0 || l.stage.trim().is_empty())
}

/// The totals of every stage, in the order the spreadsheet names them.
pub fn by_stage(lines: &[Line]) -> BTreeMap<&str, Money> {
    let mut totals = BTreeMap::new();
    for line in lines {
        *totals.entry(line.stage.as_str()).or_insert(Money::ZERO) += line.total();
    }
    totals
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_line_without_a_supplier_is_incomplete() {
        let line = Line { stage: \"Fundação\".into(), supplier: None, quantity: 2.0, unit_price: Money::reais(150) };
        assert_eq!(incomplete(&[line]).count(), 1);
    }
}
";
    let _ = std::fs::write(dir.join("README.md"), readme);
    let _ = std::fs::write(dir.join("budget.rs"), code);
    let _ = std::fs::write(dir.join("custos.csv"), "etapa;fornecedor;quantidade;preço\nFundação;Concreta;12;150,00\n");
    let notes = "Reunião de obra, 28/11\n\nPresentes: cliente, arquiteta e mestre de obras.\n\n1. Fundação: o fornecedor de concreto subiu o preço em 8%. Pedir mais dois orçamentos antes de fechar e conferir se o prazo de entrega muda com a troca.\n2. Esquadrias: medidas conferidas na planta revisada.\n\tFalta a da janela do banheiro.\n3. Próxima reunião na sexta, às 9h.\n";
    let _ = std::fs::write(dir.join("notas da reunião.txt"), notes);
    let _ = std::fs::copy(std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("assets/icon.png"), dir.join("logo.png"));
    let data = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/data");
    let _ = std::fs::copy(data.join("manual.pdf"), dir.join("Manual do usuário.pdf"));
    let _ = std::fs::copy(data.join("3-pages-password.pdf"), dir.join("Contrato assinado.pdf"));
    switch(s, 0, Location::Local(dir));
    click(s, 0, name, Mods::default());
    preview::open(s, 0);
}

/// A few Drive items for the scenes of Drive's views.
fn view_sample() -> Vec<Entry> {
    let ago = |days: u64| Some(SystemTime::now() - std::time::Duration::from_secs(days * 86_400));
    let e = |id: &str, name: &str, is_dir: bool, size: Option<u64>, days, mime: Option<&str>| Entry {
        id: id.into(),
        name: name.into(),
        is_dir,
        size,
        modified: ago(days),
        target: None,
        mime: mime.map(str::to_string),
        md5: None,
        starred: false,
        drive_origin: None,
    };
    vec![
        e("f1", "Projetos antigos", true, None, 40, None),
        e("f2", "Relatório 2025.pdf", false, Some(1_204_330), 12, None),
        e("f3", "Orçamento", false, None, 3, Some("application/vnd.google-apps.spreadsheet")),
        e("f4", "foto_praia.jpg", false, Some(3_480_112), 90, None),
    ]
}

/// Rune's own labels in the interface's language; English keeps Rune's. macOS writes its menu
/// items in title case ("Selecionar Tudo", "Ocultar Outros"), Windows and Linux in sentence case
/// ("Selecionar tudo"): each gets its system's, macOS from the `_mac` keys.
fn rune_labels(label: rune::Label<'_>) -> Option<String> {
    rune_labels_on(label, cfg!(target_os = "macos"))
}

fn rune_labels_on(label: rune::Label<'_>, mac: bool) -> Option<String> {
    use openexplorer_i18n::{Key, key, text, tn};
    use rune::Label as L;
    if openexplorer_i18n::source() {
        return None;
    }
    let word = |key: Key| text(key).to_string();
    let pick = |sentence: Key, title: Key| text(if mac { title } else { sentence }).to_string();
    Some(match label {
        L::Cut => word(key!("rune.cut")),
        L::Copy => word(key!("rune.copy")),
        L::Paste => word(key!("rune.paste")),
        L::SelectAll => pick(key!("rune.select_all"), key!("rune.select_all_mac")),
        L::Undo => word(key!("rune.undo")),
        L::Redo => word(key!("rune.redo")),
        L::LearnSpelling => pick(key!("rune.learn_spelling"), key!("rune.learn_spelling_mac")),
        L::NoGuesses => pick(key!("rune.no_guesses"), key!("rune.no_guesses_mac")),
        L::Spellcheck => pick(key!("rune.spellcheck"), key!("rune.spellcheck_mac")),
        L::SpellcheckLanguages => pick(key!("rune.spellcheck_languages"), key!("rune.spellcheck_languages_mac")),
        L::Minimize => word(key!("rune.minimize")),
        L::Maximize => word(key!("rune.maximize")),
        L::Restore => word(key!("rune.restore")),
        L::Zoom => word(key!("rune.zoom")),
        L::Close => word(key!("rune.close")),
        L::BringAllToFront => pick(key!("rune.bring_all_to_front"), key!("rune.bring_all_to_front_mac")),
        L::StartDictation => pick(key!("rune.start_dictation"), key!("rune.start_dictation_mac")),
        L::EmojiAndSymbols => pick(key!("rune.emoji_and_symbols"), key!("rune.emoji_and_symbols_mac")),
        L::About(app) => tr!("rune.about_app", app),
        L::Services => word(key!("rune.services")),
        L::Hide(app) => tr!("rune.hide_app", app),
        L::HideOthers => pick(key!("rune.hide_others"), key!("rune.hide_others_mac")),
        L::ShowAll => pick(key!("rune.show_all"), key!("rune.show_all_mac")),
        L::Quit(app) => tr!("rune.quit_app", app),
        L::MoreNestedLines(n) => tn!("rune.more_nested_lines", n),
        L::OpenLink => pick(key!("rune.open_link"), key!("rune.open_link_mac")),
        L::CopyLink => pick(key!("rune.copy_link"), key!("rune.copy_link_mac")),
        L::SaveImageAs => pick(key!("rune.save_image_as"), key!("rune.save_image_as_mac")),
        L::CopyImage => pick(key!("rune.copy_image"), key!("rune.copy_image_mac")),
        L::CopyImageAddress => pick(key!("rune.copy_image_address"), key!("rune.copy_image_address_mac")),
        // Keycap words in shortcuts. Ctrl, Shift, Alt, Tab, Esc, Delete, Home, Page Up and the
        // like are printed so on Brazilian keyboards too, and stay as Rune has them.
        L::Key("Space") => word(key!("rune.key_space")),
        L::Key("Return") => word(key!("rune.key_return")),
        L::Key("Left") => word(key!("rune.key_left")),
        L::Key("Right") => word(key!("rune.key_right")),
        L::Key("Up") => word(key!("rune.key_up")),
        L::Key("Down") => word(key!("rune.key_down")),
        // Names screen readers read for rune-kit's controls (a text field's clear button, a
        // drawn menu, a spinner).
        L::Clear => word(key!("rune.clear")),
        L::CloseTab => pick(key!("rune.close_tab"), key!("rune.close_tab_mac")),
        L::Working => word(key!("rune.working")),
        L::NeedsAttention => word(key!("rune.needs_attention")),
        L::Unread => word(key!("rune.unread")),
        L::Failed => word(key!("rune.failed")),
        L::Loading => word(key!("rune.loading")),
        L::Search(None) => word(key!("rune.search")),
        L::Search(Some(what)) => tr!("rune.search_in", what),
        L::ZoomIn => word(key!("rune.zoom_in")),
        L::ZoomOut => word(key!("rune.zoom_out")),
        L::ZoomToFit => pick(key!("rune.zoom_to_fit"), key!("rune.zoom_to_fit_mac")),
        L::ContextMenu => pick(key!("rune.context_menu"), key!("rune.context_menu_mac")),
        // A dictionary's or a menu's own name, other keycap words, and labels Rune adds later:
        // as Rune has them.
        _ => return None,
    })
}

fn main() {
    // Where the sign-in secrets live (on Linux), before anything reads one: the command line
    // below does too.
    keystore::install();
    // `openexplorer index …`: this executable as the search service (Windows starts it so), no
    // window at all.
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.first().is_some_and(|a| a == openexplorer_index::cli::ARG) {
        std::process::exit(openexplorer_index::cli::run(&args[1..]));
    }
    if cli::handles(&args) {
        std::process::exit(cli::run(&args));
    }
    // `openexplorer --warm-gpu-cache`: the setup runs it once, hidden, as the person who
    // installs. Direct3D keeps the compiled pipelines per user and per exe path, so the first
    // launch reaches the GPU as fast as later ones (Rune: 1 to 2 s sooner). No window.
    if args.first().is_some_and(|a| a == "--warm-gpu-cache") {
        std::process::exit(match rune::warm_gpu_cache() {
            Ok(()) => 0,
            Err(e) => {
                openexplorer_gdrive::log(&format!("warm_gpu_cache: {e}"));
                1
            }
        });
    }
    let (args, autostart) = take_autostart(args);
    AUTOSTARTED.store(autostart, Ordering::Relaxed);
    let (args, new_window_at) = take_new_window(args);
    if let Some(at) = new_window_at {
        let _ = NEW_WINDOW_AT.set(at);
    }
    IN_SCENE.store(args.iter().any(|a| a == "--scene"), Ordering::Relaxed);
    let cli = updater::intercept_cli(args);
    if let Some(notice) = cli.notice {
        *STARTUP_UPDATE_NOTICE.lock().unwrap_or_else(|e| e.into_inner()) = Some(notice);
    }
    let initial = settings::Settings::load();
    // The interface's language before anything is written in it; Rune's own words (a text
    // field's menu, the window buttons' names for screen readers) in it too.
    initial.language.apply();
    // `openexplorer --run-task due|login`: the system's scheduler runs the tasks with the app
    // closed (see `tasks_os`). No window, tray nor updater. `--remove-tasks`: the uninstaller
    // removes the user's jobs.
    match cli.args.first().map(String::as_str) {
        Some("--run-task") => std::process::exit(tasks::run_in_background(cli.args.get(1).is_some_and(|a| a == "login"))),
        Some("--remove-tasks") => {
            tasks_os::remove();
            std::process::exit(0);
        }
        _ => {}
    }
    rune::set_labels(rune_labels);
    if !rune::is_headless() {
        // Linux: fontconfig's font list is built on a thread of its own now, not the first
        // time a name needs a font the app doesn't carry (Chinese, an emoji), which held the
        // window 240 to 400 ms. Nothing on Windows and macOS.
        rune::text::prewarm_system_fonts();
        #[cfg(target_os = "windows")]
        rune::set_app_icon_resource(1);
        // macOS: the Dock and the app switcher. Linux: each window's icon (X11, and Wayland where
        // the compositor takes one), for title bars and switchers when no desktop entry matches.
        #[cfg(not(target_os = "windows"))]
        let _ = rune::set_app_icon(include_bytes!("../assets/icon.png").as_slice());
    }
    // Apply an update downloaded in an earlier run before opening the window. Not when this start
    // is the helper reporting that installing it failed: trying again at once would bring the
    // same refusal (a declined UAC prompt, a locked file) back at every start, the window never
    // opening. That update goes; the dialog can fetch and install it again.
    let install_failed = matches!(STARTUP_UPDATE_NOTICE.lock().unwrap_or_else(|e| e.into_inner()).as_ref(), Some(Err(_)));
    if install_failed {
        updater::clear_staged();
    } else if !rune::is_headless() && !new_window() && updater::install_kept(initial.auto_update) {
        std::process::exit(0);
    }
    accounts::start();
    let main_spec = AppSpec::<State> {
        min_size: Some((900.0, 420.0)),
        families: initial.font.families(),
        setup: Some(setup),
        poll: Some(poll),
        scenes: &[
            ("stress", |s| switch(s, 1, Location::Mock(vec!["Teste 50.000 arquivos".into()]))),
            // One pane on the same folder: its columns end short of the right edge, and the header's
            // rule runs on to it.
            ("stress-one", |s| {
                s.settings.pane_layout = settings::PaneLayout::One;
                switch(s, 0, Location::Mock(vec!["Teste 50.000 arquivos".into()]));
            }),
            // The panes against the window's left, right and bottom edges, all on mock folders
            // (no real disk in the picture): two, four, and two over a queued copy.
            ("edges", |s| {
                for p in 0..2 {
                    switch(s, p, Location::Mock(vec!["Teste 50.000 arquivos".into()]));
                }
            }),
            ("edges-four", |s| {
                s.settings.pane_layout = settings::PaneLayout::Four;
                for p in 0..4 {
                    switch(s, p, Location::Mock(vec!["Teste 50.000 arquivos".into()]));
                }
            }),
            ("edges-queue", |s| {
                for p in 0..2 {
                    switch(s, p, Location::Mock(vec!["Teste 50.000 arquivos".into()]));
                }
                let (from, to) = (std::path::Path::new(r"C:\Photos\beach.jpg"), std::path::Path::new(r"D:\Backup"));
                // Held for good, as a running job would: dropped, the row would read Interrompido.
                std::mem::forget(transfers::queue(&mut s.transfers, None, transfers::Op::Copy, [(transfers::End::local(from), transfers::End::local(to))]));
            }),
            // File explorer mode (Opções, Experimental): the panes' tabs in the title bar, two
            // panes and two tabs on the left one, all on mock folders.
            ("explorer-mode", |s| explorer_mode_scene(s, settings::PaneLayout::Two)),
            ("explorer-mode-one", |s| explorer_mode_scene(s, settings::PaneLayout::One)),
            ("explorer-mode-four", |s| explorer_mode_scene(s, settings::PaneLayout::Four)),
            // A tab's right-click menu, on the left pane's second tab, in the panes' own strips
            // and in the title bar; its name typed (Rename tab); and the name kept.
            ("tabs", |s| tab_scene(s, false)),
            ("tabs-title", |s| tab_scene(s, true)),
            ("tab-drag-title", |s| tab_drag_scene(s, settings::PaneLayout::Two)),
            ("tab-drag-title-one", |s| tab_drag_scene(s, settings::PaneLayout::One)),
            ("tab-menu", |s| {
                tab_scene(s, false);
                s.tab_menu = Some((0, s.tabs[0].items[1].id, rune::PointerPress { x: 190.0, y: 112.0 }));
            }),
            ("tab-menu-title", |s| {
                tab_scene(s, true);
                s.tab_menu = Some((0, s.tabs[0].items[1].id, rune::PointerPress { x: 190.0, y: 24.0 }));
            }),
            ("tab-rename", |s| {
                tab_scene(s, false);
                tabs::start_rename(s, 0, s.tabs[0].items[1].id);
                if let Some((_, _, edit)) = &mut s.tab_rename {
                    *edit = rune::TextEdit::new("Relatórios 2026");
                }
            }),
            ("tab-named", |s| {
                tab_scene(s, true);
                tabs::rename_tab(s, 0, 1, "Relatórios 2026");
            }),
            // Its ⋯ menu open.
            ("explorer-mode-more", |s| {
                explorer_mode_scene(s, settings::PaneLayout::Two);
                s.more_menu_open = true;
            }),
            // Contas reached from that menu: the title bar leads back to Explorar.
            ("explorer-mode-accounts", |s| {
                explorer_mode_scene(s, settings::PaneLayout::Two);
                set_main_tab(s, MainTab::Accounts);
            }),
            // How a connected account looks, without a network: a fake account and a listing.
            ("account", |s| {
                s.accounts.push(StoredAccount { email: "voce@gmail.com".into(), name: "Você".into(), client_id: String::new() });
                s.panes[1].go(Location::Drive { email: "voce@gmail.com".into(), space: Space::MyDrive, path: vec![("x".into(), "Projetos".into())] });
                s.panes[1].set_entries(Ok(MockDrive::new().list(&["Documentos".into()])));
                s.status = "Conta conectada: voce@gmail.com".into();
            }),
            // A scratch folder of sample files in %TEMP%, for trying file operations headless
            // without touching real files.
            ("ops", |s| {
                let dir = std::env::temp_dir().join("openexplorer-ops-scene");
                let _ = std::fs::remove_dir_all(&dir);
                let _ = std::fs::create_dir_all(dir.join("Projetos"));
                for (name, body) in [("Relatório.pdf", "pdf"), ("foto.jpg", "jpg"), ("notas.txt", "txt")] {
                    let _ = std::fs::write(dir.join(name), body);
                }
                switch(s, 0, Location::Local(dir.clone()));
                switch(s, 1, Location::Local(dir.join("Projetos")));
            }),
            // Right after a rename in a scratch folder: the notice offers Desfazer.
            ("undo", |s| {
                let dir = std::env::temp_dir().join("openexplorer-undo-scene");
                let _ = std::fs::create_dir_all(&dir);
                let _ = std::fs::write(dir.join("notas.txt"), "txt");
                switch(s, 0, Location::Local(dir.clone()));
                let steps = vec![undo::Step::Move { from: dir.join("notas.txt"), to: dir.join("nota.txt") }];
                let record = undo::Record { what: "renomear “nota.txt” para “notas.txt”".into(), steps, reload: vec![Location::Local(dir)] };
                let said = "Renomeado para \"notas.txt\".".to_string();
                undo::arrived(s, undo::Answer::Did { record: Some(record), reload: Vec::new(), result: Ok(said.clone()) });
                // Said at once, as the one frame drawn may come before `poll` reads the inbox.
                s.status = said;
            }),
            // This computer's own shared folders (as the network shows them) and WSL's
            // distributions, read only.
            ("network", |s| {
                switch(s, 0, Location::Local(network::server_path("localhost")));
                switch(s, 1, Location::Local(network::server_path(network::WSL)));
            }),
            // A WebDAV server on this computer (`rclone serve webdav` on 127.0.0.1:28095, no
            // login) in the left pane, its tree open; nothing is saved to the user's list.
            ("server", |s| server_scene(s, None)),
            // The same server searched for "praia".
            ("server-search", |s| server_scene(s, Some("praia"))),
            // Encrypted folders, on a made-up account: its folder holding one, selected.
            ("crypt-list", |s| {
                crypt_scene(s, true);
                s.panes[0].selected = ["Private".to_string()].into();
            }),
            // The menu over the folder's empty space, with Nova pasta criptografada.
            ("crypt-menu", |s| {
                crypt_scene(s, false);
                s.menu = Some((0, rune::PointerPress { x: 640.0, y: 260.0 }));
            }),
            // The menu on a plain folder: Abrir como pasta criptografada.
            ("crypt-open-as", |s| {
                crypt_scene(s, false);
                s.panes[0].selected = ["Work".to_string()].into();
                s.menu = Some((0, rune::PointerPress { x: 400.0, y: 240.0 }));
            }),
            // Nova pasta criptografada, typed in; then with the passwords told apart.
            ("crypt-create", |s| crypt_create_scene(s, ["correct horse", "correct horse"])),
            ("crypt-mismatch", |s| {
                crypt_create_scene(s, ["correct horse", "correct hors"]);
                encrypted::submit_create(s);
            }),
            // Inside the encrypted folder: its padlock in the path, the tab and the tree.
            ("crypt-inside", |s| {
                let private = crypt_scene(s, true);
                let top = servers::folder(&private, Vec::new());
                let ago = |days: u64| Some(SystemTime::now() - std::time::Duration::from_secs(days * 86_400));
                let e = |name: &str, size: Option<u64>| Entry { id: name.into(), name: name.into(), is_dir: size.is_none(), size, modified: ago(1), target: None, mime: None, md5: None, starred: false, drive_origin: None };
                s.panes[0].go(top.clone());
                s.panes[0].set_entries(Ok(vec![e("Taxes", None), e("Passport.pdf", Some(2_516_582)), e("ID card.jpg", Some(901_120))]));
                tree::stage_server(s, 0, &top, &["Taxes"]);
            }),
            // Going in without its password: Open "Private"; then a wrong one typed.
            ("crypt-unlock", crypt_unlock_scene),
            ("crypt-wrong", |s| {
                crypt_unlock_scene(s);
                if let Some(actions::Dialog::Unlock(u)) = &mut s.dialog {
                    u.password = rune::TextEdit::new("hunter22").secure();
                    u.checking = Some(7);
                }
                encrypted::arrived(s, encrypted::Answer::Checked { attempt: 7, result: Err(t!("remote.crypt_wrong_password").into()) });
            }),
            // An empty one: nothing to check the password against, so it's asked again.
            ("crypt-empty", |s| {
                crypt_unlock_scene(s);
                if let Some(actions::Dialog::Unlock(u)) = &mut s.dialog {
                    u.password = rune::TextEdit::new("hunter22").secure();
                    u.checking = Some(7);
                }
                encrypted::arrived(s, encrypted::Answer::Checked { attempt: 7, result: Ok(true) });
            }),
            // Today's Nova pasta there.
            ("crypt-new-folder", |s| {
                crypt_scene(s, false);
                s.name_edit = rune::TextEdit::new("Private");
                s.dialog = Some(actions::Dialog::NewFolder { pane: 0, loc: s.panes[0].loc.clone(), error: None });
            }),
            // The tree's menu on the account.
            ("crypt-tree-menu", |s| {
                crypt_scene(s, false);
                if let Some(node) = tree::node_of(s, &s.panes[0].loc.clone()) {
                    s.tree_menu = Some((0, node, true, false, rune::PointerPress { x: 120.0, y: 170.0 }));
                }
            }),
            // That server in the left pane and, in the right, a scratch folder in %TEMP% holding
            // one small file: for trying an upload and a download headless.
            ("transfer", |s| {
                let dir = std::env::temp_dir().join("openexplorer-transfer-scene");
                let _ = std::fs::remove_dir_all(&dir);
                let _ = std::fs::create_dir_all(&dir);
                let _ = std::fs::write(dir.join("enviar.txt"), "Um arquivo pequeno para enviar ao servidor.\n");
                server_scene(s, None);
                switch(s, 1, Location::Local(dir));
            }),
            // Opções open on each sidebar tab.
            ("options", |s| s.dialog = Some(actions::Dialog::Options(Box::new(settings::OptionsView::open(settings::OptionsTab::General, &s.settings))))),
            // Opções › Geral with Ao iniciar e fechar all on, over the sample tasks (never the
            // user's panes or accounts).
            ("options-startup", |s| {
                tasks_ui::scene_list(s);
                s.login_item = Some(rune::LoginItemStatus::Enabled);
                s.dialog = Some(actions::Dialog::Options(Box::new(settings::OptionsView::open(settings::OptionsTab::General, &s.settings))));
            }),
            ("options-animations", |s| s.dialog = Some(actions::Dialog::Options(Box::new(settings::OptionsView::open(settings::OptionsTab::Animations, &s.settings))))),
            // With the language list open.
            ("options-language", |s| {
                let mut v = settings::OptionsView::open(settings::OptionsTab::General, &s.settings);
                v.language_open = true;
                s.dialog = Some(actions::Dialog::Options(Box::new(v)));
            }),
            ("options-search", |s| {
                let mut view = settings::OptionsView::open(settings::OptionsTab::Animations, &s.settings);
                view.search = rune::TextEdit::new("zebra");
                s.dialog = Some(actions::Dialog::Options(Box::new(view)));
            }),
            ("options-menu", |s| {
                let mut view = settings::OptionsView::open(settings::OptionsTab::General, &s.settings);
                view.menu = Some("theme");
                s.dialog = Some(actions::Dialog::Options(Box::new(view)));
            }),
            // Animações with the mouse wheel's choices open.
            ("options-wheel-menu", |s| {
                let mut view = settings::OptionsView::open(settings::OptionsTab::Animations, &s.settings);
                view.menu = Some("wheel");
                s.dialog = Some(actions::Dialog::Options(Box::new(view)));
            }),
            ("options-transfers", |s| s.dialog = Some(actions::Dialog::Options(Box::new(settings::OptionsView::open(settings::OptionsTab::Transfers, &s.settings))))),
            ("options-experimental", |s| s.dialog = Some(actions::Dialog::Options(Box::new(settings::OptionsView::open(settings::OptionsTab::Experimental, &s.settings))))),
            // Opções › Geral at its end, where Sobre holds Licenças de terceiros.
            ("options-about", |s| about_scene(s, false, false)),
            ("options-about-dark", |s| about_scene(s, false, true)),
            // Licenças de terceiros open over Opções.
            ("licenses", |s| about_scene(s, true, false)),
            ("licenses-dark", |s| about_scene(s, true, true)),
            // Sincronizar › Opções, its list of modes drawn as Opções' list of sections.
            ("sync-options", |s| {
                s.main_tab = MainTab::Sync;
                sync::open_options(s);
            }),
            ("sync-filter", |s| {
                s.main_tab = MainTab::Sync;
                sync::open_options(s);
                sync::open_filter(s);
            }),
            ("sync", |s| s.main_tab = MainTab::Sync),
            // Agendar, with sample tasks only (never the user's tasks.json): empty, with three
            // tasks, and the editor on each of its sections.
            ("tasks-empty", tasks_ui::scene_empty),
            ("tasks", tasks_ui::scene_list),
            ("tasks-delete", tasks_ui::scene_delete),
            ("tasks-menu", tasks_ui::scene_row_menu),
            ("tasks-running", tasks_ui::scene_running),
            // The toolbar's Agendar tab says a task runs.
            ("tasks-running-tab", tasks_ui::scene_running_tab),
            // A second copy of the app open: the other one runs the tasks.
            ("tasks-elsewhere", tasks_ui::scene_elsewhere),
            // A run with no window holds the lock and runs a task: Parar stays, the rest is read only.
            ("tasks-background", tasks_ui::scene_background),
            // A copy that registers its jobs: the tasks run even with the app closed.
            ("tasks-closed", tasks_ui::scene_closed),
            // The system's scheduler refused the tasks: they run only while the app is open.
            ("tasks-refused", tasks_ui::scene_refused),
            // tasks.json couldn't be read: where its copy is, and nothing saved.
            ("tasks-unreadable", tasks_ui::scene_unreadable),
            ("task-what", |s| tasks_ui::scene_editor(s, "sample-copy", tasks_ui::Section::What)),
            ("task-what-sync", |s| tasks_ui::scene_editor(s, "sample-sync", tasks_ui::Section::What)),
            ("task-schedule", |s| tasks_ui::scene_editor(s, "sample-sync", tasks_ui::Section::Schedule)),
            ("task-schedule-menu", tasks_ui::scene_start_menu),
            ("task-schedule-monthly", tasks_ui::scene_monthly),
            // A task at sign-in: as a copy with no jobs runs it, and as one that registers them does.
            ("task-schedule-sign-in", |s| tasks_ui::scene_sign_in(s, false)),
            ("task-schedule-sign-in-closed", |s| tasks_ui::scene_sign_in(s, true)),
            ("task-log", |s| tasks_ui::scene_editor(s, "sample-copy", tasks_ui::Section::Log)),
            ("task-status", |s| tasks_ui::scene_editor(s, "sample-copy", tasks_ui::Section::Status)),
            // A folder chosen on the left, and where to browse from open on the right.
            ("sync-browse-menu", |s| {
                s.main_tab = MainTab::Sync;
                s.sync.pairs[0].left = Some(sync::SyncLocation::Local(std::env::temp_dir()));
                s.sync.open_menu = Some(sync::ToolbarMenu::BrowseQuick(s.sync.pairs[0].id, sync::Side::Right));
            }),
            // Salvar sincronização.
            ("sync-save", |s| {
                s.main_tab = MainTab::Sync;
                sync::open_save(s);
            }),
            ("sync-compared", |s| {
                use sync::{CompareRow, RowStatus, SideMeta, SyncAction};
                s.main_tab = MainTab::Sync;
                let side = |i: usize| SideMeta {
                    id: format!("IMG_{:04}.jpg", 2000 + i),
                    size: Some(2_400_000 + 37_000 * i as u64),
                    modified: Some(std::time::UNIX_EPOCH + std::time::Duration::from_secs(1_780_000_000 + 3600 * i as u64)),
                    md5: None,
                    drive_file: None,
                };
                let rows = (0..40)
                    .map(|i| {
                        let action = [SyncAction::None, SyncAction::CopyRight, SyncAction::DeleteRight, SyncAction::None, SyncAction::CopyLeft][i % 5];
                        CompareRow {
                            id: i,
                            pair_index: 0,
                            rel_path: format!("Celular/IMG_{:04}.jpg", 2000 + i),
                            is_dir: false,
                            left: (action != SyncAction::CopyLeft).then(|| side(i)),
                            right: (action != SyncAction::CopyRight).then(|| side(i)),
                            action,
                            enabled: action != SyncAction::None,
                            status: RowStatus::Pending,
                        }
                    })
                    .collect();
                s.sync.set_rows(rows);
            }),
            ("sync-options-menu", |s| {
                s.main_tab = MainTab::Sync;
                sync::open_options(s);
                if let Some(actions::Dialog::SyncOptions(o)) = &mut s.dialog {
                    o.draft.mode = sync::SyncMode::Custom;
                    o.open_dropdown = Some(sync::OptionsDropdown::LeftOnly);
                }
            }),
            ("sync-actions-menu", |s| {
                s.main_tab = MainTab::Sync;
                s.sync.open_menu = Some(sync::ToolbarMenu::ActionFilter);
            }),
            // Opções › Cache with fixed sizes (not the real folders'), as measured, asking to
            // clear, and after a clear that left a file in use.
            ("options-cache", |s| cache_scene(s, |_| {})),
            ("options-cache-confirm", |s| cache_scene(s, |p| p.confirming = true)),
            ("options-cache-error", |s| {
                cache_scene(s, |p| {
                    p.usage = Some(caches::Usage { drive: 0, mega: 48_211_968, dropbox: 0, b2: 0, onedrive: 0, telegram: 0 });
                    p.error = Some(tr!("main.couldnt_delete_path_the_process", path = r"C:\Users\voce\AppData\Local\OpenExplorer\mega\3f9a0c1b.tree"));
                })
            }),
            ("options-logs", |s| {
                let mut v = settings::OptionsView::open(settings::OptionsTab::Logs, &s.settings);
                if v.log_lines.is_empty() {
                    v.log_lines = vec![
                        "22:14:03.118 conta Google conectada: voce@gmail.com".into(),
                        "22:14:04.402 list root: 248 ms (42 itens)".into(),
                        "22:15:19.084 servidor salvo: Nextcloud (cloud.exemplo.com) (https://ana@cloud.exemplo.com)".into(),
                        "22:16:40.911 operação: Enviado: 3 itens.".into(),
                        "22:18:02.330 erro: 192.168.0.10 recusou o usuário ou a senha.".into(),
                    ];
                    v.log_bytes = 412;
                }
                s.dialog = Some(actions::Dialog::Options(Box::new(v)));
            }),
            ("options-plugins-installed", |s| plugins_options_scene(s, plugin_catalog::SubTab::Installed)),
            ("options-plugins-catalog", |s| plugins_options_scene(s, plugin_catalog::SubTab::Catalog)),
            ("options-plugins-permissions", plugins_permissions_scene),
            ("options-plugins-settings", plugins_settings_scene),
            // The address being edited, all selected.
            ("address", |s| actions::edit_address(s, 0)),
            // Drive names holding `/`, shown with `／` in the path bar, the list and the rename
            // field, without a network.
            ("slash", |s| {
                s.accounts.push(StoredAccount { email: "voce@gmail.com".into(), name: "Você".into(), client_id: String::new() });
                s.panes[1].go(Location::Drive { email: "voce@gmail.com".into(), space: Space::MyDrive, path: vec![("x".into(), "Séries/Filmes".into())] });
                let mut entries = view_sample();
                entries[0].name = "tes/test".into();
                entries[1].name = "Fotos 2024/25.pdf".into();
                // Renomear open on the second one, as F2 opens it.
                let renamed = entries[1].clone();
                s.panes[1].set_entries(Ok(entries));
                s.panes[1].selected = [renamed.id.clone()].into();
                s.name_edit = actions::name_field(&renamed);
                s.renaming = Some((1, renamed));
            }),
            // The path bar's menu over a Drive folder (with Copiar link do Drive), without a
            // network.
            ("address-menu", |s| {
                s.accounts.push(StoredAccount { email: "voce@gmail.com".into(), name: "Você".into(), client_id: String::new() });
                s.panes[1].go(Location::Drive { email: "voce@gmail.com".into(), space: Space::MyDrive, path: vec![("x".into(), "Projetos".into())] });
                s.panes[1].set_entries(Ok(MockDrive::new().list(&["Documentos".into()])));
                s.address_menu = Some((1, rune::PointerPress { x: 820.0, y: 92.0 }));
            }),
            // The address field's own right-click menu while it is edited, nothing selected.
            ("address-field-menu", |s| {
                let mut edit = rune::TextEdit::new(r"C:\Windows\Fonts");
                edit.focused = true;
                s.address[1] = Some(edit);
                s.active = 1;
                s.address_field_menu = Some((1, rune::PointerPress { x: 900.0, y: 92.0 }));
            }),
            // A search of the computer with results, a disk still being read; and one without
            // the service installed.
            ("found", |s| found_scene(s, true)),
            // The same, with the experimental highlighter on its matches.
            ("found-marker", |s| {
                s.settings.search_marker = true;
                found_scene(s, true);
            }),
            ("found-missing", |s| found_scene(s, false)),
            // The Acrylic background where the system draws none (a headless run): Rune's
            // near-opaque neutral tint shows around the panes and through the folder trees.
            ("acrylic", |s| s.acrylic = true),
            // An upload whose names are taken in the Drive folder: all at once, or the second
            // of three asked on its own.
            ("clash", |s| clash_scene(s, true)),
            ("clash-each", |s| clash_scene(s, false)),
            // The transfer queue with a row in each state.
            ("copying", |s| {
                use transfers::{End, Op};
                let from = |name: &str| End::local(&PathBuf::from(r"D:\Desenhos").join(name));
                let drive = Location::drive("voce@gmail.com", Space::MyDrive);
                let rows = [
                    (Op::Copy, from("Episódio 05.mkv"), End::local(&PathBuf::from(r"C:\Users\voce\Vídeos"))),
                    (Op::Copy, from("Episódio 06.mkv"), End::local(&PathBuf::from(r"C:\Users\voce\Vídeos"))),
                    (Op::Move, End::drive(&drive, Some("Relatório.pdf")), End::drive(&drive, None)),
                    (Op::Copy, from("Episódio 07.mkv"), End::local(&PathBuf::from(r"E:\"))),
                    (Op::Download, End::drive(&drive, Some("Fotos 2026")), End::local(&PathBuf::from(r"C:\Users\voce\Downloads"))),
                ];
                for (op, a, b) in rows {
                    std::mem::forget(transfers::queue(&mut s.transfers, None, op, [(a, b)]));
                }
                let p = |i: usize| s.transfers[i].progress.clone();
                p(0).size(2_858_000_000);
                p(0).begin();
                p(0).add_bytes(54_760_000);
                p(1).size(1_240_000_000);
                p(2).cancel();
                p(2).end(Err(ops::CANCELLED.into()));
                p(3).size(900_000_000);
                p(3).begin();
                p(3).end(Err("Copiar \"Episódio 07.mkv\": Não há espaço suficiente no disco.".into()));
                p(4).add_items(120);
                p(4).size(640_000_000);
                p(4).begin();
                p(4).add_bytes(212_000_000);
                for _ in 0..37 {
                    p(4).item_done();
                }
            }),
            // The right-click menu on an item of a Drive folder, without a network.
            ("menu-item", |s| {
                s.accounts.push(StoredAccount { email: "voce@gmail.com".into(), name: "Você".into(), client_id: String::new() });
                s.panes[1].go(Location::drive("voce@gmail.com", Space::MyDrive));
                s.panes[1].set_entries(Ok(view_sample()));
                s.panes[1].selected = ["f2".to_string()].into();
                s.menu = Some((1, rune::PointerPress { x: 900.0, y: 160.0 }));
            }),
            // The right-click menu over a folder's empty space.
            ("menu-folder", |s| {
                s.accounts.push(StoredAccount { email: "voce@gmail.com".into(), name: "Você".into(), client_id: String::new() });
                s.panes[1].go(Location::drive("voce@gmail.com", Space::MyDrive));
                s.panes[1].set_entries(Ok(view_sample()));
                s.menu = Some((1, rune::PointerPress { x: 900.0, y: 160.0 }));
            }),
            // Lixeira of an account with its menu open on an item, without a network.
            ("trash", |s| {
                s.accounts.push(StoredAccount { email: "voce@gmail.com".into(), name: "Você".into(), client_id: String::new() });
                s.panes[1].go(Location::drive("voce@gmail.com", Space::Trash));
                s.panes[1].set_entries(Ok(view_sample()));
                s.panes[1].selected = ["f2".to_string()].into();
                s.menu = Some((1, rune::PointerPress { x: 900.0, y: 200.0 }));
            }),
            // Excluir permanentemente asking to confirm.
            ("purge", |s| {
                s.accounts.push(StoredAccount { email: "voce@gmail.com".into(), name: "Você".into(), client_id: String::new() });
                s.panes[1].go(Location::drive("voce@gmail.com", Space::Trash));
                s.panes[1].set_entries(Ok(view_sample()));
                s.panes[1].selected = ["f2".to_string(), "f3".to_string()].into();
                actions::ask_delete(s, 1);
            }),
            // Esvaziar lixeira asking to confirm.
            ("empty-trash", |s| {
                s.accounts.push(StoredAccount { email: "voce@gmail.com".into(), name: "Você".into(), client_id: String::new() });
                s.panes[1].go(Location::drive("voce@gmail.com", Space::Trash));
                s.panes[1].set_entries(Ok(view_sample()));
                actions::ask_empty_trash(s, 1);
            }),
            // Com estrela with the menu on a starred file, and the views in the tree.
            ("starred", |s| {
                s.accounts.push(StoredAccount { email: "voce@gmail.com".into(), name: "Você".into(), client_id: String::new() });
                s.panes[1].go(Location::drive("voce@gmail.com", Space::Starred));
                s.panes[1].set_entries(Ok(view_sample().into_iter().map(|e| Entry { starred: true, ..e }).collect()));
                s.panes[1].selected = ["f3".to_string()].into();
                s.menu = Some((1, rune::PointerPress { x: 900.0, y: 200.0 }));
            }),
            // An account's storage in its status bar, without a network.
            ("quota", |s| {
                s.accounts.push(StoredAccount { email: "voce@gmail.com".into(), name: "Você".into(), client_id: String::new() });
                s.quotas.insert("voce@gmail.com".into(), Some(Quota { limit: Some(16_106_127_360), usage: 2_898_000_000, in_drive: 2_100_000_000, in_trash: 12_000_000 }));
                s.panes[1].go(Location::drive("voce@gmail.com", Space::MyDrive));
                s.panes[1].set_entries(Ok(MockDrive::new().list(&["Documentos".into()])));
            }),
            // A MEGA account's Cloud Drive with its storage, without a network.
            ("mega", |s| {
                let sv = openexplorer_remote::Server::mega("voce@exemplo.com");
                s.servers.list.push(sv.clone());
                s.servers.mega_quotas.insert(sv.id.clone(), Some(openexplorer_mega::Quota { total: 21_474_836_480, used: 5_798_205_849, in_rubbish: 1_073_741_824 }));
                s.panes[1].go(mega::cloud(&sv));
                s.panes[1].set_entries(Ok(MockDrive::new().list(&["Documentos".into()])));
                s.active = 1;
            }),
            // Adding a MEGA account that asks for its two-factor code.
            // A Dropbox account's top with its storage, without a network.
            ("dropbox", |s| {
                let sv = openexplorer_remote::Server::dropbox("voce@exemplo.com");
                s.servers.list.push(sv.clone());
                s.servers.dropbox_quotas.insert(sv.id.clone(), Some(openexplorer_dropbox::Quota { used: 1_288_490_189, total: 2_199_023_255_552, team: false }));
                s.panes[1].go(dropbox::top(&sv));
                s.panes[1].set_entries(Ok(MockDrive::new().list(&["Documentos".into()])));
                s.active = 1;
            }),
            // A Dropbox folder's deleted items, two ticked.
            ("dropbox-deleted", |s| {
                let sv = openexplorer_remote::Server::dropbox("voce@exemplo.com");
                s.servers.list.push(sv.clone());
                s.panes[1].go(servers::folder(&sv, vec!["Documentos".into()]));
                s.panes[1].set_entries(Ok(MockDrive::new().list(&["Documentos".into()])));
                s.active = 1;
                let d = |name: &str, dir, size, when| openexplorer_dropbox::Deleted { name: name.into(), path: format!("/Documentos/{name}"), dir, rev: None, size, when };
                let items = vec![
                    d("Relatório final.docx", Some(false), Some(48_213), Some(1_763_560_800)),
                    d("orçamento 2026.xlsx", Some(false), Some(12_904), Some(1_763_474_400)),
                    d("Fotos da viagem", Some(true), None, None),
                    d("rascunho.txt", None, None, None),
                ];
                s.dialog = Some(actions::Dialog::DropboxDeleted(Box::new(dropbox::DeletedView { server: sv, path: "/Documentos".into(), place: "Documentos".into(), picked: vec![true, false, true, false], items: Some(Ok(items)) })));
            }),
            // A B2 key's bucket, without a network.
            ("b2", |s| {
                let sv = openexplorer_remote::Server::b2("0051a2b3c4d5e6f0000000001", "B2 · fotos-familia");
                s.servers.list.push(sv.clone());
                s.panes[1].go(servers::folder(&sv, vec!["fotos-familia".into()]));
                s.panes[1].set_entries(Ok(MockDrive::new().list(&["Documentos".into()])));
                s.active = 1;
            }),
            // A B2 bucket's unfinished uploads, without a network.
            ("b2-unfinished", b2::unfinished_scene),
            // A Telegram account's channel as folders, without a network.
            ("telegram", |s| {
                let sv = openexplorer_remote::Server::telegram(123456789, "Você");
                s.servers.list.push(sv.clone());
                s.panes[1].go(servers::folder(&sv, vec!["Documentos".into()]));
                s.panes[1].set_entries(Ok(MockDrive::new().list(&["Documentos".into()])));
                s.active = 1;
            }),
            // A OneDrive account's files with its storage, without a network.
            ("onedrive", |s| {
                let sv = openexplorer_remote::Server::onedrive("b!exemplo", "voce@exemplo.com");
                s.servers.list.push(sv.clone());
                s.servers.onedrive.quotas.insert(sv.id.clone(), Some(openexplorer_onedrive::Quota { total: 1_099_511_627_776, used: 214_748_364_800, remaining: 884_763_262_976, deleted: 1_073_741_824, state: "normal".into() }));
                s.panes[1].go(onedrive::files(&sv));
                s.panes[1].set_entries(Ok(MockDrive::new().list(&["Documentos".into()])));
                s.active = 1;
            }),
            // A work OneDrive account's Lixeira, with where each item came from, without a network.
            ("onedrive-bin", |s| onedrive::scene_bin(s, true)),
            // The same Lixeira before SharePoint's permission is granted.
            ("onedrive-bin-consent", |s| onedrive::scene_bin(s, false)),
            // The question Copiar link asks on a OneDrive file with no link.
            ("onedrive-link", |s| {
                let sv = openexplorer_remote::Server::onedrive("b!exemplo", "voce@exemplo.com");
                if let Some(item) = MockDrive::new().list(&["Documentos".into()]).into_iter().find(|e| !e.is_dir) {
                    s.dialog = Some(actions::Dialog::OneDriveLink(Box::new(onedrive::MakeLink { server: sv, path: "/Meus arquivos/x".into(), item })));
                }
            }),
            // Compartilhar on a file shared with a few people and the link, without a network.
            ("share", share_scene),
            // Compartilhar with a person's role menu open.
            ("share-menu", |s| {
                share_scene(s);
                if let Some(actions::Dialog::Share(sh)) = &mut s.dialog {
                    sh.menu = Some("role-2".into());
                }
            }),
            // The question Copiar link asks on a private item.
            ("make-public", |s| {
                let item = MockDrive::new().list(&["Documentos".into()]).into_iter().find(|e| !e.is_dir);
                if let Some(item) = item {
                    s.dialog = Some(actions::Dialog::MakePublic(Box::new(sharing::MakePublic { email: "voce@gmail.com".into(), item, link: None })));
                }
            }),
            // The shared drives list of an account, without a network.
            ("shared", |s| {
                s.accounts.push(StoredAccount { email: "voce@gmail.com".into(), name: "Você".into(), client_id: String::new() });
                s.panes[1].go(Location::drive("voce@gmail.com", Space::SharedDrives));
                let d = |id: &str, name: &str| Entry { id: id.into(), name: name.into(), is_dir: true, size: None, modified: None, target: None, mime: None, md5: None, starred: false, drive_origin: None };
                s.panes[1].set_entries(Ok(vec![d("0AAa", "Equipe de design"), d("0AAb", "Financeiro"), d("0AAc", "Projetos 2026")]));
            }),
            ("accounts-hub", accounts_hub_scene),
            ("drives", drives_scene),
            ("drives-ring", drives_ring_scene),
            // The README's screenshots (`showcase`).
            ("readme-main", showcase::main_scene),
            ("readme-conflict", showcase::conflict_scene),
            ("readme-search", showcase::search_scene),
            ("accounts-hub-empty", |s| {
                s.accounts.clear();
                s.servers.list.clear();
                s.main_tab = MainTab::Accounts;
            }),
            ("accounts-hub-light", |s| {
                accounts_hub_scene(s);
                s.settings.theme = settings::Theme::Light;
            }),
            ("update-available", |s| {
                s.updater.support = Ok(updater::InstallKind::WindowsInstalled { install_dir: PathBuf::from(r"C:\Program Files\OpenExplorer") });
                s.updater.release = Some(updater::Release {
                    version: "0.5.0".into(),
                    url: "https://github.com/orezraey/OpenExplorer/releases/tag/v0.5.0".into(),
                    notes: updater::release_notes(SCENE_RELEASE_BODY),
                    asset_name: "OpenExplorer-0.5.0-windows-x64-setup.exe".into(),
                    download_url: "https://example.invalid/setup.exe".into(),
                    size: 18_400_000,
                    sha256: None,
                    signed: None,
                });
                s.updater.download = updater::DownloadState::Idle;
                s.dialog = Some(actions::Dialog::Update);
            }),
            ("update-downloading", |s| {
                s.updater.support = Ok(updater::InstallKind::WindowsInstalled { install_dir: PathBuf::from(r"C:\Program Files\OpenExplorer") });
                s.updater.release = Some(updater::Release {
                    version: "0.5.0".into(),
                    url: "https://github.com/orezraey/OpenExplorer/releases/tag/v0.5.0".into(),
                    notes: String::new(),
                    asset_name: "OpenExplorer-0.5.0-windows-x64-setup.exe".into(),
                    download_url: "https://example.invalid/setup.exe".into(),
                    size: 18_400_000,
                    sha256: None,
                    signed: None,
                });
                s.updater.download = updater::DownloadState::Downloading { received: 11_200_000, total: 18_400_000 };
                s.dialog = Some(actions::Dialog::Update);
            }),
            // Nova pasta, with a name that is taken; Propriedades of a file; Fechar o Open
            // Explorer? with a copy under way.
            ("new-folder", |s| {
                s.name_edit = rune::TextEdit::new("Documentos");
                s.dialog = Some(actions::Dialog::NewFolder { pane: 0, loc: s.panes[0].loc.clone(), error: Some("Já existe um item chamado \"Documentos\" aqui.".into()) });
            }),
            ("properties", |s| {
                let loc = s.panes[0].loc.clone();
                let item = s.panes[0].entries.iter().find(|e| !e.is_dir).or(s.panes[0].entries.first()).cloned();
                if let Some(item) = item {
                    actions::properties_of(s, 0, loc, vec![item]);
                }
            }),
            ("quit", |s| {
                use transfers::{End, Op};
                let batch = transfers::queue(&mut s.transfers, None, Op::Copy, [(End::local(&PathBuf::from(r"D:\Desenhos\Episódio 05.mkv")), End::local(&PathBuf::from(r"C:\Users\voce\Vídeos")))]);
                // The copy stays under way while the scene shows.
                std::mem::forget(batch);
                s.quit_asked = true;
            }),
            // Remover conta on a Google Drive account.
            ("remove-account", |s| {
                s.dialog = Some(actions::Dialog::RemoveAccount { target: actions::AccountTarget::GoogleDrive("voce@gmail.com".into()), provider: "Google Drive".into(), who: "voce@gmail.com".into() });
            }),
            // The image preview (Space on an image) on a folder of images in %TEMP%: a landscape
            // and the app's icon, a picture this build can't decode, and a text file (which the
            // arrows reach too, so the counter says 4).
            ("image-preview", preview_scene),
            // An image this build can't decode: no preview, and a way to open it.
            ("image-preview-fallback", |s| {
                let e = |name: &str, size: u64| Entry { size: Some(size), modified: Some(SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(1_762_000_000)), ..preview_entry(name) };
                let list = vec![e("IMG_2041.HEIC", 3_250_000), e("IMG_2042.jpg", 2_900_000), e("notas.txt", 3_100)];
                mock_scene(s, list, "IMG_2041.HEIC");
            }),
            // A README in the preview, formatted, at reading width (`setup` reads it).
            ("text-preview-markdown", |s| text_preview_scene(s, "README.md")),
            // The same at full width, as the header's button turns it.
            ("text-preview-markdown-wide", |s| {
                text_preview_scene(s, "README.md");
                preview::toggle_width(s);
            }),
            // The README in the dark theme.
            ("text-preview-markdown-dark", |s| {
                text_preview_scene(s, "README.md");
                s.settings.theme = settings::Theme::Dark;
            }),
            // Meeting notes in the preview: numbered lines wrapped at reading width.
            ("text-preview-plain", |s| text_preview_scene(s, "notas da reunião.txt")),
            // A Rust file in the preview: coloured, numbered, full width.
            ("text-preview-code", |s| text_preview_scene(s, "budget.rs")),
            // A 12-page manual in the preview: its pages at 91%, under each other (`setup`
            // reads it and draws the pages in view).
            ("pdf-preview", |s| text_preview_scene(s, "Manual do usuário.pdf")),
            // The same, its pages as wide as the room between the arrows (the header's button).
            ("pdf-preview-wide", |s| {
                text_preview_scene(s, "Manual do usuário.pdf");
                preview::toggle_width(s);
            }),
            // The manual at 200%, wider than the window, scrolled sideways to its right end:
            // the pages' bars on strips of their own, 4 points off the pages.
            ("pdf-preview-zoomed", |s| {
                text_preview_scene(s, "Manual do usuário.pdf");
                preview::pdf_scene_zoom(s, 200);
            }),
            // The manual in the dark theme: the pages stay white.
            ("pdf-preview-dark", |s| {
                text_preview_scene(s, "Manual do usuário.pdf");
                s.settings.theme = settings::Theme::Dark;
            }),
            // A PDF that needs a password: no preview, and why.
            ("pdf-preview-password", |s| text_preview_scene(s, "Contrato assinado.pdf")),
            // A picture on its way: the simulated drive reads none, so it stays loading.
            ("image-preview-loading", |s| {
                let list = ["fachada_render_final.png", "planta_baixa.png", "notas.txt"].map(preview_entry).to_vec();
                mock_scene(s, list, "fachada_render_final.png");
            }),
            ("update-ready", |s| {
                s.updater.support = Ok(updater::InstallKind::WindowsInstalled { install_dir: PathBuf::from(r"C:\Program Files\OpenExplorer") });
                s.updater.release = Some(updater::Release {
                    version: "0.5.0".into(),
                    url: "https://github.com/orezraey/OpenExplorer/releases/tag/v0.5.0".into(),
                    notes: "- Atualização integrada no aplicativo\n- Melhorias de desempenho na listagem".into(),
                    asset_name: "OpenExplorer-0.5.0-windows-x64-setup.exe".into(),
                    download_url: "https://example.invalid/setup.exe".into(),
                    size: 18_400_000,
                    sha256: None,
                    signed: None,
                });
                s.updater.download = updater::DownloadState::Ready(updater::Staged {
                    version: "0.5.0".into(),
                    file_path: PathBuf::from("staged.exe"),
                    sha256: "0".repeat(64),
                    install_kind: updater::InstallKind::WindowsInstalled { install_dir: PathBuf::from(r"C:\Program Files\OpenExplorer") },
                    release_url: "https://github.com/orezraey/OpenExplorer/releases/tag/v0.5.0".into(),
                    signed: Default::default(),
                });
                s.dialog = Some(actions::Dialog::Update);
            }),
            ("plugins-games", plugins_games_scene),
            ("plugins-flatten-confirm", plugins_flatten_confirm_scene),
        ],
        ..AppSpec::new("Open Explorer", (1280.0, 760.0), init, ui::view)
    };
    let account_app = rune::App::new(AppSpec::<State> {
        min_size: Some((680.0, 440.0)),
        families: initial.font.families(),
        setup: Some(setup_account_window),
        poll: Some(poll_account_window),
        on_key: Some(account_window_key),
        scenes: &[
            ("add-account", |s| servers::ask_add(s)),
            ("gdrive-menu", |s| {
                let mut f = servers::Form::new();
                f.open_group = Some(servers::Provider::GoogleDrive);
                s.open_account_form(f);
            }),
            ("onedrive-menu", |s| {
                let mut f = servers::Form::new();
                f.open_group = Some(servers::Provider::OneDrive);
                s.open_account_form(f);
            }),
            ("add-account-nas", |s| {
                let mut f = servers::Form::new();
                f.category = servers::Category::Nas;
                s.open_account_form(f);
            }),
            ("add-account-search", |s| {
                let mut f = servers::Form::new();
                f.filter = rune::TextEdit::new("drive");
                s.open_account_form(f);
            }),
            ("add-gdrive", |s| {
                let mut f = servers::Form::for_variant(servers::ProviderVariant::GoogleDriveCustom);
                f.custom_oauth = true;
                s.open_account_form(f);
            }),
            // Google Drive and Dropbox with their app already set up, as most people see them.
            ("add-gdrive-ready", |s| {
                let mut f = servers::Form::for_provider(servers::Provider::GoogleDrive);
                f.custom_oauth = false;
                s.open_account_form(f);
            }),
            // Tips: Telegram's app steps pressed open, Dropbox's under the pointer, Drive's
            // banner's.
            ("telegram-tip", |s| {
                let mut f = servers::Form::for_provider(servers::Provider::Telegram);
                f.tip = Some(tips::Tip::pinned("tg-app"));
                s.open_account_form(f);
            }),
            ("dropbox-tip", |s| {
                let mut f = servers::Form::for_provider(servers::Provider::Dropbox);
                f.custom_oauth = true;
                f.tip = Some(tips::Tip::hovered("dropbox-app"));
                s.open_account_form(f);
            }),
            ("gdrive-about", |s| {
                let mut f = servers::Form::for_provider(servers::Provider::GoogleDrive);
                f.custom_oauth = false;
                f.tip = Some(tips::Tip::hovered("about"));
                s.open_account_form(f);
            }),
            ("b2-tip", |s| {
                let mut f = servers::Form::for_provider(servers::Provider::B2);
                f.tip = Some(tips::Tip::pinned("b2-key"));
                s.open_account_form(f);
            }),
            ("onedrive-tip", |s| {
                let mut f = servers::Form::for_provider(servers::Provider::OneDrive);
                f.custom_oauth = true;
                let mut tip = tips::Tip::pinned("od-app");
                tip.copied = Some(("User.Read".into(), None));
                f.tip = Some(tip);
                s.open_account_form(f);
            }),
            ("dropbox-ready", |s| {
                let mut f = servers::Form::for_provider(servers::Provider::Dropbox);
                f.custom_oauth = false;
                s.open_account_form(f);
            }),
            ("add-nextcloud", |s| {
                let mut f = servers::Form::for_provider(servers::Provider::Nextcloud);
                f.host = rune::TextEdit::new("cloud.exemplo.com");
                f.user = rune::TextEdit::new("ana");
                s.open_account_form(f);
            }),
            ("add-server", |s| {
                let mut f = servers::Form::for_provider(servers::Provider::Sftp);
                f.host = rune::TextEdit::new("nas.local");
                f.user = rune::TextEdit::new("ana");
                f.password = rune::TextEdit::new("segredo").secure();
                s.open_account_form(f);
            }),
            // Plain FTP, with its warning; and a NAS's own certificate, turned down: the form shows it
            // and asks to trust it.
            ("add-server-ftp", |s| {
                let mut f = servers::Form::for_provider(servers::Provider::Ftp);
                f.protocol = openexplorer_remote::Protocol::Ftp;
                f.host = rune::TextEdit::new("192.168.0.10");
                f.error = Some("192.168.0.10 recusou o usuário ou a senha.".into());
                s.open_account_form(f);
            }),
            ("add-server-cert", |s| {
                let mut f = servers::Form::for_provider(servers::Provider::WebDav);
                f.protocol = openexplorer_remote::Protocol::Davs;
                f.host = rune::TextEdit::new("nas.local");
                f.user = rune::TextEdit::new("ana");
                f.untrusted = Some(openexplorer_remote::Rejected {
                    fingerprint: "75:25:66:B8:60:50:B3:6B:5E:1A:58:FE:38:DE:1A:DB:F5:D6:86:41:DC:8C:9F:50:75:A6:E5:33:69:5A:A6:36".into(),
                    why: "não foi emitido por uma autoridade conhecida (é um certificado próprio)".into(),
                });
                s.open_account_form(f);
            }),
            // Adding a Dropbox account before its app is set up.
            ("dropbox-add", |s| {
                let mut f = servers::Form::for_provider(servers::Provider::Dropbox);
                f.custom_oauth = true;
                f.error = Some("App do Dropbox não configurado.".into());
                s.open_account_form(f);
            }),
            ("mega-add", |s| {
                let mut f = servers::Form::for_provider(servers::Provider::Mega);
                f.user = rune::TextEdit::new("voce@exemplo.com");
                f.password = rune::TextEdit::new("segredo").secure();
                f.needs_code = true;
                f.error = Some(openexplorer_mega::Refused::NeedsCode.text());
                s.open_account_form(f);
            }),
            // Adding a B2 key, turned down.
            ("b2-add", |s| {
                let mut f = servers::Form::for_provider(servers::Provider::B2);
                f.user = rune::TextEdit::new("0051a2b3c4d5e6f0000000001");
                f.password = rune::TextEdit::new("K005abcdefghijklmnopqrstuvwxyz0").secure();
                f.error = Some(openexplorer_i18n::t!("common.the_key_id_or_the").into());
                s.open_account_form(f);
            }),
            // Connecting a Telegram account: its first step, its code, its password.
            ("telegram-add", |s| {
                let mut f = servers::Form::for_provider(servers::Provider::Telegram);
                f.client_id = rune::TextEdit::new("1234567");
                f.client_secret = rune::TextEdit::new("0123456789abcdef0123456789abcdef").secure();
                f.user = rune::TextEdit::new("+55 11 99999-8888");
                s.open_account_form(f);
            }),
            ("telegram-code", |s| {
                let mut f = servers::Form::for_provider(servers::Provider::Telegram);
                f.user = rune::TextEdit::new("+55 11 99999-8888");
                f.telegram = telegram::Stage::Code;
                f.error = Some(openexplorer_i18n::t!("common.the_code_doesnt_match").into());
                s.open_account_form(f);
            }),
            ("telegram-password", |s| {
                let mut f = servers::Form::for_provider(servers::Provider::Telegram);
                f.telegram = telegram::Stage::Password { hint: "gato".into() };
                f.password = rune::TextEdit::new("segredo").secure();
                s.open_account_form(f);
            }),
            // Adding a OneDrive account before an app registration is set up.
            ("onedrive-add", |s| {
                let mut f = servers::Form::for_provider(servers::Provider::OneDrive);
                f.custom_oauth = true;
                f.error = Some(t!("main.onedrive_oauth_client_not_set").into());
                s.open_account_form(f);
            }),
        ],
        ..AppSpec::new("Registrar conta", (980.0, 640.0), init_account_window, ui::account_window_view)
    })
    .windowless()
    .titlebar(rune::Titlebar::new(36.0))
    .wheel_glide(initial.wheel_scroll.glides())
    .wheel_curve(initial.wheel_scroll.curve())
    .font_smoothing(initial.text_render.smoothing())
    .turn_scope(enter_turn, leave_turn)
    // Linux has no system pop-up menu: the fields' menu is drawn in the window, as in the main
    // one. Rune dismisses it when the window loses focus: it goes.
    .on_popup_menu(|s, request, tx| {
        if s.is_placeholder {
            tx.resolve_popup_menu(None);
        } else {
            s.account_popup = Some(request);
        }
    })
    .on_focus(|s, focused, _| {
        if !focused && !s.is_placeholder {
            s.account_popup = None;
        }
    })
    .on_close(|s, _| {
        if !s.is_placeholder {
            s.account_popup = None;
            s.account_window_closed();
        }
    });

    let mut main_app = rune::App::new(main_spec)
        // A headless capture waits for the preview's picture to decode.
        .settle_ready(std::time::Duration::from_secs(5), |s: &State| {
            if s.is_placeholder {
                SHARED_STATE.with(|c| c.borrow().as_ref().is_none_or(|st| preview::settled(st) && st.plugins.settled()))
            } else {
                preview::settled(s) && s.plugins.settled()
            }
        })
        .titlebar(rune::Titlebar::new(34.0))
        .wheel_glide(initial.wheel_scroll.glides())
        .wheel_curve(initial.wheel_scroll.curve())
        .font_smoothing(initial.text_render.smoothing())
        .args(rune_args(cli.args.into_iter()))
        .turn_scope(enter_main_turn, leave_main_turn)
        // B2 folders and Telegram accounts on screen look for changes only while the window is in
        // front.
        .on_focus(|s, focused, tx| {
            if s.is_placeholder {
                PENDING_MAIN_FOCUS.with(|c| c.set(Some(focused)));
            } else {
                // Rune dismisses a Linux in-window menu when the window loses focus: it goes.
                if !focused {
                    s.popup = None;
                }
                main_focus(s, focused, tx);
            }
        })
        // Sleep and wake: the connections that may not have come through it are made anew, and
        // the cloud folders on screen catch up; the screen locked pauses what B2 and Telegram
        // look for, as another window in front does.
        .on_power(main_power)
        // The app ends without returning from `run`: what the cloud accounts changed since their
        // trees and listings were last kept is kept here, so the next start has less to catch up on.
        .on_quit(|s, _| {
            // A scheduled task's run under way stops, and is recorded so.
            tasks::quit(s);
            accounts::save_caches();
            // Logging off, restarting or shutting down: nothing new starts while the system ends
            // the session. A scheduled update stays downloaded for the next start, and Restart
            // leaves the app closed.
            if rune::session_ending() {
                return;
            }
            if !updater::run_pending_handoff() && RESTART.load(Ordering::Relaxed) {
                relaunch();
            }
        })
        .on_close_request(|s, _| {
            // Closing leaves the app in the tray, its window hidden, when Opções asks for it.
            // Before the question about transfers: they go on too. A scene closes.
            let ending = actions::restarting() || s.quit_asked || s.quit_app || matches!(s.updater.download, updater::DownloadState::Installing);
            if !s.is_placeholder
                && !in_scene()
                && tray::close_to_tray(s.settings.close_to_tray, s.tray.is_some(), ending)
                && let Some(win) = &s.main_win
            {
                win.hide();
                return rune::CloseResponse::Defer;
            }
            actions::close_requested(s)
        })
        // macOS: ⌘Q, Encerrar in the Dock, logging out. Elsewhere Rune never calls it.
        .on_quit_request(actions::quit_requested)
        // The tabs' and windows' keys, wherever the focus is.
        .on_key_capture(main_key_capture)
        // Linux has no system pop-up menu: a text field's is drawn in the window.
        .on_popup_menu(|s, request, _| s.popup = Some(request))
        // It opens where it was closed, as Explorer's does.
        .on_window(window_place::created)
        .on_window_geometry(|_, _, _| {
            window_place::resized();
            false
        })
        .on_placement(window_place::placed)
        .on_close(|s, _| window_place::remember(s));
    // A window Ctrl+N opened goes where the system puts it, not over the first one.
    let place = if new_window() { None } else { window_place::options(initial.window) };
    // Experimental: Mica shows through a transparent window, which only its creation sets.
    let mica = initial.mica && cfg!(windows);
    STARTED_WITH_MICA.store(mica, Ordering::Relaxed);
    MICA_ASKED.with(|a| a.set(mica.then_some(initial.material)));
    // Experimental too, off Windows: the system's material behind the page and the folder
    // trees, which also needs a transparent window.
    let acrylic = initial.acrylic_window();
    // Opened by the system at login, the window starts hidden in the tray when Opções asks.
    let hidden = tray::start_hidden(autostart, initial.start_in_tray);
    if place.is_some() || mica || acrylic || hidden {
        let maximized = place.is_some() && initial.window.is_some_and(|w| w.maximized);
        main_app = main_app.window_options(place.unwrap_or_default().transparent(mica || acrylic).visible(!hidden)).maximized(maximized);
    }
    if mica {
        main_app = main_app.window_backdrop(initial.material.backdrop());
    }
    // The material's tint follows the app's theme, not the system's.
    if mica || acrylic {
        main_app = main_app.color_scheme(initial.theme.color_scheme());
    }
    // Experimental: content that keeps up with a drag of the left or top edge. Rune ignores it
    // in a transparent window, so not with Mica or Acrylic.
    if initial.resize_sync && cfg!(windows) {
        main_app = main_app.resize_sync(rune::ResizeSync::On);
    }

    let batch_rename_app = rune::App::new(AppSpec::<State> {
        min_size: Some((600.0, 440.0)),
        families: initial.font.families(),
        setup: Some(setup_batch_rename_window),
        poll: Some(poll_batch_rename_window),
        on_key: Some(batch_rename_window_key),
        scenes: &[
            ("rename-simple", |s| batch_rename_scene(s, batch_rename::Mode::Simple)),
            ("rename-media", |s| batch_rename_scene(s, batch_rename::Mode::Media)),
            ("rename-rules", |s| batch_rename_scene(s, batch_rename::Mode::Rules)),
            ("rename-media-match", |s| {
                batch_rename_scene(s, batch_rename::Mode::Media);
                if let Some(b) = &mut s.batch_rename {
                    b.media.popup = Some(media_rename::MediaPopup::MatchMenu);
                }
            }),
            ("rename-media-presets", |s| {
                batch_rename_scene(s, batch_rename::Mode::Media);
                if let Some(b) = &mut s.batch_rename {
                    b.media.popup = Some(media_rename::MediaPopup::PresetsMenu);
                }
            }),
            ("rename-media-format", |s| {
                batch_rename_scene(s, batch_rename::Mode::Media);
                if let Some(b) = &mut s.batch_rename {
                    b.media.popup = Some(media_rename::MediaPopup::EditFormat);
                }
            }),
            ("rename-media-preferences", |s| {
                batch_rename_scene(s, batch_rename::Mode::Media);
                if let Some(b) = &mut s.batch_rename {
                    b.media.popup = Some(media_rename::MediaPopup::Preferences);
                }
            }),
            ("rename-media-select", |s| {
                batch_rename_scene(s, batch_rename::Mode::Media);
                if let Some(b) = &mut s.batch_rename {
                    b.media.popup = Some(media_rename::MediaPopup::SelectMatch);
                }
            }),
            ("rename-media-analyze", |s| {
                batch_rename_scene(s, batch_rename::Mode::Media);
                if let Some(b) = &mut s.batch_rename {
                    b.media.popup = Some(media_rename::MediaPopup::Analyze);
                }
            }),
            ("rename-rules-presets", |s| {
                batch_rename_scene(s, batch_rename::Mode::Rules);
                if let Some(b) = &mut s.batch_rename {
                    b.rules.popup = Some(rules_rename::RulesPopup::Presets);
                }
            }),
            ("rename-rules-analyze", |s| {
                batch_rename_scene(s, batch_rename::Mode::Rules);
                if let Some(b) = &mut s.batch_rename {
                    b.rules.popup = Some(rules_rename::RulesPopup::Analyze);
                }
            }),
            ("rename-rules-comment", |s| {
                batch_rename_scene(s, batch_rename::Mode::Rules);
                if let Some(b) = &mut s.batch_rename {
                    b.rules.popup = Some(rules_rename::RulesPopup::Comment(1));
                }
            }),
        ],
        ..AppSpec::new(batch_rename::window_title(), (860.0, 620.0), init_batch_rename_window, batch_rename::batch_rename_window_view)
    })
    .windowless()
    .titlebar(rune::Titlebar::new(36.0))
    .wheel_glide(initial.wheel_scroll.glides())
    .wheel_curve(initial.wheel_scroll.curve())
    .font_smoothing(initial.text_render.smoothing())
    .turn_scope(enter_turn, leave_turn)
    .on_close(|s, _| {
        if !s.is_placeholder {
            s.batch_rename_window_closed();
        }
    });

    let (account_handle, _) = main_app.window(rune::windows::WindowSpec::from_app("add-account", account_app));
    let (batch_rename_handle, _) = main_app.window(rune::windows::WindowSpec::from_app("batch-rename", batch_rename_app));
    let ed_init_size = initial
        .rule_editor_size
        .map(|(w, h)| ((w as f32).max(720.0), (h as f32).max(460.0)))
        .unwrap_or((900.0, 620.0));
    let rule_editor_app = rune::App::new(AppSpec::<State> {
        min_size: Some((720.0, 460.0)),
        families: initial.font.families(),
        setup: Some(setup_rule_editor_window),
        poll: Some(poll_rule_editor_window),
        on_key: Some(rule_editor_window_key),
        scenes: &[
            ("rule-padding", |s| rule_editor_scene(s, rules_rename::RuleKind::Padding)),
            ("rule-serialize", |s| rule_editor_scene(s, rules_rename::RuleKind::Serialize)),
            ("rule-meta-tags", |s| {
                rule_editor_scene(s, rules_rename::RuleKind::Insert);
                if let Some(b) = &mut s.batch_rename {
                    b.rules.editor.meta_target = Some(rules_rename::MetaTagTarget::InsertText);
                }
            }),
            ("rule-insert", |s| rule_editor_scene(s, rules_rename::RuleKind::Insert)),
            ("rule-delete", |s| rule_editor_scene(s, rules_rename::RuleKind::Delete)),
            ("rule-remove", |s| rule_editor_scene(s, rules_rename::RuleKind::Remove)),
            ("rule-replace", |s| rule_editor_scene(s, rules_rename::RuleKind::Replace)),
            ("rule-rearrange", |s| rule_editor_scene(s, rules_rename::RuleKind::Rearrange)),
            ("rule-extension", |s| rule_editor_scene(s, rules_rename::RuleKind::Extension)),
            ("rule-strip", |s| rule_editor_scene(s, rules_rename::RuleKind::Strip)),
            ("rule-case", |s| rule_editor_scene(s, rules_rename::RuleKind::Case)),
            ("rule-random", |s| rule_editor_scene(s, rules_rename::RuleKind::Random)),
            ("rule-clean-up", |s| rule_editor_scene(s, rules_rename::RuleKind::CleanUp)),
            ("rule-translit", |s| rule_editor_scene(s, rules_rename::RuleKind::Translit)),
            ("rule-reformat-date", |s| rule_editor_scene(s, rules_rename::RuleKind::ReformatDate)),
            ("rule-regex", |s| rule_editor_scene(s, rules_rename::RuleKind::Regex)),
            ("rule-pascal-script", |s| rule_editor_scene(s, rules_rename::RuleKind::PascalScript)),
            ("rule-user-input", |s| rule_editor_scene(s, rules_rename::RuleKind::UserInput)),
            ("rule-mapping", |s| rule_editor_scene(s, rules_rename::RuleKind::Mapping)),
            // Serializar with its numbering menu open, and the search narrowing the rules.
            ("rule-serialize-menu", |s| {
                rule_editor_scene(s, rules_rename::RuleKind::Serialize);
                if let Some(b) = &mut s.batch_rename {
                    b.rules.editor.menu = Some("ser-sys");
                }
            }),
            ("rule-search", |s| {
                rule_editor_scene(s, rules_rename::RuleKind::Replace);
                if let Some(b) = &mut s.batch_rename {
                    b.rules.editor.search = rune::TextEdit::new("re");
                }
            }),
        ],
        ..AppSpec::new(rule_editor::editor_window_title(None), ed_init_size, init_rule_editor_window, rule_editor::rule_editor_window_view)
    })
    .windowless()
    .titlebar(rune::Titlebar::new(36.0))
    .wheel_glide(initial.wheel_scroll.glides())
    .wheel_curve(initial.wheel_scroll.curve())
    .font_smoothing(initial.text_render.smoothing())
    .turn_scope(enter_turn, leave_turn)
    .on_window(rule_editor_window_created)
    .on_window_geometry(|_, _, _| {
        rule_editor_geometry_changed();
        false
    })
    .on_close(|s, _| {
        if !s.is_placeholder {
            s.rule_editor_window_closed();
        }
    });
    let (rule_editor_handle, _) = main_app.window(rune::windows::WindowSpec::from_app("rule-editor", rule_editor_app));
    // Sincronizar's Procurar pasta: a pane of the explorer in a window of its own.
    let picker_app = rune::App::new(AppSpec::<State> {
        min_size: Some((layout::BROWSE_MIN[0], layout::BROWSE_MIN[1])),
        families: initial.font.families(),
        poll: Some(poll_picker_window),
        on_key: Some(picker_window_key),
        ..AppSpec::new(t!("sync_ui.select_folder"), (layout::BROWSE[0], layout::BROWSE[1]), State::placeholder, picker_window_view)
    })
    .windowless()
    .titlebar(rune::Titlebar::new(36.0))
    .wheel_glide(initial.wheel_scroll.glides())
    .wheel_curve(initial.wheel_scroll.curve())
    .font_smoothing(initial.text_render.smoothing())
    .turn_scope(enter_picker_turn, leave_picker_turn)
    .on_window(picker_window_created)
    .on_window_geometry(|_, _, _| {
        picker_geometry_changed();
        false
    })
    .on_focus(|s, focused, _| {
        // Its pane is the active one while the window is in front.
        if focused && !s.is_placeholder && s.picker_shown && s.active != PICKER_PANE {
            s.main_active = s.active;
            s.active = PICKER_PANE;
        }
    })
    .on_close(|s, _| {
        if !s.is_placeholder {
            s.picker_window_closed();
        }
    });
    let (picker_handle, _) = main_app.window(rune::windows::WindowSpec::from_app("sync-picker", picker_app));
    let main_handle = main_app.handle();
    main_app
        .init(move || {
            let mut s = init();
            s.account_win = Some(account_handle);
            s.batch_rename_win = Some(batch_rename_handle);
            s.rule_editor_win = Some(rule_editor_handle);
            s.picker_win = Some(picker_handle);
            s.main_win = Some(main_handle.clone());
            // The first copy's tray icon is the app's (see `NEW_WINDOW_AT`).
            s.tray = if new_window() { None } else { tray::start(main_handle.clone()) };
            // No tray came: nothing could bring a hidden window back.
            if hidden && s.tray.is_none() {
                main_handle.open();
            }
            s
        })
        .run();
}

/// Central de Contas with connected cloud accounts and servers, without a network.
fn accounts_hub_scene(s: &mut State) {
    s.accounts = vec![
        StoredAccount { email: "caua@gmail.com".into(), name: "Cauã Silva".into(), client_id: String::new() },
    ];
    s.quotas.insert(
        "caua@gmail.com".into(),
        Some(Quota { limit: Some(16_106_127_360), usage: 3_113_851_289, in_drive: 2_400_000_000, in_trash: 18_000_000 }),
    );
    let od_acc = openexplorer_onedrive::StoredAccount {
        id: "b!exemplo".into(),
        email: "caua@outlook.com".into(),
        name: "Cauã Silva".into(),
        business: false,
    };
    let od_sv = onedrive::server_of(&od_acc);
    s.servers.onedrive.accounts = vec![od_acc];
    s.servers.onedrive.quotas.insert(
        od_sv.id.clone(),
        Some(openexplorer_onedrive::Quota {
            total: 1_099_511_627_776,
            used: 214_748_364_800,
            remaining: 884_763_262_976,
            deleted: 1_073_741_824,
            state: "normal".into(),
        }),
    );
    let mega_sv = openexplorer_remote::Server::mega("caua@mega.nz");
    s.servers.mega_quotas.insert(
        mega_sv.id.clone(),
        Some(openexplorer_mega::Quota { total: 21_474_836_480, used: 5_798_205_849, in_rubbish: 536_870_912 }),
    );
    let sftp_sv = openexplorer_remote::Server {
        id: "nas-home".into(),
        name: "NAS de Casa".into(),
        protocol: openexplorer_remote::Protocol::Sftp,
        brand: None,
        host: "192.168.0.10".into(),
        port: 22,
        user: "caua".into(),
        root: "/mnt/storage".into(),
        key: None,
        host_key: None,
        cert: None,
        connections: 4,
        implicit: false,
        base_id: String::new(), base_path: Vec::new(), base: None,
    };
    s.servers.list = vec![od_sv, mega_sv, sftp_sv];
    s.panes[1].go(Location::drive("caua@gmail.com", Space::MyDrive));
    s.main_tab = MainTab::Accounts;
}

/// Unidades in the tree and Este Computador's tiles, with disks and accounts of the scene's own,
/// never the computer's or the user's: a nearly full disk (red), a network disk, a card reader
/// whose space isn't known, and the clouds of [`accounts_hub_scene`].
fn drives_scene(s: &mut State) {
    accounts_hub_scene(s);
    s.main_tab = MainTab::Explore;
    let disk = |l: &str| if cfg!(windows) { PathBuf::from(format!("{l}:\\")) } else { PathBuf::from(format!("/mnt/{}", l.to_lowercase())) };
    let gib = 1u64 << 30;
    s.local_drives = vec![(disk("C"), model::DriveKind::Fixed), (disk("D"), model::DriveKind::Fixed), (disk("X"), model::DriveKind::Network), (disk("E"), model::DriveKind::Removable)];
    s.drive_names = [
        (disk("C"), "Local Disk (C:)".to_string()),
        (disk("D"), "Local Disk (D:)".to_string()),
        (disk("X"), r"AltMount (\server) (X:)".to_string()),
        (disk("E"), "SD Card (E:)".to_string()),
    ]
    .into();
    s.disk_space = [
        (disk("C"), mounts::DiskSpace { total: 930 * gib, free: 41 * gib }),
        (disk("D"), mounts::DiskSpace { total: 237 * gib, free: 130 * gib }),
        (disk("X"), mounts::DiskSpace { total: 1 << 50, free: 1 << 50 }),
    ]
    .into();
    // The left pane's tree would open the real Desktop down to Este Computador: it stays
    // hidden, and the right one shows Unidades beside the simulated drive.
    s.show_tree[0] = false;
    s.layout.tree[1] = 240.0;
    switch(s, 0, Location::Computer);
    switch(s, 1, Location::Mock(Vec::new()));
}

/// Unidades and Contas in a tree too narrow for its rows: the bars shrink to it, and the folder
/// shown (Drive simulado) is lit. Following at start puts the keyboard on that row, which has no
/// ring: for the ring around a row with a bar, a `--script` taps `t:m:` and presses ArrowUp four
/// times (an account's row).
fn drives_ring_scene(s: &mut State) {
    drives_scene(s);
    s.layout.tree[1] = 150.0;
}

/// Hands Opções' wheel choice to a window that hasn't taken it yet. Notches go through Rune's own
/// path whatever is chosen, so the hover leaves a row that moves away and a held press doesn't
/// click after the scroll; none of the choices is Rune's default ease-in-out, whose slow start
/// blurs rows that look alike.
fn sync_wheel(synced: &mut Option<settings::WheelScroll>, now: settings::WheelScroll, tx: &mut Tx) {
    if *synced != Some(now) {
        *synced = Some(now);
        now.apply(tx);
    }
}

/// Rune's flags: what the command line says, with scroll bars always shown on Windows unless
/// it says otherwise. Rune follows the system's scroll bar setting on macOS and Windows (where
/// Windows' "Always show scrollbars" is off by default) and fades bars out at rest elsewhere; on
/// Windows, as in Explorer, a list shows where it stands, whatever that setting says.
fn rune_args(given: impl Iterator<Item = String>) -> Vec<String> {
    let mut args: Vec<String> = given.collect();
    if cfg!(windows) && !args.iter().any(|a| a == "--scroll-bars") {
        args.extend(["--scroll-bars".into(), "always".into()]);
    }
    args
}

/// A path from the top of the disk, for tests that run on every system: `"Fotos/2024"` is
/// `C:\Fotos\2024` on Windows and `/Fotos/2024` elsewhere; `""` is the top itself.
#[cfg(test)]
pub(crate) fn test_path(steps: &str) -> PathBuf {
    let top = PathBuf::from(if cfg!(windows) { r"C:\" } else { "/" });
    steps.split('/').filter(|s| !s.is_empty()).fold(top, |path, step| path.join(step))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The tests that read or write `RESTART`, shared by the whole process, run one at a time.
    static RESTART_TESTS: std::sync::Mutex<()> = std::sync::Mutex::new(());

    fn restart_tests() -> std::sync::MutexGuard<'static, ()> {
        RESTART_TESTS.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// A close the app asked for, whose `on_close` comes after Adicionar conta opened a new
    /// form, keeps that form; the window's own close button drops it.
    #[test]
    fn account_close_keeps_a_form_opened_since() {
        let mut s = init();
        s.account_closes = 1;
        s.account_form = Some(Box::new(servers::Form::new()));
        s.account_window_closed();
        assert!(s.account_form.is_some() && s.account_closes == 0);
        s.account_window_closed();
        assert!(s.account_form.is_none());
    }

    /// Este Computador lists the disks by letter, by the names the system gave once they come;
    /// a disk opens at its root, Up from it lands back on it, and a disk mounted shows there.
    /// The disks themselves can't be deleted, renamed or pasted into.
    #[test]
    fn this_pc_lists_the_disks() {
        let mut s = init();
        // The disks as each system has them: by letter on Windows; elsewhere `/` and the
        // folders others are mounted in.
        let disk = |l: &str| match l {
            _ if cfg!(windows) => PathBuf::from(format!("{l}:\\")),
            "C" => PathBuf::from("/"),
            _ => PathBuf::from(format!("/mnt/{}", l.to_lowercase())),
        };
        let id = |l: &str| disk(l).display().to_string();
        let ids = |l: &[&str]| l.iter().map(|l| id(l)).collect::<Vec<_>>();
        s.local_drives = vec![(disk("C"), model::DriveKind::Fixed), (disk("W"), model::DriveKind::Fixed), (disk("X"), model::DriveKind::Network)];
        let alt = r"AltMount (\\server) (X:)";
        s.drive_names = [(disk("X"), alt.to_string())].into();
        navigate(&mut s, 0, Location::Computer);
        let rows = |s: &State| s.panes[0].entries.iter().map(|e| (e.id.clone(), e.name.clone())).collect::<Vec<_>>();
        let (c, w) = if cfg!(windows) { ("Disco local (C:)", "Disco local (W:)") } else { ("Disco local (/)", "w") };
        assert_eq!(rows(&s), [(id("C"), c.into()), (id("W"), w.into()), (id("X"), alt.into())]);
        // The names come: the rows take them, still by letter.
        tree::drive_names(&mut s, vec![(disk("C"), "Disco Local (C:)".into()), (disk("W"), "Zeta (W:)".into()), (disk("X"), alt.into())]);
        assert_eq!(rows(&s).into_iter().map(|(_, n)| n).collect::<Vec<_>>(), ["Disco Local (C:)", "Zeta (W:)", alt]);
        // Nothing to change on the disks themselves.
        assert!(!actions::editable(&Location::Computer) && !actions::items_editable(&Location::Computer));
        s.panes[0].selected = [id("C")].into();
        actions::ask_delete(&mut s, 0);
        assert!(s.dialog.is_none());
        // A disk mounted joins the list.
        tree::drives_changed(&mut s, vec![(disk("C"), model::DriveKind::Fixed), (disk("E"), model::DriveKind::Removable), (disk("W"), model::DriveKind::Fixed), (disk("X"), model::DriveKind::Network)]);
        assert_eq!(rows(&s).into_iter().map(|(id, _)| id).collect::<Vec<_>>(), ids(&["C", "E", "W", "X"]));
        // One names job at a time: asked while one runs, it runs again after.
        assert!(s.names_asking);
        tree::read_drive_names(&mut s);
        assert!(s.names_again);
        // Names read before E: came are left for the newer reading, which starts now.
        tree::drive_names(&mut s, vec![(disk("C"), "Antigo (C:)".into()), (disk("W"), "Zeta (W:)".into()), (disk("X"), alt.into())]);
        assert_eq!(rows(&s)[0].1, "Disco Local (C:)");
        assert!(s.names_asking && !s.names_again);
        // A letter taken by another disk loses the old disk's name.
        tree::drives_changed(&mut s, vec![(disk("C"), model::DriveKind::Fixed), (disk("E"), model::DriveKind::Removable), (disk("W"), model::DriveKind::Fixed), (disk("X"), model::DriveKind::Removable)]);
        assert_eq!(rows(&s)[3].1, if cfg!(windows) { "Unidade removível (X:)" } else { "x" });
        // A tab left on Este Computador lists the disks as they are when it comes back.
        tabs::open_new_tab(&mut s, 0, Location::Mock(Vec::new()));
        tree::drives_changed(&mut s, vec![(disk("C"), model::DriveKind::Fixed), (disk("W"), model::DriveKind::Fixed)]);
        tabs::select_tab(&mut s, 0, 0);
        assert_eq!(s.panes[0].loc, Location::Computer);
        assert_eq!(rows(&s).into_iter().map(|(id, _)| id).collect::<Vec<_>>(), ids(&["C", "W"]));
        // A disk opens at its root; Up comes back to it.
        let w = s.panes[0].entries.iter().find(|e| e.id == id("W")).cloned().unwrap();
        assert_eq!(folder_in(&Location::Computer, &w), Location::Local(disk("W")));
        navigate(&mut s, 0, Location::Local(disk("W")));
        go_up(&mut s, 0);
        assert_eq!(s.panes[0].loc, Location::Computer);
        assert_eq!(s.panes[0].cursor, Some(id("W")));
        assert!(s.panes[0].selected.contains(&id("W")));
        // A search from here looks through the whole computer.
        s.search[0] = rune::TextEdit::new("notas");
        actions::search_computer(&mut s, 0);
        assert!(matches!(&s.panes[0].loc, Location::Found(f) if f.within.is_none() && f.text == "notas"));
        // Emptied, the field takes the pane back to Este Computador.
        s.search[0] = rune::TextEdit::new("");
        actions::search_computer(&mut s, 0);
        assert_eq!(s.panes[0].loc, Location::Computer);
        // The × in the field does the same.
        s.search[0] = rune::TextEdit::new("notas");
        actions::search_computer(&mut s, 0);
        actions::clear_search(&mut s, 0);
        assert_eq!(s.panes[0].loc, Location::Computer);
        assert!(s.search[0].text.is_empty());
        // A volume mounted in a folder (/media/ana/PEN) goes up to Este Computador too.
        let pen = disk("C").join("media").join("PEN");
        tree::drives_changed(&mut s, vec![(disk("C"), model::DriveKind::Fixed), (pen.clone(), model::DriveKind::Removable)]);
        navigate(&mut s, 0, Location::Local(pen.clone()));
        go_up(&mut s, 0);
        assert_eq!(s.panes[0].loc, Location::Computer);
        assert_eq!(s.panes[0].cursor.as_deref(), Some(mounts::disk_id(&pen).as_str()));
        // A folder in it goes up as any folder does.
        navigate(&mut s, 0, Location::Local(pen.join("Fotos")));
        go_up(&mut s, 0);
        assert_eq!(s.panes[0].loc, Location::Local(pen));
    }

    /// Unidades lists each disk with its free space in a bar under its name, right after
    /// Área de Trabalho; a press on it shows Este Computador as tiles, the disks first, then the
    /// cloud accounts shown in Drives, which open on a press. A cloud account under Contas has
    /// its quota's bar where its service reports one; one without (a server) has none.
    #[test]
    fn drives_show_free_space_in_the_tree_and_este_computador() {
        let mut s = init();
        accounts_hub_scene(&mut s);
        s.main_tab = MainTab::Explore;
        let disk = |l: &str| if cfg!(windows) { PathBuf::from(format!("{l}:\\")) } else { PathBuf::from(format!("/mnt/{}", l.to_lowercase())) };
        let gib = 1u64 << 30;
        s.local_drives = vec![(disk("C"), model::DriveKind::Fixed), (disk("D"), model::DriveKind::Fixed), (disk("E"), model::DriveKind::Removable)];
        s.disk_space = [(disk("C"), mounts::DiskSpace { total: 100 * gib, free: 5 * gib }), (disk("D"), mounts::DiskSpace { total: 100 * gib, free: 60 * gib })].into();
        s.tree.version += 1;

        // The group and its disks, one row each, which go to the disk but don't open.
        let lines = tree::lines(&s, 0);
        let at = lines.iter().position(|l| matches!(l, tree::Line::Node { node, .. } if node.id == tree::NodeId::Drives)).expect("Unidades");
        let tree::Line::Node { node: group, open: true, depth: 0, .. } = &lines[at] else { panic!("Unidades is an open node at the top") };
        assert_eq!(group.to, Some(Location::Computer));
        let disks: Vec<&tree::Node> = lines[at + 1..at + 4].iter().map(|l| match l { tree::Line::Node { node, depth: 1, .. } => &**node, _ => panic!("a disk under Unidades") }).collect();
        assert_eq!(disks.iter().map(|n| n.id.clone()).collect::<Vec<_>>(), ["C", "D", "E"].map(|l| tree::NodeId::Disk(disk(l))));
        assert!(disks.iter().all(|n| !n.opens), "a disk under Unidades doesn't open");
        // A row with a bar is taller, and a point down the tree finds its row past them.
        assert!(lines[at + 1..at + 4].iter().all(|l| l.height() == tree::METER_ROW_H) && lines[at].height() == ROW_H);
        let top: f32 = lines[..at + 2].iter().map(tree::Line::height).sum();
        assert_eq!(tree::line_at(&lines, top - 1.0).map(tree::Line::key), Some(tree::NodeId::Disk(disk("C")).key()));
        assert_eq!(tree::line_at(&lines, top).map(tree::Line::key), Some(tree::NodeId::Disk(disk("D")).key()));
        assert!(tree::line_at(&lines, lines.iter().map(tree::Line::height).sum()).is_none());
        assert_eq!(model::format_size(1 << 50), openexplorer_i18n::decimal("1.0 PB".to_string()));
        assert_eq!(disks[1].to, Some(Location::Local(disk("D"))));
        assert!(matches!(&lines[at + 4], tree::Line::Heading(h) if *h == t!("common.accounts")), "Contas follows");
        // Their bars: the share used, red past nine tenths; empty while a disk's space is unknown.
        assert_eq!(ui::tree_meter(&s, &tree::NodeId::Disk(disk("C"))).map(|m| m.0), Some(Some(0.95)));
        assert_eq!(ui::tree_meter(&s, &tree::NodeId::Disk(disk("E"))), Some((None, String::new())));
        let (_, help) = ui::tree_meter(&s, &tree::NodeId::Disk(disk("D"))).unwrap();
        assert_eq!(help, tr!("common.free_free_of_total", free = model::format_size(60 * gib), total = ui::whole_size(100 * gib)));
        // The accounts' bars: Google's and OneDrive's quotas, none for the SFTP server.
        assert!(ui::tree_meter(&s, &tree::NodeId::Account("caua@gmail.com".into())).is_some_and(|m| m.0.is_some()));
        let od = s.servers.list.iter().find(|sv| sv.protocol == openexplorer_remote::Protocol::OneDrive).unwrap().id.clone();
        assert!(ui::tree_meter(&s, &tree::NodeId::Server(od, Vec::new())).is_some_and(|m| m.0.is_some()));
        assert_eq!(ui::tree_meter(&s, &tree::NodeId::Server("nas-home".into(), Vec::new())), None);
        // Pressing a disk under Unidades lights its row there, which keeps the cursor, and opens
        // nothing on the way to the same disk under Este Computador.
        // Este Computador at the top and open, as without a desktop: each disk shows twice.
        s.places = Default::default();
        let opened = |s: &State| tree::lines(s, 0).iter().filter_map(|l| match l { tree::Line::Node { node, open: true, .. } => Some(node.id.key()), _ => None }).collect::<Vec<_>>();
        let open = opened(&s);
        let d_row = tree::NodeId::Disk(disk("D")).key();
        tree::set_cursor(&mut s, 0, d_row.clone());
        navigate(&mut s, 0, Location::Local(disk("D")));
        assert_eq!(opened(&s), open);
        let lines = tree::lines(&s, 0);
        assert!(lines.iter().any(|l| matches!(l, tree::Line::Node { node, on: true, .. } if node.id == tree::NodeId::Disk(disk("D")))));
        assert_eq!(lines.iter().filter(|l| matches!(l, tree::Line::Node { on: true, .. })).count(), 2, "D: under Este Computador and under Unidades");
        assert_eq!(tree::to_reveal(&mut s, 0, &lines), Some(d_row.clone()));
        assert_eq!(tree::cursor(&s, 0), Some(d_row.as_str()));
        // Pressing Unidades lights it and keeps the cursor there too.
        tree::set_cursor(&mut s, 0, tree::NodeId::Drives.key());
        navigate(&mut s, 0, Location::Computer);
        assert_eq!(opened(&s), open);
        let lines = tree::lines(&s, 0);
        assert_eq!(tree::to_reveal(&mut s, 0, &lines), Some(tree::NodeId::Drives.key()));
        navigate(&mut s, 0, Location::Local(disk("D")));
        // Unidades closes and opens like any node.
        tree::toggle(&mut s, 0, group);
        assert!(!tree::lines(&s, 0).iter().any(|l| matches!(l, tree::Line::Node { node, .. } if matches!(node.id, tree::NodeId::Disk(_)))));
        tree::toggle(&mut s, 0, group);

        // Este Computador: tiles whatever the pane's mode, the disks then the clouds.
        navigate(&mut s, 0, Location::Computer);
        assert_eq!((s.panes[0].view_mode, s.panes[0].shown_mode()), (model::ViewMode::Details, model::ViewMode::Tiles));
        let mut rt = rune::Runtime::new(s, ui::view, (1600.0, 1000.0), rune::Env::new(false, 1.0));
        // The first layout tells how many tiles a line holds.
        for _ in 0..3 {
            rt.frame(1.0 / 60.0);
        }
        assert!(rt.find("drives-head").is_some() && rt.find("clouds-head").is_some());
        // A server shows too, its address where a quota would be.
        assert!(rt.find("cloud:gdrive:caua@gmail.com").is_some() && rt.find("cloud:srv:nas-home").is_some());
        // A cloud tile opens the account.
        let (x, y) = rt.find("cloud:gdrive:caua@gmail.com").unwrap();
        rt.pointer_move(x, y);
        rt.frame(1.0 / 60.0);
        rt.pointer_down(x, y);
        rt.frame(1.0 / 60.0);
        rt.pointer_up(x, y);
        rt.frame(1.0 / 60.0);
        rt.update(|s, _| assert_eq!(s.panes[0].loc, Location::drive("caua@gmail.com", Space::MyDrive)));
        // Unticked on the account, Show in Drives takes it out of the Clouds; ticked, it's back.
        rt.update(|s, _| {
            assert_eq!(tree::account_key(s, &tree::NodeId::Account("caua@gmail.com".into())).as_deref(), Some("gdrive:caua@gmail.com"));
            s.drives_shown.flip("gdrive:caua@gmail.com");
            navigate(s, 0, Location::Computer);
        });
        rt.frame(1.0 / 60.0);
        assert!(rt.find("cloud:gdrive:caua@gmail.com").is_none() && rt.find("cloud:srv:nas-home").is_some());
        rt.update(|s, _| s.drives_shown.flip("gdrive:caua@gmail.com"));
        rt.frame(1.0 / 60.0);
        assert!(rt.find("cloud:gdrive:caua@gmail.com").is_some());
    }

    /// A disk's space is read on a thread of its own, once at a time however often it's asked,
    /// and shows when it arrives; a job that changed a local folder reads it again, and an answer
    /// for a disk removed meanwhile is dropped.
    #[test]
    fn disk_space_is_read_in_the_background_once_at_a_time() {
        let mut s = init();
        let disk = std::env::temp_dir();
        s.local_drives = vec![(disk.clone(), model::DriveKind::Fixed)];
        s.disk_space.clear();
        tree::read_space(&mut s);
        tree::read_space(&mut s);
        // One answer only: the second ask waits for the first.
        let mut answers = Vec::new();
        let started = std::time::Instant::now();
        while started.elapsed() < std::time::Duration::from_secs(10) {
            let wait = if answers.is_empty() { 10_000 } else { 500 };
            match s.inbox.recv_timeout(std::time::Duration::from_millis(wait)) {
                Ok(Msg::DiskSpace(d, space)) => answers.push((d, space)),
                Ok(_) => {}
                Err(_) => break,
            }
        }
        assert_eq!(answers.len(), 1, "asked once: {answers:?}");
        let (d, space) = answers.pop().unwrap();
        assert!(tree::space_read(&mut s, d, space));
        assert!(s.space_asking.is_empty());
        let space = s.disk_space.get(&disk).copied().expect("the temp folder's disk answers");
        assert!(space.total > 0 && space.free <= space.total, "{space:?}");
        // A copy into a local folder reads the disks again.
        s.disk_space.clear();
        s.outbox.send(Msg::Done { reload: vec![Location::Local(disk.join("x"))], result: Ok(String::new()) }).unwrap();
        poll(&mut s, 0.0, &mut Tx::default());
        assert!(s.space_asking.contains(&disk) || s.disk_space.contains_key(&disk));
        // The answer for a disk no longer there is dropped, and so is what it had.
        let version = s.tree.version;
        s.local_drives.clear();
        assert!(!tree::space_read(&mut s, PathBuf::from("Z:\\gone"), Some(mounts::DiskSpace { total: 1, free: 1 })));
        assert_eq!(s.tree.version, version);
        s.local_drives = vec![(disk.clone(), model::DriveKind::Fixed)];
        s.disk_space.insert(disk.clone(), space);
        assert!(tree::space_read(&mut s, disk.clone(), None), "a disk that stops answering loses its bar");
        assert!(!s.disk_space.contains_key(&disk) && s.tree.version > version);
    }

    /// One pane on a new folder in %TEMP% holding `a.txt`, listed as going there does. The
    /// folder's clock may be coarse: the wait puts whatever the test changes next on a later time.
    fn local_pane(name: &str) -> (State, PathBuf) {
        let mut s = init();
        s.settings.pane_layout = settings::PaneLayout::One;
        let dir = std::env::temp_dir().join(format!("openexplorer-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("a.txt"), "a").unwrap();
        navigate(&mut s, 0, Location::Local(dir.clone()));
        assert!(s.panes[0].entry("a.txt").is_some());
        std::thread::sleep(std::time::Duration::from_millis(50));
        (s, dir)
    }

    /// A file another program adds, renames or deletes in the folder a pane shows appears there
    /// at the next check, a second later at most, without Atualizar.
    #[test]
    fn a_local_folder_shows_what_another_program_changes_in_it() {
        let (mut s, dir) = local_pane("refresh-changes");
        let mut now = 10.0;
        let mut step = |s: &mut State| {
            now += 1.1;
            poll(s, now, &mut Tx::default());
        };
        std::fs::write(dir.join("b.txt"), "b").unwrap();
        step(&mut s);
        assert!(s.panes[0].entry("b.txt").is_some(), "a new file shows");
        // Read once for the change, not again at the next check.
        let version = s.panes[0].version;
        step(&mut s);
        assert_eq!(s.panes[0].version, version, "once per change");
        std::thread::sleep(std::time::Duration::from_millis(50));
        std::fs::rename(dir.join("b.txt"), dir.join("c.txt")).unwrap();
        step(&mut s);
        assert!(s.panes[0].entry("b.txt").is_none() && s.panes[0].entry("c.txt").is_some(), "a rename shows");
        std::thread::sleep(std::time::Duration::from_millis(50));
        std::fs::remove_file(dir.join("c.txt")).unwrap();
        step(&mut s);
        let names: Vec<&str> = s.panes[0].entries.iter().map(|e| e.name.as_str()).collect();
        assert_eq!(names, ["a.txt"], "a delete shows");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A folder no one changes isn't read again however often the panes check it, nor before
    /// its second is up; once something changes, it is.
    #[test]
    fn an_unchanged_local_folder_is_not_read_again() {
        let (mut s, dir) = local_pane("refresh-still");
        let version = s.panes[0].version;
        for i in 0..20 {
            poll(&mut s, 10.0 + f64::from(i) * 1.5, &mut Tx::default());
        }
        assert_eq!(s.panes[0].version, version, "no change, no reload");
        // A change, polled within the second of the last check: not yet.
        std::fs::write(dir.join("b.txt"), "b").unwrap();
        poll(&mut s, 10.0 + 19.0 * 1.5 + 0.5, &mut Tx::default());
        assert_eq!(s.panes[0].version, version, "the next check is a second after the last");
        poll(&mut s, 10.0 + 20.0 * 1.5, &mut Tx::default());
        assert!(s.panes[0].entry("b.txt").is_some());
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A rename typed in the pane stays open when another program adds a file beside its item.
    #[test]
    fn a_rename_under_way_survives_a_change_made_elsewhere() {
        let (mut s, dir) = local_pane("refresh-rename");
        let item = s.panes[0].entry("a.txt").cloned().unwrap();
        s.name_edit = rune::TextEdit::new("typed so far");
        s.renaming = Some((0, item));
        std::fs::write(dir.join("b.txt"), "b").unwrap();
        poll(&mut s, 10.0, &mut Tx::default());
        assert!(s.panes[0].entry("b.txt").is_some(), "the new file shows");
        assert!(s.renaming.as_ref().is_some_and(|(p, e)| *p == 0 && e.id == "a.txt"), "the rename goes on");
        assert_eq!(s.name_edit.text, "typed so far");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The folder shown deleted by another program: the pane is read once and shows the error,
    /// then isn't read again every second.
    #[test]
    fn a_local_folder_deleted_while_shown_is_read_once() {
        let (mut s, dir) = local_pane("refresh-gone");
        let version = s.panes[0].version;
        // Deleted while shown: the pane holds nothing open on it.
        std::fs::remove_dir_all(&dir).unwrap();
        poll(&mut s, 10.0, &mut Tx::default());
        assert_eq!(s.panes[0].version, version + 1, "read once");
        assert!(s.panes[0].error.is_some() && s.panes[0].entries.is_empty());
        for i in 1..10 {
            poll(&mut s, 10.0 + f64::from(i) * 1.5, &mut Tx::default());
        }
        assert_eq!(s.panes[0].version, version + 1, "not again");
    }

    /// A folder listed with no time recorded (one a server answers for: see
    /// `mounts::on_local_disk`) is never asked its time, so a change there waits for Atualizar.
    #[test]
    fn a_folder_with_no_time_recorded_is_not_checked() {
        let (mut s, dir) = local_pane("refresh-untimed");
        assert!(s.panes[0].folder_time.is_some(), "a folder in %TEMP% is on a local disk");
        s.panes[0].folder_time = None;
        let version = s.panes[0].version;
        std::fs::write(dir.join("b.txt"), "b").unwrap();
        for i in 0..5 {
            poll(&mut s, 10.0 + f64::from(i) * 1.5, &mut Tx::default());
        }
        assert!(s.panes[0].entry("b.txt").is_none(), "not read again");
        assert_eq!(s.panes[0].version, version);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// With a local folder shown the window wakes a second after each check to make the next;
    /// with none, the check doesn't keep it awake.
    #[test]
    fn a_shown_local_folder_wakes_the_window_each_second() {
        let wakes = |tx: &Tx| {
            let debug = format!("{tx:?}");
            let list = debug.split_once("wakes: [").and_then(|(_, rest)| rest.split_once(']')).map_or("", |(list, _)| list);
            list.split(", ").map(str::to_owned).collect::<Vec<_>>()
        };
        let (mut s, dir) = local_pane("refresh-wake");
        let mut tx = Tx::default();
        assert_eq!(tx.clock(), 0.0, "a wake reads as its time from 0");
        poll(&mut s, 500.0, &mut tx);
        assert_eq!(s.local_check_at, 501.0);
        assert!(wakes(&tx).iter().any(|w| w == "501s"), "{:?}", wakes(&tx));
        // Before the check is due, the wake stays at its time.
        let mut tx = Tx::default();
        poll(&mut s, 500.5, &mut tx);
        assert!(wakes(&tx).iter().any(|w| w == "501s"), "{:?}", wakes(&tx));
        let mut s = init();
        s.settings.pane_layout = settings::PaneLayout::One;
        navigate(&mut s, 0, Location::Mock(Vec::new()));
        let mut tx = Tx::default();
        poll(&mut s, 500.0, &mut tx);
        assert!(!wakes(&tx).iter().any(|w| w == "501s"), "{:?}", wakes(&tx));
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Going to a disk, or to Este Computador, with Unidades open in the tree lights the row there
    /// and leaves Área de Trabalho as it was: the path to it through the desktop isn't opened.
    #[test]
    fn following_a_disk_under_drives_leaves_the_desktop_closed() {
        let mut s = init();
        let tmp = std::env::temp_dir().join(format!("openexplorer-follow-drives-{}", std::process::id()));
        let desk = tmp.join("Desk");
        std::fs::create_dir_all(&desk).unwrap();
        s.places = places::Places { desktop: Some((desk, "Desk".into())), desktop_also: Vec::new(), documents: None, pictures: None, user: Vec::new(), wsl: Vec::new() };
        let disk = PathBuf::from(if cfg!(windows) { "Q:\\" } else { "/mnt/q" });
        s.local_drives = vec![(disk.clone(), model::DriveKind::Fixed)];
        let desk_open = |s: &State| tree::lines(s, 0).iter().any(|l| matches!(l, tree::Line::Node { node, open: true, .. } if node.id == tree::NodeId::Desktop));
        assert!(!desk_open(&s));
        navigate(&mut s, 0, Location::Local(disk));
        let by_disk = desk_open(&s);
        navigate(&mut s, 0, Location::Computer);
        let by_computer = desk_open(&s);
        let _ = std::fs::remove_dir_all(&tmp);
        assert!(!by_disk && !by_computer, "desktop opened by the disk: {by_disk}, by Este Computador: {by_computer}");
    }

    /// A disk the system didn't tell about shows once the window gets the focus back.
    #[test]
    fn the_disks_are_read_again_when_the_window_gets_the_focus() {
        let mut s = init();
        s.local_drives.clear();
        main_focus(&mut s, false, &mut Tx::default());
        assert!(s.local_drives.is_empty());
        main_focus(&mut s, true, &mut Tx::default());
        assert_eq!(s.local_drives, mounts::list());
        assert!(s.main_dirty);
    }

    /// Closing the window asks only while a transfer runs, over the dialog open, which stays;
    /// a second close goes through and stops the transfers, and the question goes away by
    /// itself once they end.
    #[test]
    fn closing_asks_only_while_transfers_run() {
        let _one_at_a_time = restart_tests();
        let mut s = init();
        assert_eq!(actions::close_requested(&mut s), rune::CloseResponse::Close);
        let end = || transfers::End::local(std::path::Path::new(r"C:\x"));
        let batch = transfers::queue(&mut s.transfers, None, transfers::Op::Copy, [(end(), end())]);
        s.dialog = Some(actions::Dialog::EmptyTrash { email: "ana@gmail.com".into() });
        assert_eq!(actions::close_requested(&mut s), rune::CloseResponse::Defer);
        assert!(s.quit_asked && matches!(s.dialog, Some(actions::Dialog::EmptyTrash { .. })));
        assert!(!actions::quit_question_done(&mut s) && s.quit_asked);
        actions::keep_running(&mut s);
        assert!(!s.quit_asked && matches!(s.dialog, Some(actions::Dialog::EmptyTrash { .. })));

        assert_eq!(actions::close_requested(&mut s), rune::CloseResponse::Defer);
        assert_eq!(actions::close_requested(&mut s), rune::CloseResponse::Close);
        assert!(!s.quit_asked && !actions::transfers_running(&s));
        drop(batch);

        let other = transfers::queue(&mut s.transfers, None, transfers::Op::Copy, [(end(), end())]);
        assert_eq!(actions::close_requested(&mut s), rune::CloseResponse::Defer);
        drop(other);
        assert!(actions::quit_question_done(&mut s) && !s.quit_asked);
        assert_eq!(actions::close_requested(&mut s), rune::CloseResponse::Close);

        // Reiniciar put off by a transfer asks the same question; once the transfer ends by itself
        // and the question goes, a later plain close doesn't open the app again.
        let last = transfers::queue(&mut s.transfers, None, transfers::Op::Copy, [(end(), end())]);
        actions::restart(&mut s, &mut Tx::default());
        assert!(s.quit_asked && actions::restarting());
        drop(last);
        assert!(actions::quit_question_done(&mut s) && !actions::restarting());
    }

    #[test]
    fn quitting_the_app_asks_like_closing() {
        let _one_at_a_time = restart_tests();
        let mut s = init();
        let mut tx = Tx::default();
        assert_eq!(actions::quit_requested(&mut s, &mut tx), rune::QuitResponse::Quit);
        let end = || transfers::End::local(std::path::Path::new(r"C:\x"));
        let batch = transfers::queue(&mut s.transfers, None, transfers::Op::Copy, [(end(), end())]);
        assert_eq!(actions::quit_requested(&mut s, &mut tx), rune::QuitResponse::Defer);
        assert!(s.quit_asked && s.quit_app);
        actions::keep_running(&mut s);
        assert!(!s.quit_asked && !s.quit_app);

        // Asked by a quit, answered with Fechar mesmo assim: the transfers stop.
        assert_eq!(actions::quit_requested(&mut s, &mut tx), rune::QuitResponse::Defer);
        actions::quit_anyway(&mut s, &mut tx);
        assert!(!s.quit_asked && !s.quit_app && !actions::transfers_running(&s));
        drop(batch);

        // A quit asked again while the question shows quits; a window's close asking after a
        // quit did is a close again.
        let other = transfers::queue(&mut s.transfers, None, transfers::Op::Copy, [(end(), end())]);
        assert_eq!(actions::quit_requested(&mut s, &mut tx), rune::QuitResponse::Defer);
        assert_eq!(actions::close_requested(&mut s), rune::CloseResponse::Close);
        assert!(!s.quit_app);
        drop(other);
        let last = transfers::queue(&mut s.transfers, None, transfers::Op::Copy, [(end(), end())]);
        assert_eq!(actions::quit_requested(&mut s, &mut tx), rune::QuitResponse::Defer);
        assert_eq!(actions::quit_requested(&mut s, &mut tx), rune::QuitResponse::Quit);
        assert!(!s.quit_asked && !s.quit_app && !actions::transfers_running(&s));
        drop(last);

        // ⌘Q while Reiniciar asks quits, and the app doesn't open again.
        let again = transfers::queue(&mut s.transfers, None, transfers::Op::Copy, [(end(), end())]);
        actions::restart(&mut s, &mut tx);
        assert!(s.quit_asked && actions::restarting());
        assert_eq!(actions::quit_requested(&mut s, &mut tx), rune::QuitResponse::Quit);
        assert!(!s.quit_asked && !actions::restarting());
        drop(again);
    }

    #[test]
    fn runes_words_in_portuguese() {
        // Tests run in Portuguese (`openexplorer_i18n`); English keeps Rune's own words.
        assert_eq!(rune_labels(rune::Label::Cut).as_deref(), Some("Recortar"));
        assert_eq!(rune_labels_on(rune::Label::SelectAll, false).as_deref(), Some("Selecionar tudo"));
        // macOS writes its menu items in title case.
        assert_eq!(rune_labels_on(rune::Label::SelectAll, true).as_deref(), Some("Selecionar Tudo"));
        assert_eq!(rune_labels_on(rune::Label::HideOthers, true).as_deref(), Some("Ocultar Outros"));
        assert_eq!(rune_labels(rune::Label::Quit("Open Explorer")).as_deref(), Some("Encerrar Open Explorer"));
        assert_eq!(rune_labels(rune::Label::MoreNestedLines(3)).as_deref(), Some("mais 3 linhas aninhadas"));
        assert_eq!(rune_labels(rune::Label::Language("pt-BR")), None);
        assert_eq!(rune_labels(rune::Label::Clear).as_deref(), Some("Limpar"));
        assert_eq!(rune_labels(rune::Label::Search(Some("Downloads"))).as_deref(), Some("Pesquisar em Downloads"));
        assert_eq!(rune_labels(rune::Label::Key("Space")).as_deref(), Some("Espaço"));
        // Words printed on the keys themselves stay.
        assert_eq!(rune_labels(rune::Label::Key("Ctrl")), None);
        assert_eq!(rune_labels(rune::Label::Key("Page Up")), None);
    }

    /// New folder on this computer's disks stops a name at Windows' 255 characters; a Google
    /// Drive folder keeps what's typed, for Drive to judge.
    #[test]
    fn a_new_folders_name_stops_at_windows_limit_on_disk() {
        let typed = |loc: Location| {
            let mut s = init();
            s.name_edit = rune::TextEdit::new("");
            s.dialog = Some(actions::Dialog::NewFolder { pane: 0, loc, error: None });
            let mut rt = rune::Runtime::new(s, ui::view, (1400.0, 900.0), rune::Env::new(false, 1.0));
            rt.window_focus(true);
            for _ in 0..4 {
                rt.frame(0.016);
            }
            rt.key(rune::KeyEvent::from(Key::Text("a".repeat(300))));
            rt.frame(0.016);
            let mut n = 0;
            rt.update(|s, _| n = s.name_edit.text.chars().count());
            n
        };
        let disk = typed(Location::Local(PathBuf::from(r"C:\")));
        assert_eq!(disk, if cfg!(windows) { 255 } else { 300 });
        assert_eq!(typed(Location::Drive { email: "a@example.com".into(), space: Space::MyDrive, path: Vec::new() }), 300);
    }

    /// In Add account, the arrows move between the provider cards by where they're drawn:
    /// Right to the card beside, Down to the one below, Left back.
    #[test]
    fn arrows_move_between_the_add_account_cards() {
        let mut s = init();
        servers::ask_add(&mut s);
        let mut rt = rune::Runtime::new(s, ui::account_window_view, (980.0, 640.0), rune::Env::new(false, 1.0));
        rt.window_focus(true);
        for _ in 0..4 {
            rt.frame(0.016);
        }
        let focused = |rt: &rune::Runtime<State>| rt.elements().iter().find(|e| e.focused && !e.exiting).map(|e| (e.key.clone().unwrap_or_default(), e.rect));
        for _ in 0..12 {
            if focused(&rt).is_some_and(|(key, _)| key.starts_with("pop-card-")) {
                break;
            }
            rt.key(rune::KeyEvent::from(Key::Tab));
            rt.frame(0.016);
        }
        let (first, at) = focused(&rt).expect("a focused card");
        assert!(first.starts_with("pop-card-"), "{first}");
        let press = |rt: &mut rune::Runtime<State>, k: Key| {
            rt.key(rune::KeyEvent::from(k));
            rt.frame(0.016);
            focused(rt).expect("focus stays on a card")
        };
        let (right, r) = press(&mut rt, Key::Right);
        assert!(right.starts_with("pop-card-") && right != first && r[0] > at[0] && (r[1] - at[1]).abs() < 1.0, "{right} {r:?}");
        let (left, _) = press(&mut rt, Key::Left);
        assert_eq!(left, first);
        let (down, d) = press(&mut rt, Key::Down);
        assert!(down.starts_with("pop-card-") && d[1] > at[1] && (d[0] - at[0]).abs() < 1.0, "{down} {d:?}");
    }

    /// Tab to Cancel in Delete and Enter cancels: Enter presses the focused button, as on
    /// Windows, and not the dialog's default one (Delete).
    #[test]
    fn enter_on_cancel_in_delete_cancels() {
        let mut s = init();
        let loc = Location::Local(PathBuf::from(r"C:\no-such-folder-of-open-explorer-tests"));
        let item = Entry { id: "a.txt".into(), name: "a.txt".into(), is_dir: false, size: Some(1), modified: None, target: None, mime: None, md5: None, starred: false, drive_origin: None };
        s.panes[0].loc = loc.clone();
        s.panes[0].entries = vec![item.clone()];
        s.dialog = Some(actions::Dialog::Delete { pane: 0, loc, items: vec![item] });
        let mut rt = rune::Runtime::new(s, ui::view, (1400.0, 900.0), rune::Env::new(false, 1.0));
        rt.window_focus(true);
        for _ in 0..4 {
            rt.frame(0.016);
        }
        let cancel = t!("common.cancel");
        let focused = |rt: &rune::Runtime<State>| rt.elements().iter().find(|e| e.focused && !e.exiting).and_then(|e| e.label.clone());
        for _ in 0..8 {
            if focused(&rt).as_deref() == Some(cancel) {
                break;
            }
            rt.key(rune::KeyEvent::from(Key::Tab));
            rt.frame(0.016);
        }
        assert_eq!(focused(&rt).as_deref(), Some(cancel));
        let mut before = String::new();
        rt.update(|s, _| before = s.status.clone());
        rt.key(rune::KeyEvent::from(Key::Enter));
        for _ in 0..4 {
            rt.frame(0.016);
        }
        let (mut open, mut after) = (true, String::new());
        rt.update(|s, _| {
            open = s.dialog.is_some();
            after = s.status.clone();
        });
        assert!(!open, "Cancel closes the dialog");
        // Delete would say the items are going to the Recycle Bin.
        assert_eq!(after, before, "nothing was deleted");
    }

    /// Opções lists the languages in a drop-down that opens over the dialog: Automático, then
    /// each language in its own words, the current one checked. (Choosing one saves settings.json,
    /// so it isn't pressed here.)
    #[test]
    fn options_list_the_languages() {
        let mut s = init();
        let view = settings::OptionsView::open(settings::OptionsTab::General, &s.settings);
        s.dialog = Some(actions::Dialog::Options(Box::new(view)));
        let mut rt = rune::Runtime::new(s, ui::view, (1400.0, 900.0), rune::Env::new(false, 1.0));
        rt.frame(0.016);
        let place = |rt: &rune::Runtime<State>, key: &str| rt.elements().iter().position(|e| !e.exiting && e.key.as_deref() == Some(key));
        assert!(place(&rt, "language-menu").is_none());
        let r = rt.elements()[place(&rt, "language-trigger").expect("the language field")].rect;
        let (x, y) = (r[0] + r[2] / 2.0, r[1] + r[3] / 2.0);
        rt.pointer_move(x, y);
        rt.pointer_down(x, y);
        rt.pointer_up(x, y);
        for _ in 0..4 {
            rt.frame(0.016);
        }
        let all = rt.elements();
        let menu = place(&rt, "language-menu").expect("the open list");
        let offers: Vec<&str> = all.iter().filter(|e| e.parent.and_then(|option| all[option].parent) == Some(menu)).filter_map(|e| e.text.as_deref()).collect();
        assert_eq!(offers, ["Automático", "English", "Português"]);
        // Each option is found by its label, so no two languages may share one.
        let labels: Vec<&str> = settings::Language::all().map(settings::Language::label).collect();
        assert!(labels.iter().enumerate().all(|(i, l)| !labels[..i].contains(l)), "{labels:?}");
    }

    /// The address field's right-click menu is the app's own while it is edited, not the
    /// system's: Recortar and Copiar only with a selection, Selecionar tudo; the field keeps
    /// what was typed while it shows, and gets the keyboard back once it closes, by a pick or
    /// by Esc.
    #[test]
    fn the_address_fields_menu_is_the_apps() {
        let mut s = init();
        actions::edit_address(&mut s, 1);
        let mut edit = rune::TextEdit::new(r"C:\Windows\Fonts");
        edit.focused = true;
        s.address[1] = Some(edit);
        let mut rt = rune::Runtime::new(s, ui::view, (1600.0, 1000.0), rune::Env::new(false, 1.0));
        let frames = |rt: &mut rune::Runtime<State>| {
            for _ in 0..4 {
                rt.frame(0.016);
            }
        };
        frames(&mut rt);
        let open = |rt: &mut rune::Runtime<State>| {
            let (x, y) = rt.find(&ui::address_key(1)).expect("the address field");
            rt.secondary_down(x, y);
            rt.secondary_up(x, y);
            frames(rt);
        };
        // What the field and its menu are: the menu open, the field still there after the
        // check that closes it once the keyboard leaves, its text, what is selected, and
        // whether it has the keyboard.
        let state = |rt: &mut rune::Runtime<State>| {
            let mut out = (false, None);
            rt.update(|s, tx| {
                super::bring_into_view(s, 1, tx);
                out = (s.address_field_menu.is_some(), s.address[1].as_ref().map(|e| (e.text.clone(), e.selected().to_string(), e.focused)));
            });
            out
        };
        let row = |rt: &rune::Runtime<State>, label: &str| -> Option<(f32, f32)> {
            let r = rt.elements().into_iter().find(|e| !e.exiting && e.text.as_deref() == Some(label))?.rect;
            Some((r[0] + r[2] / 2.0, r[1] + r[3] / 2.0))
        };
        let path = r"C:\Windows\Fonts".to_string();

        // Nothing selected: the menu is the app's, its rows drawn in the window.
        rt.update(|s, _| s.address[1].as_mut().unwrap().set_selection(0, 0));
        open(&mut rt);
        assert_eq!(state(&mut rt), (true, Some((path.clone(), String::new(), false))));
        for label in [t!("ui.cut"), t!("common.copy"), t!("ui.paste"), t!("ui.paste_and_go"), t!("ui.select_all")] {
            assert!(row(&rt, label).is_some(), "{label}");
        }

        // Selecionar tudo selects the address and hands the keyboard back.
        let (x, y) = row(&rt, t!("ui.select_all")).unwrap();
        rt.pointer_move(x, y);
        rt.pointer_down(x, y);
        rt.pointer_up(x, y);
        frames(&mut rt);
        assert_eq!(state(&mut rt), (false, Some((path.clone(), path.clone(), true))));

        // Esc closes the menu and leaves the field as it was, with the keyboard.
        open(&mut rt);
        assert!(state(&mut rt).0);
        rt.key(rune::KeyEvent::from(Key::Escape));
        frames(&mut rt);
        assert_eq!(state(&mut rt), (false, Some((path.clone(), path, true))));
    }

    /// The menus Windows draws (a text field's Recortar, Copiar, Colar) take the app's
    /// theme, not Windows' app mode: Rune draws them as dark as the window's root fill, the
    /// colour it also clears the window with. Without one, the light theme on a dark Windows
    /// got dark menus.
    #[test]
    fn the_systems_menus_take_the_apps_theme() {
        let luma = |c: [f32; 4]| 0.2126 * c[0] + 0.7152 * c[1] + 0.0722 * c[2];
        for (theme, windows_dark) in [(settings::Theme::Light, true), (settings::Theme::Dark, false)] {
            let mut s = init();
            s.settings.theme = theme;
            let mut rt = rune::Runtime::new(s, ui::view, (1400.0, 900.0), rune::Env::new(windows_dark, 1.0));
            rt.frame(0.016);
            rt.frame(0.016);
            let fill = rt.clear_color();
            let windows = if windows_dark { "dark" } else { "light" };
            // An unfilled root clears to black, which Rune doesn't read as the app's theme.
            assert_ne!(fill, [0.0, 0.0, 0.0, 1.0], "{theme:?} on a {windows} Windows: the root has no fill");
            assert_eq!(luma(fill) < 0.25, theme == settings::Theme::Dark, "{theme:?} on a {windows} Windows: {fill:?}");
        }
    }

    /// What a running transfer queue costs the window: 40 downloads advancing, each tick
    /// through `poll`, the view and a frame, as the real loop does (no GPU). Run it with
    /// `cargo test --release -p openexplorer -- --ignored --nocapture queue_progress_cost`.
    #[test]
    #[ignore = "benchmark"]
    fn queue_progress_cost() {
        use std::sync::atomic::Ordering::Relaxed;
        let mut s = init();
        let end = |i: usize| transfers::End::local(std::path::Path::new(&format!(r"C:\Dados\Arquivo {i}.bin")));
        let batch = transfers::queue(&mut s.transfers, None, transfers::Op::Download, (0..40).map(|i| (end(i), end(i))));
        for t in &s.transfers {
            t.progress.size(1 << 34);
            t.progress.begin();
        }
        let rows: Vec<_> = s.transfers.iter().map(|t| t.progress.clone()).collect();
        let mut rt = rune::Runtime::new(s, ui::view, (1600.0, 1000.0), rune::Env::new(false, 1.0));
        let mut now = 0.0;
        let mut tick = |rt: &mut rune::Runtime<State>| {
            for p in &rows {
                p.bytes.fetch_add(3 << 20, Relaxed);
            }
            now += 0.1;
            rt.update_if(|s, tx| poll(s, now, tx));
            rt.frame(0.1);
        };
        for _ in 0..50 {
            tick(&mut rt);
        }
        let mut runs = Vec::new();
        for _ in 0..9 {
            let started = std::time::Instant::now();
            for _ in 0..200 {
                tick(&mut rt);
            }
            runs.push(started.elapsed().as_secs_f64() * 1e6 / 200.0);
        }
        runs.sort_by(f64::total_cmp);
        println!("queue tick: {:.0} µs best, {:.0} µs median of 9 runs of 200", runs[0], runs[4]);
        drop(batch);
    }

    /// A file drag over a pane: Explorer's rule for this app's own drags (the same disk moves,
    /// another disk or a cloud copies, Shift moves, Ctrl copies), always a copy for another
    /// app's, and no drop where it can't land.
    #[test]
    fn drops_copy_or_move_as_explorer_does() {
        use rune::{DragOperation as Op, DragOperations as Ops};
        let root = std::env::temp_dir().join(format!("openexplorer-drop-plan-{}", std::process::id()));
        let (a, b) = (root.join("a"), root.join("b"));
        std::fs::create_dir_all(&a).unwrap();
        std::fs::create_dir_all(&b).unwrap();
        std::fs::write(a.join("nota.txt"), "oi").unwrap();
        let mut s = init();
        s.panes[0] = Pane::new(Location::Local(a.clone()));
        s.panes[1] = Pane::new(Location::Local(b.clone()));
        let files = vec![a.join("nota.txt")];
        let both = Ops::COPY.with(Op::Move);
        let (plain, shift, ctrl) = (Mods::default(), Mods { shift: true, ..Mods::default() }, Mods { ctrl: true, ..Mods::default() });

        // Another app's files only copy, Shift or not: it might delete them on a "moved".
        assert_eq!(drop_plan(&s, 1, &files, plain, both), DropPlan::Copy);
        assert_eq!(drop_plan(&s, 1, &files, shift, both), DropPlan::Copy);
        assert_eq!(drop_plan(&s, 1, &files, plain, Ops::NONE), DropPlan::Refuse(None));

        // This app's own drag: the same disk moves, Ctrl copies.
        s.last_drag = Some((0, files.clone()));
        assert_eq!(drop_plan(&s, 1, &files, plain, both), DropPlan::Move);
        assert_eq!(drop_plan(&s, 1, &files, ctrl, both), DropPlan::Copy);
        assert_eq!(drop_plan(&s, 1, &files, shift, Ops::COPY), DropPlan::Copy, "a drag that offers no move copies");
        // Back onto the pane it came from: nothing.
        assert_eq!(drop_plan(&s, 0, &files, plain, both), DropPlan::Refuse(None));
        assert_eq!(drop_place_name(&s, 1), "b");
        // Onto a folder of that pane's tree it goes, but not into the folder it's in, and Rede
        // lists computers.
        assert_eq!(folder_drop_plan(&s, Some(&Location::Local(b.clone())), &files, plain, both), DropPlan::Move);
        assert_eq!(folder_drop_plan(&s, Some(&Location::Local(a.clone())), &files, plain, both), DropPlan::Refuse(None));
        assert!(matches!(folder_drop_plan(&s, None, &files, plain, both), DropPlan::Refuse(Some(_))));

        // Another disk copies, Shift moves.
        let elsewhere = if cfg!(windows) { PathBuf::from(r"Q:\pasta") } else { PathBuf::from("/openexplorer-no-such-disk/pasta") };
        s.panes[1] = Pane::new(Location::Local(elsewhere));
        assert_eq!(drop_plan(&s, 1, &files, plain, both), DropPlan::Copy);
        assert_eq!(drop_plan(&s, 1, &files, shift, both), DropPlan::Move);

        // Up to a cloud folder: Enviar, and with Shift the originals go once they're there.
        s.panes[1] = Pane::new(Location::Drive { email: "voce@gmail.com".into(), space: Space::MyDrive, path: vec![("id".into(), "Fotos".into())] });
        assert_eq!(drop_plan(&s, 1, &files, plain, both), DropPlan::Upload { remove: false });
        assert_eq!(drop_plan(&s, 1, &files, shift, both), DropPlan::Upload { remove: true });
        assert_eq!(drop_place_name(&s, 1), "Fotos");

        // Where nothing can land, the words say why: This PC, a Drive view that isn't a folder,
        // a folder dropped into itself.
        s.panes[1] = Pane::new(Location::Computer);
        assert!(matches!(drop_plan(&s, 1, &files, plain, both), DropPlan::Refuse(Some(_))));
        s.panes[1] = Pane::new(Location::Drive { email: "voce@gmail.com".into(), space: Space::Trash, path: Vec::new() });
        assert!(matches!(drop_plan(&s, 1, &files, plain, both), DropPlan::Refuse(Some(_))));
        s.panes[1] = Pane::new(Location::Local(a.join("dentro")));
        assert!(matches!(drop_plan(&s, 1, std::slice::from_ref(&a), plain, both), DropPlan::Refuse(Some(_))));
        let _ = std::fs::remove_dir_all(&root);
    }

    /// The same through Rune's own drop routing over the drawn window: what the pane offers
    /// while a drag hovers it, what its drop does, and the reason shown where it can't land.
    #[test]
    fn a_file_drag_over_a_pane_says_what_its_drop_will_do() {
        use rune::{DragOperation as Op, DragOperations as Ops};
        let root = std::env::temp_dir().join(format!("openexplorer-drop-wiring-{}", std::process::id()));
        let (a, b) = (root.join("a"), root.join("b"));
        std::fs::create_dir_all(&a).unwrap();
        std::fs::create_dir_all(&b).unwrap();
        std::fs::write(a.join("nota.txt"), "oi").unwrap();
        let mut s = init();
        s.settings.pane_layout = settings::PaneLayout::Two;
        s.panes[0] = Pane::new(Location::Local(a.clone()));
        s.panes[1] = Pane::new(Location::Local(b.clone()));
        for p in &mut s.panes {
            p.load_now(&s.mock, s.settings.show_hidden);
        }
        let files = vec![a.join("nota.txt")];
        let both = Ops::COPY.with(Op::Move);
        let mut rt = rune::Runtime::new(s, ui::view, (1600.0, 1000.0), rune::Env::new(false, 1.0));
        for _ in 0..3 {
            rt.frame(1.0 / 60.0);
        }
        let at = rt.find(&pane_key(1)).expect("the right pane is drawn");
        // A drag of Drive items, which this routing doesn't see, finds the same pane there, and
        // nothing to do back over its own.
        let left = rt.find(&pane_key(0)).expect("the left pane is drawn");
        let mut hit = None;
        rt.update(|s, _| {
            let map = drop_map(s, 0, &["nota.txt".into()]);
            hit = Some((map.at(at, false), map.at(left, false)));
        });
        assert_eq!(hit, Some((Landing::Into { pane: 1, to: Location::Local(b.clone()), moves: false }, Landing::Stay)));
        rt.frame(1.0 / 60.0);
        let offer = |rt: &rune::Runtime<State>| {
            let f = rt.drop_feedback();
            (f.and_then(|f| f.operation()), f.and_then(|f| f.drop_description()).map(|d| (d.message().to_string(), d.insert_text().to_string())))
        };

        // Another app's drag copies, Shift or not.
        rt.drag_files_with(files.clone(), Some(at), Mods { shift: true, ..Mods::default() }, both);
        rt.frame(1.0 / 60.0);
        assert_eq!(offer(&rt), (Some(Op::Copy), Some(("Copiar para %1".into(), "b".into()))));
        rt.drag_files_leave();
        rt.frame(1.0 / 60.0);

        // This app's own, from the left pane on the same disk: a move.
        rt.update(|s, _| s.last_drag = Some((0, files.clone())));
        rt.drag_files_with(files.clone(), Some(at), Mods::default(), both);
        rt.frame(1.0 / 60.0);
        // A new drag over the same point enters the pane once it moves there.
        assert!(rt.drag_files_to_with(Some(at), Mods::default(), both));
        rt.frame(1.0 / 60.0);
        assert_eq!(offer(&rt), (Some(Op::Move), Some(("Mover para %1".into(), "b".into()))));
        rt.drop_files_with(files.clone(), Some(at), Mods::default(), both, Some(Op::Move));
        rt.frame(1.0 / 60.0);
        let mut ended = None;
        rt.update(|s, _| ended = Some(s.inbox.recv_timeout(std::time::Duration::from_secs(10)).expect("the move answers")));
        assert!(matches!(ended, Some(Msg::Undo(undo::Answer::Did { result: Ok(_), .. }))), "the move ends well");
        assert!(b.join("nota.txt").exists() && !a.join("nota.txt").exists(), "moved");

        // Este Computador takes no files: no drop, and the status bar says why.
        rt.update(|s, _| s.panes[1] = Pane::new(Location::Computer));
        rt.frame(1.0 / 60.0);
        let files = vec![b.join("nota.txt")];
        rt.drag_files_with(files, Some(at), Mods::default(), both);
        rt.drag_files_to_with(Some(at), Mods::default(), both);
        rt.frame(1.0 / 60.0);
        assert_eq!(offer(&rt).0, None);
        let mut status = String::new();
        rt.update(|s, _| status = s.status.clone());
        assert!(status.starts_with("Solte numa pasta"), "{status}");
        let _ = std::fs::remove_dir_all(&root);
    }

    /// A window with one pane on `Disco\Dados\a`, which holds nota.txt, outra.txt and the folder
    /// `sub`, beside its sibling `b` and `more` folders "Pasta NN": the folder and the tree's way
    /// down to it read (on threads), as a hand would find them.
    struct DropScene {
        rt: rune::Runtime<State>,
        root: PathBuf,
        a: PathBuf,
        b: PathBuf,
        now: f64,
    }

    impl Drop for DropScene {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.root);
        }
    }

    impl DropScene {
        fn new(name: &str, more: usize) -> DropScene {
            let root = std::env::temp_dir().join(format!("openexplorer-{name}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&root);
            let disco = root.join("Disco");
            let dados = disco.join("Dados");
            let (a, b) = (dados.join("a"), dados.join("b"));
            std::fs::create_dir_all(a.join("sub")).unwrap();
            std::fs::create_dir_all(&b).unwrap();
            for i in 0..more {
                std::fs::create_dir_all(dados.join(format!("Pasta {i:02}"))).unwrap();
            }
            std::fs::write(a.join("nota.txt"), "oi").unwrap();
            std::fs::write(a.join("outra.txt"), "olá").unwrap();
            let mut s = init();
            s.cache = cache::Cache::memory_only();
            s.places = places::Places { desktop: None, desktop_also: Vec::new(), documents: None, pictures: None, user: Vec::new(), wsl: Vec::new() };
            s.local_drives = vec![(disco.clone(), model::DriveKind::Fixed)];
            s.settings.pane_layout = settings::PaneLayout::One;
            s.active = 0;
            switch(&mut s, 0, Location::Local(a.clone()));
            let rt = rune::Runtime::new(s, ui::view, (1200.0, 800.0), rune::Env::new(false, 1.0));
            let mut scene = DropScene { rt, root, a, b, now: 0.0 };
            let b_row = scene.tree_row(&scene.b.clone());
            for _ in 0..300 {
                scene.frames();
                if scene.rt.find(&row_key("nota.txt")).is_some() && scene.rt.find(&b_row).is_some() {
                    break;
                }
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
            scene
        }

        fn frames(&mut self) {
            for _ in 0..3 {
                self.now += 1.0 / 60.0;
                let at = self.now;
                self.rt.update_if(|s, tx| poll(s, at, tx));
                self.rt.frame(1.0 / 60.0);
            }
        }

        /// The key of the tree's row for `folder`.
        fn tree_row(&self, folder: &std::path::Path) -> String {
            format!("t:{}", tree::NodeId::Local(folder.to_path_buf()).key())
        }

        fn rect(&self, key: &str) -> [f32; 4] {
            self.rt.presented(key).unwrap_or_else(|| panic!("{key} not drawn")).0
        }

        /// Across the tree's middle, on the height of the row keyed `key`.
        fn on_tree(&self, key: &str) -> (f32, f32) {
            let (tree, r) = (self.rect(&ui::tree_key(0)), self.rect(key));
            (tree[0] + tree[2] / 2.0, r[1] + r[3] / 2.0)
        }

        /// What a drop would do, by the drag's badge and words.
        fn offer(&self) -> (Option<rune::DragOperation>, Option<(String, String)>) {
            let f = self.rt.drop_feedback();
            (f.and_then(|f| f.operation()), f.and_then(|f| f.drop_description()).map(|d| (d.message().to_string(), d.insert_text().to_string())))
        }

        /// Starts a drag of `files` from this pane's list, as its rows do, over `at`.
        fn start(&mut self, files: &[PathBuf], at: (f32, f32)) {
            let ours = files.to_vec();
            self.rt.update(|s, _| s.last_drag = Some((0, ours)));
            self.rt.drag_files_with(files.to_vec(), Some(at), Mods::default(), both());
            self.rt.frame(1.0 / 60.0);
            self.drag_to(at);
        }

        /// The drag moved to `at`: it takes its new target on the frame after.
        fn drag_to(&mut self, at: (f32, f32)) {
            self.rt.drag_files_to_with(Some(at), Mods::default(), both());
            self.rt.frame(1.0 / 60.0);
            self.rt.frame(1.0 / 60.0);
        }

        fn read<T>(&mut self, f: impl FnOnce(&State) -> T) -> T {
            let mut out = None;
            self.rt.update(|s, _| out = Some(f(s)));
            out.unwrap()
        }

        /// Waits for the transfer the drop started: whether it ended well.
        fn transfer_ends_well(&mut self) -> bool {
            self.read(|s| loop {
                if let Msg::Undo(undo::Answer::Did { result, .. }) = s.inbox.recv_timeout(std::time::Duration::from_secs(10)).expect("the transfer answers") {
                    break result.is_ok();
                }
            })
        }
    }

    /// What a drag from this app's own list offers: a move or a copy.
    fn both() -> rune::DragOperations {
        rune::DragOperations::COPY.with(rune::DragOperation::Move)
    }

    /// The tree's folders take drops of their own, as Explorer's navigation pane does: files
    /// of a pane's list dragged onto a folder of its own tree move there, the row lit while the
    /// drag is on it and the tree still scrolling under it. Where nothing can land (Este
    /// Computador, below the rows) the drag is refused, rather than landing in the pane's folder.
    #[test]
    fn files_dragged_onto_a_tree_folder_go_there() {
        use rune::DragOperation as Op;
        let mut scene = DropScene::new("tree-drop", 0);
        let (a, b) = (scene.a.clone(), scene.b.clone());
        let b_row = scene.tree_row(&b);
        let b_key = tree::NodeId::Local(b.clone()).key();
        let files = vec![a.join("nota.txt")];

        // Over b's row: a move into b, the row lit and not the pane, the tree following the drag.
        let at = scene.on_tree(&b_row);
        scene.start(&files, at);
        assert_eq!(scene.offer(), (Some(Op::Move), Some(("Mover para %1".into(), "b".into()))));
        let seen = scene.read(|s| (s.drop_row.clone(), s.panes[0].drop_over, s.autoscroll.as_ref().map(|d| d.pane)));
        assert_eq!(seen, (Some(DropRow::Tree(0, b_key)), false, Some(0)));
        // Ctrl held over it: a copy, the row still lit.
        scene.rt.drag_files_to_with(Some(at), Mods { ctrl: true, ..Mods::default() }, both());
        scene.rt.frame(1.0 / 60.0);
        scene.rt.frame(1.0 / 60.0);
        assert_eq!(scene.offer().0, Some(Op::Copy));
        assert!(matches!(scene.read(|s| s.drop_row.clone()), Some(DropRow::Tree(0, _))));

        // Este Computador takes nothing: refused, with the reason, and the row isn't lit.
        let computer = scene.on_tree("t:computer");
        scene.drag_to(computer);
        assert_eq!(scene.rt.drop_hovered().as_deref(), Some("t:computer"));
        assert_eq!(scene.offer().0, None);
        let (lit, status) = scene.read(|s| (s.drop_row.clone(), s.status.clone()));
        assert!(lit.is_none() && status.starts_with("Solte numa pasta"), "{lit:?} {status}");
        // Nor below the rows, where the pane's folder doesn't take it either.
        let tree = scene.rect(&ui::tree_key(0));
        scene.drag_to((computer.0, tree[1] + tree[3] - 4.0));
        assert_eq!(scene.rt.drop_hovered().as_deref(), Some("tree-wrap-0"));
        assert_eq!(scene.offer().0, None);

        // Let go over b: the file moves there.
        scene.drag_to(at);
        assert_eq!(scene.offer().0, Some(Op::Move));
        scene.rt.drop_files_with(files.clone(), Some(at), Mods::default(), both(), Some(Op::Move));
        scene.rt.frame(1.0 / 60.0);
        assert!(scene.transfer_ends_well(), "the move ends well");
        assert!(b.join("nota.txt").exists() && !a.join("nota.txt").exists(), "moved");
        assert_eq!(scene.read(|s| (s.drop_row.clone(), s.autoscroll.is_none())), (None, true), "the drag is over");
    }

    /// The mouse wheel turned during a drag scrolls the tree under it. The folder lit before is
    /// unlit, as it's no longer under the pointer; the drag's next move lights and names the one
    /// that is (on Windows the app moves the pointer a point for that). Let go with the pointer
    /// still, the files go to the folder under it, as its own plan says. Windows only: elsewhere
    /// nothing takes the wheel during a drag (see `dragwheel`).
    #[cfg(windows)]
    #[test]
    fn the_wheel_scrolls_the_tree_under_a_drag() {
        use rune::DragOperation as Op;
        let mut scene = DropScene::new("tree-wheel", 60);
        let dados = scene.a.parent().unwrap().to_path_buf();
        let (r10, r13) = (scene.tree_row(&dados.join("Pasta 10")), scene.tree_row(&dados.join("Pasta 13")));
        let at = scene.on_tree(&r10);
        let files = vec![scene.a.join("nota.txt")];
        scene.start(&files, at);
        assert_eq!(scene.offer().1.map(|d| d.1).as_deref(), Some("Pasta 10"));
        let before = scene.rect(&r10)[1];

        // A notch toward the user: three rows down, the pointer held still.
        scene.read(|s| s.outbox.send(Msg::DragWheel { delta: -120 }).unwrap());
        scene.frames();
        assert_eq!(scene.rect(&r10)[1], before - 3.0 * ROW_H, "the tree scrolled three rows");
        assert_eq!(scene.read(|s| s.drop_row.clone()), None, "Pasta 10 isn't lit any more");
        // Let go there: the files go to Pasta 13, under the pointer now.
        scene.rt.drop_files_with(files.clone(), Some(at), Mods::default(), both(), Some(Op::Move));
        // Rune holds a drop on a view that just changed until it's drawn again.
        scene.rt.frame(1.0 / 60.0);
        scene.rt.frame(1.0 / 60.0);
        assert!(scene.transfer_ends_well(), "the move ends well");
        assert!(dados.join("Pasta 13").join("nota.txt").exists(), "moved into Pasta 13");

        // Another drag, scrolled the same way: its next move lights Pasta 16 and names it.
        let files = vec![scene.a.join("outra.txt")];
        scene.frames();
        let at = scene.on_tree(&r13);
        scene.start(&files, at);
        scene.read(|s| s.outbox.send(Msg::DragWheel { delta: -120 }).unwrap());
        scene.frames();
        scene.drag_to(at);
        let key16 = scene.tree_row(&dados.join("Pasta 16")).trim_start_matches("t:").to_string();
        assert_eq!(scene.read(|s| s.drop_row.clone()), Some(DropRow::Tree(0, key16)), "the row under the pointer is lit");
        assert_eq!(scene.offer().1.map(|d| d.1).as_deref(), Some("Pasta 16"), "and named");
        scene.rt.drag_files_leave();
    }

    /// The list's folders take drops too, in every view: files let go on a folder go into it,
    /// lit while the drag is on it; on a file or between the items the drag is the pane's. A
    /// folder being dragged doesn't take its own drag.
    #[test]
    fn files_dragged_onto_a_folder_of_the_list_go_into_it() {
        use rune::DragOperation as Op;
        for mode in [model::ViewMode::Details, model::ViewMode::List, model::ViewMode::MediumIcons] {
            let mut scene = DropScene::new(&format!("list-drop-{mode:?}"), 0);
            let a = scene.a.clone();
            scene.rt.update(|s, _| set_view_mode(s, 0, mode));
            scene.frames();
            let sub = scene.rt.find(&row_key("sub")).unwrap_or_else(|| panic!("{mode:?}: sub not drawn"));
            let files = vec![a.join("nota.txt")];

            scene.start(&files, sub);
            assert_eq!(scene.offer(), (Some(Op::Move), Some(("Mover para %1".into(), "sub".into()))), "{mode:?}");
            assert_eq!(scene.read(|s| s.drop_row.clone()), Some(DropRow::List(0, "sub".into())), "{mode:?}");
            // On a file: the pane's, where these files are already.
            let other = scene.rt.find(&row_key("outra.txt")).unwrap();
            scene.drag_to(other);
            assert_eq!((scene.rt.drop_hovered().as_deref(), scene.offer().0), (Some("pane-0"), None), "{mode:?}");
            assert_eq!(scene.read(|s| s.drop_row.clone()), None, "{mode:?}");

            scene.drag_to(sub);
            scene.rt.drop_files_with(files.clone(), Some(sub), Mods::default(), both(), Some(Op::Move));
            scene.rt.frame(1.0 / 60.0);
            assert!(scene.transfer_ends_well(), "{mode:?}: the move ends well");
            assert!(a.join("sub").join("nota.txt").exists() && !a.join("nota.txt").exists(), "{mode:?}: moved into sub");
            scene.rt.drag_files_leave();
            scene.frames();

            // The folder itself, dragged: its row passes the drag on to the pane.
            let sub = scene.rt.find(&row_key("sub")).unwrap();
            scene.start(&[a.join("sub")], sub);
            assert_eq!(scene.rt.drop_hovered().as_deref(), Some("pane-0"), "{mode:?}");
            assert_eq!(scene.offer().0, None, "{mode:?}");
            scene.rt.drag_files_leave();
        }
    }

    /// A drag of Drive or server items, which Rune's routing doesn't see, lands by the app's
    /// own map of the window: on each folder of the list, in every view, the folder; on a file
    /// or back on the list it came from, nothing; on the tree's folders, the folder; on Este
    /// Computador or below the rows, nowhere. On Windows the drop goes there, as the pointer said.
    #[test]
    fn a_drive_drag_lands_where_the_map_says() {
        for mode in [model::ViewMode::Details, model::ViewMode::List, model::ViewMode::MediumIcons] {
            let mut scene = DropScene::new(&format!("drive-map-{mode:?}"), 0);
            let (a, b) = (scene.a.clone(), scene.b.clone());
            scene.rt.update(|s, _| set_view_mode(s, 0, mode));
            scene.frames();
            let points: Vec<(String, (f32, f32))> = ["sub", "nota.txt", "outra.txt"].iter().map(|id| (id.to_string(), scene.rt.find(&row_key(id)).unwrap())).collect();
            let (b_row, computer) = (scene.on_tree(&scene.tree_row(&b)), scene.on_tree("t:computer"));
            let tree = scene.rect(&ui::tree_key(0));
            let below = (computer.0, tree[1] + tree[3] - 4.0);
            let ids = vec!["nota.txt".to_string()];
            let seen = scene.read(|s| {
                let map = drop_map(s, 0, &ids);
                let rows: Vec<(String, Landing)> = points.iter().map(|(id, at)| (id.clone(), map.at(*at, false))).collect();
                (rows, map.at(b_row, false), map.at(b_row, true), map.at(computer, false), map.at(below, false))
            });
            let into = |to: PathBuf| Landing::Into { pane: 0, to: Location::Local(to), moves: false };
            let (rows, on_b, on_b_ctrl, on_computer, under) = seen;
            assert_eq!(rows, vec![("sub".into(), into(a.join("sub"))), ("nota.txt".into(), Landing::Stay), ("outra.txt".into(), Landing::Stay)], "{mode:?}");
            assert_eq!((on_b, on_b_ctrl), (into(b.clone()), into(b.clone())), "{mode:?}");
            assert!(matches!(on_computer, Landing::Refused(Some(_))), "{mode:?}: {on_computer:?}");
            assert_eq!(under, Landing::Refused(None), "{mode:?}");
            // The folder dragged leaves its own row to the pane: nothing.
            let sub = points[0].1;
            assert_eq!(scene.read(|s| drop_map(s, 0, &["sub".into()]).at(sub, false)), Landing::Stay, "{mode:?}");

            #[cfg(windows)]
            {
                // Two folders on disk aren't one place to it (see `actions::moves_in_place`): copies.
                scene.rt.update(|s, _| drive_drag_ended(s, 0, vec!["outra.txt".into()], dragout::Ended::InApp { at: sub, copy: false }));
                assert!(scene.transfer_ends_well(), "{mode:?}: the copy into sub ends well");
                scene.rt.update(|s, _| drive_drag_ended(s, 0, vec!["outra.txt".into()], dragout::Ended::InApp { at: b_row, copy: false }));
                assert!(scene.transfer_ends_well(), "{mode:?}: the copy into b ends well");
                assert!(a.join("sub").join("outra.txt").exists() && b.join("outra.txt").exists() && a.join("outra.txt").exists(), "{mode:?}: copied");
                let before = scene.read(|s| s.transfers.len());
                scene.rt.update(|s, _| drive_drag_ended(s, 0, vec!["outra.txt".into()], dragout::Ended::InApp { at: computer, copy: false }));
                assert_eq!(scene.read(|s| (s.transfers.len(), s.status.clone())).0, before, "{mode:?}: nothing on Este Computador");
            }
        }
    }

    /// The drop can arrive after the drag's end forgot whose drag it was (`State::last_drag`):
    /// a move the drag reported is still this app's own, the only kind offered one, and moves,
    /// on another pane, a folder of the tree and a folder of the list alike.
    #[test]
    fn a_move_still_moves_when_the_drag_ended_first() {
        use rune::DragOperation as Op;
        // On another pane.
        let root = std::env::temp_dir().join(format!("openexplorer-drop-after-end-{}", std::process::id()));
        let (a, b) = (root.join("a"), root.join("b"));
        std::fs::create_dir_all(&a).unwrap();
        std::fs::create_dir_all(&b).unwrap();
        std::fs::write(a.join("nota.txt"), "oi").unwrap();
        let mut s = init();
        s.panes[0] = Pane::new(Location::Local(a.clone()));
        s.panes[1] = Pane::new(Location::Local(b.clone()));
        let files = vec![a.join("nota.txt")];
        dropped(&mut s, 1, &files, Mods::default(), both(), Some(Op::Move));
        let done = s.inbox.recv_timeout(std::time::Duration::from_secs(10)).expect("the move answers");
        assert!(matches!(done, Msg::Undo(undo::Answer::Did { result: Ok(_), .. })), "the move ends well");
        assert!(b.join("nota.txt").exists() && !a.join("nota.txt").exists(), "moved, not copied");
        let _ = std::fs::remove_dir_all(&root);

        // On a folder of the tree, then on a folder of the list.
        let mut scene = DropScene::new("drop-after-end", 0);
        let (a, b) = (scene.a.clone(), scene.b.clone());
        let to_b = scene.on_tree(&scene.tree_row(&b));
        let to_sub = scene.rt.find(&row_key("sub")).unwrap();
        for (name, at, into) in [("nota.txt", to_b, b.clone()), ("outra.txt", to_sub, a.join("sub"))] {
            let files = vec![a.join(name)];
            scene.start(&files, at);
            scene.rt.update(|s, _| s.last_drag = None);
            scene.rt.drop_files_with(files.clone(), Some(at), Mods::default(), both(), Some(Op::Move));
            scene.rt.frame(1.0 / 60.0);
            scene.rt.frame(1.0 / 60.0);
            assert!(scene.transfer_ends_well(), "{name}: the move ends well");
            assert!(into.join(name).exists() && !a.join(name).exists(), "{name}: moved, not copied");
            scene.frames();
        }
    }

    /// Rows with a bar are taller: a drop near the top of a row below several of them lands
    /// on that row, the one lit, not on the row the old one-height count would find.
    #[test]
    fn a_drop_below_rows_with_bars_lands_on_the_row_under_the_pointer() {
        let mut scene = DropScene::new("meter-rows", 0);
        let disk = scene.a.parent().unwrap().parent().unwrap().to_path_buf();
        let other = |l: &str| if cfg!(windows) { PathBuf::from(format!("{l}:\\")) } else { PathBuf::from(format!("/mnt/{l}")) };
        scene.rt.update(|s, _| {
            s.local_drives = vec![(disk.clone(), model::DriveKind::Fixed), (other("Q"), model::DriveKind::Fixed), (other("R"), model::DriveKind::Fixed), (other("S"), model::DriveKind::Fixed)];
            s.tree.version += 1;
        });
        scene.frames();
        let target = format!("t:{}", tree::NodeId::Mock(Vec::new()).key());
        assert!(scene.read(|s| tree::lines(s, 0)).iter().filter(|l| l.height() > ROW_H).count() >= 4, "bar rows above the target");
        let (r, tree_r) = (scene.rect(&target), scene.rect(&ui::tree_key(0)));
        let ids = vec!["nota.txt".to_string()];
        let map = scene.read(|s| drop_map(s, 0, &ids));
        // The simulated drive refuses a drop with its own words: the drop reached it.
        let its_refusal = t!("actions.the_simulated_drive_is_only");
        for dy in [2.0f32, r[3] / 2.0, r[3] - 2.0] {
            let at = (tree_r[0] + tree_r[2] / 2.0, r[1] + dy);
            let landing = format!("{:?}", map.at(at, false));
            assert!(landing.contains(its_refusal), "{dy} points into the row: {landing}");
            let row = scene.read(|s| row_at(s, 0, at));
            assert!(matches!(&row, Some(DropRow::Tree(0, k)) if format!("t:{k}") == target), "{dy} points into the row: {row:?}");
        }
    }

    /// A drag of Drive or server items tells the app where it goes over the window: the wheel
    /// then scrolls the tree under it, as for a drag of files, and the pointer and the drop
    /// follow the folder that comes under it, from the map made as the drag started. Off the
    /// window, or once it ends, nothing scrolls.
    #[cfg(windows)]
    #[test]
    fn the_wheel_scrolls_under_a_drive_drag() {
        let mut scene = DropScene::new("drive-wheel", 60);
        let dados = scene.a.parent().unwrap().to_path_buf();
        let at = scene.on_tree(&scene.tree_row(&dados.join("Pasta 10")));
        let ids = vec!["nota.txt".to_string()];
        let map = scene.read(|s| drop_map(s, 0, &ids));
        let into = |n: &str| Landing::Into { pane: 0, to: Location::Local(dados.join(n)), moves: false };
        assert_eq!(map.at(at, false), into("Pasta 10"));

        scene.read(|s| s.outbox.send(Msg::DriveDragAt { at: Some(at) }).unwrap());
        scene.frames();
        assert_eq!(scene.read(|s| s.autoscroll.as_ref().map(|d| (d.pane, d.at))), Some((0, at)), "the drag is heard");
        scene.read(|s| s.outbox.send(Msg::DragWheel { delta: -120 }).unwrap());
        scene.frames();
        assert_eq!(map.at(at, false), into("Pasta 13"), "three rows on, under the pointer");

        scene.read(|s| s.outbox.send(Msg::DriveDragAt { at: None }).unwrap());
        scene.frames();
        assert!(scene.read(|s| s.autoscroll.is_none()), "off the window");
        scene.read(|s| s.outbox.send(Msg::DriveDragAt { at: Some(at) }).unwrap());
        scene.frames();
        scene.rt.update(|s, _| drive_drag_ended(s, 0, ids.clone(), dragout::Ended::Cancelled));
        assert!(scene.read(|s| s.autoscroll.is_none()), "ended");
    }

    /// The map a drag of Drive or server items reads is made again once a pane shows something
    /// else during the drag: a folder that arrives in the list takes the drop and says so.
    #[test]
    fn a_drive_drag_map_follows_what_the_panes_show() {
        let mut scene = DropScene::new("drive-map-live", 0);
        let a = scene.a.clone();
        scene.rt.update(|s, _| {
            *s.drive_map.borrow_mut() = Some(DriveMap { from: 0, ids: vec!["nota.txt".into()], shown: shown_key(s), map: drop_map(s, 0, &["nota.txt".into()]) });
        });
        std::fs::create_dir_all(a.join("nova")).unwrap();
        scene.rt.update(|s, _| load(s, 0));
        for _ in 0..100 {
            scene.frames();
            if scene.rt.find(&row_key("nova")).is_some() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        let at = scene.rt.find(&row_key("nova")).expect("the new folder is listed");
        let landing = scene.read(|s| s.drive_map.borrow().as_ref().map(|d| d.map.at(at, false)));
        assert_eq!(landing, Some(Landing::Into { pane: 0, to: Location::Local(a.join("nova")), moves: false }));
    }

    /// A drop that does nothing after the drag's end said the files moved takes those words
    /// back: nothing moved.
    #[test]
    fn a_refused_drop_takes_back_what_the_drag_end_said() {
        let mut s = init();
        s.status = t!("common.drag_ended_moved").into();
        dropped_into(&mut s, 0, Location::Computer, &[PathBuf::from("nota.txt")], DropPlan::Refuse(None));
        assert_eq!(s.status, "");
        s.status = "Outra coisa".into();
        dropped_into(&mut s, 0, Location::Computer, &[PathBuf::from("nota.txt")], DropPlan::Refuse(None));
        assert_eq!(s.status, "Outra coisa", "anything else stays");
    }

    /// Files dragged out of a pane are looked for a while; once one is gone (Explorer moved it,
    /// saying nothing moved) the pane is read again, and after a while they aren't looked for.
    #[test]
    fn a_pane_rereads_once_its_dragged_files_are_gone() {
        let mut s = init();
        let mut tx = Tx::default();
        let here = std::env::temp_dir().join(format!("openexplorer-drag-left-{}", std::process::id()));
        std::fs::write(&here, "oi").unwrap();
        s.drag_left = Some((1, vec![here.clone()], 10.0));
        assert!(!dragged_away(&mut s, 1.0, &mut tx), "still there");
        assert!(s.drag_left.is_some());
        std::fs::remove_file(&here).unwrap();
        assert!(dragged_away(&mut s, 2.0, &mut tx), "gone: read again");
        assert!(s.drag_left.is_none() && s.status.contains("movido"), "{}", s.status);
        s.drag_left = Some((1, vec![std::env::temp_dir()], 10.0));
        assert!(!dragged_away(&mut s, 11.0, &mut tx));
        assert!(s.drag_left.is_none(), "given up after a while");
    }

    /// This app's own files let go on another pane on the same disk move, and both folders
    /// are read again.
    #[test]
    fn a_dropped_move_moves_the_files() {
        let root = std::env::temp_dir().join(format!("openexplorer-drop-move-{}", std::process::id()));
        let (a, b) = (root.join("a"), root.join("b"));
        std::fs::create_dir_all(&a).unwrap();
        std::fs::create_dir_all(&b).unwrap();
        std::fs::write(a.join("nota.txt"), "oi").unwrap();
        let mut s = init();
        s.panes[0] = Pane::new(Location::Local(a.clone()));
        s.panes[1] = Pane::new(Location::Local(b.clone()));
        let files = vec![a.join("nota.txt")];
        s.last_drag = Some((0, files.clone()));
        dropped(&mut s, 1, &files, Mods::default(), rune::DragOperations::COPY.with(rune::DragOperation::Move), Some(rune::DragOperation::Move));
        assert!(s.last_drag.is_none(), "the drag is over");
        let done = s.inbox.recv_timeout(std::time::Duration::from_secs(10)).expect("the move answers");
        assert!(matches!(done, Msg::Undo(undo::Answer::Did { result: Ok(_), .. })), "the move ends well");
        assert_eq!(std::fs::read_to_string(b.join("nota.txt")).unwrap(), "oi");
        assert!(!a.join("nota.txt").exists(), "a move takes the original");
        let [t] = s.transfers.as_slice() else { panic!("one transfer: {}", s.transfers.len()) };
        assert_eq!(t.op, transfers::Op::Move);
        let _ = std::fs::remove_dir_all(&root);
    }

    /// A drag of Drive or server items let go over another pane lands in the pane under it, and
    /// nowhere over a pane the layout doesn't show, the "+" picker or Procurar pasta's window.
    /// Two folders on disk aren't one place to it (see `actions::moves_in_place`): a copy.
    #[cfg(windows)]
    #[test]
    fn a_drive_drag_lands_in_the_pane_under_it() {
        let root = std::env::temp_dir().join(format!("openexplorer-drive-drag-{}", std::process::id()));
        let (a, b) = (root.join("a"), root.join("b"));
        std::fs::create_dir_all(&a).unwrap();
        std::fs::create_dir_all(&b).unwrap();
        std::fs::write(a.join("nota.txt"), "oi").unwrap();
        let mut s = init();
        s.settings.pane_layout = settings::PaneLayout::One;
        s.panes[0] = Pane::new(Location::Local(a.clone()));
        s.panes[1] = Pane::new(Location::Local(b.clone()));
        for p in &mut s.panes {
            p.load_now(&s.mock, s.settings.show_hidden);
        }
        s.pane_rects[0] = [0.0, 0.0, 800.0, 1000.0];
        s.pane_rects[1] = [800.0, 0.0, 800.0, 1000.0];
        let over_right = |copy| dragout::Ended::InApp { at: (1200.0, 500.0), copy };
        let ended_well = |s: &State| loop {
            if let Msg::Undo(undo::Answer::Did { result, .. }) = s.inbox.recv_timeout(std::time::Duration::from_secs(10)).expect("the transfer answers") {
                break result.is_ok();
            }
        };

        // One pane shown: the right one's old place takes nothing.
        drive_drag_ended(&mut s, 0, vec!["nota.txt".into()], over_right(false));
        assert!(s.transfers.is_empty() && a.join("nota.txt").exists());

        // Nor a pane on the "+" picker, nor a drag in Procurar pasta's window.
        s.settings.pane_layout = settings::PaneLayout::Two;
        tabs::open_picker(&mut s, 1);
        drive_drag_ended(&mut s, 0, vec!["nota.txt".into()], over_right(false));
        tabs::cancel_picker(&mut s, 1);
        s.panes[PICKER_PANE] = Pane::new(Location::Local(a.clone()));
        s.panes[PICKER_PANE].load_now(&s.mock, s.settings.show_hidden);
        drive_drag_ended(&mut s, PICKER_PANE, vec!["nota.txt".into()], over_right(false));
        assert!(s.transfers.is_empty() && a.join("nota.txt").exists());
        assert_eq!(s.panes[1].loc, Location::Local(b.clone()), "back from the picker");

        drive_drag_ended(&mut s, 0, vec!["nota.txt".into()], over_right(false));
        assert!(ended_well(&s), "the copy ends well");
        assert!(b.join("nota.txt").exists() && a.join("nota.txt").exists(), "copied");
        assert_eq!(s.active, 1);
        let ops: Vec<_> = s.transfers.iter().map(|t| t.op).collect();
        assert_eq!(ops, [transfers::Op::Copy]);
        let _ = std::fs::remove_dir_all(&root);
    }

    /// A Drive or server folder dragged onto its own row of the tree, or a row under it, stays:
    /// a folder doesn't go into itself. Its siblings, and a name that only starts the same, do.
    #[test]
    fn a_dragged_folder_doesnt_go_into_itself() {
        let folder = |id: &str, name: &str| Entry {
            id: id.into(),
            name: name.into(),
            is_dir: true,
            size: None,
            modified: None,
            target: None,
            mime: None,
            md5: None,
            starred: false,
            drive_origin: None,
        };
        let mut s = init();
        let drive = |path: &[(&str, &str)]| Location::Drive { email: "voce@gmail.com".into(), space: Space::MyDrive, path: path.iter().map(|(i, n)| (i.to_string(), n.to_string())).collect() };
        s.panes[0] = Pane::new(drive(&[]));
        s.panes[0].set_entries(Ok(vec![folder("x", "Fotos"), folder("w", "Música")]));
        let ids = std::collections::HashSet::from(["x"]);
        assert!(into_itself(&s, 0, &ids, &drive(&[("x", "Fotos")])));
        assert!(into_itself(&s, 0, &ids, &drive(&[("x", "Fotos"), ("y", "2024")])));
        assert!(!into_itself(&s, 0, &ids, &drive(&[("w", "Música")])));

        let server = openexplorer_remote::Server {
            id: "nas".into(),
            name: "NAS".into(),
            protocol: openexplorer_remote::Protocol::Dav,
            brand: None,
            host: "127.0.0.1".into(),
            port: 28095,
            user: String::new(),
            root: "/".into(),
            key: None,
            host_key: None,
            cert: None,
            connections: 4,
            implicit: false,
            base_id: String::new(), base_path: Vec::new(), base: None,
        };
        let at = |path: &[&str]| Location::Server { server: Box::new(server.clone()), path: path.iter().map(|p| p.to_string()).collect(), find: None };
        s.panes[0] = Pane::new(at(&["Casa"]));
        s.panes[0].set_entries(Ok(vec![folder("Fotos", "Fotos")]));
        let ids = std::collections::HashSet::from(["Fotos"]);
        assert!(into_itself(&s, 0, &ids, &at(&["Casa", "Fotos", "2024"])));
        assert!(!into_itself(&s, 0, &ids, &at(&["Casa", "Fotos antigas"])));
        assert!(!into_itself(&s, 0, &ids, &at(&["Casa"])));
    }

    /// The mouse's side buttons step through a pane's history as Voltar and Avançar do; the
    /// wheel's press is left alone.
    #[test]
    fn side_buttons_go_back_and_forward() {
        let mut s = init();
        let start = s.panes[1].loc.clone();
        let there = Location::Mock(vec!["Documentos".into()]);
        navigate(&mut s, 1, there.clone());
        s.active = 0;
        assert!(side_button(&mut s, 1, rune::PointerButton::Back));
        assert_eq!((&s.panes[1].loc, s.active), (&start, 1));
        assert!(side_button(&mut s, 1, rune::PointerButton::Forward));
        assert_eq!(s.panes[1].loc, there);
        assert!(!side_button(&mut s, 1, rune::PointerButton::Middle));
        assert_eq!(s.panes[1].loc, there);
        // Over the transfer queue or the toolbar: the active pane; not while Contas shows.
        s.main_tab = MainTab::Accounts;
        assert!(!side_button_in_window(&mut s, rune::PointerButton::Back));
        s.main_tab = MainTab::Explore;
        assert!(side_button_in_window(&mut s, rune::PointerButton::Back));
        assert_eq!(s.panes[1].loc, start);
        // The keyboard's own Voltar and Avançar keys do the same.
        let mut tx = Tx::default();
        assert!(key(&mut s, 1, &KeyEvent { key: Key::BrowserForward, mods: Mods::default() }, &mut tx));
        assert_eq!(s.panes[1].loc, there);
        assert!(browser_key_in_window(&mut s, &Key::BrowserBack, &tx));
        assert_eq!(s.panes[1].loc, start);
        assert!(!browser_key_in_window(&mut s, &Key::Escape, &tx));
    }

    /// Alt+F4 is the window's close, not F4's address edit: Rune hands the keys to the pane
    /// before it closes the window.
    #[test]
    fn alt_f4_is_left_to_the_window() {
        let mut s = init();
        let mut tx = Tx::default();
        let alt_f4 = KeyEvent { key: Key::Function(4), mods: Mods { alt: true, ..Mods::default() } };
        assert!(!key(&mut s, 0, &alt_f4, &mut tx), "the pane took Alt+F4");
    }

    /// Ctrl+T in file explorer mode opens a new tab on the folder in view, the old tab kept on
    /// it too; in the standard mode, and from a search, it opens the "+" picker.
    #[test]
    fn ctrl_t_in_explorer_mode_opens_the_folder_in_view() {
        let mut s = init();
        let ctrl_t = KeyEvent { key: Key::Command('t'), mods: Mods { ctrl: true, ..Mods::default() } };
        let mut tx = Tx::default();
        let downloads = Location::Mock(vec!["Downloads".into()]);
        navigate(&mut s, 0, downloads.clone());
        let (before, was) = (s.tabs[0].items.len(), s.tabs[0].active.expect("a tab"));
        assert!(key(&mut s, 0, &ctrl_t, &mut tx));
        assert!(s.tabs[0].is_picker(), "the standard mode asks where to go");
        tabs::cancel_picker(&mut s, 0);
        assert_eq!(s.panes[0].loc, downloads);

        s.settings.explorer_mode = true;
        assert!(key(&mut s, 0, &ctrl_t, &mut tx));
        assert!(!s.tabs[0].is_picker());
        assert_eq!((s.tabs[0].items.len(), s.tabs[0].active), (before + 1, Some(before)));
        assert_eq!(s.panes[0].loc, downloads);
        assert_eq!(s.tabs[0].items[was].pane.as_ref().map(|p| &p.loc), Some(&downloads));

        // A search's results are no folder to open again: the picker asks.
        s.panes[0].loc = Location::Found(Box::new(model::Found { text: "x".into(), within: None, place: String::new() }));
        assert!(key(&mut s, 0, &ctrl_t, &mut tx));
        assert!(s.tabs[0].is_picker());
        assert_eq!(s.tabs[0].items.len(), before + 1);
        // On the picker it stays the picker, adding no tab.
        assert!(key(&mut s, 0, &ctrl_t, &mut tx));
        assert!(s.tabs[0].is_picker());
        assert_eq!(s.tabs[0].items.len(), before + 1);

        // A search across every Drive account asks too.
        tabs::cancel_picker(&mut s, 0);
        s.panes[0].loc = Location::DriveSearch(Box::new(model::DriveSearch { text: "fotos".into() }));
        assert!(key(&mut s, 0, &ctrl_t, &mut tx));
        assert!(s.tabs[0].is_picker());

        // A Drive search asks too, but a folder opened from its results opens again.
        let found = |path: Vec<(String, String)>| Location::Drive {
            email: "a@b.c".into(),
            space: Space::Search(Box::new(model::Search { text: "fotos".into(), within: openexplorer_gdrive::search::Within::Everything, place: actions::all_of_drive() })),
            path,
        };
        tabs::cancel_picker(&mut s, 0);
        s.panes[0].loc = found(Vec::new());
        assert!(key(&mut s, 0, &ctrl_t, &mut tx));
        assert!(s.tabs[0].is_picker());
        tabs::cancel_picker(&mut s, 0);
        let folder = found(vec![("id1".into(), "Fotos 2024".into())]);
        s.panes[0].loc = folder.clone();
        assert!(key(&mut s, 0, &ctrl_t, &mut tx));
        assert!(!s.tabs[0].is_picker());
        assert_eq!((s.tabs[0].items.len(), &s.panes[0].loc), (before + 2, &folder));
    }

    #[test]
    fn accounts_hub_lists_filters_opens_panes_and_removes() {
        let mut s = init();
        s.accounts = vec![StoredAccount { email: "ana@gmail.com".into(), name: "Ana Souza".into(), client_id: String::new() }];
        s.quotas.insert(
            "ana@gmail.com".into(),
            Some(Quota { limit: Some(15_000_000_000), usage: 5_000_000_000, in_drive: 4_000_000_000, in_trash: 0 }),
        );
        let sftp = openexplorer_remote::Server {
            id: "s1".into(),
            name: "NAS Escritório".into(),
            protocol: openexplorer_remote::Protocol::Sftp,
            brand: None,
            host: "10.0.0.5".into(),
            port: 22,
            user: "ana".into(),
            root: "/dados".into(),
            key: None,
            host_key: None,
            cert: None,
            connections: 4,
            implicit: false,
            base_id: String::new(), base_path: Vec::new(), base: None,
        };
        s.servers.list = vec![sftp];
        set_main_tab(&mut s, MainTab::Accounts);

        let cards = ui::hub_cards(&s);
        assert_eq!(cards.len(), 2);
        assert_eq!(cards[0].drive_name, "GoogleDrive");
        assert_eq!(cards[0].user_name.as_deref(), Some("Ana Souza"));
        assert_eq!(cards[0].email_or_addr, "ana@gmail.com");
        assert!(matches!(cards[0].quota, ui::HubQuota::Known { total: 15_000_000_000, free: 10_000_000_000, .. }));
        assert!(cards[0].matches_search("souza"));
        assert!(!cards[0].matches_search("10.0.0.5"));

        assert_eq!(cards[1].drive_name, "SFTP");
        assert_eq!(cards[1].user_name.as_deref(), Some("NAS Escritório"));
        assert_eq!(cards[1].email_or_addr, "ana@10.0.0.5");
        assert!(cards[1].edit_id.is_some());

        // Opening in left pane switches back to Explorar and navigates pane 0.
        open_account_in_pane(&mut s, 0, cards[0].open_loc.clone());
        assert_eq!(s.main_tab, MainTab::Explore);
        assert_eq!(s.active, 0);
        assert_eq!(s.panes[0].loc, Location::drive("ana@gmail.com", Space::MyDrive));
    }

    /// What one window turn costs in the move of the shared state: Rune runs a turn for every
    /// event-loop callback of each window (events, wakes, every frame of an animation).
    #[test]
    #[ignore = "benchmark: cargo test --release -p openexplorer turn_swap_cost -- --ignored --nocapture"]
    fn turn_swap_cost() {
        let (mut main_win, mut account_win) = (init(), State::placeholder());
        let rounds = 500;
        let started = std::time::Instant::now();
        for _ in 0..rounds {
            leave_turn(&mut main_win);
            enter_turn(&mut account_win);
            leave_turn(&mut account_win);
            enter_turn(&mut main_win);
        }
        let per_turn = started.elapsed().as_secs_f64() * 1e6 / f64::from(2 * rounds);
        println!("one turn (enter + leave): {per_turn:.2} µs");
        assert!(!main_win.is_placeholder && account_win.is_placeholder);
    }

    /// F2, then a click on another row: the rename ends (the name kept as it was) and the click
    /// selects, so the keys aren't left with a field no one is typing in. Before, the rename
    /// stayed open and both panes' arrows went to it.
    #[test]
    fn a_click_on_another_row_ends_a_rename() {
        let mut s = init();
        s.panes[0].go(Location::Mock(Vec::new()));
        s.panes[0].set_entries(Ok(MockDrive::new().list(&[])));
        let ids: Vec<String> = s.panes[0].entries.iter().map(|e| e.id.clone()).collect();
        let (a, b) = (&ids[0], &ids[1]);
        let item = s.panes[0].entry(a).cloned().unwrap();
        s.name_edit = actions::name_field(&item);
        s.renaming = Some((0, item));
        click(&mut s, 0, b, Mods::default());
        assert!(s.renaming.is_none());
        assert_eq!(s.panes[0].selected.iter().collect::<Vec<_>>(), [b]);
        // A name that can't be taken keeps the field, and the click waits.
        let item = s.panes[0].entry(a).cloned().unwrap();
        s.name_edit = rune::TextEdit::new("");
        s.renaming = Some((0, item));
        click(&mut s, 0, a, Mods::default());
        assert!(s.renaming.is_some());
        assert_eq!(s.panes[0].selected.iter().collect::<Vec<_>>(), [b]);
        assert!(rename_focused("rename-input") && !rename_focused("pane-0"));
    }

    /// A name on Windows' own disks holds 255 UTF-16 units, as Windows counts: a pasted name of
    /// emoji is cut to fit at a whole emoji, and typing past it adds nothing.
    #[cfg(windows)]
    #[test]
    fn a_name_here_holds_what_windows_takes() {
        struct Field {
            edit: rune::TextEdit,
        }
        fn view(s: &Field, _: &mut rune::Cx<Field>) -> rune::El {
            let field = rune::text_input(&s.edit, rune_kit::Kit::neutral(false).ty.ui_compact);
            ui::name_limit(field, &Location::Local(PathBuf::from("C:\\"))).single_line().key("name").on_edit(|s: &mut Field| &mut s.edit).autofocus()
        }
        let mut edit = rune::TextEdit::new("");
        edit.focused = true;
        let mut rt = rune::Runtime::new(Field { edit }, view, (400.0, 60.0), rune::Env::new(false, 1.0));
        rt.frame(0.0);
        rt.paste("\u{1F600}".repeat(130));
        rt.frame(0.0);
        let name = rt.state.edit.text.clone();
        assert_eq!(name.encode_utf16().count(), 254, "127 whole emoji, the 128th doesn't fit: {} chars", name.chars().count());
        assert!(name.chars().all(|c| c == '\u{1F600}'));
        rt.key(KeyEvent::from(Key::Text("a".into())));
        rt.frame(0.0);
        assert_eq!(rt.state.edit.text.encode_utf16().count(), 255, "one unit is still free");
        rt.key(KeyEvent::from(Key::Text("b".into())));
        rt.frame(0.0);
        assert!(rt.state.edit.text.ends_with('a') && rt.state.edit.text.encode_utf16().count() == 255);
    }

    /// Rune gets the command line as given (so --snap and --script still work), and on Windows
    /// always-shown scroll bars unless the command line picks its own.
    #[test]
    fn rune_gets_the_command_line_and_shown_scroll_bars() {
        let args = |given: &[&str]| rune_args(given.iter().map(|a| a.to_string()));
        let shown: &[&str] = if cfg!(windows) { &["--scroll-bars", "always"] } else { &[] };
        assert_eq!(args(&["--snap", "a.png"]), [&["--snap", "a.png"][..], shown].concat());
        assert_eq!(args(&["--scroll-bars", "when-scrolling"]), ["--scroll-bars", "when-scrolling"]);
    }

    fn entries(from: usize, n: usize) -> Vec<Entry> {
        (from..from + n).map(|i| Entry { id: format!("f{i}"), name: format!("arquivo {i}"), is_dir: false, size: Some(1), modified: None, target: None, mime: None, md5: None, starred: false, drive_origin: None }).collect()
    }

    /// The median of 9 runs of `per_run` calls to `step`, in µs per call, and the best.
    fn bench_runs(per_run: usize, mut step: impl FnMut()) -> (f64, f64) {
        for _ in 0..per_run / 4 {
            step();
        }
        let mut runs = Vec::new();
        for _ in 0..9 {
            let started = std::time::Instant::now();
            for _ in 0..per_run {
                step();
            }
            runs.push(started.elapsed().as_secs_f64() * 1e6 / per_run as f64);
        }
        runs.sort_by(f64::total_cmp);
        (runs[0], runs[4])
    }

    /// What List view costs the window while transfers run: both panes in List on a folder of
    /// 1 999 items (just under the count past which List goes virtual), 40 downloads advancing,
    /// each tick through `poll`, the view and a frame (no GPU). Run it with
    /// `cargo test --release -p openexplorer -- --ignored --nocapture list_view_progress_cost`.
    #[test]
    #[ignore = "benchmark"]
    fn list_view_progress_cost() {
        use std::sync::atomic::Ordering::Relaxed;
        let mut s = init();
        for p in 0..2 {
            s.panes[p].set_entries(Ok(entries(0, 1999)));
            s.panes[p].view_mode = model::ViewMode::List;
        }
        let end = |i: usize| transfers::End::local(std::path::Path::new(&format!(r"C:\Dados\Arquivo {i}.bin")));
        let batch = transfers::queue(&mut s.transfers, None, transfers::Op::Download, (0..40).map(|i| (end(i), end(i))));
        for t in &s.transfers {
            t.progress.size(1 << 34);
            t.progress.begin();
        }
        let rows: Vec<_> = s.transfers.iter().map(|t| t.progress.clone()).collect();
        let mut rt = rune::Runtime::new(s, ui::view, (1600.0, 1000.0), rune::Env::new(false, 1.0));
        let mut now = 0.0;
        let (best, median) = bench_runs(100, || {
            for p in &rows {
                p.bytes.fetch_add(3 << 20, Relaxed);
            }
            now += 0.1;
            rt.update_if(|s, tx| poll(s, now, tx));
            rt.frame(0.1);
        });
        println!("List view tick: {best:.0} µs best, {median:.0} µs median of 9 runs of 100");
        drop(batch);
    }

    /// In List's columns the wheel scrolls sideways: down goes right, notches in quick succession
    /// add up, and up comes back; switched to List from Details, and in the next folder opened.
    #[test]
    fn the_wheel_scrolls_list_columns_sideways() {
        let mut s = init();
        s.cache = cache::Cache::memory_only();
        s.panes[0].set_entries(Ok(entries(0, 1500)));
        let scroll = s.views[0].scroll.clone();
        let mut rt = rune::Runtime::new(s, ui::view, (1600.0, 1000.0), rune::Env::new(false, 1.0));
        let frames = |rt: &mut rune::Runtime<State>, n: usize| {
            for _ in 0..n {
                rt.frame(1.0 / 60.0);
            }
        };
        frames(&mut rt, 6);
        assert!(scroll.get().max_y > 1000.0, "Details scrolls up and down: {:?}", scroll.get());
        rt.update(|s, _| s.panes[0].view_mode = model::ViewMode::List);
        frames(&mut rt, 6);
        let mut rect = [0.0; 4];
        rt.update(|s, _| rect = s.views[0].rect);
        let (x, y) = (rect[0] + rect[2] / 2.0, rect[1] + rect[3] / 2.0);
        let notch = |rt: &mut rune::Runtime<State>, dy: f32| rt.wheel_event(rune::WheelEvent::new(0.0, dy).at(x, y).notch(true));
        for folder in [1500, 900] {
            let at = scroll.get();
            assert!(at.max_x > 1000.0 && at.max_y == 0.0, "the columns run past the pane: {at:?}");
            notch(&mut rt, -100.0);
            frames(&mut rt, 1);
            notch(&mut rt, -100.0);
            frames(&mut rt, 60);
            let moved = scroll.get().x - at.x;
            assert!((moved - 200.0).abs() < 1.0, "{folder} items: two notches down moved {moved} sideways");
            notch(&mut rt, 100.0);
            frames(&mut rt, 60);
            let back = scroll.get().x - at.x;
            assert!((back - 100.0).abs() < 1.0, "{folder} items: a notch up came back to {back}");
            // A trackpad's points move it at once, each adding up.
            for _ in 0..3 {
                rt.wheel_event(rune::WheelEvent::new(0.0, -10.0).at(x, y).precise(true));
            }
            frames(&mut rt, 1);
            let swiped = scroll.get().x - at.x;
            assert!((swiped - 130.0).abs() < 1.0, "{folder} items: a swipe of 30 points down went to {swiped}");
            // A swipe mostly down, with a little sideways in it, as a trackpad's is.
            rt.wheel_event(rune::WheelEvent::new(0.3, -12.0).at(x, y).precise(true));
            frames(&mut rt, 1);
            let slanted = scroll.get().x - at.x;
            assert!((slanted - 142.0).abs() < 1.0, "{folder} items: a slanted swipe of 12 points down went to {slanted}");
            assert_eq!(scroll.get().y, 0.0);
            // Windows set to scroll a screen at a time: a notch is a page of the columns, not
            // the list's height turned sideways.
            let before = scroll.get();
            let mut page = rune::WheelEvent::new(0.0, -0.875 * before.h).at(x, y).notch(true);
            page.page = true;
            page.ticks = Some(-1.0);
            rt.wheel_event(page);
            frames(&mut rt, 60);
            let paged = scroll.get().x - before.x;
            // The width the notch is measured against is the pane's, not the list's height.
            assert!(before.w <= rect[2] && before.w > rect[2] - 40.0 && (before.w - before.h).abs() > 100.0, "the view {before:?}, the pane {rect:?}");
            assert!((paged - 0.875 * before.w).abs() < 1.0, "{folder} items: a page notch went {paged}, the view {before:?}");
            // Up comes back by as much, and two pages' notches at once go twice as far.
            let page_notch = |rt: &mut rune::Runtime<State>, ticks: f32| {
                let mut e = rune::WheelEvent::new(0.0, ticks * 0.875 * before.h).at(x, y).notch(true);
                e.page = true;
                e.ticks = Some(ticks);
                rt.wheel_event(e);
            };
            page_notch(&mut rt, 1.0);
            frames(&mut rt, 60);
            assert!((scroll.get().x - before.x).abs() < 1.0, "{folder} items: a page notch up came back to {}", scroll.get().x);
            page_notch(&mut rt, -2.0);
            frames(&mut rt, 60);
            let twice = scroll.get().x - before.x;
            assert!((twice - 2.0 * 0.875 * before.w).abs() < 1.0, "{folder} items: two pages went {twice}");
            // Another folder, scrolled back to its start as a new one is.
            rt.update(|s, tx| {
                s.panes[0].set_entries(Ok(entries(0, 900)));
                tx.scroll_to_instant(ui::list_key(0), 0.0, 0.0);
            });
            frames(&mut rt, 6);
        }
    }

    /// A right-click elsewhere while the context menu is open, or still fading, opens a menu
    /// right at that spot, while the old one fades where it was: never the same menu brought back
    /// and slid across, nor, on the same spot, faded out and back in.
    #[test]
    fn a_menu_opened_elsewhere_starts_there() {
        let mut s = init();
        s.cache = cache::Cache::memory_only();
        s.panes[1].set_entries(Ok(entries(0, 60)));
        let mut rt = rune::Runtime::new(s, ui::view, (1600.0, 1000.0), rune::Env::new(false, 1.0));
        let frames = |rt: &mut rune::Runtime<State>, n: usize| {
            for _ in 0..n {
                rt.frame(1.0 / 60.0);
            }
        };
        frames(&mut rt, 4);
        let mut rect = [0.0; 4];
        rt.update(|s, _| rect = s.views[1].rect);
        // Each menu: whether it's fading out, its rect, and how much it shows.
        let menus = |rt: &mut rune::Runtime<State>| -> Vec<(bool, [f32; 4], f32)> {
            rt.elements().into_iter().filter(|e| e.role == "menu" && e.key.as_deref().is_some_and(|k| k.starts_with("menu-"))).map(|e| (e.exiting, e.rect, e.opacity)).collect()
        };
        // Opened at `p`: its corner there, or its bottom where it turns up for want of room.
        let opened_at = |r: [f32; 4], p: [f32; 2]| (r[0] - p[0]).abs() < 0.5 && ((r[1] - p[1]).abs() < 0.5 || (r[1] + r[3] - p[1]).abs() < 0.5);
        // A press held for a tenth of a second, as a hand does. Where a press outside a menu only
        // closes it (not Windows), a second one opens the next.
        let click = |rt: &mut rune::Runtime<State>, [x, y]: [f32; 2]| {
            for _ in 0..2 {
                rt.pointer_move(x, y);
                rt.secondary_down(x, y);
                frames(rt, 6);
                rt.secondary_up(x, y);
                frames(rt, 1);
                if menus(rt).iter().any(|m| !m.0) {
                    break;
                }
            }
        };
        // Near the bottom, the menu turns up: its point is outside it, to right-click again.
        let (a, b, c) = ([rect[0] + 300.0, rect[1] + 400.0], [rect[0] + 100.0, rect[1] + 100.0], [rect[0] + 200.0, rect[1] + rect[3] - 60.0]);
        click(&mut rt, a);
        frames(&mut rt, 6);
        assert!(matches!(menus(&mut rt)[..], [(false, r, 1.0)] if opened_at(r, a)));
        for (old, new) in [(a, b), (b, c), (c, c)] {
            click(&mut rt, new);
            for f in 0..12 {
                let shown = menus(&mut rt);
                assert_eq!(shown.iter().filter(|m| !m.0).count(), 1, "{new:?}, frame {f}: {shown:?}");
                for (exiting, at, opacity) in shown {
                    let want = if exiting { old } else { new };
                    assert!(opened_at(at, want), "{new:?}, frame {f}: a menu at {at:?}, exiting {exiting}, belongs at {want:?}");
                    assert!(exiting || opacity > 0.99, "{new:?}, frame {f}: the new menu shows {opacity}");
                }
                frames(&mut rt, 1);
            }
        }
        // Once the old one is gone, Esc closes the new one, the focus back on the pane.
        frames(&mut rt, 30);
        let focus = |rt: &mut rune::Runtime<State>| {
            let (mut open, mut on) = (false, None);
            rt.update(|s, tx| (open, on) = (s.menu.is_some(), tx.focused().map(str::to_string)));
            (open, on)
        };
        assert!(focus(&mut rt).0);
        rt.key(KeyEvent { key: Key::Escape, mods: Mods::default() });
        frames(&mut rt, 2);
        assert_eq!(focus(&mut rt), (false, Some(pane_key(1))));
        assert!(menus(&mut rt).iter().all(|m| m.0));
    }

    /// A tree's keyboard ring comes on when the tree takes focus, stays while another window is in
    /// front, and goes when focus moves on inside the window.
    #[test]
    fn the_tree_ring_follows_focus_not_the_window() {
        let mut rt = rune::Runtime::new(init(), ui::view, (1600.0, 1000.0), rune::Env::new(false, 1.0));
        let frames = |rt: &mut rune::Runtime<State>| {
            for _ in 0..3 {
                rt.frame(1.0 / 60.0);
            }
        };
        frames(&mut rt);
        let ring = |rt: &mut rune::Runtime<State>| {
            let mut on = false;
            rt.update(|s, _| on = s.tree.focused[0]);
            on
        };
        assert!(!ring(&mut rt));
        rt.update(|_, tx| tx.focus(ui::tree_key(0), true));
        frames(&mut rt);
        assert!(ring(&mut rt), "focus came to the tree");
        rt.window_focus(false);
        frames(&mut rt);
        assert!(ring(&mut rt), "another window in front keeps it");
        rt.window_focus(true);
        frames(&mut rt);
        assert!(ring(&mut rt), "back to the front, still on");
        rt.update(|_, tx| tx.focus(pane_key(0), true));
        frames(&mut rt);
        assert!(!ring(&mut rt), "focus moved on to the list");
        // Shift+Tab from the list with the tree hidden: focus can't go there, so no ring.
        rt.update(|s, _| s.show_tree[0] = false);
        frames(&mut rt);
        let shift_tab = KeyEvent { key: Key::Tab, mods: Mods { shift: true, ..Mods::default() } };
        rt.update(|s, tx| {
            key(s, 0, &shift_tab, tx);
        });
        frames(&mut rt);
        assert!(!ring(&mut rt), "the hidden tree never took focus");
    }

    /// A click on a tab, on its close button or on "+" gives that pane the keys: Ctrl+T, Ctrl+W
    /// and Esc work at once, with no click in the list first. Tabs take no focus themselves.
    #[test]
    fn a_click_on_a_tab_gives_the_pane_the_keys() {
        let mut s = init();
        tabs::open_new_tab(&mut s, 0, Location::Mock(vec!["B".into()]));
        tabs::open_new_tab(&mut s, 0, Location::Mock(vec!["C".into()]));
        let mut rt = rune::Runtime::new(s, ui::view, (1400.0, 900.0), rune::Env::new(false, 1.0));
        let frames = |rt: &mut rune::Runtime<State>| {
            for _ in 0..3 {
                rt.frame(1.0 / 60.0);
            }
        };
        let focused = |rt: &mut rune::Runtime<State>| {
            let mut on = None;
            rt.update(|_, tx| on = tx.focused().map(str::to_string));
            on
        };
        // The focus starts on the other pane before each click, so only the click can bring it.
        let away_from = |rt: &mut rune::Runtime<State>, p: usize| {
            rt.update(|_, tx| tx.focus(pane_key(1 - p), true));
            frames(rt);
            assert_eq!(focused(rt), Some(pane_key(1 - p)));
        };
        let ids = |rt: &rune::Runtime<State>, p: usize| rt.state.tabs[p].items.iter().map(|t| t.id).collect::<Vec<_>>();
        let ctrl = Mods { ctrl: !cfg!(target_os = "macos"), cmd: cfg!(target_os = "macos"), ..Mods::default() };
        let chord = |c| KeyEvent { key: Key::Command(c), mods: ctrl };
        let esc = KeyEvent { key: Key::Escape, mods: Mods::default() };
        frames(&mut rt);
        assert_eq!(ids(&rt, 0).len(), 3);

        // A tab: it shows, and Ctrl+T opens "+" there.
        away_from(&mut rt, 0);
        rt.click(&format!("tab-sel-0-{}", ids(&rt, 0)[0]));
        frames(&mut rt);
        assert_eq!(rt.state.tabs[0].active, Some(0));
        assert_eq!(focused(&mut rt), Some(pane_key(0)));
        rt.key(chord('t'));
        frames(&mut rt);
        assert!(rt.state.tabs[0].is_picker(), "Ctrl+T after a click on a tab");

        // Esc goes back to the tab; a click on a tab again, and Ctrl+W closes just that one.
        rt.key(esc.clone());
        frames(&mut rt);
        assert_eq!(rt.state.tabs[0].active, Some(0), "Esc back from the picker");
        away_from(&mut rt, 0);
        let clicked = ids(&rt, 0)[1];
        rt.click(&format!("tab-sel-0-{clicked}"));
        frames(&mut rt);
        assert_eq!(focused(&mut rt), Some(pane_key(0)));
        rt.key(chord('w'));
        frames(&mut rt);
        assert_eq!(ids(&rt, 0).len(), 2, "Ctrl+W after a click on a tab closes one");
        assert!(!ids(&rt, 0).contains(&clicked), "the one clicked");
        assert!(!rt.state.tabs[0].is_picker());

        // "+": the picker shows with the keys on the pane, and Esc brings the tab back.
        let before = rt.state.tabs[0].active;
        away_from(&mut rt, 0);
        rt.click("tab-plus-0");
        frames(&mut rt);
        assert!(rt.state.tabs[0].is_picker());
        assert_eq!(focused(&mut rt), Some(pane_key(0)));
        // "+" again while the picker shows: the same.
        away_from(&mut rt, 0);
        rt.click("tab-plus-0");
        frames(&mut rt);
        assert!(rt.state.tabs[0].is_picker());
        assert_eq!(focused(&mut rt), Some(pane_key(0)));
        rt.key(esc);
        frames(&mut rt);
        assert_eq!(rt.state.tabs[0].active, before, "Esc after a click on \"+\"");

        // A tab's close button.
        away_from(&mut rt, 0);
        rt.click(&format!("tab-close-0-{}", ids(&rt, 0)[0]));
        frames(&mut rt);
        assert_eq!(ids(&rt, 0).len(), 1);
        assert_eq!(focused(&mut rt), Some(pane_key(0)));
        // The last one's, which is the one shown: the pane turns to "+", keys still on it.
        away_from(&mut rt, 0);
        rt.click(&format!("tab-close-0-{}", ids(&rt, 0)[0]));
        frames(&mut rt);
        assert!(ids(&rt, 0).is_empty() && rt.state.tabs[0].is_picker());
        assert_eq!(focused(&mut rt), Some(pane_key(0)));

        // A tab of the other pane gives that pane the keys and makes it the active one.
        away_from(&mut rt, 1);
        assert_eq!(rt.state.active, 0);
        rt.click(&format!("tab-sel-1-{}", ids(&rt, 1)[0]));
        frames(&mut rt);
        assert_eq!(focused(&mut rt), Some(pane_key(1)));
        assert_eq!(rt.state.active, 1);
    }

    /// The system's text size zooms the whole window: a step of the path takes 1.5 times its
    /// share of the window's width at 150 %. Layout boxes (`target`), not the drawn ones, which
    /// glide to them.
    #[test]
    fn the_window_follows_the_system_text_size() {
        let mut rt = rune::Runtime::new(init(), ui::view, (1600.0, 1000.0), rune::Env::new(false, 1.0));
        let share = |rt: &mut rune::Runtime<State>| {
            for _ in 0..3 {
                rt.frame(1.0 / 60.0);
            }
            let els = rt.elements();
            let h = els.iter().find(|e| e.key.as_deref() == Some("crumb-0")).expect("the path's first step").target[3];
            let w = els.iter().map(|e| e.target[2]).fold(0.0, f32::max);
            h / w
        };
        let normal = share(&mut rt);
        rt.set_system_text_scale(1.5);
        let large = share(&mut rt);
        assert!((large / normal - 1.5).abs() < 0.01, "{normal} -> {large}");
    }

    /// A move of the main window goes into the settings at once (the file is written once it
    /// rests, not here: a test writes no file), and the same place again changes nothing.
    #[test]
    fn a_moved_window_is_kept_at_once() {
        let mut rt = rune::Runtime::new(init(), ui::view, (1600.0, 1000.0), rune::Env::new(false, 1.0));
        rt.frame(1.0 / 60.0);
        let moved = rune::WindowPlacement { position: (300, 200), content_size: (1300, 850), scale: 1.0, ..Default::default() };
        let kept = window_place::Saved { position: (300, 200), size: (1300, 850), maximized: false };
        rt.update(|s, tx| {
            assert!(!window_place::placed(s, moved, tx), "nothing the view reads changed");
            assert_eq!(s.settings.window, Some(kept));
            let maximized = rune::WindowPlacement { maximized: true, restore: Some(((300, 200), (1300, 850))), ..moved };
            window_place::placed(s, maximized, tx);
            assert_eq!(s.settings.window, Some(window_place::Saved { maximized: true, ..kept }));
        });
        window_place::forget_unwritten();
    }

    /// Screen readers hear which folder is the current one: the path's last step and the tree's
    /// row of the folder the pane shows.
    #[test]
    fn the_folder_shown_is_the_current_location() {
        fn labels(v: &serde_json::Value, out: &mut Vec<String>) {
            match v {
                serde_json::Value::Object(o) => {
                    if o.get("current").and_then(|c| c.as_str()) == Some("location")
                        && let Some(l) = o.get("label").or_else(|| o.get("name")).and_then(|l| l.as_str())
                    {
                        out.push(l.to_string());
                    }
                    o.values().for_each(|c| labels(c, out));
                }
                serde_json::Value::Array(a) => a.iter().for_each(|c| labels(c, out)),
                _ => {}
            }
        }
        let mut rt = rune::Runtime::new(init(), ui::view, (1600.0, 1000.0), rune::Env::new(false, 1.0));
        for _ in 0..3 {
            rt.frame(1.0 / 60.0);
        }
        let mut last = String::new();
        rt.update(|s, _| last = model::crumbs(&s.panes[0].loc).pop().expect("a step").label);
        let mut current = Vec::new();
        labels(&rt.accessibility_json(), &mut current);
        assert!(current.contains(&last), "{last:?} not among {current:?}");
    }

    /// Screen readers hear a tree folder's place among its siblings, not among every row of the
    /// tree: the simulated drive is 1 of 1 under its heading, and headings are no item.
    #[test]
    fn tree_folders_are_counted_among_their_siblings() {
        fn find<'a>(v: &'a serde_json::Value, key: &str) -> Option<&'a serde_json::Value> {
            if v["key"] == key {
                return Some(v);
            }
            v["children"].as_array()?.iter().find_map(|c| find(c, key))
        }
        // An account, so the Contas section comes before the last one on every machine.
        let mut s = init();
        s.accounts = vec![StoredAccount { email: "ana@gmail.com".into(), name: "Ana Souza".into(), client_id: String::new() }];
        let mut rt = rune::Runtime::new(s, ui::view, (1600.0, 1000.0), rune::Env::new(false, 1.0));
        for _ in 0..3 {
            rt.frame(1.0 / 60.0);
        }
        let mut lines = Vec::new();
        rt.update(|s, _| lines = tree::lines(s, 0));
        let json = rt.accessibility_json();
        let tests = lines.iter().rposition(|l| matches!(l, tree::Line::Heading(_))).expect("the Tests heading");
        assert!(tests > 1, "rows come before the last section: {}", lines.len());
        let mock = find(&json, &format!("t:{}", lines[tests + 1].key())).expect("the simulated drive's row");
        assert_eq!((&mock["position"], &mock["setSize"]), (&serde_json::json!(1), &serde_json::json!(1)), "{mock}");
        for line in &lines {
            let Some(row) = find(&json, &format!("t:{}", line.key())) else { continue };
            match line {
                tree::Line::Heading(_) => assert!(row["position"].is_null(), "a heading counted: {row}"),
                tree::Line::Node { .. } => {
                    let (at, of) = (row["position"].as_u64(), row["setSize"].as_u64());
                    assert!(at.is_some_and(|at| at >= 1 && of.is_some_and(|of| at <= of)), "a folder without its place: {row}");
                }
                tree::Line::Note { .. } => {}
            }
        }
    }

    /// The hover highlight follows the pointer to the row under it and fades when it leaves the
    /// rows, without the view running for it.
    #[test]
    fn the_hover_highlight_follows_the_pointer() {
        let mut s = init();
        s.panes[0].set_entries(Ok(entries(0, 200)));
        let mut rt = rune::Runtime::new(s, ui::view, (1600.0, 1000.0), rune::Env::new(false, 1.0));
        for _ in 0..3 {
            rt.frame(1.0 / 60.0);
        }
        let mut rect = [0.0; 4];
        rt.update(|s, _| rect = s.views[0].rect);
        let pill = |rt: &rune::Runtime<State>| rt.elements().into_iter().find(|e| e.key.as_deref() == Some("hover-pill")).map(|e| (e.rect, e.opacity));
        rt.pointer_move(rect[0] + 60.0, rect[1] + lasso::HEADER_H + 5.5 * ROW_H);
        for _ in 0..30 {
            rt.frame(1.0 / 60.0);
        }
        let (at, shown) = pill(&rt).expect("the hover highlight is there");
        assert!((at[1] - (rect[1] + lasso::HEADER_H + 5.0 * ROW_H)).abs() < 1.0, "on row 5: {at:?} in {rect:?}");
        assert!(shown > 0.99, "{shown}");
        rt.pointer_leave();
        for _ in 0..30 {
            rt.frame(1.0 / 60.0);
        }
        assert!(pill(&rt).expect("still there").1 < 0.01);
    }

    /// List builds the columns in sight; scrolled sideways, the view builds the ones it reaches.
    #[test]
    fn list_builds_the_columns_it_scrolls_to() {
        let mut s = init();
        s.panes[0].set_entries(Ok(entries(0, 1999)));
        s.panes[0].view_mode = model::ViewMode::List;
        let mut rt = rune::Runtime::new(s, ui::view, (1600.0, 1000.0), rune::Env::new(false, 1.0));
        for _ in 0..3 {
            rt.frame(1.0 / 60.0);
        }
        let has = |rt: &rune::Runtime<State>, key: &str| rt.elements().iter().any(|e| e.key.as_deref() == Some(key));
        assert!(has(&rt, "lcol-0") && !has(&rt, "lcol-40"));
        rt.update(|_, tx| tx.scroll_to_instant(ui::list_key(0), 40.0 * 238.0, 0.0));
        for i in 0..6 {
            rt.update_if(|s, tx| poll(s, 1.0 + f64::from(i), tx));
            rt.frame(1.0 / 60.0);
        }
        assert!(has(&rt, "lcol-40") && !has(&rt, "lcol-0"));
    }

    /// What the pointer costs moving down a Details list with the hover animation on (the
    /// default): one row further each frame, as a quick sweep crosses them. Run it with
    /// `cargo test --release -p openexplorer -- --ignored --nocapture hover_sweep_cost`.
    #[test]
    #[ignore = "benchmark"]
    fn hover_sweep_cost() {
        let mut s = init();
        for p in 0..2 {
            s.panes[p].set_entries(Ok(entries(0, 2000)));
        }
        let mut rt = rune::Runtime::new(s, ui::view, (1600.0, 1000.0), rune::Env::new(false, 1.0));
        for _ in 0..3 {
            rt.frame(1.0 / 60.0);
        }
        let mut rect = [0.0; 4];
        rt.update(|s, _| rect = s.views[0].rect);
        assert!(rect[3] > 200.0, "the list was laid out: {rect:?}");
        let rows = ((rect[3] - lasso::HEADER_H) / ROW_H) as usize - 1;
        let mut i = 0;
        let (best, median) = bench_runs(300, || {
            i += 1;
            let y = rect[1] + lasso::HEADER_H + (i % rows) as f32 * ROW_H + ROW_H / 2.0;
            rt.pointer_move(rect[0] + 60.0, y);
            rt.frame(1.0 / 60.0);
        });
        println!("hover, one row a frame: {best:.0} µs best, {median:.0} µs median of 9 runs of 300");
    }

    /// What going to Sincronizar and back to Explorar costs with 2 000 items in each pane: a
    /// frame on each tab, the lists leaving and coming back. Run it with
    /// `cargo test --release -p openexplorer -- --ignored --exact --nocapture tests::tab_switch_cost`.
    #[test]
    #[ignore = "benchmark"]
    fn tab_switch_cost() {
        let mut s = init();
        for p in 0..2 {
            s.panes[p].set_entries(Ok(entries(0, 2000)));
        }
        let mut rt = rune::Runtime::new(s, ui::view, (1600.0, 1000.0), rune::Env::new(false, 1.0));
        for _ in 0..3 {
            rt.frame(1.0 / 60.0);
        }
        assert!(rt.find(&pane_key(0)).is_some(), "Explorar shows");
        let (best, median) = bench_runs(100, || {
            for tab in [MainTab::Sync, MainTab::Explore] {
                rt.update(|s, _| s.main_tab = tab);
                rt.frame(1.0 / 60.0);
            }
        });
        assert!(rt.find(&pane_key(0)).is_some(), "back on Explorar");
        println!("Sincronizar and back to Explorar: {best:.0} µs best, {median:.0} µs median of 9 runs of 100");
    }

    /// What moving the keyboard focus from one pane to the other costs, 2 000 items in each:
    /// one move and a frame. Run it with
    /// `cargo test --release -p openexplorer -- --ignored --exact --nocapture tests::focus_switch_cost`.
    #[test]
    #[ignore = "benchmark"]
    fn focus_switch_cost() {
        let mut s = init();
        for p in 0..2 {
            s.panes[p].set_entries(Ok(entries(0, 2000)));
        }
        let mut rt = rune::Runtime::new(s, ui::view, (1600.0, 1000.0), rune::Env::new(false, 1.0));
        for _ in 0..3 {
            rt.frame(1.0 / 60.0);
        }
        let mut i = 0;
        let (best, median) = bench_runs(300, || {
            i += 1;
            rt.update(|_, tx| tx.focus(pane_key(i % 2), true));
            rt.frame(1.0 / 60.0);
        });
        println!("focus to the other pane: {best:.0} µs best, {median:.0} µs median of 9 runs of 300");
    }

    /// The list's bars keep gutters of their own: no row shows under the vertical bar or the
    /// horizontal one, with columns wider than the pane.
    #[test]
    fn no_row_shows_under_the_scroll_bars() {
        let mut s = init();
        s.panes[0].set_entries(Ok(entries(0, 500)));
        s.layout.columns[0] = [500.0, 200.0, 200.0, 200.0];
        let mut rt = rune::Runtime::new(s, ui::view, (1200.0, 800.0), rune::Env::new(false, 1.0));
        for i in 0..6 {
            rt.update_if(|s, tx| poll(s, f64::from(i), tx));
            rt.frame(1.0 / 60.0);
        }
        let els = rt.elements();
        let in_bars = |key: &str| els.iter().find(|e| e.path.contains("bars-viewport-0") && e.key.as_deref() == Some(key)).map(|e| e.rect);
        let (v, h) = (in_bars("v-gutter").expect("the vertical gutter"), in_bars("h-gutter").expect("the horizontal gutter"));
        let rows: Vec<_> = els.iter().filter(|e| e.path.contains("viewport-0/") && e.role == "row").collect();
        assert!(rows.len() > 10);
        for r in rows {
            let [x, y, w, hh] = r.visible;
            if w <= 0.0 || hh <= 0.0 {
                continue;
            }
            assert!(x + w <= v[0] + 0.5, "{:?} shows under the vertical bar at {v:?}: {:?}", r.key, r.visible);
            assert!(y + hh <= h[1] + 0.5, "{:?} shows under the horizontal bar at {h:?}: {:?}", r.key, r.visible);
        }
        // The kit draws its bars in those gutters (its strip told to end a gutter past the
        // viewport's edge), not over the list's edge.
        let (strip, strip_x) = (in_bars("scroll-bar").expect("the vertical bar"), in_bars("scroll-bar-x").expect("the horizontal bar"));
        assert!(strip[0] >= v[0] - 0.5 && strip[0] + strip[2] <= v[0] + v[2] + 0.5, "the vertical bar {strip:?} outside its gutter {v:?}");
        assert!(strip_x[1] >= h[1] - 0.5 && strip_x[1] + strip_x[3] <= h[1] + h[3] + 0.5, "the horizontal bar {strip_x:?} outside its gutter {h:?}");
    }

    /// The list's thumb dragged: a nudge after a rest moves the list exactly as far as a pixel of
    /// thumb is worth; in a running drag every step reads as a quarter of a row the way the thumb
    /// went, and the list stays within half a row of where the thumb puts it.
    #[test]
    fn a_thumb_drag_steps_the_way_the_thumb_goes() {
        let mut s = init();
        s.panes[0].set_entries(Ok(entries(0, 2272)));
        s.panes[0].view_mode = model::ViewMode::ExtraLargeIcons;
        let scroll = s.views[0].scroll.clone();
        let mut rt = rune::Runtime::new(s, ui::view, (1600.0, 1000.0), rune::Env::new(false, 1.0));
        for _ in 0..6 {
            rt.frame(1.0 / 60.0);
        }
        let thumb = rt.elements().into_iter().find(|e| e.path.contains("bars-viewport-0") && e.path.contains("/scroll-bar/") && e.key.as_deref() == Some("thumb")).expect("the list's thumb").rect;
        let (x, mut y) = (thumb[0] + thumb[2] / 2.0, thumb[1] + thumb[3] / 2.0);
        rt.pointer_move(x, y);
        rt.frame(1.0 / 240.0);
        rt.pointer_down(x, y);
        rt.frame(1.0 / 240.0);
        let pitch = 268.0 + 8.0;
        let mut step = |rt: &mut rune::Runtime<State>, rest: f64| {
            rt.frame(rest);
            let before = scroll.get().y;
            y += 1.0;
            rt.pointer_move(x, y);
            rt.frame(1.0 / 240.0);
            scroll.get().y - before
        };
        // A nudge: what a pixel of thumb is worth here, past half a row so the drag steers.
        let pixel = step(&mut rt, 0.3);
        assert!(pixel > pitch / 2.0, "{pixel}");
        let start = scroll.get().y;
        for n in 1..=20 {
            let moved = step(&mut rt, 1.0 / 240.0);
            let reads = (moved / pitch).rem_euclid(1.0);
            assert!((reads - 0.25).abs() < 0.01, "step {n}: {moved} reads {reads}");
            let off = scroll.get().y - (start + n as f32 * pixel);
            assert!(off.abs() <= pitch / 2.0 + 0.5, "step {n}: {off} from the thumb");
        }
        let nudged = step(&mut rt, 0.3);
        assert!((nudged - pixel).abs() < 0.01, "a nudge after the drag moved {nudged}, a pixel is {pixel}");
        rt.pointer_up(x, y);
    }

    /// A click on Details' track below the thumb pages by the rows in view, not counting the
    /// column header's height as rows (rune#3202): the next page starts right where it should.
    #[test]
    fn a_track_click_pages_by_the_rows_under_the_header() {
        let mut s = init();
        s.panes[0].set_entries(Ok(entries(0, 2272)));
        s.panes[0].view_mode = model::ViewMode::Details;
        let pitch = s.zoom[0].row_height();
        let scroll = s.views[0].scroll.clone();
        let mut rt = rune::Runtime::new(s, ui::view, (1600.0, 1000.0), rune::Env::new(false, 1.0));
        for _ in 0..6 {
            rt.frame(1.0 / 60.0);
        }
        let all = rt.elements();
        let in_bars = |key: &str| all.iter().find(|e| !e.exiting && e.path.contains("bars-viewport-0") && e.key.as_deref() == Some(key)).map(|e| e.rect);
        let thumb = all.iter().find(|e| !e.exiting && e.path.contains("bars-viewport-0") && e.path.contains("/scroll-bar/") && e.key.as_deref() == Some("thumb")).expect("the vertical thumb").rect;
        let (head, viewport) = (in_bars("v-head").expect("the header's gutter"), in_bars("viewport-0").expect("the viewport"));
        let visible = viewport[3] - head[3];
        // The kit's page over evenly spaced rows: 90% of what's in view, in whole rows plus a quarter.
        let page = |seen: f32| ((seen * 0.9 / pitch - 0.25).round() + 0.25) * pitch;
        assert!(head[3] > 0.0 && page(visible) != page(viewport[3]), "the header must change the page: {head:?} {viewport:?}");
        let (x, y) = (thumb[0] + thumb[2] / 2.0, thumb[1] + thumb[3] + 40.0);
        let before = scroll.get().y;
        rt.pointer_move(x, y);
        rt.frame(1.0 / 240.0);
        rt.pointer_down(x, y);
        rt.frame(1.0 / 240.0);
        rt.pointer_up(x, y);
        for _ in 0..60 {
            rt.frame(1.0 / 60.0);
        }
        let moved = scroll.get().y - before;
        assert!((moved - page(visible)).abs() < 0.5, "paged {moved}, the rows in view make {} (with the header {})", page(visible), page(viewport[3]));
    }

    /// A tab dragged along its strip changes place and comes into view; dragged onto the other
    /// pane's strip it goes there; Esc on the way leaves it where it was; a press still only picks
    /// a tab. The same in the panes' strips and in the title bar (file explorer mode), where the
    /// drag doesn't move the window. Nothing of it is a drag of files.
    #[test]
    fn a_dragged_tab_changes_place_or_pane() {
        for title in [false, true] {
            let mut s = init();
            tab_scene(&mut s, title);
            let mut rt = rune::Runtime::new(s, ui::view, (1280.0, 800.0), rune::Env::new(false, 1.0));
            let settle = |rt: &mut rune::Runtime<State>| {
                for _ in 0..10 {
                    rt.frame(1.0 / 60.0);
                }
            };
            settle(&mut rt);
            let ids = |rt: &mut rune::Runtime<State>, p: usize| {
                let mut v = (Vec::new(), None);
                rt.update(|s, _| v = (s.tabs[p].items.iter().map(|t| t.id).collect(), s.tabs[p].active));
                v
            };
            let centre = |rt: &rune::Runtime<State>, key: &str| {
                let r = rt.presented(key).unwrap_or_else(|| panic!("{key} shows")).0;
                (r[0] + r[2] / 2.0, r[1] + r[3] / 2.0)
            };
            // Pressed, moved to `to` in steps, and let go there, unless `escape` first.
            let drag = |rt: &mut rune::Runtime<State>, from: (f32, f32), to: (f32, f32), escape: bool| {
                rt.pointer_move(from.0, from.1);
                rt.pointer_down(from.0, from.1);
                rt.frame(1.0 / 60.0);
                for i in 1..=10 {
                    let f = i as f32 / 10.0;
                    rt.pointer_move(from.0 + (to.0 - from.0) * f, from.1 + (to.1 - from.1) * f);
                    rt.frame(1.0 / 60.0);
                }
                if escape {
                    rt.key(KeyEvent { key: Key::Escape, mods: Mods::default() });
                    rt.frame(1.0 / 60.0);
                }
                rt.pointer_up(to.0, to.1);
                settle(rt);
            };
            let shown = |rt: &mut rune::Runtime<State>, p: usize| {
                let mut loc = None;
                rt.update(|s, _| loc = Some(s.panes[p].loc.clone()));
                loc.unwrap()
            };
            let fotos = Location::Mock(vec!["Fotos".into()]);
            assert_eq!(ids(&mut rt, 0), (vec![1, 2, 3], Some(1)), "title {title}");

            // A press picks the first tab and moves nothing.
            let (x, y) = centre(&rt, "tab-sel-0-1");
            rt.pointer_move(x, y);
            rt.pointer_down(x, y);
            rt.pointer_up(x, y);
            settle(&mut rt);
            assert_eq!(ids(&mut rt, 0), (vec![1, 2, 3], Some(0)), "title {title}");

            // Dragged left of the first tab, the third comes first, and into view.
            let (first, third) = (centre(&rt, "tab-sel-0-1"), centre(&rt, "tab-sel-0-3"));
            drag(&mut rt, third, (first.0 - 30.0, first.1), false);
            assert_eq!(ids(&mut rt, 0), (vec![3, 1, 2], Some(0)), "title {title}");
            assert_eq!(shown(&mut rt, 0), fotos);
            assert_eq!(rt.take_titlebar_action(), None, "title {title}: the window didn't move");

            // Esc on the way: nothing changes.
            let (first, last) = (centre(&rt, "tab-sel-0-3"), centre(&rt, "tab-sel-0-2"));
            drag(&mut rt, first, (last.0 + 30.0, last.1), true);
            assert_eq!(ids(&mut rt, 0), (vec![3, 1, 2], Some(0)), "title {title}");

            // Out of the window, away from the strips, and let go there: nothing changes, and
            // the drag is over (no tab left lifted).
            let (x, y) = centre(&rt, "tab-sel-0-1");
            rt.pointer_move(x, y);
            rt.pointer_down(x, y);
            rt.frame(1.0 / 60.0);
            for i in 1..=10 {
                rt.pointer_move(x, y - 12.0 * i as f32);
                rt.frame(1.0 / 60.0);
            }
            rt.pointer_leave();
            rt.pointer_up(x, y - 150.0);
            settle(&mut rt);
            let mut dragging = true;
            rt.update(|s, _| dragging = s.tab_drag.is_some());
            assert!(!dragging, "title {title}");
            assert_eq!(ids(&mut rt, 0).0, vec![3, 1, 2], "title {title}");
            // Picked by that press, the first tab is in view.
            rt.update(|s, _| crate::tabs::select_tab(s, 0, 0));
            settle(&mut rt);

            // Onto the right pane's strip, at its end: it leaves the left one, with its folder,
            // and shows there; the left pane shows its next tab.
            let (tab, plus) = (centre(&rt, "tab-sel-0-3"), centre(&rt, "tab-plus-1"));
            drag(&mut rt, tab, plus, false);
            assert_eq!(ids(&mut rt, 0), (vec![1, 2], Some(0)), "title {title}");
            let (right, active) = ids(&mut rt, 1);
            assert_eq!((right.len(), active), (3, Some(2)), "title {title}: {right:?}");
            assert_eq!(shown(&mut rt, 1), fotos);
            assert_ne!(shown(&mut rt, 0), fotos);
            let mut files = Some((0, Vec::new()));
            rt.update(|s, _| files = s.last_drag.clone());
            assert!(files.is_none(), "a tab is no drag of files");
        }
    }

    /// File explorer mode, the tabs in the title bar: a dragged tab shows whole under the pointer
    /// all the way, over the other pane's strip and over the panes below (a strip clips its own
    /// tabs), never over Visualizar, ⋯ and the window's buttons; and the strip it would land in
    /// makes no more room than it has, so its "+" stays in view.
    #[test]
    fn a_tab_dragged_in_the_title_bar_of_two_panes_shows_whole_and_keeps_its_buttons_clear() {
        drag_a_tab_in_the_title_bar(settings::PaneLayout::Two);
    }

    #[test]
    fn a_tab_dragged_in_the_title_bar_of_one_pane_shows_whole_and_keeps_its_buttons_clear() {
        drag_a_tab_in_the_title_bar(settings::PaneLayout::One);
    }

    fn drag_a_tab_in_the_title_bar(layout: settings::PaneLayout) {
        {
            let mut s = init();
            tab_scene(&mut s, true);
            s.settings.pane_layout = layout;
            s.tabs[0].items[2].name = Some("Arrastada".into());
            // A third tab on the right: its strip has less room left than a tab, as on a screen
            // where the window's buttons take their part of the title bar.
            tabs::open_new_tab(&mut s, 1, Location::Mock(vec!["Contratos".into()]));
            let mut rt = rune::Runtime::new(s, ui::view, (1280.0, 800.0), rune::Env::new(false, 1.0));
            let settle = |rt: &mut rune::Runtime<State>| {
                for _ in 0..10 {
                    rt.frame(1.0 / 60.0);
                }
            };
            settle(&mut rt);
            let centre = |rt: &rune::Runtime<State>, key: &str| {
                let r = rt.presented(key).unwrap_or_else(|| panic!("{key} shows")).0;
                (r[0] + r[2] / 2.0, r[1] + r[3] / 2.0)
            };
            // What of an element is seen: its rect cut by every ancestor that clips, and the
            // window.
            let seen = |els: &[rune::ElementInfo], e: &rune::ElementInfo| {
                let mut r = [e.rect[0], e.rect[1], e.rect[0] + e.rect[2], e.rect[1] + e.rect[3]];
                let cuts = els.iter().filter(|a| a.clips && !a.exiting && e.path.starts_with(&format!("{}/", a.path))).map(|a| a.rect);
                for c in cuts.chain([[0.0, 0.0, 1280.0, 800.0]]) {
                    r = [r[0].max(c[0]), r[1].max(c[1]), r[2].min(c[0] + c[2]), r[3].min(c[1] + c[3])];
                }
                if r[2] <= r[0] || r[3] <= r[1] { [r[0], r[1], 0.0, 0.0] } else { [r[0], r[1], r[2] - r[0], r[3] - r[1]] }
            };
            // The dragged tab's name as seen (the most of it any drawn copy shows), how wide it
            // is, and the tab around it (its widest ancestor a tab's size).
            let name_seen = |rt: &rune::Runtime<State>| {
                let els = rt.elements();
                els.iter()
                    .filter(|e| !e.exiting && e.opacity > 0.5 && e.text.as_deref() == Some("Arrastada"))
                    .map(|e| {
                        let tab = els
                            .iter()
                            .filter(|a| !a.exiting && e.path.starts_with(&format!("{}/", a.path)) && a.rect[2] < 260.0 && a.rect[3] <= 34.0)
                            .map(|a| a.rect)
                            .max_by(|a, b| a[2].total_cmp(&b[2]))
                            .unwrap_or(e.rect);
                        (seen(&els, e), e.text_size.map_or(0.0, |t| t[0]), tab)
                    })
                    .max_by(|a, b| a.0[2].total_cmp(&b.0[2]))
                    .expect("the tab's name is drawn")
            };
            let whole = |rt: &rune::Runtime<State>, key: &str| {
                let els = rt.elements();
                let e = els.iter().find(|e| !e.exiting && e.key.as_deref() == Some(key)).unwrap_or_else(|| panic!("{key} shows"));
                (seen(&els, e)[2] - e.rect[2]).abs() < 0.5
            };
            let apart = |a: [f32; 4], b: [f32; 4]| {
                a[2] <= 0.0 || a[0] + a[2] <= b[0] + 0.5 || b[0] + b[2] <= a[0] + 0.5 || a[1] + a[3] <= b[1] + 0.5 || b[1] + b[3] <= a[1] + 0.5
            };
            let controls = rt.presented("title-controls").expect("the title bar's buttons").0;
            let shown_panes = layout.count();
            // Where the last strip's "+" is before the drag; on the right, less room after it
            // than a tab takes.
            let last_plus = format!("tab-plus-{}", shown_panes - 1);
            let end = centre(&rt, &last_plus);
            if shown_panes == 2 {
                let (strip, plus, tab) = (rt.presented("title-pane-1").expect("the right strip").0, rt.presented(&last_plus).expect("+").0, rt.presented("tab-0-3").expect("the tab").0);
                let free = strip[0] + strip[2] - (plus[0] + plus[2]) - controls[2];
                assert!(free < tab[2], "{free} free after the right strip's + is less than a tab ({})", tab[2]);
            }

            // Pressed, then moved in steps to each place and held there.
            let start = centre(&rt, "tab-sel-0-3");
            rt.pointer_move(start.0, start.1);
            rt.pointer_down(start.0, start.1);
            rt.frame(1.0 / 60.0);
            let mut at = start;
            let mut go = |rt: &mut rune::Runtime<State>, to: (f32, f32)| {
                for i in 1..=10 {
                    let f = i as f32 / 10.0;
                    rt.pointer_move(at.0 + (to.0 - at.0) * f, at.1 + (to.1 - at.1) * f);
                    rt.frame(1.0 / 60.0);
                }
                at = to;
                settle(rt);
            };

            // Off its own strip: over the other pane's strip, or down over the files.
            let away = if shown_panes == 2 { centre(&rt, "tab-sel-1-2") } else { (start.0, start.1 + 200.0) };
            go(&mut rt, away);
            let (name, width, _) = name_seen(&rt);
            assert!(width > 0.0 && name[2] >= width - 0.5, "{layout:?}: the whole name shows, {name:?} of {width}");
            assert!((name[0] + name[2] / 2.0 - away.0).abs() < 120.0, "{layout:?}: under the pointer, {name:?} at {away:?}");

            // Landing at the end of a strip: every "+" stays whole, clear of the buttons.
            go(&mut rt, end);
            for p in 0..shown_panes {
                let plus = rt.presented(&format!("tab-plus-{p}")).expect("+").0;
                assert!(whole(&rt, &format!("tab-plus-{p}")) && apart(plus, controls), "{layout:?}: pane {p}'s + shows whole, {plus:?}");
            }
            let (name, width, tab) = name_seen(&rt);
            assert!(name[2] >= width - 0.5 && apart(tab, controls), "{layout:?}: {name:?} in {tab:?}");

            // Over ⋯: the tab stops short of the buttons, which stay uncovered.
            let more = centre(&rt, "title-more");
            go(&mut rt, more);
            let (name, width, tab) = name_seen(&rt);
            assert!(name[2] >= width - 0.5 && apart(tab, controls), "{layout:?}: {tab:?} stays off the buttons {controls:?}");
            rt.key(KeyEvent { key: Key::Escape, mods: Mods::default() });
            rt.pointer_up(at.0, at.1);
            settle(&mut rt);
        }
    }

    /// F2 right after a press on a tab turns its name into a field, which takes the keyboard;
    /// Enter keeps the name typed, the pane gets the keys back. After a press in the pane's list,
    /// F2 is the files' again. A right-click on a tab opens its menu, whose items act on that
    /// tab: Close other tabs keeps it alone.
    #[test]
    fn f2_after_a_press_on_a_tab_and_its_menu() {
        let mut s = init();
        tab_scene(&mut s, false);
        let mut rt = rune::Runtime::new(s, ui::view, (1280.0, 800.0), rune::Env::new(false, 1.0));
        let settle = |rt: &mut rune::Runtime<State>| {
            for _ in 0..10 {
                rt.frame(1.0 / 60.0);
            }
        };
        settle(&mut rt);
        let centre = |rt: &rune::Runtime<State>, key: &str| {
            let r = rt.presented(key).unwrap_or_else(|| panic!("{key} shows")).0;
            (r[0] + r[2] / 2.0, r[1] + r[3] / 2.0)
        };
        let press = |rt: &mut rune::Runtime<State>, (x, y): (f32, f32)| {
            rt.pointer_move(x, y);
            rt.pointer_down(x, y);
            rt.pointer_up(x, y);
            settle(rt);
        };
        let f2 = KeyEvent { key: Key::Function(2), mods: Mods::default() };
        let renaming = |rt: &mut rune::Runtime<State>| {
            let mut at = (None, None);
            rt.update(|s, tx| at = (s.tab_rename.as_ref().map(|r| (r.0, r.1)), tx.focused().map(str::to_string)));
            at
        };

        let tab = centre(&rt, "tab-sel-0-3");
        press(&mut rt, tab);
        rt.key(f2.clone());
        settle(&mut rt);
        let (tab, focus) = renaming(&mut rt);
        assert_eq!(tab, Some((0, 3)));
        assert!(focus.is_some_and(|f| f.ends_with("tab-name-0")), "the field takes the keyboard");
        rt.update(|s, _| s.tab_rename.as_mut().unwrap().2 = rune::TextEdit::new("Relatórios"));
        rt.key(KeyEvent { key: Key::Enter, mods: Mods::default() });
        settle(&mut rt);
        let mut name = None;
        rt.update(|s, _| name = s.tabs[0].items[2].name.clone());
        assert_eq!(name.as_deref(), Some("Relatórios"));
        assert_eq!(renaming(&mut rt), (None, Some(pane_key(0))));
        // The tab shows its name.
        assert!(rt.elements().iter().any(|e| !e.exiting && e.path.contains("tab-sel-0-3") && e.text.as_deref() == Some("Relatórios")));

        // Pressed, then left by Ctrl+Tab: F2 doesn't rename the tab no longer in view.
        let tab = centre(&rt, "tab-sel-0-3");
        press(&mut rt, tab);
        // (A headless window has no window-wide keys: Ctrl+Tab's step, as `tab_keys` takes it.)
        rt.update(|s, _| tabs::step_tab(s, 0, 1));
        settle(&mut rt);
        rt.key(f2.clone());
        settle(&mut rt);
        assert_eq!(renaming(&mut rt).0, None);

        // Pressed, then a press in the list: F2 is the files' (nothing selected, so nothing to
        // rename).
        let tab = centre(&rt, "tab-sel-0-3");
        press(&mut rt, tab);
        let list = rt.presented(&pane_key(0)).expect("the pane").0;
        press(&mut rt, (list[0] + list[2] - 60.0, list[1] + list[3] - 60.0));
        rt.key(f2.clone());
        settle(&mut rt);
        assert_eq!(renaming(&mut rt).0, None);

        // Pressed, then an arrow down to a file: F2 is the file's, not the tab's (a mock folder
        // answers that its files can't be renamed here).
        let tab = centre(&rt, "tab-sel-0-3");
        press(&mut rt, tab);
        rt.key(KeyEvent { key: Key::Down, mods: Mods::default() });
        settle(&mut rt);
        rt.update(|s, _| s.status.clear());
        rt.key(f2);
        settle(&mut rt);
        assert_eq!(renaming(&mut rt).0, None);
        let mut answer = (0, String::new(), String::new());
        rt.update(|s, _| answer = (actions::selected(s, 0).len(), s.status.clone(), actions::why_not(&s.panes[0].loc)));
        assert_eq!(answer.0, 1, "the arrow picked a file");
        assert_eq!(answer.1, answer.2, "F2 went to the file");

        // Right-click on the first tab, then Close other tabs.
        let (x, y) = centre(&rt, "tab-sel-0-1");
        rt.pointer_move(x, y);
        rt.secondary_down(x, y);
        rt.secondary_up(x, y);
        settle(&mut rt);
        let mut menu = None;
        rt.update(|s, _| menu = s.tab_menu.map(|m| (m.0, m.1)));
        assert_eq!(menu, Some((0, 1)));
        let item = rt.elements().iter().find(|e| !e.exiting && e.text.as_deref() == Some("Fechar as outras abas")).expect("Close other tabs").rect;
        press(&mut rt, (item[0] + item[2] / 2.0, item[1] + item[3] / 2.0));
        let mut left = (Vec::new(), None, true);
        rt.update(|s, _| left = (s.tabs[0].items.iter().map(|t| t.id).collect(), s.tabs[0].active, s.tab_menu.is_some()));
        assert_eq!(left, (vec![1], Some(0), false));
    }

    /// File explorer mode (Opções, Experimental): the row of Explorar, Contas, Sincronizar and
    /// Agendar goes, and each top pane's tabs sit in the title bar, at the window's top, right
    /// over the pane (same left edge and width, the pane starting where the strip ends); the
    /// bottom panes of four keep theirs. Off, the row is back and the tabs sit under it.
    #[test]
    fn explorer_mode_puts_the_top_panes_tabs_in_the_title_bar() {
        for layout in [settings::PaneLayout::One, settings::PaneLayout::Two, settings::PaneLayout::Four] {
            for on in [false, true] {
                let mut s = init();
                s.settings.explorer_mode = on;
                s.settings.pane_layout = layout;
                let mut rt = rune::Runtime::new(s, ui::view, (1280.0, 800.0), rune::Env::new(false, 1.0));
                for _ in 0..10 {
                    rt.frame(1.0 / 60.0);
                }
                assert_eq!(rt.presented("toolbar").is_some(), !on, "{layout:?}: the row of buttons shows only with the mode off");
                assert_eq!(rt.presented("tab-accounts").is_some(), !on);
                let top = if layout == settings::PaneLayout::One { 1 } else { 2 };
                for p in 0..layout.count() {
                    let pane = rt.presented(&format!("pane-wrap-{p}")).expect("the pane").0;
                    let strip = rt.presented(&format!("pane-tabs-{p}")).expect("the pane's tabs").0;
                    if on && p < top {
                        // The tabs themselves, and the band over the pane that holds them (and, on
                        // the last, the window's buttons).
                        let band = rt.presented(&format!("title-pane-{p}")).expect("the pane's part of the title bar").0;
                        for (what, r) in [("tabs", strip), ("band", band)] {
                            assert_eq!(r[1], 0.0, "{layout:?}: pane {p}'s {what} {r:?} start at the window's top");
                            assert!((r[0] - pane[0]).abs() < 0.5, "{layout:?}: pane {p}'s {what} {r:?} start at the pane's left edge {pane:?}");
                            assert!((r[1] + r[3] - pane[1]).abs() < 0.5, "{layout:?}: pane {p} {pane:?} starts where its {what} {r:?} end");
                        }
                        assert!((band[2] - pane[2]).abs() < 0.5, "{layout:?}: pane {p}'s band {band:?} as wide as the pane {pane:?}");
                        assert!(strip[0] + strip[2] <= band[0] + band[2] + 0.5, "{layout:?}: pane {p}'s tabs {strip:?} inside its band {band:?}");
                    } else {
                        assert!(rt.presented(&format!("title-pane-{p}")).is_none());
                        assert!(strip[1] >= pane[1] && strip[0] >= pane[0], "{layout:?}: pane {p}'s tabs {strip:?} inside the pane {pane:?}");
                    }
                }
            }
        }
    }

    /// However many tabs the last top pane holds, Visualizar and the ⋯ menu stay whole inside
    /// the window and over their pane: ⋯ is the only way to Contas and Opções there. (A headless
    /// window has no buttons of its own; the room kept for them is `ChromeInsets::trailing`.)
    #[test]
    fn explorer_modes_buttons_stay_in_view_with_many_tabs() {
        for layout in [settings::PaneLayout::One, settings::PaneLayout::Two] {
            let mut s = init();
            s.settings.explorer_mode = true;
            s.settings.pane_layout = layout;
            let last = layout.count() - 1;
            for i in 0..12 {
                tabs::open_new_tab(&mut s, last, Location::Mock(vec![format!("Uma pasta de nome comprido {i}")]));
            }
            let (w, h) = (900.0, 700.0);
            let mut rt = rune::Runtime::new(s, ui::view, (w, h), rune::Env::new(false, 1.0));
            for _ in 0..10 {
                rt.frame(1.0 / 60.0);
            }
            for key in ["toolbar-view", "title-more"] {
                let r = rt.presented(key).unwrap_or_else(|| panic!("{key} shows")).0;
                assert!(r[0] >= 0.0 && r[0] + r[2] <= w - 6.0 + 0.5 && r[2] >= 30.0, "{layout:?}: {key} at {r:?} in a {w} point window");
            }
            let pane = rt.presented(&format!("pane-wrap-{last}")).expect("the pane").0;
            let more = rt.presented("title-more").expect("⋯").0;
            assert!(more[0] >= pane[0] && more[0] + more[2] <= pane[0] + pane[2] + 0.5, "{layout:?}: ⋯ {more:?} over its pane {pane:?}");
        }
    }

    /// In file explorer mode the title bar's ⋯ reaches Contas, whose title bar leads back to
    /// Explorar and its tabs.
    #[test]
    fn explorer_modes_more_menu_reaches_accounts_and_back() {
        let mut s = init();
        s.settings.explorer_mode = true;
        let mut rt = rune::Runtime::new(s, ui::view, (1280.0, 800.0), rune::Env::new(false, 1.0));
        let press = |rt: &mut rune::Runtime<State>, key: &str| {
            for _ in 0..10 {
                rt.frame(1.0 / 60.0);
            }
            let r = rt.presented(key).unwrap_or_else(|| panic!("{key} shows")).0;
            let (x, y) = (r[0] + r[2] / 2.0, r[1] + r[3] / 2.0);
            rt.pointer_move(x, y);
            rt.frame(1.0 / 60.0);
            rt.pointer_down(x, y);
            rt.frame(1.0 / 60.0);
            rt.pointer_up(x, y);
            // Long enough for what leaves to fade out.
            for _ in 0..60 {
                rt.frame(1.0 / 60.0);
            }
        };
        press(&mut rt, "title-more");
        assert!(rt.presented("more-menu").is_some(), "the ⋯ menu opens");
        press(&mut rt, "more-accounts");
        assert!(rt.presented("pane-tabs-0").is_none(), "Contas shows in place of the panes");
        assert!(rt.presented("more-menu").is_none(), "the menu closes");
        press(&mut rt, "title-back");
        assert!(rt.presented("pane-tabs-0").is_some(), "back in Explorar, with its tabs");
        assert!(rt.presented("title-back").is_none());
    }

    /// A pick of one, two or four panes in Visualizar's menu lands at once: the panes don't
    /// slide to their new size.
    #[test]
    fn a_pane_layout_lands_at_once() {
        for (from, to) in [(settings::PaneLayout::Two, settings::PaneLayout::One), (settings::PaneLayout::One, settings::PaneLayout::Two)] {
            let mut s = init();
            s.settings.pane_layout = from;
            s.view_menu_open = true;
            let mut rt = rune::Runtime::new(s, ui::view, (1280.0, 800.0), rune::Env::new(false, 1.0));
            for _ in 0..30 {
                rt.frame(1.0 / 60.0);
            }
            let before = rt.presented("pane-wrap-0").expect("the first pane").0;
            let item = rt.presented(&format!("view-opt-{to:?}")).expect("the menu's item").0;
            let (x, y) = (item[0] + item[2] / 2.0, item[1] + item[3] / 2.0);
            rt.pointer_move(x, y);
            rt.frame(1.0 / 60.0);
            rt.pointer_down(x, y);
            rt.frame(1.0 / 60.0);
            rt.pointer_up(x, y);
            rt.frame(1.0 / 60.0);
            let first = rt.presented("pane-wrap-0").expect("the first pane").0;
            for _ in 0..60 {
                rt.frame(1.0 / 60.0);
            }
            let end = rt.presented("pane-wrap-0").expect("the first pane").0;
            assert!((end[2] - before[2]).abs() > 100.0, "{from:?} to {to:?}: the pane's width changes, {before:?} to {end:?}");
            assert!((first[2] - end[2]).abs() < 0.5, "{from:?} to {to:?}: {} wide on the first frame, {} at rest", first[2], end[2]);
        }
    }

    /// Explorar's panes run to the window's left, right and bottom edges in every layout, with
    /// no strip of the page around them; the transfer queue, when open, takes the bottom edge
    /// and runs to both sides.
    #[test]
    fn the_panes_and_the_queue_run_to_the_window_edges() {
        let (w, h) = (1280.0, 800.0);
        for layout in [settings::PaneLayout::One, settings::PaneLayout::Two, settings::PaneLayout::Four] {
            for queued in [false, true] {
                let mut s = init();
                s.settings.pane_layout = layout;
                if queued {
                    let (from, to) = (PathBuf::from("a.txt"), PathBuf::from("b"));
                    std::mem::forget(transfers::queue(&mut s.transfers, None, transfers::Op::Copy, [(transfers::End::local(&from), transfers::End::local(&to))]));
                }
                let mut rt = rune::Runtime::new(s, ui::view, (w, h), rune::Env::new(false, 1.0));
                for _ in 0..6 {
                    rt.frame(1.0 / 60.0);
                }
                let mut drawn = Vec::new();
                rt.update(|s, _| drawn = (0..4).map(|p| ui::window_edges(s, p)).collect());
                let rect = |key: &str| rt.presented(key).unwrap_or_else(|| panic!("{layout:?}, queued {queued}: no {key}")).0;
                let panes = match layout {
                    settings::PaneLayout::One => 1,
                    settings::PaneLayout::Two => 2,
                    settings::PaneLayout::Four => 4,
                };
                let at = |a: f32, b: f32| (a - b).abs() < 0.5;
                let (mut left, mut right, mut bottom) = (f32::MAX, f32::MIN, f32::MIN);
                for (p, &edges) in drawn.iter().enumerate().take(panes) {
                    let r = rect(&format!("pane-wrap-{p}"));
                    left = left.min(r[0]);
                    right = right.max(r[0] + r[2]);
                    bottom = bottom.max(r[1] + r[3]);
                    // The card leaves its line out exactly on the sides where it meets the edge.
                    let meets = (at(r[0] + r[2], w), at(r[1] + r[3], h), at(r[0], 0.0));
                    assert_eq!(edges, meets, "{layout:?}, queued {queued}: pane {p} at {r:?} meets (right, bottom, left) {meets:?}, drawn as {edges:?}");
                }
                assert!(at(left, 0.0) && at(right, w), "{layout:?}, queued {queued}: the panes span {left} to {right}, not 0 to {w}");
                if queued {
                    let q = rect("queue");
                    assert!(at(q[0], 0.0) && at(q[0] + q[2], w) && at(q[1] + q[3], h), "{layout:?}: the queue {q:?} meets the window's sides and bottom");
                    assert!(bottom < q[1], "{layout:?}: the panes end at {bottom}, above the queue at {}", q[1]);
                } else {
                    assert!(at(bottom, h), "{layout:?}: the panes end at {bottom}, not at the window's bottom {h}");
                }
            }
        }
    }

    /// One pane whose Details columns end short of its right edge: the header's rule runs on to
    /// the edge, over the bar's gutter, with no empty piece of header there.
    #[test]
    fn the_header_runs_to_the_right_edge_past_the_columns() {
        let mut s = init();
        s.settings.pane_layout = settings::PaneLayout::One;
        s.panes[0].set_entries(Ok(entries(0, 2272)));
        s.panes[0].view_mode = model::ViewMode::Details;
        let total: f32 = s.layout.columns[0].iter().sum();
        let mut rt = rune::Runtime::new(s, ui::view, (1600.0, 1000.0), rune::Env::new(false, 1.0));
        for _ in 0..6 {
            rt.frame(1.0 / 60.0);
        }
        let all = rt.elements();
        let in_list = |key: &str| all.iter().find(|e| !e.exiting && e.path.contains("/list/") && e.key.as_deref() == Some(key)).map(|e| e.rect);
        let viewport = in_list("viewport-0").expect("the viewport");
        let head = in_list("v-head").expect("the header's gutter");
        let rest = in_list("header-rest").expect("the header's rule past the columns");
        assert!(total + 100.0 < viewport[2], "the columns ({total}) end short of the viewport: {viewport:?}");
        assert!((rest[1] - viewport[1]).abs() < 0.5 && (rest[3] - ui::HEADER_H).abs() < 0.5, "as tall as the header, at its top: {rest:?} {viewport:?}");
        assert!(rest[0] <= viewport[0] + total && rest[0] + rest[2] >= head[0] - 0.5, "from the columns to the gutter: {rest:?}, columns end at {}, gutter at {head:?}", viewport[0] + total);
    }

    /// Each wheel choice moves a list by its share of a notch in the first 60 Hz frame after it,
    /// down Details and sideways in List: about a third with the fast glide (as RustyFiles'
    /// does), 7 % with the previous one, all of it with the glide off; and the whole notch once
    /// the glide ends.
    #[test]
    fn each_wheel_choice_moves_its_share_of_a_notch_in_the_first_frame() {
        use settings::WheelScroll;
        let share = |spring: rune::Spring| spring.sample(0.0, 0.0, 1.0, 1.0 / 60.0).0;
        for wheel in WheelScroll::ALL {
            let mut s = init();
            s.cache = cache::Cache::memory_only();
            s.panes[0].set_entries(Ok(entries(0, 1500)));
            let scroll = s.views[0].scroll.clone();
            let mut rt = rune::Runtime::new(s, ui::view, (1600.0, 1000.0), rune::Env::new(false, 1.0));
            // As Opções sets it.
            rt.update(|s, tx| {
                s.settings.wheel_scroll = wheel;
                wheel.apply(tx);
            });
            let frames = |rt: &mut rune::Runtime<State>, n: usize| {
                for _ in 0..n {
                    rt.frame(1.0 / 60.0);
                }
            };
            for list in [model::ViewMode::Details, model::ViewMode::List] {
                rt.update(|s, _| s.panes[0].view_mode = list);
                frames(&mut rt, 6);
                let mut rect = [0.0; 4];
                rt.update(|s, _| rect = s.views[0].rect);
                let along = |at: lasso::Scroll| if list == model::ViewMode::List { at.x } else { at.y };
                let at = along(scroll.get());
                rt.wheel_event(rune::WheelEvent::new(0.0, -100.0).at(rect[0] + rect[2] / 2.0, rect[1] + rect[3] / 2.0).notch(true));
                frames(&mut rt, 1);
                let first = along(scroll.get()) - at;
                frames(&mut rt, 60);
                let whole = along(scroll.get()) - at;
                assert!(whole > 50.0, "{wheel:?} in {list:?}: a notch went {whole}");
                let got = first / whole;
                match wheel {
                    WheelScroll::Fast => assert!(got > 0.3 && (got - share(settings::FAST_WHEEL)).abs() < 0.02, "{list:?}: the fast glide moved {got} of a notch"),
                    WheelScroll::Smooth => assert!(got < 0.1 && (got - share(rune::WheelCurve::FAST_START_SPRING)).abs() < 0.02, "{list:?}: the previous glide moved {got} of a notch"),
                    WheelScroll::Off => assert!(got > 0.999, "{list:?}: with no glide a notch moved {got} of itself"),
                }
            }
        }
    }

    /// Picked in Opções › Animações as a user picks it (the field, then the choice in its menu),
    /// each wheel choice moves the main window's list by its share of a notch in the first
    /// frame after it. Off comes first: the window starts on Rune's own ease, which moves
    /// nothing in that frame.
    #[test]
    fn a_wheel_choice_picked_in_options_moves_the_list_at_once() {
        use settings::WheelScroll;
        let share = |spring: rune::Spring| spring.sample(0.0, 0.0, 1.0, 1.0 / 60.0).0;
        let mut s = init();
        s.cache = cache::Cache::memory_only();
        s.settings = settings::Settings::default();
        s.panes[0].set_entries(Ok(entries(0, 1500)));
        let scroll = s.views[0].scroll.clone();
        let mut rt = rune::Runtime::new(s, ui::view, (1600.0, 1000.0), rune::Env::new(false, 1.0));
        let frames = |rt: &mut rune::Runtime<State>, n: usize| {
            for _ in 0..n {
                rt.frame(1.0 / 60.0);
            }
        };
        let click = |rt: &mut rune::Runtime<State>, key: &str| {
            let (x, y) = rt.find(key).unwrap_or_else(|| panic!("{key}"));
            rt.pointer_down(x, y);
            rt.pointer_up(x, y);
            frames(rt, 2);
        };
        frames(&mut rt, 6);
        for wheel in [WheelScroll::Off, WheelScroll::Smooth, WheelScroll::Fast] {
            rt.update(|s, _| s.dialog = Some(actions::Dialog::Options(Box::new(settings::OptionsView::open(settings::OptionsTab::Animations, &s.settings)))));
            frames(&mut rt, 2);
            click(&mut rt, "wheel-trigger");
            click(&mut rt, &format!("wheel-{wheel:?}"));
            let mut chosen = None;
            rt.update(|s, _| {
                chosen = Some(s.settings.wheel_scroll);
                s.dialog = None;
            });
            assert_eq!(chosen, Some(wheel));
            frames(&mut rt, 6);
            let mut rect = [0.0; 4];
            rt.update(|s, _| rect = s.views[0].rect);
            let at = scroll.get().y;
            rt.wheel_event(rune::WheelEvent::new(0.0, -100.0).at(rect[0] + rect[2] / 2.0, rect[1] + rect[3] / 2.0).notch(true));
            frames(&mut rt, 1);
            let first = scroll.get().y - at;
            frames(&mut rt, 60);
            let whole = scroll.get().y - at;
            assert!(whole > 50.0, "{wheel:?}: a notch went {whole}");
            let got = first / whole;
            match wheel {
                WheelScroll::Fast => assert!(got > 0.3 && (got - share(settings::FAST_WHEEL)).abs() < 0.02, "the fast glide moved {got} of a notch"),
                WheelScroll::Smooth => assert!(got < 0.1 && (got - share(rune::WheelCurve::FAST_START_SPRING)).abs() < 0.02, "the previous glide moved {got} of a notch"),
                WheelScroll::Off => assert!(got > 0.999, "with no glide a notch moved {got} of itself"),
            }
        }
    }

    /// The numbers behind the wheel's choices, as Rune moves a list: the share of a notch in the
    /// first frame at 60 and 144 Hz, and the time to half of it, to 95 % and to where it lands
    /// (Rune's rule: 0.1 pt from the end, slower than 4 pt/s), stepped 1 ms at a time. Run it with
    /// `cargo test -p openexplorer -- --ignored --exact --nocapture tests::wheel_curve_numbers`.
    #[test]
    #[ignore = "measurement"]
    fn wheel_curve_numbers() {
        use settings::WheelScroll;
        let notch = |wheel: WheelScroll, step: f64, frames: usize| {
            let mut s = init();
            s.panes[0].set_entries(Ok(entries(0, 1500)));
            let scroll = s.views[0].scroll.clone();
            let mut rt = rune::Runtime::new(s, ui::view, (1600.0, 1000.0), rune::Env::new(false, 1.0));
            rt.update(|_, tx| wheel.apply(tx));
            for _ in 0..6 {
                rt.frame(1.0 / 60.0);
            }
            let mut rect = [0.0; 4];
            rt.update(|s, _| rect = s.views[0].rect);
            let at = scroll.get().y;
            rt.wheel_event(rune::WheelEvent::new(0.0, -100.0).at(rect[0] + 100.0, rect[1] + 200.0).notch(true));
            (0..frames)
                .map(|_| {
                    rt.frame(step);
                    f64::from(scroll.get().y - at)
                })
                .collect::<Vec<_>>()
        };
        for wheel in WheelScroll::ALL {
            let ys = notch(wheel, 0.001, 1000);
            let whole = *ys.last().unwrap();
            let ms = |part: f64| ys.iter().position(|y| *y >= part * whole).map_or(0, |i| i + 1);
            let lands = ys.iter().rposition(|y| *y != whole).map_or(0, |i| i + 2);
            let at60 = notch(wheel, 1.0 / 60.0, 1)[0] / whole;
            let at144 = notch(wheel, 1.0 / 144.0, 1)[0] / whole;
            println!(
                "{wheel:?}: a notch of {whole:.1} pt; first frame {:.1} % at 60 Hz, {:.1} % at 144 Hz; half in {} ms, 95 % in {} ms, lands in {} ms",
                at60 * 100.0,
                at144 * 100.0,
                ms(0.5),
                ms(0.95),
                lands
            );
        }
    }

    /// What scrolling Details costs on the frames that bring new rows in: Rune mounts them
    /// without running the view (a remount, not a rebuild) when the lists whose rows move allow
    /// it. 2 000 items in both panes, notches 40 ms apart at 240 Hz, 10 runs of 6 notches for each
    /// of the wheel's choices, taken in turn. Run it with
    /// `cargo test --release -p openexplorer -- --ignored --exact --nocapture tests::wheel_rows_entering_cost`.
    #[test]
    #[ignore = "benchmark"]
    fn wheel_rows_entering_cost() {
        use settings::WheelScroll;
        static VIEWS: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
        #[derive(Default)]
        struct Cost {
            entering: Vec<f64>,
            others: Vec<f64>,
            views: usize,
            rebuilds: u64,
            remounts: u64,
        }
        let mut costs: [Cost; 3] = Default::default();
        for run in 0..30 {
            let (wheel, c) = (WheelScroll::ALL[run % 3], &mut costs[run % 3]);
            let mut s = init();
            for p in 0..2 {
                s.panes[p].set_entries(Ok(entries(0, 2000)));
            }
            let view = |s: &State, cx: &mut rune::Cx<State>| {
                VIEWS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                ui::view(s, cx)
            };
            let mut rt = rune::Runtime::new(s, view, (1600.0, 1000.0), rune::Env::new(false, 1.0));
            rt.check_live_only(false);
            rt.update(|_, tx| wheel.apply(tx));
            for _ in 0..6 {
                rt.frame(1.0 / 60.0);
            }
            let mut rect = [0.0; 4];
            rt.update(|s, _| rect = s.views[0].rect);
            rt.frame(1.0 / 60.0);
            let v0 = VIEWS.load(std::sync::atomic::Ordering::Relaxed);
            let (r0, m0) = (rt.stats.rebuilds, rt.stats.remounts);
            for f in 0..60 {
                if f % 10 == 0 {
                    rt.wheel_event(rune::WheelEvent::new(0.0, -400.0 / 3.0).at(rect[0] + 100.0, rect[1] + 200.0).notch(true));
                }
                let c0 = rt.stats.commits;
                let started = std::time::Instant::now();
                rt.frame(1.0 / 240.0);
                let cost = started.elapsed().as_secs_f64() * 1e6;
                if rt.stats.commits > c0 { c.entering.push(cost) } else { c.others.push(cost) }
            }
            c.views += VIEWS.load(std::sync::atomic::Ordering::Relaxed) - v0;
            c.rebuilds += rt.stats.rebuilds - r0;
            c.remounts += rt.stats.remounts - m0;
        }
        let median = |v: &mut Vec<f64>| {
            v.sort_by(f64::total_cmp);
            v.get(v.len() / 2).copied().unwrap_or(0.0)
        };
        for (wheel, c) in WheelScroll::ALL.iter().zip(&mut costs) {
            println!(
                "{wheel:?}: Details, rows entering: {} frames, median {:.0} µs, worst {:.0} µs; {} view runs, {} rebuilds, {} remounts; other frames median {:.0} µs",
                c.entering.len(),
                median(&mut c.entering),
                c.entering.last().copied().unwrap_or(0.0),
                c.views,
                c.rebuilds,
                c.remounts,
                median(&mut c.others)
            );
        }
    }

    /// Transferring local files into a folder with collisions prompts via Dialog::Conflict,
    /// supports Replace, Skip, KeepBoth, ReplaceNewer, Apply-to-all, and Cancel.
    #[test]
    fn a_transfer_into_existing_files_prompts_and_honours_choices() {
        let mut s = init();
        s.cache = cache::Cache::memory_only();
        let root = std::env::temp_dir().join(format!("oe-conflict-e2e-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let src_dir = root.join("src");
        let dst_dir = root.join("dst");
        std::fs::create_dir_all(&src_dir).unwrap();
        std::fs::create_dir_all(&dst_dir).unwrap();
        std::fs::write(src_dir.join("a.txt"), "new-a").unwrap();
        std::fs::write(src_dir.join("b.txt"), "new-b").unwrap();
        std::fs::write(dst_dir.join("a.txt"), "old-a").unwrap();
        std::fs::write(dst_dir.join("b.txt"), "old-b").unwrap();

        let sources = vec![src_dir.join("a.txt"), src_dir.join("b.txt")];
        actions::local_transfer(&mut s, transfers::Op::Copy, sources, dst_dir.clone(), vec![], None);

        let start = std::time::Instant::now();
        let mut prompts = 0usize;
        while start.elapsed() < std::time::Duration::from_secs(10) {
            poll(&mut s, 0.0, &mut Tx::default());
            if matches!(&s.dialog, Some(actions::Dialog::Conflict(_))) {
                prompts += 1;
                if prompts == 1 {
                    actions::answer_conflict(&mut s, Some(conflict::Choice::Skip));
                } else {
                    actions::answer_conflict(&mut s, Some(conflict::Choice::KeepBoth));
                }
            }
            if !actions::transfers_running(&s) && s.dialog.is_none() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        assert_eq!(prompts, 2);
        assert_eq!(std::fs::read_to_string(dst_dir.join("a.txt")).unwrap(), "old-a");
        assert_eq!(std::fs::read_to_string(dst_dir.join("b.txt")).unwrap(), "old-b");
        assert_eq!(std::fs::read_to_string(dst_dir.join("b (2).txt")).unwrap(), "new-b");

        // Cancel from the conflict dialog aborts remaining items cleanly.
        clash_scene(&mut s, true);
        assert!(matches!(&s.dialog, Some(actions::Dialog::Conflict(p)) if p.may_have_more && !p.apply_all));
        actions::toggle_conflict_all(&mut s);
        assert!(matches!(&s.dialog, Some(actions::Dialog::Conflict(p)) if p.apply_all));
        actions::answer_conflict(&mut s, None);
        assert!(s.dialog.is_none());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn conflict_dialog_lays_out_in_light_and_dark_themes() {
        for dark in [false, true] {
            let mut s = init();
            s.settings.theme = if dark { settings::Theme::Dark } else { settings::Theme::Light };
            clash_scene(&mut s, true);
            let mut rt = rune::Runtime::new(s, ui::view, (1400.0, 900.0), rune::Env::new(dark, 1.0));
            for _ in 0..3 {
                rt.frame(1.0 / 60.0);
            }
            for key in ["conflict-replace", "conflict-skip", "conflict-keep-both", "conflict-replace-newer", "conflict-cancel"] {
                let found = rt.elements().into_iter().find(|e| e.key.as_deref() == Some(key)).unwrap_or_else(|| panic!("missing {key} (dark={dark})"));
                assert!(found.rect[2] > 0.0 && found.rect[3] > 0.0, "{key} has empty rect: {:?}", found.rect);
            }
        }
    }

    #[test]
    fn a_streamed_listing_keeps_every_page() {
        let mut s = init();
        s.cache = cache::Cache::memory_only();
        s.panes[1].go(Location::Drive { email: "t@t".into(), space: Space::Shared { id: "0AAx".into(), name: "x".into() }, path: vec![("big".into(), "Grande".into())] });
        s.live[1].store(7, Ordering::Relaxed);
        let pages = [1000, 1000, 1000, 1000, 1000, 720];
        let mut from = 0;
        for (i, n) in pages.iter().enumerate() {
            let part = Part::Page { first: i == 0, more: i + 1 < pages.len() };
            s.outbox.send(Msg::Listed { pane: 1, request: 7, part, result: Ok(entries(from, *n)), at: None }).unwrap();
            from += n;
        }
        poll(&mut s, 0.0, &mut Tx::default());
        assert_eq!(s.panes[1].entries.len(), 5720);
        assert!(!s.panes[1].loading);
    }

    /// Each item a Drive job moved shows in its new folder as soon as Google answered: it leaves
    /// the pane it came from and arrives, in order, in the one it went to, the kept listings
    /// with them. The job's end then reads neither folder again, unless the panes missed a
    /// change (a merge) or a listing of the folder was still coming in.
    #[test]
    fn a_drive_move_shows_as_google_answers_each_item() {
        let mut s = init();
        s.cache = cache::Cache::memory_only();
        let file = |id: &str, name: &str| Entry { id: id.into(), name: name.into(), is_dir: false, size: Some(1), modified: None, target: None, mime: None, md5: None, starred: false, drive_origin: None };
        let folder = |id: &str| Location::Drive { email: "t@t".into(), space: Space::MyDrive, path: vec![(id.into(), id.into())] };
        let (left, right) = (folder("a"), folder("b"));
        for (p, loc, items) in [(0, &left, vec![file("1", "nota.txt"), file("2", "foto.jpg")]), (1, &right, vec![file("3", "zebra.txt")])] {
            s.panes[p].go(loc.clone());
            s.panes[p].set_entries(Ok(items.clone()));
            s.cache.put(cache::key(loc).unwrap(), Arc::new(items), None);
        }
        s.panes[1].selected.insert("3".into());
        s.panes[0].selected = ["1".to_string(), "2".to_string()].into();
        let names = |s: &State, p: usize| s.panes[p].entries.iter().map(|e| e.name.clone()).collect::<Vec<_>>();
        let kept = |s: &State, loc: &Location| {
            let mut ids: Vec<String> = s.cache.get(&cache::key(loc).unwrap()).unwrap().entries.iter().map(|e| e.id.clone()).collect();
            ids.sort();
            ids
        };

        // "nota.txt" moved, as Google has it now (renamed on the way, say).
        let there = Entry { name: "nota (2).txt".into(), ..file("1", "nota.txt") };
        s.outbox.send(Msg::Placed(Box::new(actions::Placed { left: Some((left.clone(), "1".into())), arrived: Some((right.clone(), there)) }))).unwrap();
        poll(&mut s, 0.0, &mut Tx::default());
        assert_eq!(names(&s, 0), ["foto.jpg"]);
        assert_eq!(names(&s, 1), ["nota (2).txt", "zebra.txt"], "in the pane's order");
        assert_eq!(s.panes[0].selected, ["2".to_string()].into(), "what left isn't selected");
        assert_eq!((kept(&s, &left), kept(&s, &right)), (vec!["2".to_string()], vec!["1".to_string(), "3".to_string()]));
        // One that replaced "zebra.txt": that one left.
        s.outbox.send(Msg::Placed(Box::new(actions::Placed { left: Some((right.clone(), "3".into())), arrived: None }))).unwrap();
        poll(&mut s, 0.0, &mut Tx::default());
        assert_eq!(names(&s, 1), ["nota (2).txt"]);

        // Whether a folder is read again shows in its pane's request number: a reading starts a
        // real listing on another thread, whose answer (this machine's, without an account) may
        // come in during the same poll and end the loading.
        let reads = |s: &State| (s.live[0].load(Ordering::Relaxed), s.live[1].load(Ordering::Relaxed));

        // The job ends with every change taken: neither folder is read again.
        let before = reads(&s);
        s.outbox.send(Msg::Settled(vec![right.clone(), left.clone()])).unwrap();
        s.outbox.send(Msg::Done { reload: vec![right.clone(), left.clone()], result: Ok("Movido: 1 item.".into()) }).unwrap();
        poll(&mut s, 0.0, &mut Tx::default());
        assert_eq!(reads(&s), before, "not read again");
        assert!(s.settled.is_empty(), "settled for that job only");
        assert_eq!(names(&s, 1), ["nota (2).txt"]);
        // A job whose changes the panes didn't all take, or a folder still listing, is read again.
        s.panes[0].loading = true;
        let before = reads(&s);
        s.outbox.send(Msg::Settled(vec![right.clone(), left.clone()])).unwrap();
        s.outbox.send(Msg::Done { reload: vec![right.clone(), left.clone()], result: Ok(String::new()) }).unwrap();
        poll(&mut s, 0.0, &mut Tx::default());
        assert_eq!(reads(&s), (before.0 + 1, before.1), "only the folder still listing is read again");
        let before = reads(&s);
        s.outbox.send(Msg::Done { reload: vec![right.clone()], result: Ok(String::new()) }).unwrap();
        poll(&mut s, 0.0, &mut Tx::default());
        assert_eq!(reads(&s), (before.0, before.1 + 1), "read again");

        // Moved out of search results, the item leaves the folder Drive named, by its id alone,
        // in the pane that shows it there.
        s.panes[0].loading = false;
        let named = Location::Drive { email: "t@t".into(), space: Space::MyDrive, path: vec![("a".into(), String::new())] };
        s.outbox.send(Msg::Placed(Box::new(actions::Placed { left: Some((named, "2".into())), arrived: None }))).unwrap();
        poll(&mut s, 0.0, &mut Tx::default());
        assert!(names(&s, 0).is_empty() && kept(&s, &left).is_empty());
        // A pane still reading a folder when an item arrives there: the job's end reads it
        // again, settled or not, since that reading may predate the item.
        s.panes[1].loading = true;
        s.live[1].store(9, Ordering::Relaxed);
        s.outbox.send(Msg::Placed(Box::new(actions::Placed { left: None, arrived: Some((right.clone(), file("4", "nova.txt"))) }))).unwrap();
        s.outbox.send(Msg::Listed { pane: 1, request: 9, part: Part::WHOLE, result: Ok(vec![file("1", "nota (2).txt")]), at: None }).unwrap();
        poll(&mut s, 0.0, &mut Tx::default());
        assert!(!s.panes[1].loading && names(&s, 1) == ["nota (2).txt"], "the older listing landed over it");
        let before = reads(&s);
        s.outbox.send(Msg::Settled(vec![right.clone()])).unwrap();
        s.outbox.send(Msg::Done { reload: vec![right.clone()], result: Ok(String::new()) }).unwrap();
        poll(&mut s, 0.0, &mut Tx::default());
        assert!(reads(&s).1 == before.1 + 1 && s.relist.is_empty(), "read again");
    }

    /// A fresh listing's last page keeps where in the change log it's valid; a cached listing
    /// the log proved unchanged ends the loading without touching what the pane shows, and an
    /// answer for a folder left since is dropped.
    #[test]
    fn listings_keep_their_position_and_an_unchanged_one_just_stops_loading() {
        let mut s = init();
        s.cache = cache::Cache::memory_only();
        let loc = Location::Drive { email: "t@t".into(), space: Space::MyDrive, path: vec![("pasta".into(), "Pasta".into())] };
        let k = cache::key(&loc).unwrap();
        s.panes[1].go(loc);
        s.live[1].store(7, Ordering::Relaxed);
        let at = |token: &str| Some(cache::Pos { token: token.into(), fetched: 1 });
        s.outbox.send(Msg::Listed { pane: 1, request: 7, part: Part::Page { first: true, more: true }, result: Ok(entries(0, 1000)), at: None }).unwrap();
        s.outbox.send(Msg::Listed { pane: 1, request: 7, part: Part::Page { first: false, more: false }, result: Ok(entries(1000, 5)), at: at("t1") }).unwrap();
        poll(&mut s, 0.0, &mut Tx::default());
        assert_eq!(s.cache.get(&k).map(|l| (l.entries.len(), l.pos.clone())), Some((1005, at("t1"))));
        // Opened again: the cached listing shows, then the log proves it unchanged.
        s.panes[1].loading = true;
        s.live[1].store(8, Ordering::Relaxed);
        let listing = cache::Listing { pos: at("t2"), ..s.cache.get(&k).unwrap().clone() };
        s.outbox.send(Msg::Unchanged { pane: 1, request: 7, listing: listing.clone() }).unwrap();
        poll(&mut s, 0.0, &mut Tx::default());
        assert!(s.panes[1].loading, "an answer for an older request is dropped");
        s.outbox.send(Msg::Unchanged { pane: 1, request: 8, listing }).unwrap();
        poll(&mut s, 0.0, &mut Tx::default());
        assert!(!s.panes[1].loading);
        assert_eq!(s.panes[1].entries.len(), 1005);
        assert_eq!(s.cache.get(&k).unwrap().pos, at("t2"));
        // The app changed the folder itself: on reopening it's read whole.
        let here = s.panes[1].loc.clone();
        changed_here(&mut s, &[here]);
        assert_eq!(s.cache.get(&k).unwrap().pos, None);
    }

    /// Atualizar and every reload read a Drive folder whole; only opening it may skip that.
    #[test]
    fn only_opening_a_folder_may_keep_its_cached_listing() {
        let mut s = init();
        s.cache = cache::Cache::memory_only();
        let loc = Location::Drive { email: "t@t".into(), space: Space::MyDrive, path: vec![] };
        assert!(checks(&s, &loc, false).0.is_some());
        let (check, provable) = checks(&s, &loc, true);
        assert!(check.is_none() && provable.is_some(), "a refresh still records where its listing is valid");
        let shared = Location::Drive { email: "t@t".into(), space: Space::Shared { id: "0A".into(), name: "E".into() }, path: vec![] };
        assert!(checks(&s, &shared, false).0.is_none());
    }

    /// What a screen reader hears from the notice at app clock `now`.
    fn heard(s: &mut State, now: f64) -> Vec<(String, LiveRegion)> {
        let mut said = Vec::new();
        notice(s, now, &mut |text, how| said.push((text, how)));
        said
    }

    /// Each message the notice starts for is said once: an error at once, anything else when
    /// the reader is idle. Asked again while it shows, it isn't repeated; once it has gone, the
    /// same words are said again.
    #[test]
    fn each_notice_is_announced_once() {
        let mut s = init();
        s.cache = cache::Cache::memory_only();
        let polite = |m: &str| vec![(m.to_string(), LiveRegion::Polite)];
        s.status = "Copiado: 3 itens.".into();
        assert_eq!(heard(&mut s, 0.0), polite("Copiado: 3 itens."));
        assert_eq!(heard(&mut s, 0.1), []);
        s.status = "Copiado: 3 itens.".into();
        assert_eq!(heard(&mut s, 1.0), []);
        // An operation that failed interrupts; the message after it doesn't.
        // (`Msg::Done` does this with its error; sent through `poll` it would write the log.)
        fail(&mut s, "Sem permissão para excluir.".into());
        assert_eq!(heard(&mut s, 1.6), [("Sem permissão para excluir.".to_string(), LiveRegion::Assertive)]);
        s.status = "Movido: 1 item.".into();
        assert_eq!(heard(&mut s, 2.0), polite("Movido: 1 item."));
        // Gone after its time, then said again.
        assert_eq!(heard(&mut s, 2.0 + NOTICE_SECS), []);
        assert!(s.status.is_empty());
        s.status = "Movido: 1 item.".into();
        assert_eq!(heard(&mut s, 10.0), polite("Movido: 1 item."));
    }

    /// Shift+F10 and the Menu key open the list's context menu: on the folder at the top of
    /// the rows with nothing selected, else under the cursor's row. F10 alone, or with Ctrl,
    /// doesn't.
    #[test]
    fn the_keyboard_opens_the_context_menu() {
        let mut s = init();
        s.cache = cache::Cache::memory_only();
        s.panes[1].set_entries(Ok(entries(0, 50)));
        s.panes[1].selected.clear();
        let h = lasso::HEADER_H + 10.0 * ROW_H;
        s.views[1].rect = [400.0, 100.0, 600.0, h];
        s.views[1].scroll.set(lasso::Scroll { x: 0.0, y: 0.0, max_x: 0.0, max_y: 40.0 * ROW_H + 2.0 * ROW_H, h, w: 400.0 });
        let mut tx = Tx::default();
        let ev = |key, mods| KeyEvent { key, mods };
        let shift = Mods { shift: true, ..Mods::default() };
        assert!(!key(&mut s, 1, &ev(Key::Function(10), Mods::default()), &mut tx));
        assert!(!key(&mut s, 1, &ev(Key::ContextMenu, Mods { cmd: true, ..Mods::default() }), &mut tx));
        assert!(s.menu.is_none());
        let top = 100.0 + lasso::HEADER_H;
        s.active = 0;
        assert!(key(&mut s, 1, &ev(Key::Function(10), shift), &mut tx));
        assert_eq!(s.menu, Some((1, rune::PointerPress { x: 424.0, y: top })));
        assert_eq!(s.active, 1);
        s.menu = None;
        click(&mut s, 1, "f2", Mods::default());
        click(&mut s, 1, "f4", Mods { cmd: true, ..Mods::default() });
        assert!(key(&mut s, 1, &ev(Key::ContextMenu, Mods::default()), &mut tx));
        assert_eq!(s.menu, Some((1, rune::PointerPress { x: 424.0, y: top + 5.0 * ROW_H })));
        // The cursor left the selection: the menu goes under the first selected row.
        s.panes[1].cursor = Some("f9".into());
        assert!(key(&mut s, 1, &ev(Key::ContextMenu, Mods::default()), &mut tx));
        assert_eq!(s.menu, Some((1, rune::PointerPress { x: 424.0, y: top + 3.0 * ROW_H })));
    }

    #[test]
    fn finished_downloads_stay_until_cleared_unless_auto_clear_is_on() {
        let mut s = init();
        s.settings = settings::Settings::default();
        assert!(!s.settings.clear_completed);

        let end = |name: &str| transfers::End::local(std::path::Path::new(name));
        let batch = transfers::queue(
            &mut s.transfers,
            None,
            transfers::Op::Download,
            [(end(r"C:\a.zip"), end(r"D:\a.zip")), (end(r"C:\b.zip"), end(r"D:\b.zip"))],
        );
        s.transfers[0].progress.begin();
        s.transfers[0].progress.end(Ok(()));
        s.transfers[1].progress.begin();
        s.transfers[1].progress.end(Err("falha".into()));

        // By default, completed transfers stay in the queue across `poll` and show the clear button.
        let mut tx = Tx::default();
        poll(&mut s, 0.1, &mut tx);
        assert_eq!(s.transfers.len(), 2);

        let mut rt = rune::Runtime::new(s, ui::view, (1280.0, 800.0), rune::Env::new(false, 1.0));
        rt.frame(1.0 / 60.0);
        assert!(rt.elements().into_iter().any(|e| e.key.as_deref() == Some("queue-clear")));

        // Manual clear removes finished rows from the queue.
        rt.update(|s, _| {
            actions::clear_transfers(s);
            assert!(s.transfers.is_empty());

            // With `clear_completed` enabled, `poll` removes Done rows and keeps Failed ones.
            let batch2 = transfers::queue(
                &mut s.transfers,
                None,
                transfers::Op::Download,
                [(end(r"C:\c.zip"), end(r"D:\c.zip")), (end(r"C:\d.zip"), end(r"D:\d.zip"))],
            );
            s.transfers[0].progress.begin();
            s.transfers[0].progress.end(Ok(()));
            s.transfers[1].progress.begin();
            s.transfers[1].progress.end(Err("falha".into()));
            s.settings.clear_completed = true;
            poll(s, 0.2, &mut Tx::default());
            assert_eq!(s.transfers.len(), 1);
            assert_eq!(s.transfers[0].progress.stage(), ops::Stage::Failed);
            drop(batch2);
        });

        // The auto-clear option lives in Options -> Transfers, not General.
        rt.update(|s, _| {
            s.dialog = Some(actions::Dialog::Options(Box::new(settings::OptionsView::open(settings::OptionsTab::General, &s.settings))));
        });
        rt.frame(1.0 / 60.0);
        assert!(!rt.elements().into_iter().any(|e| e.key.as_deref() == Some("opt-clear-done")));

        rt.update(|s, _| {
            s.dialog = Some(actions::Dialog::Options(Box::new(settings::OptionsView::open(settings::OptionsTab::Transfers, &s.settings))));
        });
        rt.frame(1.0 / 60.0);
        assert!(rt.elements().into_iter().any(|e| e.key.as_deref() == Some("opt-clear-done")));

        drop(batch);
    }

    /// Pesquisar opções keeps the sections that hold what is typed, in their name or a setting's,
    /// whatever the case and accents; nothing typed keeps them all.
    #[test]
    fn options_search_finds_the_sections_that_hold_it() {
        use settings::OptionsTab::*;
        assert_eq!(ui::found_tabs(""), settings::OptionsTab::ALL.to_vec());
        assert_eq!(ui::found_tabs("  ZEBRA "), vec![Animations]);
        assert_eq!(ui::found_tabs("mega"), vec![Cache]);
        assert_eq!(ui::found_tabs(&t!("ui.third_party_licenses").to_uppercase()), vec![General], "Sobre's Licenças de terceiros");
        assert_eq!(ui::found_tabs("Ctrl+C"), vec![Animations]);
        assert!(ui::found_tabs("xyzzy").is_empty());
        assert_eq!(ui::fold("Ação Rápida Ç"), "acao rapida c");
    }

    /// Opções grows with the window, 62 % of its width and 80 % of its height, never under the
    /// old 840 × 608 points, and stays whole inside a window too small for that.
    #[test]
    fn options_grow_with_the_window() {
        for (w, h, want_w, want_h) in [
            (2560.0_f32, 1440.0_f32, 2560.0 * 0.62, 1440.0_f32 * 0.8),
            (1920.0, 1080.0, 1920.0 * 0.62, 1080.0 * 0.8),
            (1280.0, 800.0, 840.0, 800.0 * 0.8),
            (1000.0, 700.0, 840.0, 608.0),
            (900.0, 600.0, 840.0, 600.0 - 32.0),
            (860.0, 600.0, 860.0 - 32.0, 600.0 - 32.0),
        ] {
            let mut s = init();
            s.dialog = Some(actions::Dialog::Options(Box::new(settings::OptionsView::open(settings::OptionsTab::General, &s.settings))));
            let mut rt = rune::Runtime::new(s, ui::view, (w, h), rune::Env::new(false, 1.0));
            for _ in 0..60 {
                rt.frame(1.0 / 60.0);
            }
            let d = rt.presented("options-dialog").expect("Opções").0;
            // The dialog's edge pads its body by a point on each side; the layer around it pads 16.
            let want_h = (want_h + 2.0).min(h - 32.0);
            assert!((d[2] - want_w).abs() < 1.0, "{w}×{h}: Opções {d:?} is {want_w} wide");
            assert!((d[3] - want_h).abs() < 1.0, "{w}×{h}: Opções {d:?} is {want_h} tall");
            assert!(d[0] >= 0.0 && d[1] >= 0.0 && d[0] + d[2] <= w && d[1] + d[3] <= h, "{w}×{h}: Opções {d:?} inside the window");
            // Concluído's footer whole, inside the dialog's edge.
            let f = rt.presented("opt-footer").expect("the footer").0;
            assert!(f[1] + f[3] <= d[1] + d[3] - 1.0 + 0.01, "{w}×{h}: the footer {f:?} inside Opções {d:?}");
        }
    }

    /// Opções' choices among a few open in a menu under their field: choosing one takes it and
    /// closes the menu, and Esc or a press outside closes the menu alone, leaving Opções open.
    /// With the field focused, ↑ and ↓ choose too.
    #[test]
    fn options_choices_open_in_a_menu() {
        let mut s = init();
        s.settings = settings::Settings::default();
        s.dialog = Some(actions::Dialog::Options(Box::new(settings::OptionsView::open(settings::OptionsTab::General, &s.settings))));
        let mut rt = rune::Runtime::new(s, ui::view, (1600.0, 1000.0), rune::Env::new(false, 1.0));
        rt.frame(1.0 / 60.0);
        let click = |rt: &mut rune::Runtime<State>, key: &str| {
            let (x, y) = rt.find(key).unwrap_or_else(|| panic!("{key}"));
            rt.pointer_down(x, y);
            rt.pointer_up(x, y);
            rt.frame(1.0 / 60.0);
            rt.frame(1.0 / 60.0);
        };
        let shown = |rt: &mut rune::Runtime<State>| {
            let mut out = (None, settings::TextFont::System, settings::OptionsTab::Logs);
            rt.update(|s, _| {
                let Some(actions::Dialog::Options(opt)) = &s.dialog else { panic!("Opções closed") };
                out = (opt.menu, s.settings.font, opt.tab);
            });
            out
        };
        use settings::{OptionsTab::General, TextFont::*};
        assert!(rt.find("font-Inter").is_none());

        // Opened, then Inter chosen.
        click(&mut rt, "font-trigger");
        assert_eq!(shown(&mut rt), (Some("font"), System, General));
        click(&mut rt, "font-Inter");
        assert_eq!(shown(&mut rt), (None, Inter, General));
        assert!(rt.find("font-Inter").is_none());

        // Esc closes the menu, not Opções.
        click(&mut rt, "font-trigger");
        rt.key(KeyEvent { key: Key::Escape, mods: Mods::default() });
        rt.frame(1.0 / 60.0);
        assert_eq!(shown(&mut rt), (None, Inter, General));

        // So does a press outside it, on another section, which stays as it was.
        click(&mut rt, "font-trigger");
        click(&mut rt, "opt-tab-Animations");
        assert_eq!(shown(&mut rt), (None, Inter, General));

        // With the field focused, ↑ and ↓ choose, without opening the menu; Esc, closing the
        // menu, leaves the focus on the field.
        click(&mut rt, "font-trigger");
        rt.key(KeyEvent { key: Key::Escape, mods: Mods::default() });
        rt.frame(1.0 / 60.0);
        for (key, font) in [(Key::Up, System), (Key::Up, System), (Key::Down, Inter)] {
            rt.key(KeyEvent { key, mods: Mods::default() });
            rt.frame(1.0 / 60.0);
            assert_eq!(shown(&mut rt), (None, font, General));
        }
    }

    /// Opções › Transferências takes the transfers at once typed, as the rule editor takes its
    /// numbers: one past the bounds counts as the bound and shows so once the field is left, text
    /// that is no number changes nothing, and ▲ ▼ step within the bounds.
    #[test]
    fn transfers_at_once_are_typed_or_stepped() {
        let mut s = init();
        s.settings = settings::Settings::default();
        s.dialog = Some(actions::Dialog::Options(Box::new(settings::OptionsView::open(settings::OptionsTab::Transfers, &s.settings))));
        let mut rt = rune::Runtime::new(s, ui::view, (1600.0, 1000.0), rune::Env::new(false, 1.0));
        rt.frame(1.0 / 60.0);
        let click = |rt: &mut rune::Runtime<State>, key: &str| {
            let (x, y) = rt.find(key).unwrap_or_else(|| panic!("{key}"));
            rt.pointer_down(x, y);
            rt.pointer_up(x, y);
            rt.frame(1.0 / 60.0);
        };
        let press = |rt: &mut rune::Runtime<State>, key: Key| {
            rt.key(KeyEvent { key, mods: Mods::default() });
            rt.frame(1.0 / 60.0);
        };
        let typed = |rt: &mut rune::Runtime<State>, what: &str| {
            for ch in what.chars() {
                rt.key(KeyEvent { key: Key::Text(ch.to_string()), mods: Mods::default() });
            }
            rt.frame(1.0 / 60.0);
        };
        let shown = |rt: &mut rune::Runtime<State>| {
            let mut out = (0, 0, String::new(), String::new());
            rt.update(|s, _| {
                let Some(actions::Dialog::Options(opt)) = &s.dialog else { panic!("Opções closed") };
                out = (s.settings.uploads, s.settings.downloads, opt.uploads.text.clone(), opt.downloads.text.clone());
            });
            out
        };
        assert_eq!(shown(&mut rt), (4, 4, "4".into(), "4".into()));

        // 4 erased and 7 typed in its place.
        click(&mut rt, "uploads");
        press(&mut rt, Key::End);
        press(&mut rt, Key::Backspace);
        typed(&mut rt, "7");
        assert_eq!(shown(&mut rt), (7, 4, "7".into(), "4".into()));
        // No number: nothing changes.
        typed(&mut rt, "x");
        assert_eq!(shown(&mut rt).0, 7);
        press(&mut rt, Key::Backspace);
        press(&mut rt, Key::Backspace);
        // 50, past the bounds: 10 is taken, and shows once Tab leaves the field.
        typed(&mut rt, "50");
        assert_eq!(shown(&mut rt), (10, 4, "50".into(), "4".into()));
        press(&mut rt, Key::Tab);
        assert_eq!(shown(&mut rt), (10, 4, "10".into(), "4".into()));
        // Left empty, the field shows again the number in use: 1, which erasing 10 went by.
        click(&mut rt, "uploads");
        press(&mut rt, Key::End);
        press(&mut rt, Key::Backspace);
        press(&mut rt, Key::Backspace);
        assert_eq!(shown(&mut rt), (1, 4, String::new(), "4".into()));
        press(&mut rt, Key::Tab);
        assert_eq!(shown(&mut rt), (1, 4, "1".into(), "4".into()));
        // And back to 10.
        click(&mut rt, "uploads");
        press(&mut rt, Key::End);
        press(&mut rt, Key::Backspace);
        typed(&mut rt, "10");
        assert_eq!(shown(&mut rt), (10, 4, "10".into(), "4".into()));

        // ▲ and ▼, and ▲ at the most changes nothing.
        click(&mut rt, "downloads-up");
        assert_eq!(shown(&mut rt), (10, 5, "10".into(), "5".into()));
        click(&mut rt, "downloads-dn");
        click(&mut rt, "downloads-dn");
        assert_eq!(shown(&mut rt), (10, 3, "10".into(), "3".into()));
        click(&mut rt, "uploads-up");
        assert_eq!(shown(&mut rt), (10, 3, "10".into(), "3".into()));

        // Opened again, Opções shows what was kept.
        rt.update(|s, _| s.dialog = Some(actions::Dialog::Options(Box::new(settings::OptionsView::open(settings::OptionsTab::Transfers, &s.settings)))));
        rt.frame(1.0 / 60.0);
        assert_eq!(shown(&mut rt), (10, 3, "10".into(), "3".into()));
    }

    fn f_my_template() -> DriveFile {
        DriveFile { id: "f2".into(), name: "Filme.mkv".into(), is_dir: false, size: Some(1), modified: None, mime: "video/x-matroska".into(), target: None, starred: false, md5: None, drive_id: None, owned_by_me: Some(true) }
    }

    #[test]
    fn drive_origin_and_folder_in_for_global_drive_search() {
        let sd = HashMap::from([("0AA".into(), "Séries／HD".into())]);
        let f_sd = DriveFile {
            id: "f1".into(),
            name: "Lost".into(),
            is_dir: true,
            size: None,
            modified: None,
            mime: openexplorer_gdrive::api::FOLDER_MIME.into(),
            target: None,
            starred: false,
            md5: None,
            drive_id: Some("0AA".into()),
            owned_by_me: Some(false),
        };
        let o_single = make_drive_origin("a@b", &f_sd, &sd, false);
        assert_eq!(o_single.label, "Séries／HD");
        let o_multi = make_drive_origin("a@b", &f_sd, &sd, true);
        assert_eq!(o_multi.label, "a@b · Séries／HD");

        let f_my = DriveFile { drive_id: None, owned_by_me: Some(true), ..f_sd.clone() };
        assert_eq!(make_drive_origin("a@b", &f_my, &sd, false).label, "Meu Drive");
        let f_swm = DriveFile { drive_id: None, owned_by_me: Some(false), ..f_sd.clone() };
        assert_eq!(make_drive_origin("a@b", &f_swm, &sd, true).label, "a@b · Compartilhados comigo");

        // A folder found in every account opens under that account's search for the same words,
        // wherever it sits (a shared drive, My Drive, shared with the account).
        let global = Location::DriveSearch(Box::new(model::DriveSearch { text: "lost".into() }));
        let under_search = |email: &str, id: &str, name: &str| Location::Drive {
            email: email.into(),
            space: Space::Search(Box::new(model::Search { text: "lost".into(), within: openexplorer_gdrive::search::Within::Everything, place: actions::all_of_drive() })),
            path: vec![(id.into(), name.into())],
        };
        assert_eq!(folder_in(&global, &entry_of_search("a@b", f_sd, &sd, true)), under_search("a@b", "f1", "Lost"));
        assert_eq!(folder_in(&global, &entry_of_search("c@d", f_my, &sd, true)), under_search("c@d", "f1", "Lost"));
        assert_eq!(folder_in(&global, &entry_of_search("a@b", f_swm, &sd, true)), under_search("a@b", "f1", "Lost"));
        // Up from it goes back to that account's results.
        let mut opened = under_search("a@b", "f1", "Lost");
        if let Location::Drive { path, .. } = &mut opened {
            path.pop();
        }
        assert!(opened.is_drive_search());

        // A shared drive's name not known when the results came is taken once it arrives.
        let mut s = init();
        s.accounts.push(openexplorer_gdrive::store::StoredAccount { email: "a@b".into(), name: "A".into(), client_id: String::new() });
        let unknown = DriveFile { drive_id: Some("0BB".into()), owned_by_me: Some(false), ..f_my_template() };
        s.panes[1].go(global.clone());
        s.panes[1].set_entries(Ok(vec![entry_of_search("a@b", unknown, &HashMap::new(), true)]));
        assert_eq!(s.panes[1].entries[0].drive_origin.as_ref().unwrap().label, "a@b · Drive compartilhado");
        s.shared_drive_names.insert("a@b".into(), HashMap::from([("0BB".into(), "Filmes".into())]));
        name_shared_drives(&mut s, "a@b");
        assert_eq!(s.panes[1].entries[0].drive_origin.as_ref().unwrap().label, "a@b · Filmes");
    }

    /// A folder of a Drive search's results (one account's or every account's) opens where it
    /// really sits, so the tree opens down to it and Up goes to its real parent; folders
    /// anywhere else open at once.
    #[test]
    fn a_folder_found_on_drive_opens_where_it_sits() {
        use openexplorer_gdrive::api::{Place, Top};
        let sd = HashMap::new();
        let folder = DriveFile { id: "f1".into(), name: "Temp 3".into(), is_dir: true, drive_id: None, owned_by_me: Some(true), ..f_my_template() };
        let global = Location::DriveSearch(Box::new(model::DriveSearch { text: "temp".into() }));
        let found = entry_of_search("a@b", folder.clone(), &sd, true);
        assert_eq!(actions::found_folder(&global, &found), Some(("a@b".into(), "f1".into())));
        // One account's search, whose entries may carry no origin.
        let search = model::Search { text: "temp".into(), within: openexplorer_gdrive::search::Within::Everything, place: actions::all_of_drive() };
        let one = Location::Drive { email: "c@d".into(), space: Space::Search(Box::new(search)), path: Vec::new() };
        assert!(one.is_drive_search());
        let plain = entry_of(folder.clone());
        assert_eq!(actions::found_folder(&one, &plain), Some(("c@d".into(), "f1".into())));
        // A shortcut opens its target.
        let shortcut = Entry { target: Some("t9".into()), ..plain.clone() };
        assert_eq!(actions::found_folder(&one, &shortcut), Some(("c@d".into(), "t9".into())));
        // Files, and folders already inside a folder, open as before.
        assert_eq!(actions::found_folder(&one, &Entry { is_dir: false, ..plain.clone() }), None);
        let inside = folder_in(&one, &plain);
        assert!(!inside.is_drive_search());
        assert_eq!(actions::found_folder(&inside, &plain), None);
        assert_eq!(actions::found_folder(&Location::drive("c@d", Space::MyDrive), &plain), None);

        // Where it opens, from where Drive says it sits.
        let place = |top, folders: &[(&str, &str)]| Place { top, folders: folders.iter().map(|(i, n)| (i.to_string(), n.to_string())).collect(), name: "Temp 3".into(), is_folder: true };
        let streaming = [("s1", "Séries"), ("s2", "Streaming")];
        assert_eq!(
            address::folder_location("a@b".into(), "f1", place(Top::MyDrive, &streaming)),
            Location::Drive { email: "a@b".into(), space: Space::MyDrive, path: vec![("s1".into(), "Séries".into()), ("s2".into(), "Streaming".into()), ("f1".into(), "Temp 3".into())] }
        );
        let shared = Top::SharedDrive { id: "0AA".into(), name: "Filmes".into() };
        assert_eq!(
            address::folder_location("a@b".into(), "f1", place(shared.clone(), &[("s2", "Streaming")])),
            Location::Drive { email: "a@b".into(), space: Space::Shared { id: "0AA".into(), name: "Filmes".into() }, path: vec![("s2".into(), "Streaming".into()), ("f1".into(), "Temp 3".into())] }
        );
        // A shared drive found is the drive itself.
        assert_eq!(address::folder_location("a@b".into(), "0AA", place(shared, &[])), Location::Drive { email: "a@b".into(), space: Space::Shared { id: "0AA".into(), name: "Filmes".into() }, path: Vec::new() });
        assert_eq!(
            address::folder_location("a@b".into(), "f1", place(Top::SharedWithMe, &[("s2", "Streaming")])),
            Location::Drive { email: "a@b".into(), space: Space::SharedWithMe, path: vec![("s2".into(), "Streaming".into()), ("f1".into(), "Temp 3".into())] }
        );
    }
    /// Sincronizar's Procurar pasta is a pane of the explorer in a window of its own: it opens
    /// where it's asked, the one folder selected in its list is the one chosen, its tree's menu
    /// and a dialog opened from it draw in its window, Selecionar sets the pair, and closing
    /// parks the pane on Este Computador and gives the main window its active pane back.
    #[test]
    fn procurar_pasta_is_a_pane_in_its_own_window() {
        let root = std::env::temp_dir().join("openexplorer-picker-ui");
        let _ = std::fs::remove_dir_all(&root);
        let disco = root.join("Disco");
        let dados = disco.join("Dados");
        std::fs::create_dir_all(dados.join("2024")).unwrap();
        for i in 0..10 {
            std::fs::create_dir_all(dados.join(format!("Pasta {i}"))).unwrap();
        }
        let mut s = init();
        s.cache = cache::Cache::memory_only();
        s.places = places::Places { desktop: None, desktop_also: Vec::new(), documents: None, pictures: None, user: Vec::new(), wsl: Vec::new() };
        s.local_drives = vec![(disco.clone(), model::DriveKind::Fixed)];
        s.main_tab = MainTab::Sync;
        s.active = 1;
        s.sync.pairs[0].left = Some(sync::SyncLocation::Local(dados.clone()));
        let pair = s.sync.pairs[0].id;
        sync::open_browse_at(&mut s, pair, sync::Side::Left, Location::Local(dados.clone()));
        // The main window's pane stays active until the picker's window comes to the front.
        assert_eq!((s.panes[PICKER_PANE].loc.clone(), s.active, s.main_active), (Location::Local(dados.clone()), 1, 1));
        let mut rt = rune::Runtime::new(s, sync_ui::picker_window_view, (900.0, 640.0), rune::Env::new(false, 1.0));
        let mut now = 0.0;
        let mut frames = |rt: &mut rune::Runtime<State>| {
            for _ in 0..3 {
                now += 1.0 / 60.0;
                let at = now;
                rt.update_if(|s, tx| poll(s, at, tx) | poll_picker_window(s, at, tx));
                rt.frame(1.0 / 60.0);
            }
        };
        // The folder and the tree's way down to it are read on threads.
        let row = format!("t:{}", tree::NodeId::Local(dados.clone()).key());
        for _ in 0..300 {
            frames(&mut rt);
            if rt.find(&row_key("2024")).is_some() && rt.find(&row).is_some() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        let at = |rt: &rune::Runtime<State>, key: &str| rt.find(key).unwrap_or_else(|| panic!("{key} not shown"));
        // A frame between each step, as a hand gives: a menu takes a press only once hovered.
        let click = |rt: &mut rune::Runtime<State>, key: &str| {
            let (x, y) = at(rt, key);
            rt.pointer_move(x, y);
            rt.frame(1.0 / 60.0);
            rt.pointer_down(x, y);
            rt.frame(1.0 / 60.0);
            rt.pointer_up(x, y);
            rt.frame(1.0 / 60.0);
        };
        let read = |rt: &mut rune::Runtime<State>, f: &mut dyn FnMut(&mut State)| rt.update(|s, _| f(s));
        assert!(rt.find("picker-select").is_some() && rt.find("pane-tabs-4").is_none());
        // The pane fills the window across, between the title and the buttons.
        let rect = |rt: &rune::Runtime<State>, key: &str| rt.presented(key).unwrap_or_else(|| panic!("{key} not drawn")).0;
        let (pane, footer) = (rect(&rt, "pane-4"), rect(&rt, "picker-footer"));
        assert!(pane[2] > 850.0 && pane[1] + pane[3] <= footer[1] + 0.5 && footer[1] + footer[3] <= 640.5, "{pane:?} {footer:?}");
        assert!(rt.elements_at(pane[0] + pane[2] / 2.0, pane[1] + pane[3] / 2.0).iter().any(|e| e.key() == Some("pane-4")), "the pane takes clicks");
        // A tree row's highlight reaches across the tree.
        let (tree, computer) = (rect(&rt, "tree-scroll-4"), rect(&rt, "t:computer"));
        assert!(computer[2] >= tree[2] - crate::scrollbars::GUTTER - 0.5, "{computer:?} in {tree:?}");

        // With nothing selected the folder shown is chosen; a folder selected in the list (as
        // the explorer selects) is.
        read(&mut rt, &mut |s| assert_eq!(sync::browse_chosen(s), Location::Local(dados.clone())));
        read(&mut rt, &mut |s| s.panes[PICKER_PANE].selected = ["2024".to_string()].into());
        frames(&mut rt);
        read(&mut rt, &mut |s| assert_eq!(sync::browse_chosen(s), Location::Local(dados.join("2024"))));

        // The tree's menu draws in this window; Propriedades from it too (the window whose turn
        // opened a dialog draws it).
        // On its name, at the tree's left: a long row reaches past the tree's right edge.
        let [x, y, _, h] = rt.presented(&row).unwrap().0;
        let (x, y) = (x + 40.0, y + h / 2.0);
        rt.pointer_move(x, y);
        rt.secondary_down(x, y);
        rt.secondary_up(x, y);
        frames(&mut rt);
        read(&mut rt, &mut |s| assert!(s.tree_menu.as_ref().is_some_and(|m| m.0 == PICKER_PANE)));
        click(&mut rt, "tree-menu-properties");
        read(&mut rt, &mut |s| note_dialog_host(s, true));
        frames(&mut rt);
        read(&mut rt, &mut |s| assert!(matches!(&s.dialog, Some(actions::Dialog::Properties(_))) && s.dialog_in_picker));
        assert!(rt.find("props-dialog").is_some(), "Propriedades draws in Procurar pasta's window");
        read(&mut rt, &mut |s| {
            actions::close_properties(s);
            note_dialog_host(s, false);
            assert!(!s.dialog_in_picker);
        });

        // Selecionar sets the pair's side and closes; the pane parks, the main pane is active again.
        read(&mut rt, &mut |s| s.panes[PICKER_PANE].selected = ["2024".to_string()].into());
        frames(&mut rt);
        click(&mut rt, "picker-select");
        frames(&mut rt);
        read(&mut rt, &mut |s| {
            assert_eq!(s.sync.pairs[0].left, Some(sync::SyncLocation::Local(dados.join("2024"))));
            assert!(s.sync.browse.is_none());
            assert_eq!((s.panes[PICKER_PANE].loc.clone(), s.active), (Location::Computer, 1));
        });

        // Open again: every control of its pane works there as in the main window's.
        read(&mut rt, &mut |s| sync::open_browse_at(s, pair, sync::Side::Left, Location::Local(dados.join("2024"))));
        for _ in 0..300 {
            frames(&mut rt);
            if rt.find("picker-select").is_some() && rt.find("pane-new-folder-4").is_some() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        read(&mut rt, &mut |s| assert_eq!(s.panes[PICKER_PANE].loc, Location::Local(dados.join("2024"))));
        let mode = |rt: &mut rune::Runtime<State>| {
            let mut m = model::ViewMode::Details;
            rt.update(|s, _| m = s.panes[PICKER_PANE].view_mode);
            m
        };
        let before = mode(&mut rt);
        click(&mut rt, "view-mode-cycle-4");
        frames(&mut rt);
        assert_ne!(mode(&mut rt), before, "the view mode changes");
        click(&mut rt, "view-mode-cycle-4");
        click(&mut rt, "toggle-tree-4");
        frames(&mut rt);
        click(&mut rt, "toggle-tree-4");
        frames(&mut rt);
        click(&mut rt, "up");
        frames(&mut rt);
        read(&mut rt, &mut |s| assert_eq!(s.panes[PICKER_PANE].loc, Location::Local(dados.clone())));
        click(&mut rt, "back");
        frames(&mut rt);
        read(&mut rt, &mut |s| assert_eq!(s.panes[PICKER_PANE].loc, Location::Local(dados.join("2024"))));
        click(&mut rt, "reload");
        frames(&mut rt);
        // Nova pasta opens its dialog for the pane's folder, drawn in this window.
        click(&mut rt, "pane-new-folder-4");
        read(&mut rt, &mut |s| note_dialog_host(s, true));
        frames(&mut rt);
        read(&mut rt, &mut |s| assert!(matches!(&s.dialog, Some(actions::Dialog::NewFolder { pane, loc, .. }) if *pane == PICKER_PANE && *loc == Location::Local(dados.join("2024")))));
        assert!(rt.find("name-dialog").is_some());
        read(&mut rt, &mut |s| {
            s.dialog = None;
            note_dialog_host(s, false);
        });
        // The address to type in, and a search of the folder.
        read(&mut rt, &mut |s| actions::edit_address(s, PICKER_PANE));
        frames(&mut rt);
        read(&mut rt, &mut |s| {
            assert!(s.address[PICKER_PANE].is_some());
            s.address[PICKER_PANE] = None;
            s.search[PICKER_PANE] = rune::TextEdit::new("Pasta");
        });
        for _ in 0..20 {
            frames(&mut rt);
        }
        read(&mut rt, &mut |s| assert!(matches!(s.panes[PICKER_PANE].loc, Location::Found(_)), "{:?}", s.panes[PICKER_PANE].loc));
        // Cancelar leaves the pair as it was.
        click(&mut rt, "picker-cancel");
        frames(&mut rt);
        read(&mut rt, &mut |s| {
            assert!(s.sync.browse.is_none() && s.active == 1);
            assert_eq!(s.sync.pairs[0].left, Some(sync::SyncLocation::Local(dados.join("2024"))));
        });
        let _ = std::fs::remove_dir_all(&root);
    }

    /// Nova pasta pressed in Procurar pasta shows its box at the next frame. Rune runs the press
    /// and draws the window in one turn, and only the turn's end says the dialog is that
    /// window's: the window must draw again then, not wait for something else to wake it.
    #[test]
    fn nova_pasta_in_procurar_pasta_shows_at_once() {
        let root = std::env::temp_dir().join("openexplorer-picker-new-folder");
        let _ = std::fs::remove_dir_all(&root);
        let dados = root.join("Disco").join("Dados");
        std::fs::create_dir_all(dados.join("2024")).unwrap();
        let mut s = init();
        s.cache = cache::Cache::memory_only();
        s.places = places::Places { desktop: None, desktop_also: Vec::new(), documents: None, pictures: None, user: Vec::new(), wsl: Vec::new() };
        s.local_drives = vec![(root.join("Disco"), model::DriveKind::Fixed)];
        s.main_tab = MainTab::Sync;
        let pair = s.sync.pairs[0].id;
        sync::open_browse_at(&mut s, pair, sync::Side::Left, Location::Local(dados.clone()));
        let mut rt = rune::Runtime::new(s, sync_ui::picker_window_view, (900.0, 640.0), rune::Env::new(false, 1.0));
        let mut now = 0.0;
        for _ in 0..300 {
            now += 1.0 / 60.0;
            let at = now;
            rt.update_if(|s, tx| poll(s, at, tx) | poll_picker_window(s, at, tx));
            rt.frame(1.0 / 60.0);
            if rt.find(&row_key("2024")).is_some() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        assert!(rt.find(&row_key("2024")).is_some(), "the folder never listed");
        // The picker's turn starts with no dialog open.
        rt.update_if(|s, _| {
            DIALOG_BEFORE_TURN.with(|c| c.set(s.dialog.is_some()));
            false
        });
        let (x, y) = rt.find(&format!("pane-new-folder-{PICKER_PANE}")).expect("Nova pasta's button");
        rt.pointer_move(x, y);
        rt.frame(1.0 / 60.0);
        rt.pointer_down(x, y);
        rt.frame(1.0 / 60.0);
        rt.pointer_up(x, y);
        rt.frame(1.0 / 60.0);
        // The frame of the press drew no box: the dialog wasn't the picker's yet.
        assert!(rt.find("name-input").is_none(), "the press's own frame already shows the box");
        // The turn ends (`leave_picker_turn`), without itself drawing.
        rt.update_if(|s, _| {
            assert!(matches!(s.dialog, Some(actions::Dialog::NewFolder { .. })));
            note_dialog_host(s, true);
            false
        });
        // The very next frame draws the box: only the picker's own poll runs, nothing else.
        now += 1.0 / 60.0;
        let at = now;
        rt.update_if(|s, tx| poll_picker_window(s, at, tx));
        rt.frame(1.0 / 60.0);
        assert!(rt.find("name-input").is_some(), "Nova pasta's box waits for something else to wake the window");
        let _ = std::fs::remove_dir_all(&root);
    }

    /// A tree's rows are as wide as the tree shows, so a highlight reaches across it, at any
    /// scale and tree width, without making a sideways scroll bar where every name fits.
    #[test]
    fn tree_rows_fill_the_tree_without_a_sideways_bar() {
        // The last: a name too long for the tree makes the bar, so the check can fail.
        for (scale, width, name) in [(1.0, 400.0, "C:"), (1.25, 233.3, "C:"), (1.5, 301.7, "C:"), (1.0, 140.0, "Um disco de nome bem comprido demais (C:)")] {
            let mut s = init();
            s.places = places::Places { desktop: None, desktop_also: Vec::new(), documents: None, pictures: None, user: Vec::new(), wsl: Vec::new() };
            s.accounts.clear();
            s.servers.list.clear();
            s.local_drives = vec![(PathBuf::from(if cfg!(windows) { r"C:\" } else { "/" }), model::DriveKind::Fixed)];
            s.drive_names = [(s.local_drives[0].0.clone(), name.to_string())].into();
            s.layout.tree[0] = width;
            let mut rt = rune::Runtime::new(s, ui::view, (1600.0, 1000.0), rune::Env::new(false, scale));
            // As the window does: a bar that comes or goes wakes `poll`, which builds it.
            for i in 0..6 {
                rt.update_if(|s, tx| poll(s, f64::from(i), tx));
                rt.frame(1.0 / 60.0);
            }
            let view = rt.presented("tree-scroll-0").unwrap().0;
            let row = rt.presented("t:computer").unwrap().0;
            assert!(row[2] >= view[2] - crate::scrollbars::GUTTER - 1.5, "scale {scale}: row {row:?} in {view:?}");
            let bar = rt.presented("bars-tree-scroll-0/h-gutter").is_some();
            assert_eq!(bar, name.len() > 2, "scale {scale}, {width} wide: a sideways bar only for a name that doesn't fit");
        }
    }

    /// The keyboard's row is outlined only off the folder shown, whose fill already says where it
    /// is, as a selected row of the list. The ring is as wide as the tree shows and stays there
    /// when the tree scrolls sideways: a name too long for the tree makes every row wider than
    /// it, and a ring around the row would have its right end out of view.
    #[test]
    fn the_keyboards_ring_stays_in_view_in_a_tree_scrolled_sideways() {
        let mut s = init();
        s.places = places::Places { desktop: None, desktop_also: Vec::new(), documents: None, pictures: None, user: Vec::new(), wsl: Vec::new() };
        s.accounts.clear();
        s.servers.list.clear();
        s.local_drives = vec![(PathBuf::from(if cfg!(windows) { r"C:\" } else { "/" }), model::DriveKind::Fixed)];
        s.drive_names = [(s.local_drives[0].0.clone(), "Um disco de nome bem comprido demais (C:)".to_string())].into();
        s.layout.tree[0] = 140.0;
        let disk = s.local_drives[0].0.clone();
        switch(&mut s, 0, Location::Local(disk));
        let mut rt = rune::Runtime::new(s, ui::view, (1600.0, 1000.0), rune::Env::new(false, 1.0));
        let frames = |rt: &mut rune::Runtime<State>| {
            for i in 0..6 {
                rt.update_if(|s, tx| poll(s, f64::from(i), tx));
                rt.frame(1.0 / 60.0);
            }
        };
        rt.update(|_, tx| tx.focus(ui::tree_key(0), true));
        frames(&mut rt);
        let lit = |s: &State, on: bool| tree::lines(s, 0).iter().find(|l| matches!(l, tree::Line::Node { on: o, .. } if *o == on)).map(tree::Line::key);
        assert_eq!(tree::cursor(&rt.state, 0).map(str::to_string), lit(&rt.state, true), "the keyboard came in on the disk shown");
        assert!(rt.presented("ring").is_none(), "the folder shown has no ring");
        rt.update(|s, _| {
            let other = lit(s, false).expect("a row not shown");
            tree::set_cursor(s, 0, other);
        });
        frames(&mut rt);
        let view = rt.presented("tree-scroll-0").unwrap().0;
        let inside = |ring: [f32; 4]| ring[0] >= view[0] - 0.5 && ring[0] + ring[2] <= view[0] + view[2] + 0.5 && ring[2] > view[2] - 2.0;
        let (ring, row) = (rt.presented("ring").expect("the keyboard's row has a ring").0, rt.presented("t:computer").unwrap().0);
        assert!(row[2] > view[2], "the long name makes the rows wider than the tree: {row:?} in {view:?}");
        assert!(inside(ring), "{ring:?} in {view:?}");
        rt.update(|_, tx| tx.scroll_to_instant(ui::tree_key(0), 40.0, 0.0));
        frames(&mut rt);
        let (after, row_after) = (rt.presented("ring").unwrap().0, rt.presented("t:computer").unwrap().0);
        assert!((row[0] - row_after[0] - 40.0).abs() < 0.5, "the rows scrolled 40 points: {row:?} to {row_after:?}");
        assert!(inside(after) && (after[0] - ring[0]).abs() < 0.5, "the ring stayed: {ring:?} to {after:?}");
    }

    /// A disk's bar is its full width in a wide tree and shrinks with the tree, never cut by its
    /// right edge, as the user drags the splitter.
    #[test]
    fn a_disks_bar_shrinks_with_a_narrow_tree() {
        let mut s = init();
        s.places = places::Places { desktop: None, desktop_also: Vec::new(), documents: None, pictures: None, user: Vec::new(), wsl: Vec::new() };
        s.accounts.clear();
        s.servers.list.clear();
        let disk = PathBuf::from(if cfg!(windows) { r"C:\" } else { "/" });
        s.local_drives = vec![(disk.clone(), model::DriveKind::Fixed)];
        s.drive_names = [(disk.clone(), "C:".to_string())].into();
        s.disk_space = [(disk, mounts::DiskSpace { total: 100, free: 40 })].into();
        s.layout.tree[0] = 300.0;
        let mut rt = rune::Runtime::new(s, ui::view, (1600.0, 1000.0), rune::Env::new(false, 1.0));
        let frames = |rt: &mut rune::Runtime<State>| {
            for i in 0..6 {
                rt.update_if(|s, tx| poll(s, f64::from(i), tx));
                rt.frame(1.0 / 60.0);
            }
        };
        frames(&mut rt);
        let wide = rt.presented("meter").expect("the disk's bar").0;
        assert!((wide[2] - 124.0).abs() < 0.5, "full width in a wide tree: {wide:?}");
        // Frames alone after the drag: nothing else rebuilds the rows meanwhile.
        rt.update(|s, _| s.layout.tree[0] = 110.0);
        for _ in 0..3 {
            rt.frame(1.0 / 60.0);
        }
        let (view, bar) = (rt.presented("tree-scroll-0").unwrap().0, rt.presented("meter").unwrap().0);
        assert!(bar[2] < wide[2] - 30.0 && bar[2] >= 12.0, "it shrank: {bar:?}");
        assert!(bar[0] + bar[2] <= view[0] + view[2] + 0.5, "not cut by the tree's edge: {bar:?} in {view:?}");
    }

    /// Procurar pasta's tree leaves out the simulated drive, which can't be synchronized; the
    /// panes' trees keep it.
    #[test]
    fn procurar_pasta_tree_leaves_out_the_simulated_drive() {
        let s = init();
        let tests = |p: usize| tree::lines(&s, p).iter().any(|l| matches!(l, tree::Line::Heading(h) if *h == t!("tree.tests")));
        assert!(tests(0) && !tests(PICKER_PANE));
    }
    /// Sincronizar's folder field takes a path pasted in it and Enter, as Air Explorer's; the
    /// toolbar and the foot fit the window, the foot telling the items and the size.
    #[test]
    fn a_path_pasted_in_sincronizar_sets_the_side() {
        let root = std::env::temp_dir().join("openexplorer-sync-paste");
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("Fotos")).unwrap();
        let mut s = init();
        s.main_tab = MainTab::Sync;
        let mut rt = rune::Runtime::new(s, ui::view, (1280.0, 800.0), rune::Env::new(false, 1.0));
        let frames = |rt: &mut rune::Runtime<State>| {
            for _ in 0..4 {
                rt.frame(1.0 / 60.0);
            }
        };
        frames(&mut rt);
        let (x, y) = rt.find("sync-path-1-l").expect("the left folder field");
        rt.pointer_move(x, y);
        rt.frame(1.0 / 60.0);
        rt.pointer_down(x, y);
        rt.frame(1.0 / 60.0);
        rt.pointer_up(x, y);
        frames(&mut rt);
        rt.paste(format!("\"{}\"", root.join("Fotos").display()));
        frames(&mut rt);
        rt.key(KeyEvent { key: Key::Enter, mods: Mods::default() });
        frames(&mut rt);
        rt.update(|s, _| assert_eq!(s.sync.pairs[0].left, Some(sync::SyncLocation::Local(root.join("Fotos")))));
        // The search ends the toolbar inside the window, and the foot shows the items and the
        // size whole, at 1280 and at the window's narrowest.
        let rect = |rt: &rune::Runtime<State>, key: &str| rt.presented(key).unwrap_or_else(|| panic!("{key} not drawn")).0;
        for (w, h) in [(1280.0, 800.0), (900.0, 700.0)] {
            rt.set_viewport((w, h), 1.0);
            frames(&mut rt);
            let (bar, search) = (rect(&rt, "sync-toolbar"), rect(&rt, "sync-search"));
            assert!(search[0] + search[2] <= bar[0] + bar[2] + 0.5 && bar[0] + bar[2] <= w, "{search:?} in {bar:?} at {w}");
            let head = rect(&rt, "sync-header");
            assert!(head[0] + head[2] <= w, "{head:?} at {w}");
            for key in ["sync-footer-items", "sync-footer-size"] {
                let r = rect(&rt, key);
                assert!(r[2] >= 120.0 && r[0] + r[2] <= w, "{key} {r:?} at {w}");
            }
        }
        let _ = std::fs::remove_dir_all(&root);
    }
    /// Procurar's menu starts from Este Computador or an account connected, named as Air
    /// Explorer names them ("name - service"); picking one opens Procurar pasta's window there.
    #[test]
    fn procurar_menu_starts_from_the_computer_or_an_account() {
        let mut s = init();
        s.accounts = vec![StoredAccount { email: "ana@gmail.com".into(), name: "Ana Souza".into(), client_id: String::new() }];
        let od = onedrive::server_of(&openexplorer_onedrive::StoredAccount { id: "b!x".into(), email: "ana@outlook.com".into(), name: "Ana".into(), business: false });
        s.servers.list = vec![od.clone()];
        let starts = sync::browse_starts(&s);
        let labels: Vec<&str> = starts.iter().map(|(label, ..)| label.as_str()).collect();
        assert_eq!(labels, ["Este Computador", "Ana Souza - Google Drive", &format!("{} - OneDrive", od.name)]);
        assert_eq!((starts[0].1.clone(), starts[0].3.clone()), (Some(sysicons::IconKey::Computer), Location::Computer), "Windows' own icon for it");
        assert_eq!(starts[1].3, Location::drive("ana@gmail.com", Space::MyDrive));
        assert_eq!(starts[2].3, servers::folder(&od, Vec::new()));
        // From the menu, as clicked.
        s.main_tab = MainTab::Sync;
        let mut rt = rune::Runtime::new(s, ui::view, (1280.0, 800.0), rune::Env::new(false, 1.0));
        let click = |rt: &mut rune::Runtime<State>, key: &str| {
            for _ in 0..3 {
                rt.frame(1.0 / 60.0);
            }
            let (x, y) = rt.find(key).unwrap_or_else(|| panic!("{key} not shown"));
            rt.pointer_move(x, y);
            rt.frame(1.0 / 60.0);
            rt.pointer_down(x, y);
            rt.frame(1.0 / 60.0);
            rt.pointer_up(x, y);
            rt.frame(1.0 / 60.0);
        };
        click(&mut rt, "sync-browse-btn-1-r");
        click(&mut rt, "sb-start-1-r-0");
        rt.update(|s, _| {
            assert!(s.sync.browse.as_ref().is_some_and(|b| b.side == sync::Side::Right));
            assert_eq!(s.panes[PICKER_PANE].loc, Location::Computer);
        });
    }
    /// Closing Procurar pasta drops a search typed in its pane and not run yet (the keys' pause):
    /// it would else run on the hidden pane and make it the active one again.
    #[test]
    fn closing_the_picker_drops_its_pending_search() {
        let mut s = init();
        s.active = 1;
        let pair = s.sync.pairs[0].id;
        sync::open_browse_at(&mut s, pair, sync::Side::Left, Location::Computer);
        s.search[PICKER_PANE] = rune::TextEdit::new("relatorio");
        let mut rt = rune::Runtime::new(s, ui::view, (1280.0, 800.0), rune::Env::new(false, 1.0));
        rt.update_if(|s, tx| poll(s, 10.0, tx));
        rt.update(|s, _| sync::browse_close(s));
        rt.update_if(|s, tx| poll(s, 11.0, tx));
        rt.update(|s, _| assert_eq!((s.panes[PICKER_PANE].loc.clone(), s.active), (Location::Computer, 1)));
    }
    /// Explorer's tab keys, wherever the focus is (the window takes them first): Ctrl+Tab and
    /// Ctrl+Shift+Tab go round the active pane's tabs (from the "+" picker to the first or the
    /// last), Ctrl+1 to Ctrl+9 to that tab, one that isn't there nothing. Not with a dialog over
    /// the panes, nor in Contas.
    #[test]
    fn ctrl_tab_and_ctrl_number_go_through_the_tabs() {
        let mut s = init();
        let first = s.panes[1].loc.clone();
        let (one, two) = (Location::Mock(vec!["1".into()]), Location::Mock(vec!["2".into()]));
        tabs::open_new_tab(&mut s, 1, one.clone());
        tabs::open_new_tab(&mut s, 1, two.clone());
        let ctrl = Mods { ctrl: true, cmd: !cfg!(target_os = "macos"), ..Mods::default() };
        let ctrl_shift = Mods { shift: true, ..ctrl };
        let cmd = Mods { cmd: true, ctrl: !cfg!(target_os = "macos"), ..Mods::default() };
        let mut tx = Tx::default();
        let mut press = |s: &mut State, key: Key, mods: Mods| assert!(main_key_capture(s, &KeyEvent { key, mods }, &mut tx));
        let shown = |s: &State| (s.tabs[1].active, s.panes[1].loc.clone());
        assert_eq!(s.active, 1);
        press(&mut s, Key::Tab, ctrl);
        assert_eq!(shown(&s), (Some(0), first.clone()), "round from the last to the first");
        press(&mut s, Key::Tab, ctrl_shift);
        assert_eq!(shown(&s), (Some(2), two.clone()), "and back");
        press(&mut s, Key::Tab, ctrl_shift);
        assert_eq!(shown(&s), (Some(1), one.clone()));
        press(&mut s, Key::Command('3'), cmd);
        assert_eq!(shown(&s), (Some(2), two.clone()));
        press(&mut s, Key::Command('1'), cmd);
        assert_eq!(shown(&s), (Some(0), first.clone()));
        press(&mut s, Key::Command('9'), cmd);
        assert_eq!(shown(&s), (Some(0), first.clone()), "no ninth tab");
        // A name typed in place that can't be taken (empty) keeps its field, and the tab stays.
        let renamed = Entry { id: "x".into(), name: "x".into(), is_dir: false, size: None, modified: None, target: None, mime: None, md5: None, starred: false, drive_origin: None };
        s.renaming = Some((1, renamed));
        s.name_edit = rune::TextEdit::new("");
        press(&mut s, Key::Tab, ctrl);
        assert_eq!((shown(&s), s.renaming.is_some()), ((Some(0), first.clone()), true));
        s.renaming = None;
        tabs::open_picker(&mut s, 1);
        press(&mut s, Key::Tab, ctrl_shift);
        assert_eq!(shown(&s), (Some(2), two.clone()), "from the picker back to the last");
        tabs::open_picker(&mut s, 1);
        press(&mut s, Key::Tab, ctrl);
        assert_eq!(shown(&s), (Some(0), first.clone()), "from the picker on to the first");
        // Not under a dialog, nor in Contas; the other pane's tabs stay as they were.
        let mut tx = Tx::default();
        let ctrl_tab = KeyEvent { key: Key::Tab, mods: ctrl };
        s.dialog = Some(actions::Dialog::Purge { loc: first.clone(), items: Vec::new() });
        assert!(!main_key_capture(&mut s, &ctrl_tab, &mut tx));
        s.dialog = None;
        s.main_tab = MainTab::Accounts;
        assert!(!main_key_capture(&mut s, &ctrl_tab, &mut tx));
        s.main_tab = MainTab::Explore;
        // Nor under a menu or the quit question: what they do would land on another tab.
        let at = rune::PointerPress { x: 400.0, y: 240.0 };
        let covers: [fn(&mut State, rune::PointerPress); 7] = [
            |s, at| s.menu = Some((1, at)),
            |s, at| s.tree_menu = tree::node_of(s, &s.panes[1].loc.clone()).map(|node| (1, node, true, false, at)),
            |s, at| s.address_menu = Some((1, at)),
            |s, at| s.address_field_menu = Some((1, at)),
            |s, _| s.quit_asked = true,
            // A tab's menu, and its name being typed.
            |s, at| s.tab_menu = Some((0, 1, at)),
            |s, _| s.tab_rename = Some((0, 1, rune::TextEdit::new("Nome"))),
        ];
        for cover in covers {
            cover(&mut s, at);
            assert!(!main_key_capture(&mut s, &ctrl_tab, &mut tx));
            (s.menu, s.tree_menu, s.address_menu, s.address_field_menu, s.quit_asked) = (None, None, None, None, false);
            (s.tab_menu, s.tab_rename) = (None, None);
        }
        assert_eq!((shown(&s), s.tabs[0].items.len()), ((Some(0), first), 1));
    }

    /// The pane's keys with the focus outside the pane (a toolbar button, nothing), as in
    /// Explorer: Ctrl+W closes the tab, Ctrl+T opens one, Ctrl+L, F4 and Alt+D the address,
    /// Alt+Left goes back. A focused text field keeps what it types or moves with, the address
    /// its half-typed text, and a name typed in place every key. Not under the queue's menu.
    #[test]
    fn the_pane_keys_work_with_the_focus_outside_the_pane() {
        let mut s = init();
        let cmd = Mods { cmd: true, ctrl: !cfg!(target_os = "macos"), ..Mods::default() };
        let alt = Mods { alt: true, ..Mods::default() };
        let alt_gr = Mods { alt: true, ..cmd };
        let mut tx = Tx::default();
        let ev = |key: Key, mods: Mods| KeyEvent { key, mods };
        let (x, ab) = (Location::Mock(vec!["X".into()]), Location::Mock(vec!["A".into(), "B".into()]));
        navigate(&mut s, 1, x.clone());
        tabs::open_new_tab(&mut s, 1, ab.clone());
        assert_eq!((s.tabs[1].items.len(), s.active), (2, 1));
        assert!(main_key_capture(&mut s, &ev(Key::Command('w'), cmd), &mut tx));
        assert_eq!((s.tabs[1].items.len(), s.panes[1].loc.clone()), (1, x.clone()), "Ctrl+W closed the new tab");
        // Ctrl+Shift+T opens it again, where it was; Ctrl+W closes it once more.
        assert!(main_key_capture(&mut s, &ev(Key::Command('t'), Mods { shift: true, ..cmd }), &mut tx));
        assert_eq!((s.tabs[1].items.len(), s.tabs[1].active, s.panes[1].loc.clone()), (2, Some(1), ab.clone()), "Ctrl+Shift+T reopened it");
        assert!(main_key_capture(&mut s, &ev(Key::Command('w'), cmd), &mut tx));
        assert!(main_key_capture(&mut s, &ev(Key::Command('t'), cmd), &mut tx));
        assert!(s.tabs[1].is_picker(), "Ctrl+T opened the picker");
        tabs::cancel_picker(&mut s, 1);
        assert!(!s.tabs[1].is_picker());
        // Reload and the search box (which a mock folder has none of: a disk's here).
        for reload in [ev(Key::Function(5), Mods::default()), ev(Key::Command('r'), cmd)] {
            assert!(main_key_capture(&mut s, &reload, &mut tx), "{reload:?}");
        }
        s.panes[1].go(Location::Local(std::env::temp_dir()));
        for search in [ev(Key::Command('f'), cmd), ev(Key::Command('e'), cmd), ev(Key::Function(3), Mods::default())] {
            assert!(main_key_capture(&mut s, &search, &mut tx), "{search:?}");
        }
        s.panes[1].go(x.clone());
        // The address, from nothing focused; once open (and so focused), it keeps what was typed.
        let opens = [ev(Key::Command('l'), cmd), ev(Key::Function(4), Mods::default()), ev(Key::Text("d".into()), alt)];
        for open in &opens {
            s.address[1] = None;
            assert!(main_key_capture(&mut s, open, &mut tx), "{open:?}");
            assert!(s.address[1].is_some(), "{open:?} opens the address");
        }
        // Alt+F4 closes the window: the address stays shut.
        s.address[1] = None;
        assert!(!main_key_capture(&mut s, &ev(Key::Function(4), alt), &mut tx));
        assert!(s.address[1].is_none(), "Alt+F4");
        s.address[1] = Some(rune::TextEdit::new("C:\\half typ".to_string()));
        for open in &opens {
            assert!(!pane_keys_anywhere(&mut s, 1, open, &mut tx, true), "{open:?}");
            assert_eq!(s.address[1].as_ref().map(|a| a.text.as_str()), Some("C:\\half typ"), "{open:?} keeps the text");
        }
        s.address[1] = None;
        // Alt+Left goes back, but not from a text field (Option+Left moves by word on macOS);
        // Ctrl+Alt is AltGr, typing.
        navigate(&mut s, 1, ab.clone());
        assert!(!pane_keys_anywhere(&mut s, 1, &ev(Key::Left, alt), &mut tx, true));
        assert!(!pane_keys_anywhere(&mut s, 1, &ev(Key::Command('t'), alt_gr), &mut tx, false));
        assert_eq!((s.panes[1].loc.clone(), s.tabs[1].is_picker()), (ab.clone(), false));
        assert!(main_key_capture(&mut s, &ev(Key::Left, alt), &mut tx));
        assert_eq!(s.panes[1].loc, x, "Alt+Left went back");
        // A name typed in place keeps every key while its field has the focus.
        let renamed = Entry { id: "x".into(), name: "x".into(), is_dir: false, size: None, modified: None, target: None, mime: None, md5: None, starred: false, drive_origin: None };
        s.renaming = Some((1, renamed));
        s.name_edit = rune::TextEdit::new("");
        assert!(!pane_keys_anywhere(&mut s, 1, &ev(Key::Command('t'), cmd), &mut tx, true));
        // Elsewhere, Ctrl+T keeps a name that can't be taken (empty) and its field, as a click does.
        assert!(main_key_capture(&mut s, &ev(Key::Command('t'), cmd), &mut tx));
        assert_eq!((s.renaming.is_some(), s.tabs[1].is_picker()), (true, false));
        s.renaming = None;
        // Not under the queue's menu, nor the title bar's ⋯: what they do would land on another tab.
        s.transfer_menu = Some((None, rune::PointerPress { x: 400.0, y: 700.0 }));
        assert!(!main_key_capture(&mut s, &ev(Key::Command('t'), cmd), &mut tx));
        s.transfer_menu = None;
        s.more_menu_open = true;
        assert!(!main_key_capture(&mut s, &ev(Key::Command('t'), cmd), &mut tx));
        s.more_menu_open = false;
        assert!(!s.tabs[1].is_picker());
        assert_eq!(s.tabs[0].items.len(), 1, "the other pane's tabs stay");
    }

    /// Ctrl+T goes to the pane the focus is in, not only the active one: with the left pane
    /// active, a click on the right pane's Atualizar (no focus of its own: the pane's card gets
    /// it) or on the empty part of its tabs' strip opens the new tab on the right.
    #[test]
    fn the_pane_keys_go_to_the_pane_the_focus_is_in() {
        let cmd = Mods { cmd: true, ctrl: !cfg!(target_os = "macos"), ..Mods::default() };
        let ctrl_t = KeyEvent { key: Key::Command('t'), mods: cmd };
        for target in ["pane-1/nav/reload", "tab-trail-1"] {
            let mut s = init();
            for p in 0..2 {
                navigate(&mut s, p, Location::Mock(vec!["A".into()]));
            }
            s.active = 0;
            let mut rt = rune::Runtime::new(s, ui::view, (1280.0, 800.0), rune::Env::new(false, 1.0));
            for _ in 0..10 {
                rt.frame(1.0 / 60.0);
            }
            let (x, y) = rt.find(target).unwrap_or_else(|| panic!("no {target}"));
            rt.pointer_move(x, y);
            rt.frame(1.0 / 60.0);
            rt.pointer_down(x, y);
            rt.frame(1.0 / 60.0);
            rt.pointer_up(x, y);
            rt.frame(1.0 / 60.0);
            assert!(rt.update_if(|s, tx| main_key_capture(s, &ctrl_t, tx)), "{target}");
            rt.frame(1.0 / 60.0);
            rt.update(|s, _| assert_eq!((s.tabs[0].is_picker(), s.tabs[1].is_picker()), (false, true), "{target}"));
        }
    }

    /// Alt+Up goes up a folder and Backspace back, as in Explorer; Ctrl+Shift+1 to 6 pick the
    /// view as Explorer numbers them (4 is no view here).
    #[test]
    fn alt_up_goes_up_backspace_goes_back_and_ctrl_shift_numbers_pick_the_view() {
        let mut s = init();
        navigate(&mut s, 1, Location::Mock(vec!["X".into()]));
        navigate(&mut s, 1, Location::Mock(vec!["A".into(), "B".into()]));
        let mut tx = Tx::default();
        let alt = Mods { alt: true, ..Mods::default() };
        assert!(super::key(&mut s, 1, &KeyEvent { key: Key::Up, mods: alt }, &mut tx));
        assert_eq!(s.panes[1].loc, Location::Mock(vec!["A".into()]));
        assert!(super::key(&mut s, 1, &KeyEvent { key: Key::Backspace, mods: Mods::default() }, &mut tx));
        assert_eq!(s.panes[1].loc, Location::Mock(vec!["A".into(), "B".into()]), "back where Alt+Up came from");
        assert!(super::key(&mut s, 1, &KeyEvent { key: Key::Backspace, mods: Mods::default() }, &mut tx));
        assert_eq!(s.panes[1].loc, Location::Mock(vec!["X".into()]));
        // From the tree too.
        assert!(!tree::key(&mut s, 1, &KeyEvent { key: Key::Up, mods: alt }, &mut tx));
        // Ctrl+Shift+number, whatever the digit types with Shift: a script's key has no place,
        // so the digit stands for it.
        let cmd_shift = Mods { cmd: true, shift: true, ctrl: !cfg!(target_os = "macos"), ..Mods::default() };
        for (digit, view) in [('1', model::ViewMode::ExtraLargeIcons), ('2', model::ViewMode::LargeIcons), ('3', model::ViewMode::MediumIcons), ('4', model::ViewMode::MediumIcons), ('5', model::ViewMode::List), ('6', model::ViewMode::Details)] {
            super::key(&mut s, 1, &KeyEvent { key: Key::Command(digit), mods: cmd_shift }, &mut tx);
            assert_eq!(s.panes[1].view_mode, view, "Ctrl+Shift+{digit}");
        }
    }

    /// Ctrl+D asks to send the selection to Lixeira as Del does; Shift+Del asks to delete it for
    /// good, as in Explorer. From the tree, neither reaches the files beside it.
    #[test]
    fn ctrl_d_and_shift_delete_ask_as_explorer_does() {
        let mut s = init();
        let dir = std::env::temp_dir().join("openexplorer-shift-delete");
        s.panes[1].go(Location::Local(dir.clone()));
        let item = Entry { id: "a.txt".into(), name: "a.txt".into(), is_dir: false, size: Some(1), modified: None, target: None, mime: None, md5: None, starred: false, drive_origin: None };
        s.panes[1].set_entries(Ok(vec![item]));
        s.panes[1].selected = ["a.txt".to_string()].into();
        let mut tx = Tx::default();
        let cmd = Mods { cmd: true, ctrl: !cfg!(target_os = "macos"), ..Mods::default() };
        let shift = Mods { shift: true, ..Mods::default() };
        assert!(super::key(&mut s, 1, &KeyEvent { key: Key::Command('d'), mods: cmd }, &mut tx));
        assert!(matches!(&s.dialog, Some(actions::Dialog::Delete { items, .. }) if items.len() == 1), "Ctrl+D: to Lixeira");
        s.dialog = None;
        assert!(super::key(&mut s, 1, &KeyEvent { key: Key::Delete, mods: shift }, &mut tx));
        assert!(matches!(&s.dialog, Some(actions::Dialog::Purge { loc, items }) if items.len() == 1 && *loc == Location::Local(dir.clone())), "Shift+Del: for good");
        s.dialog = None;
        assert!(super::key(&mut s, 1, &KeyEvent { key: Key::Delete, mods: Mods::default() }, &mut tx));
        assert!(matches!(&s.dialog, Some(actions::Dialog::Delete { .. })), "Del still to Lixeira");
        s.dialog = None;
        // Typing in the search box, neither reaches the files.
        s.search[1].focused = true;
        assert!(!super::key(&mut s, 1, &KeyEvent { key: Key::Command('d'), mods: cmd }, &mut tx));
        assert!(!super::key(&mut s, 1, &KeyEvent { key: Key::Delete, mods: shift }, &mut tx));
        assert!(s.dialog.is_none());
        s.search[1].focused = false;
        assert!(tree::key(&mut s, 1, &KeyEvent { key: Key::Command('d'), mods: cmd }, &mut tx));
        assert!(tree::key(&mut s, 1, &KeyEvent { key: Key::Delete, mods: shift }, &mut tx));
        assert!(s.dialog.is_none());
    }

    /// On screen: Ctrl+E and F3 take the keyboard to the search box, Ctrl+Shift+6 picks Details
    /// by the key's place whatever Shift makes it type, and middle clicks open a folder of the
    /// list or of the tree in a new tab behind the one in view, and close a tab.
    #[test]
    fn search_keys_view_keys_and_middle_clicks_on_screen() {
        let mut s = init();
        let photos = Entry { id: "Fotos".into(), name: "Fotos".into(), is_dir: true, size: None, modified: None, target: None, mime: None, md5: None, starred: false, drive_origin: None };
        let notes = Entry { id: "notas.txt".into(), name: "notas.txt".into(), is_dir: false, size: Some(3), modified: None, target: None, mime: None, md5: None, starred: false, drive_origin: None };
        let home = test_path("Casa");
        s.panes[1].go(Location::Local(home.clone()));
        s.panes[1].set_entries(Ok(vec![photos, notes]));
        let mut rt = rune::Runtime::new(s, ui::view, (1400.0, 900.0), rune::Env::new(false, 1.0));
        let frames = |rt: &mut rune::Runtime<State>| {
            for _ in 0..4 {
                rt.frame(0.016);
            }
        };
        frames(&mut rt);
        let focus = |rt: &mut rune::Runtime<State>, key: String| {
            rt.update(|_, tx| tx.focus(key, false));
            frames(rt);
        };
        let focused = |rt: &mut rune::Runtime<State>| {
            let mut out = None;
            rt.update(|_, tx| out = tx.focused().map(str::to_string));
            out
        };
        let cmd = Mods { cmd: true, ctrl: !cfg!(target_os = "macos"), ..Mods::default() };
        for ev in [KeyEvent { key: Key::Command('e'), mods: cmd }, KeyEvent { key: Key::Function(3), mods: Mods::default() }] {
            focus(&mut rt, pane_key(1));
            rt.key(ev.clone());
            frames(&mut rt);
            assert_eq!(focused(&mut rt), Some(ui::search_key(1)), "{ev:?}");
        }
        // Ctrl+Shift+6 types "^" on a US layout, a dead key on a Brazilian one: the place counts.
        focus(&mut rt, pane_key(1));
        rt.update(|s, _| s.panes[1].view_mode = model::ViewMode::List);
        rt.key_with(KeyEvent { key: Key::Command('^'), mods: Mods { shift: true, ..cmd } }, rune::PhysicalKeyCode::Digit6, Some('6'));
        frames(&mut rt);
        let mut view = None;
        rt.update(|s, _| view = Some(s.panes[1].view_mode));
        assert_eq!(view, Some(model::ViewMode::Details));

        let tabs_of = |rt: &mut rune::Runtime<State>| {
            let mut out = (0, None, Vec::new());
            rt.update(|s, _| out = (s.tabs[1].items.len(), s.tabs[1].active, (0..s.tabs[1].items.len()).map(|i| s.tabs[1].location_of(&s.panes[1], i).clone()).collect()));
            out
        };
        // The right pane's element keyed `key` (both trees key their rows alike).
        let middle = |rt: &mut rune::Runtime<State>, key: &str| {
            let r = rt.elements().into_iter().find(|e| !e.exiting && e.key.as_deref() == Some(key) && e.rect[0] > 700.0).unwrap_or_else(|| panic!("{key}")).rect;
            let (x, y) = (r[0] + r[2] / 2.0, r[1] + r[3] / 2.0);
            rt.pointer_move(x, y);
            rt.button_down(x, y, rune::PointerButton::Middle);
            rt.button_up(x, y, rune::PointerButton::Middle);
            frames(rt);
        };
        // A folder of the list: a new tab behind; a file: nothing.
        middle(&mut rt, &row_key("Fotos"));
        assert_eq!(tabs_of(&mut rt), (2, Some(0), vec![Location::Local(home.clone()), Location::Local(home.join("Fotos"))]));
        middle(&mut rt, &row_key("notas.txt"));
        assert_eq!(tabs_of(&mut rt).0, 2);
        let mut shown = None;
        rt.update(|s, _| shown = Some(s.panes[1].loc.clone()));
        assert_eq!(shown, Some(Location::Local(home.clone())), "the tab in view stays");
        // A folder of the tree, whichever its row: the folder that row goes to.
        let tree_row = rt.elements().into_iter().find(|e| !e.exiting && e.key.as_deref().is_some_and(|k| k.starts_with("t:")) && e.rect[0] > 700.0).and_then(|e| e.key.clone()).expect("a row of the right pane's tree");
        let mut goes_to = None;
        rt.update(|s, _| {
            goes_to = tree::lines(s, 1).into_iter().find_map(|line| match &line {
                tree::Line::Node { node, .. } if format!("t:{}", line.key()) == tree_row => Some(node.to.clone()),
                _ => None,
            });
        });
        let goes_to = goes_to.flatten().map(|to| {
            let mut opened = None;
            rt.update(|s, _| opened = Some(encrypted::opened(s, to.clone())));
            opened.unwrap()
        });
        middle(&mut rt, &tree_row);
        let (n, active, locs) = tabs_of(&mut rt);
        match goes_to {
            Some(to) => assert_eq!((n, active, &locs[2]), (3, Some(0), &to), "{tree_row}"),
            None => assert_eq!((n, active), (2, Some(0)), "{tree_row} goes nowhere: no tab"),
        }
        // A middle click on a tab closes that tab.
        let ids = |rt: &mut rune::Runtime<State>| {
            let mut ids = Vec::new();
            rt.update(|s, _| ids = s.tabs[1].items.iter().map(|t| t.id).collect());
            ids
        };
        let before = ids(&mut rt);
        middle(&mut rt, &format!("tab-1-{}", before[1]));
        assert_eq!(ids(&mut rt), [before[0]].into_iter().chain(before[2..].iter().copied()).collect::<Vec<_>>());
    }

    /// Ctrl+N opens another window on the folder in view, as Explorer's does: a folder of this
    /// computer goes along, a cloud's doesn't (the window opens where the app starts). Ctrl+Shift+N
    /// is still New folder; Procurar pasta opens none.
    #[test]
    fn ctrl_n_opens_a_window_on_the_folder_in_view() {
        let mut s = init();
        let dir = test_path("Projetos");
        s.panes[1].go(Location::Local(dir.clone()));
        let opened = || OPENED_WINDOWS.with(|w| std::mem::take(&mut *w.borrow_mut()));
        let cmd = Mods { cmd: true, ctrl: !cfg!(target_os = "macos"), ..Mods::default() };
        let mut tx = Tx::default();
        s.active = 1;
        assert!(main_key_capture(&mut s, &KeyEvent { key: Key::Command('n'), mods: cmd }, &mut tx));
        assert_eq!(opened(), [vec![std::ffi::OsString::from(NEW_WINDOW), dir.clone().into_os_string()]]);
        assert!(s.dialog.is_none(), "no New folder");
        s.panes[1].go(Location::Mock(vec!["Fotos".into()]));
        assert!(main_key_capture(&mut s, &KeyEvent { key: Key::Command('n'), mods: cmd }, &mut tx));
        assert_eq!(opened(), [vec![std::ffi::OsString::from(NEW_WINDOW)]]);
        assert!(!main_key_capture(&mut s, &KeyEvent { key: Key::Command('n'), mods: Mods { shift: true, ..cmd } }, &mut tx));
        assert!(opened().is_empty(), "Ctrl+Shift+N is left to New folder");
        // Procurar pasta opens none.
        s.active = PICKER_PANE;
        assert!(!main_key_capture(&mut s, &KeyEvent { key: Key::Command('n'), mods: cmd }, &mut tx));
        assert!(opened().is_empty());
    }

    /// The window Ctrl+N opened takes its folder off the command line, when it is one.
    #[test]
    fn a_new_windows_folder_comes_off_the_command_line() {
        let strings = |v: &[&str]| v.iter().map(|a| a.to_string()).collect::<Vec<_>>();
        let here = std::env::temp_dir();
        let here_s = here.to_string_lossy().into_owned();
        let missing = here.join("openexplorer-no-such-folder").to_string_lossy().into_owned();
        assert_eq!(take_new_window(strings(&["--scene", "x"])), (strings(&["--scene", "x"]), None));
        assert_eq!(take_new_window(strings(&[NEW_WINDOW, &here_s])), (Vec::new(), Some(Some(here.clone()))));
        assert_eq!(take_new_window(strings(&[NEW_WINDOW, &missing])), (Vec::new(), Some(None)), "not a folder: where the app starts");
        assert_eq!(take_new_window(strings(&[NEW_WINDOW, "--scroll-bars", "always"])), (strings(&["--scroll-bars", "always"]), Some(None)));
        assert_eq!(take_new_window(strings(&[NEW_WINDOW])), (Vec::new(), Some(None)));
    }

    /// A window opened by Ctrl+N shows its folder in every pane and keeps the first pane
    /// active, one the layout always shows, so its keys don't act on a hidden one.
    #[test]
    fn a_new_window_opens_every_pane_on_its_folder_with_a_shown_pane_active() {
        let mut s = init();
        s.active = 0;
        let picker = s.panes[PICKER_PANE].loc.clone();
        let here = std::env::temp_dir();
        open_panes_on(&mut s, &here);
        assert_eq!(s.active, 0);
        for p in (0..MAX_PANES).filter(|&p| p != PICKER_PANE) {
            assert_eq!(s.panes[p].loc, Location::Local(here.clone()), "pane {p}");
        }
        assert_eq!(s.panes[PICKER_PANE].loc, picker);
    }
}
