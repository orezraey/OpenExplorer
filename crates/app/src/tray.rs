//! System tray icon and menu for Open Explorer (Windows and Linux).

use openexplorer_i18n::t;

use crate::State;

/// The app icon's own drawings at the sizes the notification area asks for (16 px at 100 %,
/// 24 at 150 %, 32 at 200 %, 48 at 300 %), from `icon.ico`: Windows picks the one for its
/// scale and Linux's tray host the closest, so none is a blurry scaled copy.
const TRAY_ICONS: [(u32, &[u8]); 4] = [
    (32, include_bytes!("../assets/tray-32.rgba")),
    (16, include_bytes!("../assets/tray-16.rgba")),
    (24, include_bytes!("../assets/tray-24.rgba")),
    (48, include_bytes!("../assets/tray-48.rgba")),
];

/// The tray icon, every size of it.
fn icon() -> rune::TrayIcon {
    let [(size, rgba), more @ ..] = TRAY_ICONS;
    more.into_iter().fold(rune::TrayIcon::rgba(size, size, rgba.to_vec()), |icon, (size, rgba)| icon.with_rgba(size, size, rgba.to_vec()))
}

/// Builds the tray context menu in the active UI language.
pub fn menu() -> Vec<rune::TrayItem> {
    vec![
        rune::TrayItem::action("open", t!("tray.open_open_explorer")),
        rune::TrayItem::Separator,
        rune::TrayItem::action("quit", t!("tray.quit")),
    ]
}

/// Starts the system tray icon on Windows and Linux when not running headless. Not on macOS,
/// where a menu bar icon is the exception and Cmd+Q already quits.
pub fn start(main_win: rune::AppHandle<State>) -> Option<rune::Tray> {
    if rune::is_headless() || cfg!(target_os = "macos") {
        return None;
    }
    let spec = rune::TraySpec::new(
        "openexplorer",
        "Open Explorer",
        icon(),
    )
    .tooltip("Open Explorer")
    .menu(menu());

    let handle = main_win.clone();
    match rune::Tray::new(spec, move |event| match event {
        rune::TrayEvent::Activate { token } => match token {
            Some(tok) => handle.activate(tok),
            None => handle.open(),
        },
        rune::TrayEvent::Menu(id) if id == "open" => handle.open(),
        rune::TrayEvent::Menu(id) if id == "quit" => {
            let win = handle.clone();
            handle.update(move |s, tx| {
                if crate::actions::close_requested(s) == rune::CloseResponse::Close {
                    crate::window_place::remember(s);
                    tx.quit();
                } else {
                    win.open();
                }
            });
        }
        _ => {}
    }) {
        Ok(tray) => Some(tray),
        Err(rune::TrayError::Unsupported) => None,
        Err(e) => {
            openexplorer_gdrive::log(&format!("tray: {e}"));
            None
        }
    }
}

/// Whether closing the main window hides it in the tray rather than quitting: Opções asks for it
/// (`asked`), the tray is there to bring the window back (`tray`), and the close isn't one that
/// must end the app (`ending`: Reiniciar, an update being installed, or a quit already asked for).
/// Windows only: on Linux the icon shows only where the desktop hosts one (GNOME needs an
/// extension), which the app can't tell, and a hidden window would have no way back nor out.
pub fn close_to_tray(asked: bool, tray: bool, ending: bool) -> bool {
    cfg!(windows) && asked && tray && !ending
}

/// Whether the main window starts hidden in the tray: the system opened the app at login
/// (`autostart`) and Opções asks for it (`asked`), on Windows (see [`close_to_tray`]). If no tray
/// comes, the window opens after all (see `main`).
pub fn start_hidden(autostart: bool, asked: bool) -> bool {
    cfg!(windows) && autostart && asked && !rune::is_headless()
}

/// Refreshes the tray menu labels (for example after switching the interface language).
pub fn refresh_menu(s: &State) {
    if let Some(tray) = &s.tray {
        tray.set_menu(menu());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Each drawing holds its size's pixels, mostly visible, and the four sizes differ.
    #[test]
    fn the_tray_icon_has_a_visible_drawing_for_each_size() {
        let mut sizes: Vec<u32> = TRAY_ICONS.iter().map(|&(size, _)| size).collect();
        for (size, rgba) in TRAY_ICONS {
            assert_eq!(rgba.len(), (size * size * 4) as usize, "{size} px");
            let opaque = rgba.as_chunks::<4>().0.iter().filter(|px| px[3] > 128).count();
            assert!(opaque > (size * size / 4) as usize, "{size} px: {opaque} visible pixels");
        }
        sizes.sort_unstable();
        assert_eq!(sizes, [16, 24, 32, 48]);
    }

    /// Closing hides the window only when Opções asks and a tray can bring it back, whether or
    /// not a task is on, and on Windows only; Reiniciar, an update or a quit already asked for
    /// still end the app.
    #[test]
    fn closing_hides_in_the_tray_when_asked() {
        assert_eq!(close_to_tray(true, true, false), cfg!(windows));
        for (asked, tray, ending) in [(false, true, false), (true, false, false), (true, true, true)] {
            assert!(!close_to_tray(asked, tray, ending), "{asked} {tray} {ending}");
        }
        // Started by the user, or with the option off, the window shows.
        assert!(!start_hidden(false, true) && !start_hidden(true, false));
    }

    #[test]
    fn tray_menu_has_open_and_quit() {
        let items = menu();
        assert!(items.iter().any(|i| matches!(i, rune::TrayItem::Action { id, .. } if id == "open")));
        assert!(items.iter().any(|i| matches!(i, rune::TrayItem::Action { id, .. } if id == "quit")));
    }
}
