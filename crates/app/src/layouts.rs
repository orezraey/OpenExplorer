//! Adaptive layout (the view popover's switch): the layout each folder was last given by hand,
//! kept in `layouts.json` in the settings folder, and the guess for a folder with none (Grid for
//! one of pictures and videos, Details for the rest).

use std::path::PathBuf;

use crate::model::{Entry, Kind, Location, Space, ViewMode};

/// How many folders are remembered: the most recent ones.
pub const CAP: usize = 2_000;

/// A layout as the file keeps it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
enum Layout {
    Details,
    List,
    Cards,
    Grid,
}

/// A folder and the layout it was given, with its size for Cards and Grid.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
struct Kept {
    folder: String,
    layout: Layout,
    #[serde(default)]
    stop: u8,
}

impl Kept {
    fn mode(&self) -> ViewMode {
        match self.layout {
            Layout::Details => ViewMode::Details,
            Layout::List => ViewMode::List,
            Layout::Cards => ViewMode::Cards(0).at_stop(self.stop),
            Layout::Grid => ViewMode::Grid(0).at_stop(self.stop),
        }
    }
}

#[derive(Default)]
pub struct Layouts {
    /// Newest first.
    kept: Vec<Kept>,
    /// Where it's saved; `None` (tests) saves nothing.
    file: Option<PathBuf>,
}

impl Layouts {
    fn at(file: Option<PathBuf>) -> Layouts {
        let kept = file.as_ref().and_then(|f| std::fs::read(f).ok()).and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default();
        Layouts { kept, file }
    }

    /// The layouts saved; in tests, none, and nothing is ever written.
    pub fn load() -> Layouts {
        Layouts::at((!cfg!(test)).then(|| openexplorer_gdrive::config_dir().join("layouts.json")))
    }

    fn save(&self) {
        let Some(file) = &self.file else { return };
        let Ok(text) = serde_json::to_vec(&self.kept) else { return };
        if let Some(dir) = file.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        let _ = std::fs::write(file, text);
    }

    /// The layout `folder` was last given, if any.
    pub fn get(&self, folder: &str) -> Option<ViewMode> {
        self.kept.iter().find(|k| k.folder == folder).map(Kept::mode)
    }

    /// `folder` was given `mode` by hand: it goes first, the oldest past [`CAP`] go.
    pub fn remember(&mut self, folder: &str, mode: ViewMode) {
        let (layout, stop) = match mode {
            ViewMode::Details => (Layout::Details, 0),
            ViewMode::List => (Layout::List, 0),
            ViewMode::Cards(stop) => (Layout::Cards, stop),
            ViewMode::Grid(stop) => (Layout::Grid, stop),
        };
        let kept = Kept { folder: folder.to_string(), layout, stop };
        if self.kept.first() == Some(&kept) {
            return;
        }
        self.kept.retain(|k| k.folder != folder);
        self.kept.insert(0, kept);
        self.kept.drain(CAP.min(self.kept.len())..);
        self.save();
    }
}

/// What a folder at `loc` is remembered by: its address. A search's results, This PC and the
/// like have no layout of their own.
pub fn folder_key(loc: &Location) -> Option<String> {
    match loc {
        Location::Computer | Location::Found(_) | Location::DriveSearch(_) | Location::Server { find: Some(_), .. } => None,
        // A search of Drive's results and the folders opened from them: the address names only
        // the account.
        Location::Drive { space: Space::Search(_), .. } => None,
        _ => Some(crate::address::text(loc)),
    }
}

/// The layout a folder nobody chose one for opens in: Grid at its middle size when most of its
/// files (one at least; folders don't count) are pictures or videos, Details otherwise.
pub fn guess(entries: &[Entry]) -> ViewMode {
    let (files, media) = entries.iter().filter(|e| !e.is_dir).fold((0usize, 0usize), |(files, media), e| (files + 1, media + usize::from(matches!(e.kind(), Kind::Image | Kind::Video))));
    if files > 0 && media * 2 > files { ViewMode::Grid(ViewMode::GRID_DEFAULT) } else { ViewMode::Details }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn file(name: &str) -> Entry {
        Entry { id: name.into(), name: name.into(), is_dir: false, size: Some(1), modified: None, target: None, mime: None, md5: None, starred: false, drive_origin: None }
    }

    #[test]
    fn the_memory_keeps_the_newest_two_thousand_folders() {
        let mut l = Layouts::default();
        for i in 0..CAP + 5 {
            l.remember(&format!("C:\\pasta {i}"), ViewMode::List);
        }
        assert_eq!(l.kept.len(), CAP);
        assert_eq!(l.kept[0].folder, format!("C:\\pasta {}", CAP + 4), "newest first");
        assert_eq!(l.kept[CAP - 1].folder, "C:\\pasta 5");
        assert_eq!(l.get("C:\\pasta 4"), None, "the oldest went");
        // Given again, a folder moves to the front with its new layout, kept once.
        l.remember("C:\\pasta 10", ViewMode::Cards(3));
        assert_eq!((l.kept.len(), l.kept[0].folder.as_str()), (CAP, "C:\\pasta 10"));
        assert_eq!(l.kept.iter().filter(|k| k.folder == "C:\\pasta 10").count(), 1);
        assert_eq!(l.get("C:\\pasta 10"), Some(ViewMode::Cards(3)));
        l.remember("C:\\pasta 11", ViewMode::Grid(4));
        assert_eq!(l.get("C:\\pasta 11"), Some(ViewMode::Grid(4)));
        // What the file holds reads back the same.
        let text = serde_json::to_vec(&l.kept).unwrap();
        let back: Vec<Kept> = serde_json::from_slice(&text).unwrap();
        assert_eq!(back, l.kept);
    }

    #[test]
    fn mostly_pictures_and_videos_open_in_grid() {
        let names = |n: &[&str]| n.iter().map(|n| file(n)).collect::<Vec<_>>();
        assert_eq!(guess(&names(&["a.jpg", "b.mp4", "c.txt"])), ViewMode::Grid(2));
        assert_eq!(guess(&names(&["a.jpg", "c.txt"])), ViewMode::Details, "half isn't most");
        assert_eq!(guess(&names(&["a.pdf", "b.docx"])), ViewMode::Details);
        assert_eq!(guess(&[]), ViewMode::Details, "no files");
        let mut folders = names(&["a.jpg"]);
        folders.extend(["x", "y", "z"].iter().map(|n| Entry { is_dir: true, ..file(n) }));
        assert_eq!(guess(&folders), ViewMode::Grid(2), "folders don't count");
        assert_eq!(folder_key(&Location::Computer), None);
    }

    /// Places that aren't one folder have no layout of their own: This PC, a search's results
    /// (on the computer, across Drive accounts, on a server, in one Drive account at its top and
    /// in the folders opened from it, whose address names only the account).
    #[test]
    fn a_search_and_this_pc_have_no_key() {
        use crate::model::{DriveSearch, Search};
        let server = |find: Option<&str>| Location::Server {
            server: Box::new(openexplorer_remote::Server {
                id: "s".into(),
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
                base_id: String::new(),
                base_path: Vec::new(),
                base: None,
            }),
            path: vec!["docs".into()],
            find: find.map(str::to_string),
        };
        let search = |path: Vec<(String, String)>| Location::Drive {
            email: "voce@gmail.com".into(),
            space: Space::Search(Box::new(Search { text: "nota".into(), within: openexplorer_gdrive::search::Within::Everything, place: "todo o Drive".into() })),
            path,
        };
        let found = Location::Found(Box::new(crate::finder::found("nota", Some(PathBuf::from("Dados")))));
        for loc in [Location::Computer, found, Location::DriveSearch(Box::new(DriveSearch { text: "nota".into() })), server(Some("nota")), search(Vec::new()), search(vec![("x".into(), "Projetos".into())])] {
            assert_eq!(folder_key(&loc), None, "{loc:?}");
        }
        // The folders themselves have one.
        assert!(folder_key(&server(None)).is_some());
        assert!(folder_key(&Location::Drive { email: "voce@gmail.com".into(), space: Space::MyDrive, path: vec![("x".into(), "Projetos".into())] }).is_some());
        assert!(folder_key(&Location::Mock(vec!["Fotos".into()])).is_some());
    }
}
