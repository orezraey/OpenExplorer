//! The README's screenshots: headless scenes with made-up accounts and files, so nothing of the
//! machine they run on shows. Run them with an empty profile (`APPDATA` and `LOCALAPPDATA` set
//! to an empty folder) so no saved account joins them, and `OE_SHOT_LANG=en` for English. Each
//! scene is taken in English and Portuguese, light and dark, into `docs/screenshots`:
//!
//! `openexplorer --scene readme-main --snap docs/screenshots/main-en-dark.png --theme dark
//! --size 1600x900 --scale 1 --settle`

use std::path::PathBuf;
use std::time::{Duration, SystemTime};

use openexplorer_gdrive::Quota;
use openexplorer_gdrive::store::StoredAccount;
use openexplorer_i18n::t;

use crate::model::{DriveOrigin, DriveSearch, Entry, Location, Space};
use crate::settings::{Language, PaneLayout};
use crate::transfers::{self, End, Op};
use crate::{State, conflict, model};

/// The language the screenshots are taken in: `OE_SHOT_LANG=en` for English, any other id the
/// app has (`pt-BR`), else Portuguese.
pub(crate) fn language(s: &mut State) {
    let asked = std::env::var("OE_SHOT_LANG").unwrap_or_default();
    let id = openexplorer_i18n::locales().iter().map(|l| l.id()).find(|id| id.eq_ignore_ascii_case(&asked)).unwrap_or(openexplorer_i18n::PORTUGUESE);
    s.settings.language = Language::Locale(id);
    s.settings.language.apply();
    if let Some((_, name)) = &mut s.places.desktop {
        *name = t!("showcase.desktop").into();
    }
    s.local_drives = vec![(PathBuf::from(r"C:\"), model::DriveKind::Fixed), (PathBuf::from(r"D:\"), model::DriveKind::Fixed)];
}

/// Both trees open down to the folder each pane shows, without reading anything.
fn trees(s: &mut State) {
    s.layout.tree[0] = 220.0;
    s.layout.tree[1] = 220.0;
    crate::tree::stage(s, 0, &[t!("showcase.studio"), t!("showcase.office")]);
    crate::tree::stage(s, 1, &[t!("showcase.studio"), t!("showcase.office")]);
}

fn ago(hours: u64) -> Option<SystemTime> {
    Some(SystemTime::now() - Duration::from_secs(hours * 3600))
}

fn entry(name: &str, size: Option<u64>, hours: u64, mime: Option<&str>) -> Entry {
    Entry {
        id: name.into(),
        name: name.into(),
        is_dir: size.is_none() && mime.is_none(),
        size,
        modified: ago(hours),
        target: None,
        mime: mime.map(str::to_string),
        md5: None,
        starred: false,
        drive_origin: None,
    }
}

fn folder(name: &str, hours: u64) -> Entry {
    entry(name, None, hours, None)
}

fn file(name: &str, size: u64, hours: u64) -> Entry {
    entry(name, Some(size), hours, None)
}

/// Two Google accounts and one of each other cloud and a server, in the tree.
fn accounts(s: &mut State) {
    s.accounts = vec![
        StoredAccount { email: "voce@gmail.com".into(), name: t!("showcase.you").into(), client_id: String::new() },
        StoredAccount { email: "voce@empresa.com".into(), name: t!("showcase.you").into(), client_id: String::new() },
    ];
    s.quotas.insert("voce@gmail.com".into(), Some(Quota { limit: Some(2_199_023_255_552), usage: 412_316_860_416, in_drive: 401_000_000_000, in_trash: 1_200_000_000 }));
    let server = |id: &str, name: &str, protocol, brand, host: &str, port, user: &str| openexplorer_remote::Server {
        id: id.into(),
        name: name.into(),
        protocol,
        brand,
        host: host.into(),
        port,
        user: user.into(),
        root: "/".into(),
        key: None,
        host_key: None,
        cert: None,
        connections: 4,
        implicit: false,
        base_id: String::new(), base_path: Vec::new(), base: None,
    };
    let pcloud = server("pcloud", "pCloud (voce@exemplo.com)", openexplorer_remote::Protocol::Dav, Some(openexplorer_remote::Brand::PCloud), "webdav.pcloud.com", 443, "voce@exemplo.com");
    let nas = server("nas", t!("showcase.home_nas"), openexplorer_remote::Protocol::Sftp, None, "192.168.0.20", 22, "voce");
    s.servers.list = vec![
        openexplorer_remote::Server::onedrive("b!exemplo", "voce@outlook.com"),
        openexplorer_remote::Server::dropbox("voce@exemplo.com"),
        openexplorer_remote::Server::mega("fotos@exemplo.com"),
        openexplorer_remote::Server::b2("0051a2b3c4d5e6f0000000001", "B2 · backup"),
        openexplorer_remote::Server::telegram(123456789, t!("showcase.you")),
        pcloud,
        nas,
    ];
}

/// A project folder on the computer.
fn local_files() -> Vec<Entry> {
    vec![
        folder(t!("showcase.site_photos"), 30),
        folder(t!("showcase.floor_plans"), 52),
        folder(t!("showcase.contracts"), 400),
        file(t!("showcase.client_presentation_pdf"), 18_431_220, 5),
        file(t!("showcase.schedule_2026_csv"), 84_112, 26),
        file(t!("showcase.specification_docx"), 241_870, 74),
        file(t!("showcase.revised_budget_pdf"), 1_204_330, 3),
        file("fachada_render_final.png", 6_812_004, 2),
        file(t!("showcase.land_survey_zip"), 12_550_912, 120),
        file(t!("showcase.site_walkthrough_mp4"), 486_201_344, 300),
        file(t!("showcase.meeting_notes_txt"), 3_214, 1),
    ]
}

/// A shared project folder on Google Drive.
fn drive_files() -> Vec<Entry> {
    vec![
        folder(t!("showcase.deliverables"), 20),
        folder(t!("showcase.references"), 200),
        folder(t!("showcase.site_photos"), 1),
        file(t!("showcase.cost_tracking_csv"), 96_412, 4),
        file(t!("showcase.meeting_minutes_docx"), 38_120, 28),
        file(t!("showcase.client_presentation_pdf"), 18_431_220, 6),
        file(t!("showcase.revised_budget_pdf"), 1_204_330, 3),
        file("fachada_render_final.png", 6_812_004, 2),
        file(t!("showcase.signed_contract_pdf"), 2_408_660, 500),
    ]
}

/// The free space the computer's pane shows.
const FREE: u64 = 684_500_000_000;

fn project_dir() -> PathBuf {
    PathBuf::from(t!("showcase.d_projects_garden_house"))
}

fn drive_project() -> Location {
    Location::Drive {
        email: "voce@gmail.com".into(),
        space: Space::MyDrive,
        path: vec![("p".into(), t!("showcase.projects").into()), ("c".into(), t!("showcase.garden_house").into())],
    }
}

/// The computer and a Google Drive folder side by side, with copies running in the queue.
pub fn main_scene(s: &mut State) {
    language(s);
    accounts(s);
    s.settings.pane_layout = PaneLayout::Two;
    s.panes[0].go(Location::Local(project_dir()));
    s.panes[0].set_entries(Ok(local_files()));
    // A made-up free space, not the one of the disk the screenshot is taken on.
    s.panes[0].free = Some(FREE);
    s.panes[0].selected = [t!("showcase.site_photos").to_string(), "fachada_render_final.png".to_string()].into();
    s.panes[1].go(drive_project());
    s.panes[1].set_entries(Ok(drive_files()));
    s.active = 0;
    trees(s);
    let dir = project_dir();
    let drive = drive_project();
    let rows = [
        (Op::Upload, End::local(&dir.join(t!("showcase.site_walkthrough_mp4"))), End::drive(&drive, None)),
        (Op::Upload, End::local(&dir.join(t!("showcase.site_photos"))), End::drive(&drive, None)),
        (Op::Download, End::drive(&drive, Some(t!("showcase.deliverables"))), End::local(&dir)),
    ];
    for (op, a, b) in rows {
        std::mem::forget(transfers::queue(&mut s.transfers, None, op, [(a, b)]));
    }
    let p = |i: usize| s.transfers[i].progress.clone();
    p(0).size(486_201_344);
    p(0).begin();
    p(0).add_bytes(301_000_000);
    p(1).add_items(84);
    p(1).size(912_000_000);
    p(1).begin();
    p(1).add_bytes(240_000_000);
    for _ in 0..22 {
        p(1).item_done();
    }
    p(2).add_items(12);
    p(2).size(96_000_000);
    p(2).begin();
    p(2).add_bytes(96_000_000);
    for _ in 0..12 {
        p(2).item_done();
    }
    p(2).end(Ok(()));
}

/// Copying into a folder where a file of the same name is already, the question open.
pub fn conflict_scene(s: &mut State) {
    language(s);
    accounts(s);
    s.panes[0].go(Location::Local(project_dir()));
    s.panes[0].set_entries(Ok(local_files()));
    s.panes[0].free = Some(FREE);
    s.panes[1].go(drive_project());
    s.panes[1].set_entries(Ok(drive_files()));
    s.active = 0;
    trees(s);
    let name = t!("showcase.revised_budget_pdf");
    let src = conflict::FileInfo {
        name: name.into(),
        place: project_dir().display().to_string(),
        is_dir: false,
        size: Some(1_318_204),
        modified: ago(1),
        kind: model::Kind::Pdf,
    };
    let dst = conflict::FileInfo {
        name: name.into(),
        place: t!("showcase.my_drive_projects_garden_house").into(),
        is_dir: false,
        size: Some(1_204_330),
        modified: ago(75),
        kind: model::Kind::Pdf,
    };
    s.dialog = Some(crate::actions::Dialog::Conflict(Box::new(conflict::Prompt {
        op: Op::Upload,
        src,
        dst,
        renamed: t!("showcase.revised_budget_2_pdf").into(),
        may_have_more: true,
        apply_all: false,
        reply: None,
        live: None,
    })));
}

/// A search of every Google account, where each result is in the Location column.
pub fn search_scene(s: &mut State) {
    language(s);
    accounts(s);
    let text = t!("showcase.budget");
    let loc = Location::DriveSearch(Box::new(DriveSearch { text: text.into() }));
    s.panes[1].go(loc);
    s.search_scope[1] = model::DriveSearchScope::AllAccounts;
    s.search[1] = rune::TextEdit::new(text);
    s.searched[1] = text.to_string();
    // Room for the Location column.
    s.show_tree[1] = false;
    s.layout.columns[1] = [280.0, 90.0, 150.0, 300.0];
    let at = |e: Entry, email: &str, place: &str| Entry {
        drive_origin: Some(Box::new(DriveOrigin { email: email.into(), shared_drive: None, owned_by_me: true, label: format!("{email} · {place}") })),
        ..e
    };
    let my = t!("common.my_drive");
    let finance = t!("showcase.finance");
    s.panes[1].set_entries(Ok(vec![
        at(file(t!("showcase.revised_budget_pdf"), 1_204_330, 3), "voce@gmail.com", my),
        at(file(t!("showcase.budget_2026_csv"), 210_330, 50), "voce@empresa.com", finance),
        at(folder(t!("showcase.old_budgets"), 900), "voce@gmail.com", my),
        at(file(t!("showcase.renovation_budget_docx"), 61_904, 300), "voce@gmail.com", t!("common.shared_with_me")),
        at(file(t!("showcase.supplier_budget_csv"), 48_210, 130), "voce@empresa.com", finance),
        at(file(t!("showcase.approved_budget_pdf"), 880_120, 700), "voce@empresa.com", t!("showcase.board")),
    ]));
    s.panes[0].go(Location::Local(project_dir()));
    s.panes[0].set_entries(Ok(local_files()));
    s.panes[0].free = Some(FREE);
    trees(s);
}
