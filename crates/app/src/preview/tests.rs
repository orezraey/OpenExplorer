use super::lightbox::{ZOOM_BAR_W, format_media_time};
use super::media::{MediaPlan, MediaRangeSource, RemoteMediaStream, media_plan, player, plays, set_volume, toggle_mute};
use super::tiff::preflight_tiff;
use super::*;
use crate::model::Pane;
use crate::{init, pane_key};

fn entry(name: &str) -> Entry {
    let is_dir = !name.contains('.');
    Entry { id: name.to_string(), name: name.to_string(), is_dir, size: Some(1), modified: None, target: None, mime: None, md5: None, starred: false, drive_origin: None }
}

/// A state whose pane `p` lists `list` in the simulated drive, the cursor on `cursor`.
fn state_on(p: usize, list: &[&str], cursor: &str) -> State {
    let mut s = init();
    s.panes[p] = Pane::new(Location::Mock(Vec::new()));
    s.panes[p].set_entries(Ok(list.iter().map(|n| entry(n)).collect()));
    s.panes[p].cursor = Some(cursor.into());
    s.panes[p].selected = [cursor.to_string()].into();
    s
}

fn press(s: &mut State, p: usize, k: Key) -> bool {
    crate::key(s, p, &KeyEvent { key: k, mods: Mods::default() }, &mut Tx::default())
}

fn space() -> Key {
    Key::Text(" ".into())
}

fn cursor(s: &State) -> &str {
    s.panes[0].cursor.as_deref().unwrap_or_default()
}

fn selected(s: &State) -> Vec<&str> {
    let pane = &s.panes[0];
    pane.entries.iter().filter(|e| pane.selected.contains(&e.id)).map(|e| e.id.as_str()).collect()
}

/// Space opens the preview on an image or a text file (text, code, Markdown, CSV), not on a
/// folder, an archive or a program.
#[test]
fn space_opens_only_on_an_image_or_text() {
    let list = ["Fotos", "a.png", "b.txt", "c.rs", "d.md", "e.csv", "f.zip", "g.exe"];
    for not in ["Fotos", "f.zip", "g.exe"] {
        let mut s = state_on(0, &list, not);
        press(&mut s, 0, space());
        assert!(s.preview.is_none(), "{not} has no preview");
    }
    for yes in ["b.txt", "c.rs", "d.md", "e.csv"] {
        let mut s = state_on(0, &list, yes);
        assert!(press(&mut s, 0, space()));
        assert_eq!(s.preview.as_ref().map(|lb| lb.items.len()), Some(5), "{yes} opens, among the five with a preview");
    }
    let mut s = state_on(0, &list, "a.png");
    let shift = KeyEvent { key: space(), mods: Mods { shift: true, ..Mods::default() } };
    crate::key(&mut s, 0, &shift, &mut Tx::default());
    assert!(s.preview.is_none(), "Shift+Space doesn't open it");
    assert!(press(&mut s, 0, space()));
    assert!(s.preview.is_some(), "a.png opens");
}

/// The start of a PNG: its signature and the header chunk giving its size.
fn png_head(w: u32, h: u32) -> Vec<u8> {
    let mut b = b"\x89PNG\r\n\x1a\n\0\0\0\x0dIHDR".to_vec();
    b.extend(w.to_be_bytes());
    b.extend(h.to_be_bytes());
    b.extend([8, 6, 0, 0, 0]);
    b
}

/// An image with more pixels a side than Rune decodes whole goes to it to be scaled down;
/// when that fails too, it says it's too large, not unreadable. One within the limit goes to
/// the decoder as it is.
#[test]
fn too_many_pixels_says_so() {
    let mut s = state_on(0, &["big.png", "ok.png"], "big.png");
    s.previews.start(ImageCache::new(Arc::new(|| {})));
    assert!(open(&mut s, 0));
    let seq = s.preview.as_ref().unwrap().seq;
    arrived(&mut s, seq, Ok(png_head(9000, 6000)));
    assert!(matches!(s.preview.as_ref().unwrap(), Lightbox { shown: Shown::Image(_), scaled: true, .. }));
    pump(&mut s);
    let too_many: String = t!("preview.too_many_pixels").into();
    assert!(matches!(&s.preview.as_ref().unwrap().shown, Shown::Failed(why) if *why == too_many));
    // Opened again, one within the limit is decoded whole.
    start(&mut s);
    let seq = s.preview.as_ref().unwrap().seq;
    arrived(&mut s, seq, Ok(png_head(4000, 3000)));
    assert!(matches!(s.preview.as_ref().unwrap(), Lightbox { shown: Shown::Image(_), scaled: false, .. }));
    assert_eq!(undecoded(imagesize::blob_size(b"not an image")), t!("preview.couldnt_read_this_image"));
}

/// A state whose left pane lists folder `dir` here, the preview open on `name` with a decoder.
fn opened_here(dir: PathBuf, name: &str) -> State {
    let mut s = init();
    s.panes[0] = Pane::new(Location::Local(dir));
    crate::load(&mut s, 0);
    s.panes[0].cursor = Some(name.into());
    s.previews.start(ImageCache::new(Arc::new(|| {})));
    assert!(open(&mut s, 0), "Space opens on {name}");
    s
}

/// Runs `poll` until the preview has its answer: a picture decoded and seen by `tick`, or
/// why there's none. Up to a minute: Windows' thumbnail of a large file takes a while, more
/// with the other tests running.
fn pump(s: &mut State) {
    for _ in 0..6000 {
        crate::poll(s, 0.0, &mut Tx::default());
        match &s.preview.as_ref().unwrap() {
            Lightbox { shown: Shown::Failed(_), .. } => return,
            Lightbox { shown: Shown::Image(_), landed: true, .. } => return,
            _ => std::thread::sleep(std::time::Duration::from_millis(10)),
        }
    }
    panic!("the preview never got its answer");
}

/// A file here with too many pixels: the decoder refuses it whole and scaled down, and the
/// preview then says why from its header (on Windows, once Windows has no thumbnail of it
/// either: this one is only a header).
#[test]
fn a_file_here_with_too_many_pixels_says_so() {
    let dir = std::env::temp_dir().join("openexplorer-preview-test-big");
    let _ = std::fs::create_dir_all(&dir);
    std::fs::write(dir.join("big.png"), png_head(9000, 6000)).unwrap();
    let mut s = opened_here(dir, "big.png");
    pump(&mut s);
    let too_many: String = t!("preview.too_many_pixels").into();
    assert!(matches!(&s.preview.as_ref().unwrap().shown, Shown::Failed(why) if *why == too_many));
    let lb = s.preview.as_ref().unwrap();
    assert!(lb.scaled, "Rune was asked to scale it down first");
    assert_eq!(lb.asked_shell, cfg!(windows));
}

/// A real 9000×6000 PNG, red on top and blue below: more pixels a side than Rune decodes whole.
fn huge_png() -> Vec<u8> {
    let picture = image::RgbImage::from_fn(9000, 6000, |_, y| image::Rgb(if y < 3000 { [255, 0, 0] } else { [0, 0, 255] }));
    let mut png = Vec::new();
    picture.write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png).unwrap();
    png
}

/// The preview shows [`huge_png`] scaled down by Rune to [`MAX_SIDE`] its long side, 3:2 as
/// the file, upright and in its colours, without asking Windows.
fn shows_huge_png_scaled(s: &State) {
    let Some(Lightbox { shown: Shown::Image(image), scaled: true, asked_shell: false, .. }) = &s.preview else { panic!("not scaled down by Rune") };
    assert!(image.error().is_none(), "{:?}", image.error());
    let (w, h, rgba) = image.to_rgba().expect("decoded");
    assert_eq!(w, MAX_SIDE as u32, "the long side, as wide as Rune draws");
    assert!(h.abs_diff(w * 2 / 3) <= 1, "3:2 as the file: {w}×{h}");
    let at = |x: u32, y: u32| &rgba[((y * w + x) * 4) as usize..][..4];
    assert_eq!(at(w / 2, h / 8), [255, 0, 0, 255], "red on top");
    assert_eq!(at(w / 2, h * 7 / 8), [0, 0, 255, 255], "blue below");
}

/// A GIF of two frames, 1×1 px: black, then white.
fn two_frame_gif() -> Vec<u8> {
    let mut gif = b"GIF89a\x01\0\x01\0\x80\0\0\0\0\0\xff\xff\xff".to_vec();
    gif.extend(b"\x21\xff\x0bNETSCAPE2.0\x03\x01\0\0\0");
    for pixel in [0x44, 0x4c] {
        gif.extend(b"\x21\xf9\x04\0\x0a\0\0\0\x2c\0\0\0\0\x01\0\x01\0\0\x02\x02");
        gif.extend([pixel, 0x01, 0x00]);
    }
    gif.push(0x3b);
    gif
}

/// A small animation here or read from elsewhere decodes as it is, every frame: it isn't
/// scaled down, which keeps only the first.
#[test]
fn a_small_animation_stays_animated() {
    let shows_animated = |s: &State| {
        let Some(Lightbox { shown: Shown::Image(image), scaled: false, .. }) = &s.preview else { panic!("not decoded as it is") };
        assert!(image.error().is_none(), "{:?}", image.error());
        assert!(image.is_animated(), "both frames");
    };
    let mut s = state_on(0, &["a.gif"], "a.gif");
    s.previews.start(ImageCache::new(Arc::new(|| {})));
    assert!(open(&mut s, 0));
    let seq = s.preview.as_ref().unwrap().seq;
    arrived(&mut s, seq, Ok(two_frame_gif()));
    pump(&mut s);
    shows_animated(&s);

    let dir = std::env::temp_dir().join("openexplorer-preview-test-gif");
    let _ = std::fs::create_dir_all(&dir);
    std::fs::write(dir.join("a.gif"), two_frame_gif()).unwrap();
    let mut s = opened_here(dir, "a.gif");
    pump(&mut s);
    shows_animated(&s);
}

/// A 9000×6000 PNG here shows, scaled down.
#[test]
fn a_huge_png_here_shows_scaled_down() {
    let dir = std::env::temp_dir().join("openexplorer-preview-test-huge");
    let _ = std::fs::create_dir_all(&dir);
    std::fs::write(dir.join("huge.png"), huge_png()).unwrap();
    let mut s = opened_here(dir, "huge.png");
    pump(&mut s);
    shows_huge_png_scaled(&s);
}

/// A file here that Windows' thumbnail was asked for first (over CAP, or a format Rune doesn't
/// read): a thumbnail Rune refuses says why, and Rune doesn't read the file after it.
#[test]
fn a_refused_thumbnail_isnt_followed_by_reading_the_file() {
    let dir = std::env::temp_dir().join("openexplorer-preview-test-refused-thumbnail");
    let _ = std::fs::create_dir_all(&dir);
    std::fs::write(dir.join("huge.png"), huge_png()).unwrap();
    let mut s = opened_here(dir, "huge.png");
    let images = s.previews.images.as_ref().unwrap();
    let lb = s.preview.as_mut().unwrap();
    lb.asked_shell = true;
    lb.landed = false;
    lb.shown = Shown::Image(images.load(b"not an image".to_vec()));
    pump(&mut s);
    let too_many: String = t!("preview.too_many_pixels").into();
    let lb = s.preview.as_ref().unwrap();
    assert!(!lb.scaled, "Rune read the file after the thumbnail");
    assert!(matches!(&lb.shown, Shown::Failed(why) if *why == too_many));
}

/// A 9000×6000 PNG read from a cloud or a server shows, scaled down.
#[test]
fn a_huge_png_from_elsewhere_shows_scaled_down() {
    let mut s = state_on(0, &["huge.png"], "huge.png");
    s.previews.start(ImageCache::new(Arc::new(|| {})));
    assert!(open(&mut s, 0));
    let seq = s.preview.as_ref().unwrap().seq;
    arrived(&mut s, seq, Ok(huge_png()));
    pump(&mut s);
    shows_huge_png_scaled(&s);
}

/// Windows' thumbnail of a huge PNG, what shows when Rune can't scale an image down: upright
/// and in its colours, at most [`SHELL_SIDE`] a side.
#[cfg(windows)]
#[test]
fn windows_thumbnail_of_a_huge_png_is_upright() {
    let dir = std::env::temp_dir().join("openexplorer-preview-test-shell");
    let _ = std::fs::create_dir_all(&dir);
    let path = dir.join("huge.png");
    std::fs::write(&path, huge_png()).unwrap();
    let started = std::time::Instant::now();
    let (w, h, rgba) = shell_thumbnail(&path, || true).expect("Windows has a thumbnail of a PNG");
    eprintln!("Windows' thumbnail of 9000×6000: {w}×{h} in {:?}", started.elapsed());
    assert_eq!(w.max(h), 3840, "the long side asked for");
    assert_eq!(w * 2, h * 3, "3:2 as the file");
    let at = |x: u32, y: u32| &rgba[((y * w + x) * 4) as usize..][..4];
    assert_eq!(at(w / 2, h / 8), [255, 0, 0, 255], "red on top");
    assert_eq!(at(w / 2, h * 7 / 8), [0, 0, 255, 255], "blue below");
}

/// Windows' thumbnail comes as RGBA with its width and height after: those that add up come
/// back whole, the rest not at all.
#[test]
fn a_thumbnail_unpacks_only_when_its_sizes_add_up() {
    let packed = |w: u32, h: u32, px: usize| {
        let mut b: Vec<u8> = (0..px).map(|i| i as u8).collect();
        b.extend(w.to_le_bytes());
        b.extend(h.to_le_bytes());
        b
    };
    let (w, h, px) = unpack(packed(3, 2, 24)).expect("3×2 is 24 bytes");
    assert_eq!((w, h), (3, 2));
    assert_eq!(px, (0..24u8).collect::<Vec<_>>());
    assert!(unpack(packed(2, 3, 20)).is_none(), "too few pixels");
    assert!(unpack(packed(0, 3, 0)).is_none(), "no width");
    assert!(unpack(packed(u32::MAX, u32::MAX, 4)).is_none(), "sizes that overflow");
    assert!(unpack(vec![1, 2, 3]).is_none(), "shorter than the sizes");
}

/// A file here that only claims to be a HEIC (noise, the same each run): Rune's decoder tries
/// it and refuses it as unreadable.
#[test]
fn a_broken_heic_here_has_no_preview() {
    let dir = std::env::temp_dir().join("openexplorer-preview-test-heic");
    let _ = std::fs::create_dir_all(&dir);
    let noise: Vec<u8> = (0..4096u32).map(|i| (i.wrapping_mul(2_654_435_761) >> 24) as u8).collect();
    std::fs::write(dir.join("broken.heic"), noise).unwrap();
    let mut s = opened_here(dir, "broken.heic");
    pump(&mut s);
    assert!(matches!(&s.preview.as_ref().unwrap().shown, Shown::Failed(why) if why == t!("preview.couldnt_read_this_image")));
}

/// A camera RAW shaped like a TIFF (as NEF and DNG are) never reaches Rune's decoder, which
/// would read it as one: on Windows it goes to Windows, elsewhere it has no preview.
#[test]
fn a_raw_shaped_like_a_tiff_skips_the_decoder() {
    let dir = std::env::temp_dir().join("openexplorer-preview-test-raw");
    let _ = std::fs::create_dir_all(&dir);
    let mut tiff = std::io::Cursor::new(Vec::new());
    image::RgbImage::from_pixel(4, 2, image::Rgb([255, 0, 0])).write_to(&mut tiff, image::ImageFormat::Tiff).unwrap();
    for name in ["photo.nef", "photo.dng"] {
        std::fs::write(dir.join(name), tiff.get_ref()).unwrap();
        assert!(!decodes(&entry(name)), "{name}");
        let s = opened_here(dir.clone(), name);
        let shown = &s.preview.as_ref().unwrap().shown;
        if cfg!(windows) {
            assert!(matches!(shown, Shown::Shell(why) if why == t!("preview.no_preview_for_this_format")), "{name}");
        } else {
            assert!(matches!(shown, Shown::Failed(why) if why == t!("preview.no_preview_for_this_format")), "{name}");
        }
    }
}

/// A space while a name is being typed is part of the name: "a c" reaches "a c.png" past
/// "a b.png", which the "a" had reached.
#[test]
fn a_space_in_a_typed_name_stays_in_it() {
    let mut s = state_on(0, &["a b.png", "a c.png"], "a b.png");
    s.panes[0].cursor = None;
    s.now = 10.0;
    press(&mut s, 0, Key::Text("a".into()));
    assert_eq!(cursor(&s), "a b.png");
    s.now = 10.2;
    press(&mut s, 0, space());
    assert!(s.preview.is_none(), "the space went to the name");
    s.now = 10.4;
    press(&mut s, 0, Key::Text("c".into()));
    assert_eq!(cursor(&s), "a c.png");
    // After the pause, Space opens it.
    s.now = 12.0;
    press(&mut s, 0, space());
    assert!(s.preview.is_some());
}

/// Procurar pasta's pane has no preview; the same list in the left pane has.
#[test]
fn procurar_pastas_pane_has_no_preview() {
    let mut s = state_on(PICKER_PANE, &["a.png"], "a.png");
    assert!(!open(&mut s, PICKER_PANE));
    assert!(s.preview.is_none());
    let mut s = state_on(0, &["a.png"], "a.png");
    assert!(open(&mut s, 0));
}

/// Without a selection the steps go through all the pane's images, in its order, coming
/// round, and select each; in a selection of several only through the selected images,
/// which stay selected.
#[test]
fn steps_follow_the_images_or_the_selection() {
    let list = ["a.png", "b.zip", "c.png", "d.jpg", "e.png"];
    let mut s = state_on(0, &list, "c.png");
    assert!(open(&mut s, 0));
    let mut tx = Tx::default();
    let mut go = |s: &mut State, k: Key| assert!(key(s, &KeyEvent { key: k, mods: Mods::default() }, &mut tx));
    go(&mut s, Key::Right);
    assert_eq!((cursor(&s), selected(&s)), ("d.jpg", vec!["d.jpg"]));
    go(&mut s, Key::Right);
    go(&mut s, Key::Right);
    assert_eq!((cursor(&s), selected(&s)), ("a.png", vec!["a.png"]), "round to the first");
    go(&mut s, Key::Right);
    assert_eq!(cursor(&s), "c.png", "b.zip has no preview");
    go(&mut s, Key::Left);
    go(&mut s, Key::Left);
    assert_eq!(cursor(&s), "e.png");

    let mut s = state_on(0, &list, "d.jpg");
    s.panes[0].selected = ["a.png", "d.jpg", "e.png"].map(String::from).into();
    assert!(open(&mut s, 0));
    go(&mut s, Key::Right);
    assert_eq!(cursor(&s), "e.png");
    go(&mut s, Key::Right);
    assert_eq!(cursor(&s), "a.png", "c.png isn't selected");
    assert_eq!(selected(&s), ["a.png", "d.jpg", "e.png"], "the selection stays");

    // The cursor outside the selection: all the images again.
    let mut s = state_on(0, &list, "c.png");
    s.panes[0].selected = ["a.png", "d.jpg"].map(String::from).into();
    assert!(open(&mut s, 0));
    go(&mut s, Key::Right);
    assert_eq!(cursor(&s), "d.jpg");
    go(&mut s, Key::Right);
    assert_eq!(cursor(&s), "e.png");
}

/// An answer for an image left behind is dropped; the one for the image shown lands.
#[test]
fn a_stale_answer_is_dropped() {
    let mut s = state_on(0, &["a.png", "b.png"], "a.png");
    assert!(open(&mut s, 0));
    let old = s.preview.as_ref().unwrap().seq;
    step(&mut s, 1);
    let seq = s.preview.as_ref().unwrap().seq;
    assert_ne!(old, seq);
    let failed = |s: &State| match &s.preview.as_ref().unwrap().shown {
        Shown::Failed(why) => Some(why.clone()),
        _ => None,
    };
    s.outbox.send(Msg::Preview { seq: old, result: Err("old".into()) }).unwrap();
    crate::poll(&mut s, 0.0, &mut Tx::default());
    assert_eq!(failed(&s), None);
    s.outbox.send(Msg::Preview { seq, result: Err("now".into()) }).unwrap();
    crate::poll(&mut s, 0.0, &mut Tx::default());
    assert_eq!(failed(&s).as_deref(), Some("now"));
}

/// A read goes on while its image is the latest and within the cap; a newer one, or one
/// byte past the cap, stops it, and closing counts as newer.
#[test]
fn a_read_stops_when_newer_or_too_large() {
    let latest = AtomicU64::new(5);
    assert!(keep_going(&latest, 5, 0, CAP));
    assert!(keep_going(&latest, 5, CAP, CAP));
    assert!(!keep_going(&latest, 5, CAP + 1, CAP));
    assert_eq!(stopped(&latest, 5, CAP), too_large(CAP));
    // A text file's cap is its own, and so is what it says.
    let text = preview_text::CAP;
    assert!(keep_going(&latest, 5, text, text));
    assert!(!keep_going(&latest, 5, text + 1, text));
    assert_eq!(stopped(&latest, 5, text), tr!("preview.too_large", size = 4));
    latest.store(6, Ordering::Relaxed);
    assert!(!keep_going(&latest, 5, 10, CAP));
    assert_eq!(stopped(&latest, 5, CAP), "");
    let mut s = state_on(0, &["a.png"], "a.png");
    assert!(open(&mut s, 0));
    let seq = s.preview.as_ref().unwrap().seq;
    assert!(keep_going(&s.previews.latest, seq, 10, CAP));
    close(&mut s, &mut Tx::default());
    assert!(!keep_going(&s.previews.latest, seq, 10, CAP), "closed: the read stops");
}

/// Runs `poll` until the text file shown is ready or has no preview.
fn pump_doc(s: &mut State) {
    for _ in 0..3000 {
        crate::poll(s, 0.0, &mut Tx::default());
        if matches!(&s.preview.as_ref().unwrap().shown, Shown::Doc(_) | Shown::Failed(_)) {
            return;
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    panic!("the text file never came");
}

/// A folder here of a Rust file, a Markdown file, a text in Windows-1252, a binary file
/// named as text and a text over the cap, made afresh.
fn text_folder() -> PathBuf {
    let dir = std::env::temp_dir().join("openexplorer-preview-test-text");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("a.rs"), "fn main() {\n\tprintln!(\"oi\");\n}\n").unwrap();
    std::fs::write(dir.join("b.md"), "# Title\n\nSome *text*.\n").unwrap();
    std::fs::write(dir.join("c.txt"), b"a\xe7\xe3o\r\n").unwrap();
    std::fs::write(dir.join("d.log"), b"MZ\x90\0\x03\0\0\0\x04\0").unwrap();
    std::fs::write(dir.join("e.txt"), vec![b'a'; preview_text::CAP as usize + 1]).unwrap();
    dir
}

/// Text files here are read on a thread and shown: code as lines, Markdown formatted, a
/// Windows-1252 text decoded; a binary one says it isn't text, and one over 4 MB that it's
/// too large, without being read. None of them goes to Windows' thumbnail.
#[test]
fn text_files_here_open() {
    let dir = text_folder();
    let mut s = opened_here(dir.clone(), "a.rs");
    assert!(!settled(&s), "a capture waits for the read");
    pump_doc(&mut s);
    assert!(settled(&s));
    let lb = s.preview.as_ref().unwrap();
    assert!(!lb.asked_shell);
    let Shown::Doc(doc) = &lb.shown else { panic!("a.rs isn't shown") };
    assert_eq!((doc.rows(), doc.row(1)), (3, ("    println!(\"oi\");", 2)));

    let mut s = opened_here(dir.clone(), "b.md");
    pump_doc(&mut s);
    assert!(matches!(&s.preview.as_ref().unwrap().shown, Shown::Doc(d) if d.formatted()));

    let mut s = opened_here(dir.clone(), "c.txt");
    pump_doc(&mut s);
    let Some(Lightbox { shown: Shown::Doc(doc), .. }) = &s.preview else { panic!("c.txt isn't shown") };
    assert_eq!(doc.row(0), ("ação", 1));

    let mut s = opened_here(dir.clone(), "d.log");
    pump_doc(&mut s);
    assert!(matches!(&s.preview.as_ref().unwrap().shown, Shown::Failed(why) if why == t!("preview.this_file_isnt_text")));

    let s = opened_here(dir.clone(), "e.txt");
    let lb = s.preview.as_ref().unwrap();
    assert!(matches!(&lb.shown, Shown::Failed(why) if *why == tr!("preview.too_large", size = 4)), "said at once");
    assert!(!lb.reading && !lb.asked_shell, "nothing read, Windows not asked");
    // Read anyway (a file that grew since it was listed), it stops past the cap.
    let latest = AtomicU64::new(1);
    assert_eq!(preview_text::read_file(&dir.join("e.txt"), &latest, 1).err(), Some(tr!("preview.too_large", size = 4)));
    assert_eq!(preview_text::read_file(&dir.join("a.rs"), &latest, 1).map(|b| b.len()), Ok(31));
}

/// A step on before a text file's read came: the next file shows once read, never the one
/// left behind nor an empty card for its read given up. A read for a file no longer wanted
/// gives up with nothing to say.
#[test]
fn a_text_read_left_behind_is_dropped() {
    let files = [("a.rs".to_string(), "fn left_behind() {}\n".to_string()), ("b.md".to_string(), "# Next\n\nShown.\n".to_string())];
    let dir = folder("openexplorer-preview-test-stale", &files);
    let mut s = opened_here(dir.clone(), "a.rs");
    let left = s.preview.as_ref().unwrap().seq;
    step(&mut s, 1);
    assert_eq!(s.preview.as_ref().unwrap().items[s.preview.as_ref().unwrap().at].name, "b.md");
    for _ in 0..3000 {
        crate::poll(&mut s, 0.0, &mut Tx::default());
        match &s.preview.as_ref().unwrap().shown {
            Shown::Failed(why) => panic!("a card instead of b.md: {why:?}"),
            Shown::Doc(d) => assert!(d.formatted(), "a.rs's lines shown in b.md's place"),
            _ => {}
        }
        if settled(&s) {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    assert!(settled(&s), "b.md never came");
    // a.rs's read, however late it comes back (its lines or its read given up), changes
    // nothing: the threads above may have answered in either order.
    arrived_doc(&mut s, left, preview_text::prepare(b"fn left_behind() {}\n".to_vec(), Form::Code, None));
    arrived_doc(&mut s, left, Err(String::new()));
    assert!(matches!(&s.preview.as_ref().unwrap().shown, Shown::Doc(d) if d.formatted()));
    assert_eq!(preview_text::read_file(&dir.join("a.rs"), &AtomicU64::new(2), 1), Err(String::new()));
}

/// Code opens full width, Markdown and plain text at reading width. The header's button
/// turns every text file the other way while the preview stays open, stepping included,
/// and the next preview opens as the types say again.
#[test]
fn the_width_follows_the_type_until_chosen() {
    let list = ["a.rs", "b.md", "c.txt", "d.png"];
    let mut s = state_on(0, &list, "a.rs");
    assert!(open(&mut s, 0));
    let is_wide = |s: &State| wide(s.preview.as_ref().unwrap());
    assert!(is_wide(&s), "code opens wide");
    step(&mut s, 1);
    assert!(!is_wide(&s), "Markdown at reading width");
    step(&mut s, 1);
    assert!(!is_wide(&s), "plain text at reading width");
    toggle_width(&mut s);
    assert!(is_wide(&s));
    step(&mut s, -1);
    assert!(is_wide(&s), "Markdown wide too now");
    step(&mut s, -1);
    assert!(is_wide(&s));
    toggle_width(&mut s);
    assert!(!is_wide(&s), "and code narrow");
    close(&mut s, &mut Tx::default());
    s.panes[0].cursor = Some("a.rs".into());
    assert!(open(&mut s, 0));
    assert!(is_wide(&s), "closed and opened again: code wide again");
}

/// The text's size steps through the levels and stops at either end; 0 brings back 100%.
#[test]
fn the_text_size_steps_and_stops() {
    let mut s = state_on(0, &["a.rs"], "a.rs");
    assert!(open(&mut s, 0));
    let level = |s: &State| preview_text::LEVELS[s.preview.as_ref().unwrap().level];
    assert_eq!(level(&s), 100);
    zoom_text(&mut s, 1);
    assert_eq!(level(&s), 110);
    for _ in 0..20 {
        zoom_text(&mut s, 1);
    }
    assert_eq!(level(&s), 300);
    for _ in 0..20 {
        zoom_text(&mut s, -1);
    }
    assert_eq!(level(&s), 50);
    zoom_text(&mut s, 0);
    assert_eq!(level(&s), 100);
}

/// Once its pane goes to another folder, the preview closes: Abrir would act there.
#[test]
fn it_closes_when_the_pane_moves_on() {
    let mut s = state_on(0, &["a.png"], "a.png");
    assert!(open(&mut s, 0));
    assert!(!tick(&mut s, 0.0, &mut Tx::default()));
    assert!(s.preview.is_some(), "still there");
    s.panes[0].go(Location::Mock(vec!["Fotos".into()]));
    assert!(tick(&mut s, 0.0, &mut Tx::default()));
    assert!(s.preview.is_none());
}

/// Formats this build can't decode go straight to why, nothing read.
#[test]
fn dng_has_no_preview() {
    let mut s = state_on(0, &["IMG_2041.DNG", "b.png"], "IMG_2041.DNG");
    assert!(open(&mut s, 0));
    assert!(matches!(&s.preview.as_ref().unwrap().shown, Shown::Failed(why) if why == t!("preview.no_preview_for_this_format")));
}

fn assert_runtime_codec_fallback(
    dir_name: &str,
    first_name: &str,
    second_name: &str,
    bytes: &[u8],
    heif: bool,
) {
    let flag = |s: &State| if heif { s.previews.heif_unavailable } else { s.previews.avif_unavailable };
    let set_flag = |s: &mut State, v: bool| {
        if heif {
            s.previews.heif_unavailable = v;
        } else {
            s.previews.avif_unavailable = v;
        }
    };
    let is_unavail = |err: &str| if heif { is_heif_unavailable(err) } else { is_avif_unavailable(err) };

    // Local file: on Windows it asks the shell thumbnail once; elsewhere it fails with
    // no_preview_for_this_format.
    let dir = std::env::temp_dir().join(dir_name);
    let _ = std::fs::create_dir_all(&dir);
    std::fs::write(dir.join(first_name), bytes).unwrap();
    let mut s = opened_here(dir.clone(), first_name);
    handle_image_error(&mut s, heif, !heif, false);
    assert!(flag(&s), "remembered for the session");
    let lb = s.preview.as_ref().unwrap();
    let expected: String = t!("preview.no_preview_for_this_format").into();
    if cfg!(windows) {
        assert!(lb.asked_shell);
        assert!(matches!(&lb.shown, Shown::Shell(why) if *why == expected));
        // Second failure after shell already asked falls through to Failed, never looping.
        handle_image_error(&mut s, heif, !heif, false);
        assert!(matches!(&s.preview.as_ref().unwrap().shown, Shown::Failed(why) if *why == expected));
    } else {
        assert!(!lb.asked_shell);
        assert!(matches!(&lb.shown, Shown::Failed(why) if *why == expected));
    }

    // Cloud / remote file (no local path): always Failed with no_preview_for_this_format, and
    // once the missing codec is remembered, subsequent `start()` skips loading/downloading.
    let mut s = state_on(0, &[first_name, second_name], first_name);
    s.previews.start(ImageCache::new(Arc::new(|| {})));
    assert!(open(&mut s, 0));
    let seq = s.preview.as_ref().unwrap().seq;
    arrived(&mut s, seq, Ok(bytes.to_vec()));
    handle_image_error(&mut s, heif, !heif, false);
    assert!(flag(&s));
    assert!(matches!(&s.preview.as_ref().unwrap().shown, Shown::Failed(why) if *why == expected));
    step(&mut s, 1);
    assert!(matches!(&s.preview.as_ref().unwrap().shown, Shown::Failed(why) if *why == expected));

    // Subsequent local file once the flag is set goes straight to shell/failed
    // without asking Rune to read the file again.
    let mut s2 = init();
    set_flag(&mut s2, true);
    s2.panes[0] = Pane::new(Location::Local(dir.clone()));
    crate::load(&mut s2, 0);
    s2.panes[0].cursor = Some(first_name.into());
    assert!(open(&mut s2, 0));
    let lb2 = s2.preview.as_ref().unwrap();
    if cfg!(windows) {
        assert!(lb2.asked_shell);
        assert!(matches!(&lb2.shown, Shown::Shell(why) if *why == expected));
    } else {
        assert!(!lb2.asked_shell);
        assert!(matches!(&lb2.shown, Shown::Failed(why) if *why == expected));
    }

    // End-to-end through `tick()` when the runtime codec is not installed on this machine.
    let probe = s.previews.images.as_ref().unwrap().load(bytes.to_vec());
    let _ = probe.wait();
    if probe.error().is_some_and(|e| is_unavail(&e.0)) {
        let mut s = state_on(0, &[first_name], first_name);
        s.previews.start(ImageCache::new(Arc::new(|| {})));
        assert!(open(&mut s, 0));
        let seq = s.preview.as_ref().unwrap().seq;
        arrived(&mut s, seq, Ok(bytes.to_vec()));
        pump(&mut s);
        assert!(flag(&s));
        assert!(matches!(&s.preview.as_ref().unwrap().shown, Shown::Failed(why) if *why == expected));

        let mut s = opened_here(dir.clone(), first_name);
        pump(&mut s);
        let lb = s.preview.as_ref().unwrap();
        assert_eq!(lb.asked_shell, cfg!(windows));
        assert!(matches!(&lb.shown, Shown::Failed(why) if *why == expected));
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// When system `libheif` is missing (`HeifError::CodecUnavailable`), `tick` asks Windows for
/// a shell thumbnail on a local file (if not yet asked) and says the format has no preview
/// elsewhere or on a cloud/server file.
#[test]
fn heic_without_libheif_falls_back_cleanly() {
    assert!(is_heif_unavailable("HEIF/HEIC codec unavailable: could not load system libheif"));
    assert!(!is_heif_unavailable("HEIF/HEIC decode failed: corrupt bitstream"));
    assert_runtime_codec_fallback(
        "openexplorer-preview-test-no-libheif",
        "photo.heic",
        "next.heif",
        b"\x00\x00\x00\x18ftypheic\x00\x00\x00\x00mif1heic",
        true,
    );
}

/// When no runtime AV1/AVIF codec is available (`AVIF codec unavailable`), `tick` remembers that
/// for the session, asks Windows for a shell thumbnail on a local file, and says the format has
/// no preview elsewhere or on a cloud/server file.
#[test]
fn avif_without_codec_falls_back_cleanly() {
    assert!(is_avif_unavailable("AVIF codec unavailable: could not load system dav1d"));
    assert!(!is_avif_unavailable("AVIF: primary item is not av01"));
    assert_runtime_codec_fallback(
        "openexplorer-preview-test-no-avif",
        "photo.avif",
        "next.avif",
        include_bytes!("../../tests/data/hello-320.avif"),
        false,
    );
}

/// `bytes` as Space previews them, decoded: as file `name` in a folder here, and as the
/// bytes of one in a cloud. The two come out alike.
fn previewed(name: &str, bytes: &[u8]) -> Image {
    let dir = std::env::temp_dir().join("openexplorer-preview-test-formats");
    let _ = std::fs::create_dir_all(&dir);
    std::fs::write(dir.join(name), bytes).unwrap();
    let mut s = init();
    s.panes[0] = Pane::new(Location::Local(dir));
    crate::load(&mut s, 0);
    s.panes[0].cursor = Some(name.into());
    s.previews.start(ImageCache::new(Arc::new(|| {})));
    assert!(open(&mut s, 0), "Space opens on {name}");
    let Some(Lightbox { shown: Shown::Image(here), .. }) = &s.preview else { panic!("{name} isn't decoding") };
    let here = here.clone();
    here.wait().unwrap_or_else(|e| panic!("{name} here: {e:?}"));

    let mut s = state_on(0, &[name], name);
    s.previews.start(ImageCache::new(Arc::new(|| {})));
    assert!(open(&mut s, 0));
    let seq = s.preview.as_ref().unwrap().seq;
    arrived(&mut s, seq, Ok(bytes.to_vec()));
    let Some(Lightbox { shown: Shown::Image(cloud), .. }) = &s.preview else { panic!("{name} isn't decoding") };
    cloud.wait().unwrap_or_else(|e| panic!("{name} from a cloud: {e:?}"));
    assert_eq!(here.to_rgba(), cloud.to_rgba(), "{name}");
    here
}

/// The colours of a decoded image's rows, a letter a pixel: R, G, B or W(hite).
fn colours(image: &Image) -> Vec<String> {
    let (w, _, rgba) = image.to_rgba().expect("decoded");
    let letter = |p: &[u8]| match (p[0] > 128, p[1] > 128, p[2] > 128) {
        (true, false, false) => 'R',
        (false, true, false) => 'G',
        (false, false, true) => 'B',
        (true, true, true) => 'W',
        _ => '?',
    };
    rgba.chunks(w as usize * 4).map(|row| row.chunks(4).map(letter).collect()).collect()
}

/// The 4×2 picture the JPEG XL and TIFF tests use, its top half red and green, its bottom
/// half blue and white.
const FOUR_BY_TWO: [&str; 2] = ["RRGG", "BBWW"];

/// A tiny uncompressed little-endian RGBA TIFF (`samples = 4`), optionally declaring fake
/// dimensions/float bits for budget tests or EXIF Orientation tag `274`.
fn raw_tiff_bytes(w: u32, h: u32, bits_per_sample: u16, sample_format: Option<u16>, orientation: Option<u16>, pixels: &[u8]) -> Vec<u8> {
    let mut entries: Vec<(u16, u16, u32, u32)> = vec![
        (256, 4, 1, w),
        (257, 4, 1, h),
        (258, 3, 1, u32::from(bits_per_sample)),
        (259, 3, 1, 1), // uncompressed
        (262, 3, 1, 2), // RGB
    ];
    if let Some(o) = orientation {
        entries.push((274, 3, 1, u32::from(o)));
    }
    entries.push((277, 3, 1, 4)); // SamplesPerPixel = 4 (RGBA)
    let data_off_placeholder_idx = entries.len();
    entries.push((273, 4, 1, 0)); // StripOffsets
    entries.push((278, 4, 1, h)); // RowsPerStrip
    entries.push((279, 4, 1, pixels.len() as u32));
    if let Some(fmt) = sample_format {
        entries.push((339, 3, 1, u32::from(fmt)));
    }
    entries.sort_by_key(|e| e.0);
    let ifd_start = 8u32;
    let pixel_off = ifd_start + 2 + (entries.len() as u32) * 12 + 4;
    for e in &mut entries {
        if e.0 == 273 {
            e.3 = pixel_off;
        }
    }
    let _ = data_off_placeholder_idx;
    let mut out = Vec::with_capacity(pixel_off as usize + pixels.len());
    out.extend_from_slice(b"II\x2A\0");
    out.extend_from_slice(&ifd_start.to_le_bytes());
    out.extend_from_slice(&(entries.len() as u16).to_le_bytes());
    for (tag, ty, cnt, val) in entries {
        out.extend_from_slice(&tag.to_le_bytes());
        out.extend_from_slice(&ty.to_le_bytes());
        out.extend_from_slice(&cnt.to_le_bytes());
        out.extend_from_slice(&val.to_le_bytes());
    }
    out.extend_from_slice(&0u32.to_le_bytes());
    out.extend_from_slice(pixels);
    out
}

/// A TIFF decodes (Rune's own `image` reads only PNG, JPEG, GIF, WebP, BMP and ICO), respects
/// EXIF orientation, downscales when `target_max_side` is smaller, and rejects over-budget
/// TIFFs with `is_over_budget`.
#[test]
fn a_tiff_decodes() {
    let pixels = |x: u32, y: u32| image::Rgb(match (x < 2, y == 0) {
        (true, true) => [255, 0, 0],
        (false, true) => [0, 255, 0],
        (true, false) => [0, 0, 255],
        (false, false) => [255, 255, 255],
    });
    let mut tiff = std::io::Cursor::new(Vec::new());
    image::RgbImage::from_fn(4, 2, pixels).write_to(&mut tiff, image::ImageFormat::Tiff).unwrap();
    let image = previewed("a.tif", tiff.get_ref());
    assert_eq!(image.intrinsic_size(), Some([4.0, 2.0]));
    assert_eq!(colours(&image), FOUR_BY_TWO);

    // Downscaling: an 8x4 TIFF shrunk to target_max_side = 4 comes out as 4x2.
    let mut big = std::io::Cursor::new(Vec::new());
    image::RgbImage::from_pixel(8, 4, image::Rgb([10, 200, 30])).write_to(&mut big, image::ImageFormat::Tiff).unwrap();
    let png = decode_tiff_to_png(big.get_ref(), MAX_SIDE as u32, (MAX_SIDE * MAX_SIDE) as u64, Some(4)).unwrap();
    let (dw, dh, _) = rune::image::png_rgba_bytes(&png).unwrap();
    assert_eq!((dw, dh), (4, 2));

    // EXIF orientation 6 (Rotate90): 2x4 portrait input becomes 4x2 landscape, first row red.
    let mut orient_px = Vec::with_capacity(2 * 4 * 4);
    for y in 0..4u32 {
        for _x in 0..2u32 {
            orient_px.extend_from_slice(if y == 0 { &[255, 0, 0, 255] } else { &[0, 0, 255, 255] });
        }
    }
    let oriented = raw_tiff_bytes(2, 4, 8, None, Some(6), &orient_px);
    let oriented_png = decode_tiff_to_png(&oriented, MAX_SIDE as u32, (MAX_SIDE * MAX_SIDE) as u64, None).unwrap();
    let (ow, oh, orgba) = rune::image::png_rgba_bytes(&oriented_png).unwrap();
    assert_eq!((ow, oh), (4, 2));
    assert_eq!(&orgba[0..4], &[0, 0, 255, 255], "bottom row rotates to top-left");
    assert_eq!(&orgba[(3 * 4)..(3 * 4 + 4)], &[255, 0, 0, 255], "top row rotates to top-right");

    // Allocation bomb guard: 8192x8192 32-bit float RGBA (1 GiB total_bytes) fails without
    // allocating, and maps to `is_over_budget`.
    let bomb = raw_tiff_bytes(8192, 8192, 32, Some(3), None, &[0u8; 16]);
    let err = decode_tiff_to_png(&bomb, MAX_SIDE as u32, (MAX_SIDE * MAX_SIDE) as u64, None).unwrap_err();
    assert!(is_over_budget(&err.0), "unexpected error: {}", err.0);

    // `image::ImageError::Limits` from exceeding `max_source_side` maps to `is_over_budget`.
    let side_err = decode_tiff_to_png(&oriented, 2, 1 << 30, None).unwrap_err();
    assert!(is_over_budget(&side_err.0), "unexpected side limit error: {}", side_err.0);
}

fn tiff_with_ifd(mut entries: Vec<(u16, u16, u32, u32)>, offset_tag: u16, payload: &[u8], extra: Option<(u16, &[u8])>) -> Vec<u8> {
    entries.sort_by_key(|e| e.0);
    let ifd_start = 8u32;
    let extra_off = ifd_start + 2 + (entries.len() as u32) * 12 + 4;
    let extra_len = extra.map_or(0u32, |(_, b)| b.len() as u32);
    let payload_off = extra_off + extra_len;
    for e in &mut entries {
        if let Some((tag, _)) = extra
            && e.0 == tag
        {
            e.3 = extra_off;
        } else if e.0 == offset_tag {
            e.3 = payload_off;
        }
    }
    let mut out = Vec::with_capacity(payload_off as usize + payload.len());
    out.extend_from_slice(b"II\x2A\0");
    out.extend_from_slice(&ifd_start.to_le_bytes());
    out.extend_from_slice(&(entries.len() as u16).to_le_bytes());
    for (tag, ty, cnt, val) in entries {
        out.extend_from_slice(&tag.to_le_bytes());
        out.extend_from_slice(&ty.to_le_bytes());
        out.extend_from_slice(&cnt.to_le_bytes());
        out.extend_from_slice(&val.to_le_bytes());
    }
    out.extend_from_slice(&0u32.to_le_bytes());
    if let Some((_, bytes)) = extra {
        out.extend_from_slice(bytes);
    }
    out.extend_from_slice(payload);
    out
}

#[test]
fn a_tiff_tile_and_jpeg_bomb_is_rejected() {
    // 1. 1x1 tiled TIFF declaring TileWidth = u32::MAX with FloatingPoint predictor: must be
    // rejected before tiff-0.11.3 allocates chunk_row_bytes.
    let tile_bomb = tiff_with_ifd(
        vec![
            (256, 4, 1, 1),        // ImageWidth
            (257, 4, 1, 1),        // ImageLength
            (258, 3, 1, 32),       // BitsPerSample
            (259, 3, 1, 1),        // Compression = None
            (262, 3, 1, 2),        // Photometric = RGB
            (277, 3, 1, 4),        // SamplesPerPixel
            (317, 3, 1, 3),        // Predictor = FloatingPoint
            (322, 4, 1, u32::MAX), // TileWidth
            (323, 4, 1, 1),        // TileLength
            (324, 4, 1, 0),        // TileOffsets
            (325, 4, 1, 16),       // TileByteCounts
            (339, 3, 1, 3),        // SampleFormat = IEEEFP
        ],
        324,
        &[0u8; 16],
        None,
    );
    let err = decode_tiff_to_png(&tile_bomb, 1 << 20, 1 << 30, None).unwrap_err();
    assert!(is_over_budget(&err.0), "tile bomb error: {}", err.0);

    // 2. 16x16 ModernJPEG TIFF whose strip holds a JPEG SOF0 declaring 16384x16384: must be
    // rejected before zune_jpeg allocates a full 16K frame buffer.
    let jpeg_strip: [u8; 23] = [
        0xFF, 0xD8, // SOI
        0xFF, 0xC0, 0x00, 0x11, 0x08, 0x40, 0x00, 0x40, 0x00, 0x03, // SOF0: 16384x16384, 3 comps
        1, 0x11, 0, 2, 0x11, 0, 3, 0x11, 0, //
        0xFF, 0xD9, // EOI
    ];
    let jpeg_bomb = tiff_with_ifd(
        vec![
            (256, 4, 1, 16), // ImageWidth
            (257, 4, 1, 16), // ImageLength
            (258, 3, 1, 8),  // BitsPerSample
            (259, 3, 1, 7),  // Compression = ModernJPEG
            (262, 3, 1, 2),  // Photometric = RGB
            (273, 4, 1, 0),  // StripOffsets
            (277, 3, 1, 3),  // SamplesPerPixel
            (278, 4, 1, 16), // RowsPerStrip
            (279, 4, 1, jpeg_strip.len() as u32),
        ],
        273,
        &jpeg_strip,
        None,
    );
    let err = decode_tiff_to_png(&jpeg_bomb, 1 << 20, 1 << 30, None).unwrap_err();
    assert!(is_over_budget(&err.0), "modern-jpeg bomb error: {}", err.0);

    // 3. Valid 4000x3000 single-strip 8-bit RGB TIFF (RowsPerStrip = u32::MAX, > 8.38 MP) passes preflight.
    let large_strip_hdr = tiff_with_ifd(
        vec![
            (256, 4, 1, 4000),     // ImageWidth
            (257, 4, 1, 3000),     // ImageLength
            (258, 3, 1, 8),        // BitsPerSample
            (259, 3, 1, 1),        // Compression = None
            (262, 3, 1, 2),        // Photometric = RGB
            (273, 4, 1, 0),        // StripOffsets
            (277, 3, 1, 3),        // SamplesPerPixel
            (278, 4, 1, u32::MAX), // RowsPerStrip
            (279, 4, 1, 4),        // StripByteCounts
        ],
        273,
        &[0u8; 4],
        None,
    );
    assert!(preflight_tiff(&large_strip_hdr, MAX_SIDE as u32, (MAX_SIDE * MAX_SIDE) as u64).is_ok());

    // 4. 8192x1 TIFF declaring SamplesPerPixel = 65535 + BitsPerSample = 32: must be rejected before
    // tiff-0.11.3 allocates chunk_row_bytes.
    let spp_bomb = tiff_with_ifd(
        vec![
            (256, 4, 1, 8192),  // ImageWidth
            (257, 4, 1, 1),     // ImageLength
            (258, 3, 1, 32),    // BitsPerSample
            (259, 3, 1, 1),     // Compression = None
            (262, 3, 1, 2),     // Photometric = RGB
            (273, 4, 1, 0),     // StripOffsets
            (277, 3, 1, 65535), // SamplesPerPixel
            (278, 4, 1, 1),     // RowsPerStrip
            (279, 4, 1, 16),    // StripByteCounts
            (317, 3, 1, 3),     // Predictor = FloatingPoint
            (339, 3, 1, 3),     // SampleFormat = IEEEFP
        ],
        273,
        &[0u8; 16],
        None,
    );
    let err = decode_tiff_to_png(&spp_bomb, MAX_SIDE as u32, (MAX_SIDE * MAX_SIDE) as u64, None).unwrap_err();
    assert!(is_over_budget(&err.0), "samples-per-pixel bomb error: {}", err.0);

    // 5. 16x16 ModernJPEG TIFF where JPEGTables opens an APP0 (len=26) that swallows a decoy
    // 16x16 SOF0+SOS in the spliced strip prefix before revealing a 16384x16384 SOF0.
    let tables: [u8; 8] = [0xFF, 0xD8, 0xFF, 0xE0, 0x00, 0x1A, 0xFF, 0xD9];
    let mut splice_strip = Vec::new();
    splice_strip.extend_from_slice(&[0xFF, 0xD8]); // SOI stripped by tiff-0.11.3
    // 24 bytes consumed as payload of JPEGTables' APP0 (len 26 = 2 length bytes + 24 payload bytes):
    splice_strip.extend_from_slice(&[
        0xFF, 0xC0, 0x00, 0x11, 0x08, 0x00, 0x10, 0x00, 0x10, 0x03, // decoy 16x16 SOF0 (19 bytes)
        1, 0x11, 0, 2, 0x11, 0, 3, 0x11, 0, //
        0xFF, 0xDA, 0x00, 0x02, 0x00, // decoy SOS + padding = 24 bytes total
    ]);
    // Hidden real SOF0: 16384x16384.
    splice_strip.extend_from_slice(&jpeg_strip[2..]);
    let splice_bomb = tiff_with_ifd(
        vec![
            (256, 4, 1, 16), // ImageWidth
            (257, 4, 1, 16), // ImageLength
            (258, 3, 1, 8),  // BitsPerSample
            (259, 3, 1, 7),  // Compression = ModernJPEG
            (262, 3, 1, 2),  // Photometric = RGB
            (273, 4, 1, 0),  // StripOffsets
            (277, 3, 1, 3),  // SamplesPerPixel
            (278, 4, 1, 16), // RowsPerStrip
            (279, 4, 1, splice_strip.len() as u32),
            (347, 7, tables.len() as u32, 0), // JPEGTables
        ],
        273,
        &splice_strip,
        Some((347, &tables)),
    );
    let err = decode_tiff_to_png(&splice_bomb, 1 << 20, 1 << 30, None).unwrap_err();
    assert!(is_over_budget(&err.0), "jpegtables splice bomb error: {}", err.0);
}

/// An OpenEXR decodes (both from disk and from a cloud).
#[test]
fn an_exr_decodes() {
    let pixels = |x: u32, y: u32| image::Rgb(match (x < 2, y == 0) {
        (true, true) => [1.0, 0.0, 0.0],
        (false, true) => [0.0, 1.0, 0.0],
        (true, false) => [0.0, 0.0, 1.0],
        (false, false) => [1.0, 1.0, 1.0],
    });
    let mut exr = std::io::Cursor::new(Vec::new());
    image::Rgb32FImage::from_fn(4, 2, pixels).write_to(&mut exr, image::ImageFormat::OpenExr).unwrap();
    let image = previewed("a.exr", exr.get_ref());
    assert_eq!(image.intrinsic_size(), Some([4.0, 2.0]));
    assert_eq!(colours(&image), FOUR_BY_TWO);

    // Over-budget OpenEXR (<= 8192 px a side, > 256 MiB float buffer) says too many pixels.
    assert!(is_over_budget("OpenEXR image exceeds pixel budget"));
    assert!(!is_over_budget("OpenEXR: truncated header"));
    let mut s = state_on(0, &["huge.exr"], "huge.exr");
    s.previews.start(ImageCache::new(Arc::new(|| {})));
    assert!(open(&mut s, 0));
    handle_image_error(&mut s, false, false, true);
    let too_many: String = t!("preview.too_many_pixels").into();
    assert!(matches!(&s.preview.as_ref().unwrap().shown, Shown::Failed(why) if *why == too_many));
}

/// An AVIF decodes when a runtime AV1 codec is present, or falls back cleanly when unavailable
/// (the file is Rune's, MIT: `tests/data/README.md`).
#[test]
fn an_avif_decodes() {
    let bytes = include_bytes!("../../tests/data/hello-320.avif");
    let images = ImageCache::new(Arc::new(|| {}));
    let probe = images.load(bytes.to_vec());
    let _ = probe.wait();
    if probe.error().is_some_and(|e| is_avif_unavailable(&e.0)) {
        let mut s = state_on(0, &["hello.avif"], "hello.avif");
        s.previews.start(images);
        assert!(open(&mut s, 0));
        let seq = s.preview.as_ref().unwrap().seq;
        arrived(&mut s, seq, Ok(bytes.to_vec()));
        pump(&mut s);
        let expected: String = t!("preview.no_preview_for_this_format").into();
        assert!(s.previews.avif_unavailable);
        assert!(matches!(&s.preview.as_ref().unwrap().shown, Shown::Failed(why) if *why == expected));
    } else {
        let image = previewed("hello.avif", bytes);
        assert_eq!(image.intrinsic_size(), Some([320.0, 200.0]));
    }
}

/// A JPEG XL decodes.
#[test]
fn a_jpeg_xl_decodes() {
    let image = previewed("a.jxl", include_bytes!("../../tests/data/4x2.jxl"));
    assert_eq!(image.intrinsic_size(), Some([4.0, 2.0]));
    assert_eq!(colours(&image), FOUR_BY_TWO);
}

/// A JPEG XL on its side (orientation 6, in its header and again in its Exif) is turned
/// upright once: a quarter turn clockwise, not a half turn.
#[test]
fn a_turned_jpeg_xl_is_turned_upright_once() {
    let image = previewed("turned.jxl", include_bytes!("../../tests/data/4x2-orientation-6.jxl"));
    assert_eq!(image.intrinsic_size(), Some([2.0, 4.0]));
    assert_eq!(colours(&image), ["BR", "BR", "WG", "WG"]);
}

/// A phone-sized JPEG XL decodes: 4000×3000, one colour (so the file is small).
#[test]
fn a_12_mp_jpeg_xl_decodes() {
    let image = previewed("12mp.jxl", include_bytes!("../../tests/data/4000x3000.jxl"));
    assert_eq!(image.intrinsic_size(), Some([4000.0, 3000.0]));
}

// In a window: presses and keys.

type Rt = rune::Runtime<State>;

/// The left pane on a folder of three SVG images and an archive, the keys in it, the
/// decoder made as `setup` makes it.
fn window() -> Rt {
    // One folder for every run, its files the same each time, so runs don't leave folders.
    let dir = std::env::temp_dir().join("openexplorer-preview-test");
    let _ = std::fs::create_dir_all(&dir);
    let svg = r##"<svg xmlns="http://www.w3.org/2000/svg" width="400" height="300"><rect width="400" height="300" fill="#4a8"/></svg>"##;
    for name in ["a.svg", "b.svg", "c.svg"] {
        std::fs::write(dir.join(name), svg).unwrap();
    }
    // A text file had no preview when these tests were written: the archive stands in.
    let _ = std::fs::remove_file(dir.join("d.txt"));
    std::fs::write(dir.join("d.zip"), "d").unwrap();
    windowed(dir, "a.svg")
}

/// The left pane on folder `dir` here, `at` selected and the keys in it.
fn windowed(dir: PathBuf, at: &str) -> Rt {
    windowed_at(dir, at, 1.0)
}

/// [`windowed`], in a window drawn at `scale` pixels a point.
fn windowed_at(dir: PathBuf, at: &str, scale: f32) -> Rt {
    let mut s = init();
    s.panes[0] = Pane::new(Location::Local(dir));
    crate::load(&mut s, 0);
    s.previews.start(ImageCache::new(Arc::new(|| {})));
    let mut rt = rune::Runtime::new(s, ui::view, (1280.0, 800.0), rune::Env::new(false, scale));
    frames(&mut rt);
    rt.update(|s, tx| {
        crate::click(s, 0, at, Mods::default());
        tx.focus(pane_key(0), false);
    });
    frames(&mut rt);
    rt
}

fn frames(rt: &mut Rt) {
    for _ in 0..3 {
        rt.frame(1.0 / 60.0);
    }
}

fn hit(rt: &mut Rt, k: Key) {
    rt.key(KeyEvent { key: k, mods: Mods::default() });
    frames(rt);
}

/// Space, and the image decoded.
fn opened(rt: &mut Rt) {
    hit(rt, space());
    rt.update(|s, _| {
        if let Some(Lightbox { shown: Shown::Image(image), .. }) = &s.preview {
            image.wait().expect("the image decodes");
        }
    });
    frames(rt);
    rt.update(|s, tx| {
        tick(s, 0.0, tx);
    });
    frames(rt);
}

fn is_open(rt: &mut Rt) -> bool {
    let mut open = false;
    rt.update(|s, _| open = s.preview.is_some());
    open
}

fn click_at(rt: &mut Rt, x: f32, y: f32) {
    rt.pointer_move(x, y);
    rt.pointer_down(x, y);
    rt.pointer_up(x, y);
    frames(rt);
}

/// Where `key` is laid out (not where a transition draws it now).
fn rect(rt: &Rt, key: &str) -> [f32; 4] {
    rt.elements().into_iter().find(|e| !e.exiting && e.key.as_deref() == Some(key)).unwrap_or_else(|| panic!("{key} shows")).target
}

/// A press on the header (not on Abrir) leaves the preview open; one on the backdrop closes it.
#[test]
fn a_press_on_the_header_stays_one_on_the_backdrop_closes() {
    let mut rt = window();
    opened(&mut rt);
    assert!(is_open(&mut rt));
    let r = rect(&rt, "image-preview-header");
    click_at(&mut rt, r[0] + 4.0, r[1] + r[3] / 2.0);
    assert!(is_open(&mut rt), "the header keeps it");
    let r = rect(&rt, "image-preview-count");
    click_at(&mut rt, r[0] + 3.0, r[1] + r[3] / 2.0);
    assert!(is_open(&mut rt), "the counter keeps it");
    click_at(&mut rt, 8.0, 6.0);
    assert!(!is_open(&mut rt), "the backdrop closes it");
}

/// The keys stay with the preview after a press on an arrow: Space closes it then.
#[test]
fn space_closes_after_pressing_next() {
    let mut rt = window();
    opened(&mut rt);
    let (x, y) = rt.find("image-preview-next").expect("the next arrow");
    click_at(&mut rt, x, y);
    let mut at = String::new();
    rt.update(|s, _| at = s.panes[0].cursor.clone().unwrap_or_default());
    assert_eq!(at, "b.svg");
    assert!(is_open(&mut rt));
    hit(&mut rt, space());
    assert!(!is_open(&mut rt));
}

/// Esc closes it and gives the keys back to the list: Down then moves the cursor.
#[test]
fn after_esc_the_list_has_the_keys() {
    let mut rt = window();
    opened(&mut rt);
    hit(&mut rt, Key::Escape);
    assert!(!is_open(&mut rt));
    hit(&mut rt, Key::Down);
    let mut at = String::new();
    rt.update(|s, _| at = s.panes[0].cursor.clone().unwrap_or_default());
    assert_eq!(at, "b.svg");
}

/// The counter's right edge sits 8 pt left of Rune's zoom bar, as wide as [`ZOOM_BAR_W`]
/// says, and level with it; the counter reads "1 de 3".
#[test]
fn the_counter_sits_beside_the_zoom_bar() {
    let mut rt = window();
    opened(&mut rt);
    let bar = rect(&rt, "image-preview-controls");
    assert_eq!(bar[2], ZOOM_BAR_W, "Rune's zoom bar changed width");
    let count = rect(&rt, "image-preview-count");
    assert!((count[0] + count[2] - (bar[0] - 8.0)).abs() < 0.5, "{count:?} beside {bar:?}");
    assert!((count[1] + count[3] - (bar[1] + bar[3])).abs() < 0.5, "{count:?} level with {bar:?}");
    let words: Vec<String> = rt.elements().into_iter().filter_map(|e| e.text).collect();
    assert!(words.iter().any(|w| w == "1 de 3"), "{words:?}");
}

// A text file in a window.

/// A folder here of a 300-line Rust file, a short Markdown file and an image, the cursor on
/// the Rust file.
fn docs_window() -> Rt {
    let dir = std::env::temp_dir().join("openexplorer-preview-test-docs");
    let _ = std::fs::create_dir_all(&dir);
    let code: String = (1..=300).map(|n| format!("let line_{n} = {n};\n")).collect();
    std::fs::write(dir.join("long.rs"), code).unwrap();
    std::fs::write(dir.join("notes.md"), "# Notes\n\nA short note.\n").unwrap();
    std::fs::write(dir.join("a.svg"), r##"<svg xmlns="http://www.w3.org/2000/svg" width="40" height="30"/>"##).unwrap();
    windowed(dir, "long.rs")
}

/// Runs the window until the text file shown is ready.
fn doc_ready(rt: &mut Rt) {
    for _ in 0..500 {
        let mut ready = false;
        rt.update(|s, tx| {
            crate::poll(s, 0.0, tx);
            ready = doc(s).is_some();
        });
        frames(rt);
        if ready {
            return;
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    panic!("the text file never came");
}

/// Where row `key` of the text file is drawn, scrolled, if it's built.
fn row_at(rt: &Rt, key: &str) -> Option<[f32; 4]> {
    rt.elements().into_iter().find(|e| !e.exiting && e.key.as_deref() == Some(key)).map(|e| e.rect)
}

fn scroll_of(rt: &mut Rt) -> String {
    let mut key = String::new();
    rt.update(|s, _| key = preview_text::scroll_key(s.preview.as_ref().unwrap().seq));
    key
}

fn settle(rt: &mut Rt) {
    for _ in 0..40 {
        rt.frame(1.0 / 60.0);
    }
}

/// Code shows full width on a sheet between the header and the zoom bar, which sits where
/// Rune's does beside the counter. A press on the text keeps the preview; the wheel scrolls
/// it over the sheet and beside it; Home and End go to its ends.
#[test]
fn a_text_file_shows_on_a_sheet_and_scrolls() {
    let mut rt = docs_window();
    hit(&mut rt, space());
    doc_ready(&mut rt);
    let sheet = rect(&rt, "preview-doc-sheet");
    assert_eq!(sheet, [44.0, 56.0, 1280.0 - 88.0, 800.0 - 112.0], "code full width");
    let bar = rect(&rt, "image-preview-controls");
    assert_eq!(bar[2], ZOOM_BAR_W);
    assert!((bar[0] + bar[2] / 2.0 - 640.0).abs() < 0.5 && (bar[1] + bar[3] - (800.0 - 12.0)).abs() < 0.5, "{bar:?} where Rune's is");
    let count = rect(&rt, "image-preview-count");
    assert!((count[0] + count[2] - (bar[0] - 8.0)).abs() < 0.5, "{count:?} beside {bar:?}");

    let first = row_at(&rt, "5:0").expect("the first row shows");
    click_at(&mut rt, sheet[0] + 300.0, first[1] + first[3] / 2.0);
    assert!(is_open(&mut rt), "a press on the text keeps it");

    rt.wheel(640.0, 400.0, -120.0);
    settle(&mut rt);
    let moved = row_at(&rt, "5:0").map(|r| r[1]);
    assert!(moved.is_none_or(|y| y < first[1] - 20.0), "the wheel over the sheet scrolls it: {moved:?} from {first:?}");
    let before = row_at(&rt, "5:20").map(|r| r[1]);
    rt.wheel(20.0, 200.0, -120.0);
    settle(&mut rt);
    assert_ne!(row_at(&rt, "5:20").map(|r| r[1]), before, "the wheel beside it scrolls it too");
    assert!(is_open(&mut rt));

    let scroll = scroll_of(&mut rt);
    hit(&mut rt, Key::End);
    settle(&mut rt);
    assert_eq!(rt.scroll_at_bottom(&scroll), Some(true), "End goes to the end");
    let last = row_at(&rt, "5:299").expect("the last row shows");
    assert!(last[1] + last[3] <= sheet[1] + sheet[3], "{last:?} inside {sheet:?}");
    hit(&mut rt, Key::Home);
    settle(&mut rt);
    assert_eq!(row_at(&rt, "5:0").map(|r| r[1]), Some(first[1]), "Home back to the top");
    hit(&mut rt, Key::Down);
    settle(&mut rt);
    assert!(row_at(&rt, "5:0").is_some_and(|r| r[1] < first[1]), "Down scrolls a little");
}

/// Ctrl and + (and + alone) make the text larger, not the window; 0 brings it back. At a
/// larger size, End still shows the last line whole.
#[test]
fn the_zoom_keys_size_the_text() {
    let mut rt = docs_window();
    hit(&mut rt, space());
    doc_ready(&mut rt);
    let ctrl = Mods { ctrl: !cfg!(target_os = "macos"), cmd: cfg!(target_os = "macos"), ..Mods::default() };
    rt.key(KeyEvent { key: Key::Command('='), mods: ctrl });
    frames(&mut rt);
    let level = |rt: &mut Rt| {
        let mut l = 0;
        rt.update(|s, _| l = preview_text::LEVELS[s.preview.as_ref().unwrap().level]);
        l
    };
    assert_eq!(level(&mut rt), 110);
    for _ in 0..20 {
        hit(&mut rt, Key::Text("+".into()));
    }
    assert_eq!(level(&mut rt), 300);
    let words: Vec<String> = rt.elements().into_iter().filter_map(|e| e.text).collect();
    assert!(words.iter().any(|w| w == "300%"), "{words:?}");
    let row = row_at(&rt, "12:0").expect("rows at 300%");
    assert_eq!(row[3], 60.0, "three times as tall");
    hit(&mut rt, Key::End);
    settle(&mut rt);
    let sheet = rect(&rt, "preview-doc-sheet");
    let last = row_at(&rt, "12:299").expect("the last row shows");
    assert!(last[1] + last[3] <= sheet[1] + sheet[3], "{last:?} inside {sheet:?}");
    hit(&mut rt, Key::Text("0".into()));
    assert_eq!(level(&mut rt), 100);
}

/// How long large text files take, for the record: on the reading thread (read, decode,
/// rows, colours) and on the window's (the frame that first shows it, the slowest of the
/// next ones, and End). Run in an optimised build, alone:
/// `cargo test --release -p openexplorer -- --ignored preview::tests::text_preview_timings --nocapture`
#[test]
#[ignore]
fn text_preview_timings() {
    use std::time::Instant;
    let dir = std::env::temp_dir().join("openexplorer-preview-timings");
    let _ = std::fs::create_dir_all(&dir);
    let section = "## Section\n\nA paragraph with *emphasis*, `code` and a [link](https://example.com), long enough to wrap once or twice at reading width in the preview.\n\n- one item\n- another item\n\n```rust\nfn main() {\n    println!(\"hi\");\n}\n```\n\n| a | b |\n|---|---|\n| 1 | 2 |\n\n";
    let table = format!(
        "| ID | Description | Status | Duration |\n| ---: | :--- | :--- | ---: |\n{}",
        (0..60_000).map(|n| format!("| {n} | Item row {n} with enough text to size | ok | {n} ms |\n")).collect::<String>()
    );
    let cases: [(&str, String); 6] = [
        ("big.rs", (0..100_000).map(|n| format!("    let v{n} = f({n}) + 1; // note\n")).collect()),
        ("min.json", "{\"a\":1},".repeat((preview_text::CAP / 8) as usize)),
        ("doc.md", section.repeat(preview_text::MARKDOWN_CAP / section.len())),
        ("table.md", table),
        ("long.md", section.repeat((3 << 20) / section.len())),
        // The most rows shown: a million empty lines (a 4 MB file of them has no preview).
        ("blank.txt", "\n".repeat(preview_text::MAX_ROWS)),
    ];
    for (name, body) in &cases {
        std::fs::write(dir.join(name), body).unwrap();
    }
    for round in 0..3 {
        for (name, body) in &cases {
            let mut rt = windowed(dir.clone(), name);
            let (form, lang) = (preview_text::form(&entry(name)).unwrap(), preview_text::language(&entry(name)));
            let started = Instant::now();
            let bytes = preview_text::read_file(&dir.join(name), &AtomicU64::new(0), 0).unwrap();
            let doc = preview_text::prepare(bytes, form, lang).unwrap();
            let thread = started.elapsed();
            let rows = doc.rows();
            rt.update(|s, _| {
                // No read of its own: the one above is the one timed.
                s.previews.images = None;
                assert!(open(s, 0));
                let seq = s.preview.as_ref().unwrap().seq;
                arrived_doc(s, seq, Ok(doc));
            });
            let started = Instant::now();
            rt.frame(1.0 / 60.0);
            let first = started.elapsed();
            let mut next = std::time::Duration::ZERO;
            for _ in 0..10 {
                let started = Instant::now();
                rt.frame(1.0 / 60.0);
                next = next.max(started.elapsed());
            }
            rt.key(KeyEvent { key: Key::End, mods: Mods::default() });
            let started = Instant::now();
            rt.frame(1.0 / 60.0);
            let end = started.elapsed();
            eprintln!(
                "round {round} {name}: {} KB, {rows} rows; thread {:.1} ms; first frame {:.1} ms, next frames at most {:.1} ms, End {:.1} ms",
                body.len() >> 10,
                thread.as_secs_f64() * 1e3,
                first.as_secs_f64() * 1e3,
                next.as_secs_f64() * 1e3,
                end.as_secs_f64() * 1e3
            );
        }
    }
}

/// A folder here named `name` holding `files` (name and contents), made afresh.
fn folder(name: &str, files: &[(String, String)]) -> PathBuf {
    let dir = std::env::temp_dir().join(name);
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    for (file, body) in files {
        std::fs::write(dir.join(file), body).unwrap();
    }
    dir
}

fn rust_lines(n: usize) -> String {
    (1..=n).map(|n| format!("let line_{n} = {n};\n")).collect()
}

/// Where the text file's first row is drawn, at the size it shows at.
fn first_row(rt: &mut Rt) -> Option<[f32; 4]> {
    let mut level = 0;
    rt.update(|s, _| level = s.preview.as_ref().unwrap().level);
    row_at(rt, &format!("{level}:0"))
}

/// The keys stay with a text file's preview after a press on its buttons (the next arrow,
/// the width button, the zoom bar's +): Down scrolls it, then Space closes it.
#[test]
fn the_keys_stay_after_pressing_its_buttons() {
    let dir = folder("openexplorer-preview-test-buttons", &[("long.rs".into(), rust_lines(300)), ("more.rs".into(), rust_lines(300))]);
    for button in ["image-preview-next", "image-preview-width", "image-preview-zoom-in"] {
        let mut rt = windowed(dir.clone(), "long.rs");
        hit(&mut rt, space());
        doc_ready(&mut rt);
        let (x, y) = rt.find(button).unwrap_or_else(|| panic!("{button} shows"));
        click_at(&mut rt, x, y);
        doc_ready(&mut rt);
        settle(&mut rt);
        let top = first_row(&mut rt).unwrap_or_else(|| panic!("after {button}: no first row"));
        hit(&mut rt, Key::Down);
        settle(&mut rt);
        assert!(first_row(&mut rt).is_none_or(|r| r[1] < top[1]), "after {button}: Down scrolls");
        assert!(is_open(&mut rt));
        hit(&mut rt, space());
        assert!(!is_open(&mut rt), "after {button}: Space closes");
    }
}

/// The wheel over a text file's preview never reaches the list behind it: not over a short
/// file with nothing to scroll, nor at a long one's end.
#[test]
fn the_wheel_stays_with_the_preview() {
    let mut files: Vec<(String, String)> = (0..300).map(|n| (format!("f{n:03}.bin"), String::new())).collect();
    files.push(("a_long.rs".into(), rust_lines(300)));
    files.push(("a_short.md".into(), "# Short\n\nNothing to scroll.\n".into()));
    let dir = folder("openexplorer-preview-test-wheel", &files);
    for name in ["a_short.md", "a_long.rs"] {
        let mut rt = windowed(dir.clone(), name);
        hit(&mut rt, space());
        doc_ready(&mut rt);
        if name == "a_long.rs" {
            hit(&mut rt, Key::End);
            settle(&mut rt);
        }
        let row = crate::row_key("f010.bin");
        let before = row_at(&rt, &row).expect("the list's row shows");
        // Over the list (the left pane's runs from 237 to 603 pt): under the sheet, beside a
        // narrow one, and under the header.
        for (x, y) in [(337.0, 388.0), (280.0, 388.0), (337.0, 30.0)] {
            rt.wheel(x, y, -360.0);
            settle(&mut rt);
        }
        assert_eq!(row_at(&rt, &row), Some(before), "{name}: the list stays");
        assert!(is_open(&mut rt));
        // Closed, the same wheel scrolls the list: the test can see it move.
        hit(&mut rt, Key::Escape);
        settle(&mut rt);
        rt.wheel(337.0, 388.0, -360.0);
        settle(&mut rt);
        assert_ne!(row_at(&rt, &row), Some(before), "{name}: closed, the list scrolls");
    }
}

/// Text wraps at reading width, and End still shows its last line whole.
#[test]
fn end_reaches_the_last_wrapped_line() {
    let long: String = (1..=200).map(|n| format!("{n} {}\n", "words that wrap at reading width ".repeat(10))).collect();
    let dir = folder("openexplorer-preview-test-wrap", &[("notes.txt".into(), long)]);
    let mut rt = windowed(dir, "notes.txt");
    hit(&mut rt, space());
    doc_ready(&mut rt);
    let sheet = rect(&rt, "preview-doc-sheet");
    assert_eq!(sheet[2], 640.0, "reading width");
    let first = row_at(&rt, "5:0").expect("the first row");
    assert!(first[3] >= 60.0, "wrapped over lines: {first:?}");
    let scroll = scroll_of(&mut rt);
    hit(&mut rt, Key::End);
    for _ in 0..4 {
        settle(&mut rt);
    }
    assert_eq!(rt.scroll_at_bottom(&scroll), Some(true));
    let last = row_at(&rt, "5:199").expect("the last row shows");
    assert!(last[1] >= sheet[1] && last[1] + last[3] <= sheet[1] + sheet[3] + 0.5, "{last:?} inside {sheet:?}");
}

/// Markdown opens at reading width; the header's button widens it, and its words say what
/// it does next.
/// A click on a Markdown file's link (including URLs inside inline code) opens it only when
/// it's a web page's: one to an email address, a file or another file beside it opens nothing
/// (the test window records what would open instead of opening it).
#[test]
fn only_a_web_link_opens() {
    let links = [
        ("web", "[web](https://example.com/notes)", "https://example.com/notes"),
        ("mail", "[mail](mailto:someone@example.com)", ""),
        ("program", "[program](file:///C:/Windows/System32/calc.exe)", ""),
        ("beside", "[beside](other.md)", ""),
        ("https://example.com/inline", "`https://example.com/inline`", "https://example.com/inline"),
        ("http://example.com/plain", "`http://example.com/plain`", "http://example.com/plain"),
        ("mailto:inline@example.com", "`mailto:inline@example.com`", ""),
        ("file:///C:/Windows/System32/notepad.exe", "`file:///C:/Windows/System32/notepad.exe`", ""),
    ];
    let md: String = links.iter().map(|(_, line, _)| format!("{line}\n\n")).collect();
    let dir = folder("openexplorer-preview-test-links", &[("links.md".to_string(), md)]);
    let mut rt = windowed(dir, "links.md");
    hit(&mut rt, space());
    doc_ready(&mut rt);
    let mut opened = Vec::new();
    for (needle, _, _) in links {
        let at = rt
            .elements()
            .into_iter()
            .find(|e| !e.exiting && e.text.as_deref().is_some_and(|t| t.trim_matches(|c| matches!(c, '\u{202f}' | '\u{2066}' | '\u{2069}' | '\u{200b}')) == needle))
            .unwrap_or_else(|| panic!("the {needle} link shows"))
            .rect;
        click_at(&mut rt, at[0] + 12.0, at[1] + at[3] / 2.0);
        opened.extend(rt.take_url_requests().into_iter().map(|url| (needle, url)));
    }
    assert_eq!(
        opened,
        [
            ("web", "https://example.com/notes".to_string()),
            ("https://example.com/inline", "https://example.com/inline".to_string()),
            ("http://example.com/plain", "http://example.com/plain".to_string()),
        ]
    );
    assert!(is_open(&mut rt));
}

/// A single large Markdown table past [`preview_text::MARKDOWN_CAP`] formats row by row,
/// virtualises distant rows, scrolls vertically, reaches the last row on `End`, widens on
/// `toggle_width`, and scrolls horizontally when wider than the sheet.
#[test]
fn large_markdown_table_virtualizes_scrolls_widens_and_scrolls_wide() {
    use std::fmt::Write;
    const ROWS: usize = 1_500;
    let mut table = String::from(
        "| ID | EndpointPrincipalSemQuebraMuitoLongo | Responsavel | ObservacaoTecnicaSemQuebraMuitoLongaParaEstourarLargura | DetalheAdicionalSemQuebraMuitoLongoParaPassarLarguraTotal |\n| ---: | :--- | :--- | :--- | :--- |\n",
    );
    for i in 0..ROWS {
        writeln!(
            table,
            "| {i} | https://servico-{i:04}.exemplo.com/api/v2/operacoes/sincronizacao/lote | Equipe-{i} | IdentificadorUnicoExtensoParaManterLarguraNaturalDaColuna-{i:04} | BlocoComplementarDeLarguraFixaSemEspacosParaGarantirOverflow-{i:04} |"
        )
        .unwrap();
    }
    assert!(table.len() > preview_text::MARKDOWN_CAP);

    let dir = folder("openexplorer-preview-test-big-table", &[("table.md".to_string(), table)]);
    let mut rt = windowed(dir, "table.md");
    hit(&mut rt, space());
    doc_ready(&mut rt);
    settle(&mut rt);
    rt.update(|s, tx| {
        crate::poll(s, 0.0, tx);
    });
    frames(&mut rt);

    rt.update(|s, _| assert!(doc(s).is_some_and(|d| d.formatted())));
    let sheet = rect(&rt, "preview-doc-sheet");
    assert_eq!(sheet[2], 640.0, "opens at reading width");

    let mounted_rows = rt.elements().into_iter().filter(|e| !e.exiting && e.role == "row").count();
    assert!((2..ROWS).contains(&mounted_rows), "virtualised rows: {mounted_rows}");
    assert!(row_at(&rt, "r0").is_some(), "first body row mounted");
    assert!(row_at(&rt, "r1499").is_none(), "last body row not mounted yet");

    let first = row_at(&rt, "r0").unwrap();
    assert!(first[2] > sheet[2], "wide table overflows reading width ({} > {})", first[2], sheet[2]);
    assert!(row_at(&rt, "h-gutter").is_some(), "horizontal scrollbar gutter shows for wide table");

    // Horizontal scroll shifts the wide row left.
    let scroll = scroll_of(&mut rt);
    let x_before = first[0];
    rt.update(|_, tx| tx.scroll_to_x(&scroll, 240.0));
    settle(&mut rt);
    let x_after = row_at(&rt, "r0").unwrap()[0];
    assert!(x_after < x_before - 100.0, "horizontal scroll moved row left: {x_before} -> {x_after}");

    // Vertical scroll and Key::End reach the bottom row, Key::Home returns to top.
    rt.wheel(640.0, 400.0, -120.0);
    settle(&mut rt);
    let moved_y = row_at(&rt, "r0").map(|r| r[1]);
    assert!(moved_y.is_none_or(|y| y < first[1] - 20.0), "wheel scrolls table: {moved_y:?} from {first:?}");

    hit(&mut rt, Key::End);
    for _ in 0..4 {
        settle(&mut rt);
    }
    assert_eq!(rt.scroll_at_bottom(&scroll), Some(true), "End reaches bottom");
    let last = row_at(&rt, "r1499").expect("last row mounted at End");
    assert!(last[1] >= sheet[1] && last[1] + last[3] <= sheet[1] + sheet[3] + 0.5, "{last:?} inside {sheet:?}");

    hit(&mut rt, Key::Home);
    for _ in 0..4 {
        settle(&mut rt);
    }
    assert!(row_at(&rt, "r0").is_some(), "Home returns to top");

    // Width toggle widens sheet to full width and keeps wide table scrolling horizontally.
    let (wx, wy) = rt.find("image-preview-width").expect("the width button");
    click_at(&mut rt, wx, wy);
    settle(&mut rt);
    rt.update(|s, tx| {
        crate::poll(s, 0.0, tx);
    });
    frames(&mut rt);
    let wide_sheet = rect(&rt, "preview-doc-sheet");
    assert_eq!(wide_sheet[2], 1280.0 - 88.0, "full width");
    let wide_row = row_at(&rt, "r0").expect("first row mounted at full width");
    assert!(wide_row[2] > wide_sheet[2], "wide table still overflows full width");
    assert!(row_at(&rt, "h-gutter").is_some(), "horizontal scrollbar gutter stays for wide table");
    assert!(is_open(&mut rt));
}

/// A wide Mermaid flowchart fits inside the reading-width sheet without overflowing its card.
#[test]
fn mermaid_diagram_fits_inside_sheet() {
    let md = "```mermaid\nflowchart LR\n    AlphaService[Alpha Service Node] --> BetaGateway[Beta Gateway Node] --> GammaWorker[Gamma Worker Node] --> DeltaStore[Delta Store Node]\n```\n";
    let dir = folder("openexplorer-preview-test-mermaid", &[("flow.md".to_string(), md.to_string())]);
    let mut rt = windowed(dir, "flow.md");
    hit(&mut rt, space());
    doc_ready(&mut rt);
    settle(&mut rt);
    let sheet = rect(&rt, "preview-doc-sheet");
    assert_eq!(sheet[2], 640.0, "reading width");
    let figure = rt.elements().into_iter().find(|e| !e.exiting && e.role == "figure").expect("Mermaid figure");
    let diagram = rt
        .elements()
        .into_iter()
        .find(|e| !e.exiting && e.key.as_deref() == Some("diagram"))
        .expect("Mermaid diagram drawing");
    assert!(
        diagram.rect[0] >= figure.rect[0] + 15.5 && diagram.rect[0] + diagram.rect[2] <= figure.rect[0] + figure.rect[2] - 15.5,
        "Mermaid diagram {:?} fits inside padded card {:?}",
        diagram.rect,
        figure.rect
    );
}

#[test]
fn the_width_button_widens_markdown() {
    let mut rt = docs_window();
    hit(&mut rt, space());
    doc_ready(&mut rt);
    hit(&mut rt, Key::Right);
    doc_ready(&mut rt);
    let mut at = String::new();
    rt.update(|s, _| at = s.panes[0].cursor.clone().unwrap_or_default());
    assert_eq!(at, "notes.md");
    assert_eq!(rect(&rt, "preview-doc-sheet")[2], 640.0, "reading width");
    let labels = |rt: &Rt| rt.elements().into_iter().filter(|e| e.key.as_deref() == Some("image-preview-width")).filter_map(|e| e.label).collect::<Vec<_>>();
    assert_eq!(labels(&rt), ["Largura total"]);
    let (x, y) = rt.find("image-preview-width").expect("the width button");
    click_at(&mut rt, x, y);
    assert_eq!(rect(&rt, "preview-doc-sheet")[2], 1280.0 - 88.0, "full width");
    assert_eq!(labels(&rt), ["Largura de leitura"]);
    assert!(is_open(&mut rt));
}

// PDFs.

/// The test PDF: three pages (A4, US Letter, A4 turned), each with a black shape.
const THREE_PAGES: &[u8] = include_bytes!("../../tests/data/3-pages.pdf");

/// Space opens the preview on a PDF, not on a Google document named as one.
#[test]
fn space_opens_on_a_pdf() {
    let mut s = state_on(0, &["a.pdf", "Fotos", "b.zip"], "a.pdf");
    assert!(press(&mut s, 0, space()));
    assert_eq!(s.preview.as_ref().map(|lb| lb.items.len()), Some(1));
    let google = Entry { mime: Some("application/vnd.google-apps.form".into()), ..entry("Form.pdf") };
    assert!(!previewable(&google));
}

/// Runs `poll` until the PDF shown opened, or has no preview.
fn pump_pdf(s: &mut State) {
    for _ in 0..3000 {
        crate::poll(s, 0.0, &mut Tx::default());
        match &s.preview.as_ref().unwrap().shown {
            Shown::Failed(_) => return,
            Shown::Pdf(doc) if doc.opened() => return,
            _ => std::thread::sleep(std::time::Duration::from_millis(10)),
        }
    }
    panic!("the PDF never came");
}

/// A folder here of the test PDF, the same cut short, one that needs a password and one
/// over the cap (only its size: it's never read).
fn pdf_folder() -> PathBuf {
    let locked = include_bytes!("../../tests/data/3-pages-password.pdf").to_vec();
    let files = [("a.pdf", THREE_PAGES.to_vec()), ("damaged.pdf", THREE_PAGES[..300].to_vec()), ("locked.pdf", locked)];
    let dir = std::env::temp_dir().join("openexplorer-preview-test-pdf");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    for (name, bytes) in files {
        std::fs::write(dir.join(name), bytes).unwrap();
    }
    let big = std::fs::File::create(dir.join("big.pdf")).unwrap();
    big.set_len(CAP + 1).unwrap();
    dir
}

/// A PDF here is read and opened on threads, never sent to Windows' thumbnail: three
/// pages, and the pages in view and one past them drawn once the window says which are in
/// view. A capture waits for them.
#[test]
fn a_pdf_here_opens_and_draws_its_pages_in_view() {
    let mut s = opened_here(pdf_folder(), "a.pdf");
    assert!(!settled(&s), "a capture waits for the read");
    pump_pdf(&mut s);
    let lb = s.preview.as_ref().unwrap();
    assert!(!lb.asked_shell);
    let Shown::Pdf(doc) = &lb.shown else { panic!("a.pdf isn't shown") };
    assert_eq!(doc.pages(), 3);
    assert!(!settled(&s), "no page is drawn before the window lays them out");
    let seq = lb.seq;
    pdf_visible(&mut s, seq, 0..1);
    for _ in 0..3000 {
        crate::poll(&mut s, 0.0, &mut Tx::default());
        if settled(&s) && pdf(&s).unwrap().drawn(1).is_some() {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    assert!(settled(&s), "page 1 never drawn");
    let doc = pdf(&s).unwrap();
    // As it opens, the widest page (the A4 turned, 842 points) shows 720 points wide; so the
    // A4 upright shows 595/842 of that, at 100% scale.
    let (w, h) = doc.drawn(0).unwrap();
    assert!((507..=509).contains(&w) && (718..=720).contains(&h), "{w}×{h}");
    assert!(doc.drawn(1).is_some(), "the page after the view, drawn ahead");
    assert!(doc.drawn(2).is_none(), "not the one after it");
}

/// A damaged PDF says it couldn't be read; one that needs a password says so; one over the
/// cap that it's too large, without reading it.
#[test]
fn a_pdf_without_a_preview_says_why() {
    let dir = pdf_folder();
    for (name, why) in [("damaged.pdf", t!("preview.couldnt_read_this_pdf")), ("locked.pdf", t!("preview.this_pdf_needs_a_password"))] {
        let mut s = opened_here(dir.clone(), name);
        pump_pdf(&mut s);
        assert!(matches!(&s.preview.as_ref().unwrap().shown, Shown::Failed(w) if w == why), "{name}");
    }
    let s = opened_here(dir, "big.pdf");
    let lb = s.preview.as_ref().unwrap();
    assert!(matches!(&lb.shown, Shown::Failed(why) if *why == too_large(CAP)), "said at once");
    assert!(!lb.reading && !lb.asked_shell);
}

/// What comes for a PDF left behind is dropped: its bytes, and its thread's pages.
#[test]
fn a_pdf_left_behind_is_dropped() {
    let mut s = state_on(0, &["a.pdf", "b.pdf"], "a.pdf");
    s.previews.start(ImageCache::new(Arc::new(|| {})));
    assert!(open(&mut s, 0));
    let old = s.preview.as_ref().unwrap().seq;
    step(&mut s, 1);
    let seq = s.preview.as_ref().unwrap().seq;
    arrived(&mut s, old, Ok(THREE_PAGES.to_vec()));
    assert!(matches!(&s.preview.as_ref().unwrap().shown, Shown::Loading), "a.pdf's bytes, late, show nothing");
    arrived(&mut s, seq, Ok(THREE_PAGES.to_vec()));
    pump_pdf(&mut s);
    assert_eq!(pdf(&s).map(preview_pdf::Doc::pages), Some(3));
    // A page of the PDF left behind, however late, changes nothing.
    let page = preview_pdf::Got::Page { page: 0, scale: 1.0, w: 1, h: 1, rgba: Arc::from(vec![0u8; 4]) };
    arrived_pdf(&mut s, old, page);
    assert_eq!(pdf(&s).unwrap().drawn(0), None);
    arrived_pdf(&mut s, old, preview_pdf::Got::Opened(Err("old".into())));
    assert!(matches!(&s.preview.as_ref().unwrap().shown, Shown::Pdf(_)));
}

/// The left pane on a folder of the 12-page manual and the test PDF, the manual in the
/// preview, opened and its pages in view drawn.
fn pdf_window(name: &str) -> Rt {
    let dir = folder(&format!("openexplorer-preview-test-pdf-{name}"), &[]);
    std::fs::write(dir.join("a.pdf"), THREE_PAGES).unwrap();
    std::fs::write(dir.join("manual.pdf"), include_bytes!("../../tests/data/manual.pdf")).unwrap();
    let mut rt = windowed(dir, "manual.pdf");
    hit(&mut rt, space());
    pdf_settled(&mut rt);
    rt
}

/// Runs the window until the PDF shown has its pages in view drawn.
fn pdf_settled(rt: &mut Rt) {
    for _ in 0..1000 {
        let mut done = false;
        rt.update(|s, tx| {
            crate::poll(s, 0.0, tx);
            done = settled(s) && pdf(s).is_some_and(preview_pdf::Doc::opened);
        });
        frames(rt);
        if done {
            settle(rt);
            return;
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    panic!("the PDF's pages never came");
}

/// Key `k`, then `poll` as the app runs it after a handler (the test window has none).
fn hit_polled(rt: &mut Rt, k: Key) {
    hit(rt, k);
    rt.update(|s, tx| {
        crate::poll(s, 0.0, tx);
    });
    frames(rt);
}

fn pdf_of(rt: &mut Rt, f: impl FnOnce(&preview_pdf::Doc, Zoom) -> String) -> String {
    let mut out = String::new();
    rt.update(|s, _| out = f(pdf(s).unwrap(), s.preview.as_ref().unwrap().pdf_zoom));
    out
}

/// An A4 manual opens at 91%, its pages 720 points wide, centred under the header, its
/// scroll bar 4 points right of them; the chips read "2 de 2" and "Página 1 de 12", and the
/// zoom bar "91%".
#[test]
fn a_pdf_shows_its_pages_centred_at_91_percent() {
    let mut rt = pdf_window("centred");
    let page = rect(&rt, "pdf-page-0");
    assert_eq!(page[..3], [280.0, 56.0, 720.0]);
    let words: Vec<String> = rt.elements().into_iter().filter_map(|e| e.text).collect();
    assert!(words.iter().any(|w| w == "91%"), "{words:?}");
    assert!(words.iter().any(|w| w == "2 de 2"), "{words:?}");
    assert_eq!(pdf_of(&mut rt, |d, _| d.page_said()), "Página 1 de 12");
    let bar = rect(&rt, "preview-pdf-page");
    let count = rect(&rt, "image-preview-count");
    let zoom = rect(&rt, "image-preview-controls");
    assert!((count[0] + count[2] + 8.0 - bar[0]).abs() < 0.5 && (bar[0] + bar[2] + 8.0 - zoom[0]).abs() < 0.5, "{count:?} {bar:?} {zoom:?}");
    let area = rect(&rt, "preview-pdf");
    assert!((area[0] + area[2] - (280.0 + 720.0 + 4.0 + crate::scrollbars::GUTTER)).abs() < 0.5, "the bar right of the pages: {area:?}");
}

/// Page Down and End scroll the pages and the chip follows; + zooms a step from 91% to 100%
/// and keeps the same page in view; 0 is 100% too; the header's button fits the pages to
/// the width, and − afterwards takes it back off.
#[test]
fn a_pdf_scrolls_and_zooms() {
    let mut rt = pdf_window("zooms");
    for _ in 0..4 {
        hit(&mut rt, Key::PageDown);
        settle(&mut rt);
    }
    let at = pdf_of(&mut rt, |d, _| d.at().to_string());
    assert_ne!(at, "0", "Page Down moved on");
    assert_eq!(pdf_of(&mut rt, |d, _| d.page_said()), format!("Página {} de 12", at.parse::<usize>().unwrap() + 1));
    hit_polled(&mut rt, Key::Text("+".into()));
    pdf_settled(&mut rt);
    assert_eq!(pdf_of(&mut rt, |d, z| format!("{z:?} {}", d.percent(z).round())), "Percent(100) 100");
    assert_eq!(pdf_of(&mut rt, |d, _| d.at().to_string()), at, "the same page in view");
    assert_eq!(rect(&rt, &format!("pdf-page-{at}"))[2].round(), 793.0, "595 PDF points at 100%: 793 points wide");
    hit_polled(&mut rt, Key::Text("-".into()));
    hit_polled(&mut rt, Key::Text("-".into()));
    assert_eq!(pdf_of(&mut rt, |d, z| format!("{}", d.percent(z).round())), "80");
    hit_polled(&mut rt, Key::Text("0".into()));
    assert_eq!(pdf_of(&mut rt, |d, z| format!("{}", d.percent(z).round())), "100");

    let (x, y) = rt.find("image-preview-width").expect("the width button");
    click_at(&mut rt, x, y);
    rt.update(|s, tx| {
        crate::poll(s, 0.0, tx);
    });
    pdf_settled(&mut rt);
    assert_eq!(pdf_of(&mut rt, |_, z| format!("{z:?}")), "Width");
    assert_eq!(pdf_of(&mut rt, |d, z| format!("{}", d.percent(z).round())), "148");
    assert!(is_open(&mut rt));
    hit_polled(&mut rt, Key::Text("-".into()));
    assert_eq!(pdf_of(&mut rt, |_, z| format!("{z:?}")), "Percent(125)", "− takes it off the width");

    hit(&mut rt, Key::End);
    pdf_settled(&mut rt);
    assert_eq!(pdf_of(&mut rt, |d, _| d.page_said()), "Página 12 de 12");
    hit(&mut rt, Key::Home);
    pdf_settled(&mut rt);
    assert_eq!(pdf_of(&mut rt, |d, _| d.page_said()), "Página 1 de 12");
    // Left and Right still step through the files.
    hit(&mut rt, Key::Left);
    let mut at = String::new();
    rt.update(|s, _| at = s.panes[0].cursor.clone().unwrap_or_default());
    assert_eq!(at, "a.pdf");
}

/// A press on a page or on the scroll bar's strip keeps the preview open; the wheel over a
/// page scrolls the pages, never the list behind; a press beside the pages closes it.
#[test]
fn a_pdf_keeps_presses_and_the_wheel() {
    let mut rt = pdf_window("presses");
    let page = rect(&rt, "pdf-page-0");
    click_at(&mut rt, page[0] + page[2] / 2.0, page[1] + 300.0);
    assert!(is_open(&mut rt), "a press on a page keeps it");
    let area = rect(&rt, "preview-pdf");
    click_at(&mut rt, area[0] + area[2] - 8.0, area[1] + area[3] / 2.0);
    assert!(is_open(&mut rt), "a press on the bar's strip keeps it");
    click_at(&mut rt, page[0] + page[2] + 6.0, page[1] + 300.0);
    assert!(is_open(&mut rt), "a press between the page and its bar keeps it");
    let row = crate::row_key("a.pdf");
    let before = row_at(&rt, &row);
    for _ in 0..6 {
        rt.wheel(640.0, 400.0, -360.0);
        settle(&mut rt);
    }
    assert_ne!(pdf_of(&mut rt, |d, _| d.page_said()), "Página 1 de 12", "the wheel scrolls the pages");
    assert_eq!(row_at(&rt, &row), before, "the list stays");
    click_at(&mut rt, 120.0, 400.0);
    assert!(!is_open(&mut rt), "a press beside the pages closes it");
}

/// This process's memory in MB, working set and private, as Windows counts it (none elsewhere).
fn memory_mb() -> (f64, f64) {
    let ask = format!("$p = Get-Process -Id {}; \"$($p.WorkingSet64) $($p.PrivateMemorySize64)\"", std::process::id());
    let out = std::process::Command::new("powershell").args(["-NoProfile", "-Command", &ask]).output().ok();
    let words = out.map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string()).unwrap_or_default();
    let mut n = words.split(' ').map(|w| w.parse::<f64>().unwrap_or(0.0) / 1_048_576.0);
    (n.next().unwrap_or(0.0), n.next().unwrap_or(0.0))
}

/// How a long PDF does, for the record: the time to open it and to show its first pages,
/// what a Page Down costs the window's thread and how long its new pages take to come, and
/// the memory before and after paging through it all. Run in an optimised build, alone, the
/// PDF's path in `OPENEXPLORER_PDF`:
/// `cargo test --release -p openexplorer -- --ignored preview::tests::pdf_preview_timings --nocapture`
#[test]
#[ignore]
fn pdf_preview_timings() {
    use std::time::{Duration, Instant};
    let Ok(path) = std::env::var("OPENEXPLORER_PDF") else { panic!("OPENEXPLORER_PDF names no PDF") };
    let path = PathBuf::from(path);
    let dir = folder("openexplorer-preview-pdf-timings", &[]);
    std::fs::copy(&path, dir.join("long.pdf")).unwrap();
    let ms = |d: Duration| d.as_secs_f64() * 1e3;
    for round in 0..3 {
        let mut rt = windowed(dir.clone(), "long.pdf");
        let before = memory_mb();
        let started = Instant::now();
        rt.key(KeyEvent { key: space(), mods: Mods::default() });
        let (mut opened, mut shown) = (None, None);
        while shown.is_none() && started.elapsed() < Duration::from_secs(60) {
            let (mut open, mut done) = (false, false);
            rt.update(|s, tx| {
                crate::poll(s, 0.0, tx);
                open = pdf(s).is_some_and(preview_pdf::Doc::opened);
                done = open && settled(s);
            });
            rt.frame(1.0 / 60.0);
            if open && opened.is_none() {
                opened = Some(started.elapsed());
            }
            if done {
                shown = Some(started.elapsed());
            }
            std::thread::sleep(Duration::from_millis(1));
        }
        let (opened, shown) = (opened.expect("opened"), shown.expect("first pages shown"));
        let pages = pdf_of(&mut rt, |d, _| d.pages().to_string());
        let last = format!("Página {pages} de {pages}");
        // Page Down to the end: the frame each one takes, and the time until its pages are
        // drawn and ready.
        let (mut frames, mut waits, mut steps, mut along) = (Vec::new(), Vec::new(), 0, Vec::new());
        while pdf_of(&mut rt, |d, _| d.page_said()) != last && steps < 2000 {
            rt.key(KeyEvent { key: Key::PageDown, mods: Mods::default() });
            let at = Instant::now();
            rt.frame(1.0 / 60.0);
            frames.push(ms(at.elapsed()));
            loop {
                let mut done = false;
                rt.update(|s, tx| {
                    crate::poll(s, 0.0, tx);
                    done = settled(s);
                });
                rt.frame(1.0 / 60.0);
                if done || at.elapsed() > Duration::from_secs(10) {
                    break;
                }
                std::thread::sleep(Duration::from_millis(1));
            }
            waits.push(ms(at.elapsed()));
            steps += 1;
            if steps % 100 == 0 {
                along.push(format!("{steps}: {:.0}", memory_mb().1));
            }
        }
        let after = memory_mb();
        let stats = |v: &mut Vec<f64>| {
            v.sort_by(f64::total_cmp);
            (v[v.len() / 2], v[v.len() * 95 / 100], v[v.len() - 1])
        };
        let (f50, f95, fmax) = stats(&mut frames);
        let (w50, w95, wmax) = stats(&mut waits);
        eprintln!(
            "round {round}: {pages} pages; opened {:.0} ms, first pages shown {:.0} ms; {steps} Page Downs: frame p50 {f50:.1} p95 {f95:.1} max {fmax:.1} ms, pages ready p50 {w50:.0} p95 {w95:.0} max {wmax:.0} ms; memory before {:.0}/{:.0} MB (working set/private), after {:.0}/{:.0} MB; private MB along the way {along:?}",
            ms(opened),
            ms(shown),
            before.0,
            before.1,
            after.0,
            after.1
        );
    }
}

/// The memory of the worst case, for the record: a long PDF at the top zoom (300%) on a
/// screen at 200%, paged through 20 Page Downs. Private memory after opening, after
/// zooming, at the most along the way and at the end. Run in an optimised build, alone, the
/// PDF's path in `OPENEXPLORER_PDF`:
/// `cargo test --release -p openexplorer -- --ignored --exact preview::tests::pdf_top_zoom_memory --nocapture`
#[test]
#[ignore]
fn pdf_top_zoom_memory() {
    use std::time::{Duration, Instant};
    let Ok(path) = std::env::var("OPENEXPLORER_PDF") else { panic!("OPENEXPLORER_PDF names no PDF") };
    let dir = folder("openexplorer-preview-pdf-memory", &[]);
    std::fs::copy(PathBuf::from(path), dir.join("long.pdf")).unwrap();
    let wait = |rt: &mut Rt| {
        let at = Instant::now();
        loop {
            let mut done = false;
            rt.update(|s, tx| {
                crate::poll(s, 0.0, tx);
                done = settled(s) && pdf(s).is_some_and(preview_pdf::Doc::opened);
            });
            rt.frame(1.0 / 60.0);
            if done || at.elapsed() > Duration::from_secs(30) {
                return at.elapsed();
            }
            std::thread::sleep(Duration::from_millis(1));
        }
    };
    let mut rt = windowed_at(dir, "long.pdf", 2.0);
    let before = memory_mb().1;
    hit(&mut rt, space());
    wait(&mut rt);
    let opened = memory_mb().1;
    for _ in 0..12 {
        hit_polled(&mut rt, Key::Text("+".into()));
    }
    let zoom = wait(&mut rt);
    let zoomed = memory_mb().1;
    let percent = pdf_of(&mut rt, |d, z| format!("{}", d.percent(z).round()));
    let drawn = pdf_of(&mut rt, |d, _| format!("{:?}", d.drawn(0)));
    let (mut most, mut slowest) = (zoomed, Duration::ZERO);
    for _ in 0..20 {
        hit(&mut rt, Key::PageDown);
        slowest = slowest.max(wait(&mut rt));
        most = most.max(memory_mb().1);
    }
    let end = memory_mb().1;
    eprintln!("{percent}% at scale 2, page 1 drawn {drawn} (in {:.0} ms); private MB: before {before:.0}, opened {opened:.0}, zoomed {zoomed:.0}, most over 20 Page Downs {most:.0}, end {end:.0}; slowest Page Down until drawn {:.0} ms", zoom.as_secs_f64() * 1e3, slowest.as_secs_f64() * 1e3);
}

/// Zoomed wider than the window, the pages scroll sideways too, and no page is drawn over
/// Rune's 8192 pixels a side.
#[test]
fn a_pdf_zoomed_past_the_window_scrolls_sideways() {
    let mut rt = pdf_window("sideways");
    for _ in 0..12 {
        hit_polled(&mut rt, Key::Text("+".into()));
    }
    pdf_settled(&mut rt);
    assert_eq!(pdf_of(&mut rt, |d, z| format!("{}", d.percent(z).round())), "300");
    let area = rect(&rt, "preview-pdf");
    assert!(area[0] >= 44.0 - 8.0 && area[0] + area[2] <= 1280.0 - 44.0 + 0.5, "{area:?}");
    let page = rect(&rt, "pdf-page-0");
    assert!(page[2] > area[2], "wider than the view: {page:?}");
    // The pages' view starts at the arrows' room, and its bars sit 4 points off it, right
    // and below.
    let mut seq = 0;
    rt.update(|s, _| seq = s.preview.as_ref().unwrap().seq);
    let view = rect(&rt, &preview_pdf::scroll_key(seq));
    let gutter = crate::scrollbars::GUTTER;
    assert_eq!(view, [44.0, 56.0, 1280.0 - 88.0 - 4.0 - gutter, 800.0 - 112.0 - 4.0 - gutter]);
    assert_eq!(area, [44.0, 56.0, 1280.0 - 88.0, 800.0 - 112.0]);
    // A4 at 300%: 2381 × 3368 points, as many pixels.
    let drawn = pdf_of(&mut rt, |d, _| format!("{:?}", d.drawn(0)));
    assert!(["Some((2380, 3368))", "Some((2381, 3368))"].contains(&drawn.as_str()), "{drawn}");
}

/// The preview on the 40-page PDF whose first page is A4 turned and the rest A4 upright,
/// opened and its pages in view drawn.
fn mixed_window(name: &str) -> Rt {
    let dir = folder(&format!("openexplorer-preview-test-pdf-{name}"), &[]);
    std::fs::write(dir.join("mixed.pdf"), include_bytes!("../../tests/data/mixed-sizes.pdf")).unwrap();
    let mut rt = windowed(dir, "mixed.pdf");
    hit(&mut rt, space());
    pdf_settled(&mut rt);
    rt
}

/// The pages showing in the PDF's view as the window laid them out: each page and how many
/// points of it show, from the top down.
fn pages_in_view(rt: &mut Rt) -> Vec<(usize, f32)> {
    let mut seq = 0;
    rt.update(|s, _| seq = s.preview.as_ref().unwrap().seq);
    let view = rect(rt, &preview_pdf::scroll_key(seq));
    // The pages' rects are in the view's content, before its scroll.
    let y = preview_pdf::scrolled(seq);
    let mut shown: Vec<(usize, f32)> = rt
        .elements()
        .into_iter()
        .filter(|e| !e.exiting)
        .filter_map(|e| {
            let i = e.key.as_deref()?.strip_prefix("pdf-page-")?.parse().ok()?;
            let r = [e.target[0], e.target[1] - y, e.target[2], e.target[3]];
            let shown = (r[1] + r[3]).min(view[1] + view[3]) - r[1].max(view[1]);
            (shown > 0.5).then_some((i, shown))
        })
        .collect();
    shown.sort_by_key(|&(i, _)| i);
    shown
}

/// The page most of the view shows, from 1, as the window laid them out.
fn most_shown(rt: &mut Rt) -> usize {
    let shown = pages_in_view(rt);
    let most = shown.iter().fold((0, 0.0), |best, &(i, h)| if h > best.1 + 0.5 { (i, h) } else { best });
    most.0 + 1
}

/// The page at the view's top, from 1, and how far down it the view starts (0 to 1).
fn page_at_top(rt: &mut Rt) -> (usize, f32) {
    let mut seq = 0;
    rt.update(|s, _| seq = s.preview.as_ref().unwrap().seq);
    let top = rect(rt, &preview_pdf::scroll_key(seq))[1];
    let i = pages_in_view(rt)[0].0;
    let page = rect(rt, &format!("pdf-page-{i}"));
    (i + 1, (top + preview_pdf::scrolled(seq) - page[1]).max(0.0) / page[3])
}

/// Pages of mixed sizes: after End, the chip names the page the view shows most of, not one
/// a guess at the pages' heights would put there.
#[test]
fn a_pdf_of_mixed_pages_names_the_page_in_view_at_its_end() {
    let mut rt = mixed_window("mixed-end");
    hit(&mut rt, Key::End);
    pdf_settled(&mut rt);
    let shown = pages_in_view(&mut rt);
    assert!(shown.iter().any(|&(i, _)| i == 39), "the last page shows: {shown:?}");
    let most = most_shown(&mut rt);
    assert_eq!(pdf_of(&mut rt, |d, _| d.page_said()), format!("Página {most} de 40"), "{shown:?}");
}

/// A page in view not drawn yet shows a spinner amid the part of it the view can show; drawn,
/// it shows none.
#[test]
fn a_page_not_drawn_yet_shows_a_spinner() {
    let mut rt = mixed_window("mixed-spinner");
    let spinners = |rt: &Rt| rt.elements().into_iter().filter(|e| !e.exiting && e.role == "progressbar" && e.path.contains("pdf-page-39")).map(|e| e.target).collect::<Vec<_>>();
    assert!(spinners(&rt).is_empty(), "the last page isn't laid out yet");
    // End, and the window not told yet that the page came.
    hit(&mut rt, Key::End);
    let spinner = spinners(&rt);
    assert_eq!(spinner.len(), 1, "{spinner:?}");
    let page = rect(&rt, "pdf-page-39");
    let tall = page[3].min(800.0 - 112.0);
    assert!((spinner[0][1] + spinner[0][3] / 2.0 - (page[1] + tall / 2.0)).abs() < 1.0, "amid the part in view: {spinner:?} {page:?}");
    pdf_settled(&mut rt);
    assert!(spinners(&rt).is_empty(), "drawn");
}

/// Pages of mixed sizes: from the start, with only the first pages laid out, the pages' list
/// is as tall as all of them, so the scroll bar's thumb is already its right size.
#[test]
fn a_pdf_of_mixed_pages_is_as_tall_as_its_pages_from_the_start() {
    let mut rt = mixed_window("mixed-height");
    let total: f32 = pdf_of(&mut rt, |d, z| d.total_height(z).to_string()).parse().unwrap();
    let shown = pages_in_view(&mut rt);
    assert!(shown.iter().all(|&(i, _)| i < 10), "only the first pages are laid out: {shown:?}");
    let list = rect(&rt, "preview-pdf-pages");
    assert!((list[3] - total).abs() < 1.0, "the list is {} tall, the pages {total}", list[3]);
}

/// Fitted to the width, a window made narrower keeps the same page at the top of the view,
/// though every page grows shorter, near the same place on it: Rune keeps the scroll's share
/// of the way down, within 5 % of a page here (without it, the next page came up).
#[test]
fn a_pdf_keeps_its_place_when_the_window_narrows() {
    let mut rt = pdf_window("narrows");
    let (x, y) = rt.find("image-preview-width").expect("the width button");
    click_at(&mut rt, x, y);
    rt.update(|s, tx| {
        crate::poll(s, 0.0, tx);
    });
    pdf_settled(&mut rt);
    for _ in 0..9 {
        hit(&mut rt, Key::PageDown);
    }
    settle(&mut rt);
    pdf_settled(&mut rt);
    let (page, into) = page_at_top(&mut rt);
    assert!(page > 3 && into > 0.05, "Page Down went down into a page: page {page} {into:.3}");
    let wide = rect(&rt, &format!("pdf-page-{}", page - 1))[2];
    rt.set_viewport((1000.0, 800.0), 1.0);
    frames(&mut rt);
    pdf_settled(&mut rt);
    assert!(rect(&rt, &format!("pdf-page-{}", page - 1))[2] < wide - 100.0, "the pages narrowed with the window");
    let (now, now_into) = page_at_top(&mut rt);
    assert!(now == page && (now_into - into).abs() < 0.05, "page {page} {into:.3} at the top before, page {now} {now_into:.3} after");
}

/// At a set zoom, a window made shorter leaves the pages where they were: the place at the
/// top of the view doesn't move.
#[test]
fn a_pdf_at_a_set_zoom_stays_put_when_the_window_shortens() {
    let mut rt = pdf_window("shortens");
    for _ in 0..9 {
        hit(&mut rt, Key::PageDown);
    }
    settle(&mut rt);
    pdf_settled(&mut rt);
    let (page, into) = page_at_top(&mut rt);
    assert!(page > 3, "Page Down went down: page {page}");
    rt.set_viewport((1280.0, 640.0), 1.0);
    frames(&mut rt);
    pdf_settled(&mut rt);
    assert_eq!(pdf_of(&mut rt, |d, z| format!("{}", d.percent(z).round())), "91");
    let (now, now_into) = page_at_top(&mut rt);
    assert!(now == page && (now_into - into).abs() < 0.005, "page {page} {into:.3} at the top before, page {now} {now_into:.3} after");
}

/// Pages of mixed sizes: + keeps the page at the top of the view there, the same way down
/// it, and the chip names the page the view shows most of.
#[test]
fn a_pdf_of_mixed_pages_keeps_its_place_through_a_zoom() {
    let mut rt = mixed_window("mixed-zoom");
    for _ in 0..30 {
        hit(&mut rt, Key::PageDown);
    }
    settle(&mut rt);
    pdf_settled(&mut rt);
    let (page, into) = page_at_top(&mut rt);
    assert!(page > 20, "Page Down went far down: page {page}");
    hit_polled(&mut rt, Key::Text("+".into()));
    pdf_settled(&mut rt);
    assert_eq!(pdf_of(&mut rt, |d, z| format!("{}", d.percent(z).round())), "67", "a step up from 64%, where the turned page is 720 points wide");
    let (now, now_into) = page_at_top(&mut rt);
    assert!(now == page && (now_into - into).abs() < 0.02, "page {page} {into:.3} at the top before, page {now} {now_into:.3} after: {:?}", pages_in_view(&mut rt));
    let most = most_shown(&mut rt);
    assert_eq!(pdf_of(&mut rt, |d, _| d.page_said()), format!("Página {most} de 40"));
}

// Video and audio. Nothing here waits for a player to open: a plain test run draws no
// frame, and a headless audio clip opens its file the first time its state is read.

/// A folder here named `name` of the test clip (`a.mp4`), a second of tone (`b.wav`), a
/// picture and a text file, made afresh.
fn media_folder(name: &str) -> PathBuf {
    let svg = r##"<svg xmlns="http://www.w3.org/2000/svg" width="40" height="30"/>"##;
    let dir = folder(name, &[("c.svg".into(), svg.into()), ("d.txt".into(), "notes\n".into())]);
    std::fs::write(dir.join("a.mp4"), include_bytes!("../../tests/data/clip.mp4")).unwrap();
    std::fs::write(dir.join("b.wav"), crate::tone_wav(1)).unwrap();
    dir
}

/// A state whose left pane lists folder `dir` here, the cursor on `name`, with the decoder
/// and the waker `setup` gives.
fn set_up_here(dir: PathBuf, name: &str) -> State {
    let mut s = init();
    s.panes[0] = Pane::new(Location::Local(dir));
    crate::load(&mut s, 0);
    s.panes[0].cursor = Some(name.into());
    s.panes[0].selected = [name.to_string()].into();
    s.previews.start(ImageCache::new(Arc::new(|| {})));
    s.waker = Some(Arc::new(|| {}));
    s
}

/// The video or audio file the preview shows: whether it's audio, or `None` when it shows
/// something else.
fn media(s: &State) -> Option<bool> {
    player(s).map(Player::is_audio)
}

/// Space opens the preview on a video and on an audio file here, playing each from its path,
/// nothing read on a thread nor asked of Windows; the arrows reach the picture and the text
/// file too.
#[test]
fn space_opens_on_a_video_and_an_audio_file() {
    let dir = media_folder("openexplorer-preview-test-media");
    for (name, audio) in [("a.mp4", false), ("b.wav", true)] {
        let mut s = set_up_here(dir.clone(), name);
        assert!(press(&mut s, 0, space()), "Space opens on {name}");
        assert_eq!(media(&s), Some(audio), "{name}");
        let lb = s.preview.as_ref().unwrap();
        assert_eq!(lb.items.len(), 4);
        assert!(!lb.reading && !lb.asked_shell && !lb.images, "{name}");
        assert!(player(&s).unwrap().is_playing(), "{name} plays as it opens");
        assert!(!player(&s).unwrap().muted(), "{name} plays with sound");
    }
    // Opened before `setup` (a scene): it waits for the waker, and `setup` plays it.
    let mut s = set_up_here(dir, "a.mp4");
    s.waker = None;
    assert!(open(&mut s, 0));
    assert!(matches!(&s.preview.as_ref().unwrap().shown, Shown::Loading));
    s.waker = Some(Arc::new(|| {}));
    start(&mut s);
    assert_eq!(media(&s), Some(false));
}

/// The steps go through images, videos, audio files, text files and PDFs alike, in the pane's
/// order; the arrows then say file, not image. Each video or audio file plays in turn, and
/// the one left behind stops.
#[test]
fn steps_pass_through_videos_and_audio_files() {
    let mut s = state_on(0, &["a.png", "b.mp4", "c.zip", "d.mp3", "e.txt", "f.pdf"], "a.png");
    assert!(open(&mut s, 0));
    assert!(!s.preview.as_ref().unwrap().images);
    let mut at = Vec::new();
    for _ in 0..5 {
        step(&mut s, 1);
        at.push(cursor(&s).to_string());
    }
    assert_eq!(at, ["b.mp4", "d.mp3", "e.txt", "f.pdf", "a.png"]);

    let mut s = set_up_here(media_folder("openexplorer-preview-test-media-steps"), "a.mp4");
    assert!(open(&mut s, 0));
    let video = player(&s).unwrap().clone();
    step(&mut s, 1);
    assert_eq!((cursor(&s), media(&s)), ("b.wav", Some(true)));
    assert!(!video.is_playing(), "the video left behind stopped");
    let audio = player(&s).unwrap().clone();
    step(&mut s, 1);
    assert_eq!(cursor(&s), "c.svg");
    assert!(matches!(&s.preview.as_ref().unwrap().shown, Shown::Image(_)));
    assert!(!audio.is_playing(), "the audio file left behind stopped");
    step(&mut s, 1);
    assert_eq!(cursor(&s), "d.txt");
    assert!(s.preview.as_ref().unwrap().reading, "the text file is read");
    step(&mut s, 1);
    assert_eq!((cursor(&s), media(&s)), ("a.mp4", Some(false)));
    step(&mut s, -1);
    assert_eq!(cursor(&s), "d.txt", "and back");
}

/// With a video playing, the keys keep their meaning: Space closes the preview, Enter opens
/// the file in its program (the simulated drive says it can't), Right steps to the next file;
/// each stops the video.
#[test]
fn the_keys_keep_their_meaning_over_a_video() {
    let clip = media_folder("openexplorer-preview-test-media-keys").join("a.mp4");
    for k in [space(), Key::Enter, Key::Right] {
        let mut s = state_on(0, &["a.mp4", "b.wav"], "a.mp4");
        assert!(open(&mut s, 0));
        let video = Player::file(&clip);
        video.play();
        s.preview.as_mut().unwrap().shown = Shown::Media(video.clone());
        assert!(waiting_key(&mut s, &KeyEvent { key: k.clone(), mods: Mods::default() }, &mut Tx::default()), "{k:?}");
        assert!(!video.is_playing(), "{k:?} stops the video");
        match k {
            Key::Right => assert_eq!((cursor(&s), s.preview.is_some()), ("b.wav", true)),
            Key::Enter => {
                assert!(s.preview.is_none());
                assert_eq!(s.status, t!("actions.the_simulated_drive_is_only"), "Enter asked to open it");
            }
            _ => assert!(s.preview.is_none() && s.status.is_empty(), "Space closes it, and only that"),
        }
    }
}

/// The window hiding in the tray or the app ending: the preview goes, and what it played stops
/// though the last frame drawn may still hold the video.
#[test]
fn ending_the_preview_stops_what_plays() {
    let clip = media_folder("openexplorer-preview-test-media-end").join("a.mp4");
    let mut s = state_on(0, &["a.mp4", "b.wav"], "a.mp4");
    assert!(open(&mut s, 0));
    let video = Player::file(&clip);
    video.play();
    s.preview.as_mut().unwrap().shown = Shown::Media(video.clone());
    let before = s.previews.latest.load(Ordering::Relaxed);
    end(&mut s);
    assert!(s.preview.is_none());
    assert!(!video.is_playing(), "the video stops");
    assert!(s.previews.latest.load(Ordering::Relaxed) > before, "a read on its way stops");
}

/// A video or audio file in a cloud over the cap says it's too large, nothing read; one here
/// as large plays from its path.
#[test]
fn a_cloud_video_over_the_cap_isnt_read() {
    let mut s = state_on(0, &["big.mp4"], "big.mp4");
    s.panes[0].set_entries(Ok(vec![Entry { size: Some(CAP + 1), ..entry("big.mp4") }, Entry { size: Some(CAP + 1), ..entry("big.wav") }]));
    s.previews.start(ImageCache::new(Arc::new(|| {})));
    s.waker = Some(Arc::new(|| {}));
    assert!(open(&mut s, 0));
    for name in ["big.mp4", "big.wav"] {
        let lb = s.preview.as_ref().unwrap();
        assert_eq!(cursor(&s), name);
        assert!(matches!(&lb.shown, Shown::Failed(why) if *why == too_large(CAP)), "{name}");
        assert!(!lb.reading, "{name}");
        step(&mut s, 1);
    }

    let dir = media_folder("openexplorer-preview-test-media-big");
    std::fs::File::create(dir.join("big.mp4")).unwrap().set_len(CAP + 1).unwrap();
    let mut s = set_up_here(dir, "big.mp4");
    assert!(open(&mut s, 0));
    assert_eq!(media(&s), Some(false), "here, it plays");
}

/// The bytes read of a video or an audio file elsewhere play from memory, the video's as a
/// video and the audio file's as audio; what comes for a file left behind is dropped, and a
/// read that failed says why.
#[test]
fn bytes_from_a_cloud_play_from_memory() {
    let clip: Arc<[u8]> = Arc::from(&include_bytes!("../../tests/data/clip.mp4")[..]);
    let tone: Arc<[u8]> = Arc::from(crate::tone_wav(1));
    let mut s = state_on(0, &["a.mp4", "b.wav"], "a.mp4");
    s.previews.start(ImageCache::new(Arc::new(|| {})));
    s.waker = Some(Arc::new(|| {}));
    assert!(open(&mut s, 0));
    let video = s.preview.as_ref().unwrap().seq;
    arrived_media(&mut s, video, Ok(clip.clone()));
    assert_eq!(media(&s), Some(false));
    assert!(player(&s).unwrap().is_playing() && !player(&s).unwrap().muted());
    step(&mut s, 1);
    let audio = s.preview.as_ref().unwrap().seq;
    arrived_media(&mut s, video, Ok(clip));
    assert!(matches!(&s.preview.as_ref().unwrap().shown, Shown::Loading), "a.mp4's bytes, late, show nothing");
    arrived_media(&mut s, audio, Ok(tone));
    assert_eq!(media(&s), Some(true));
    start(&mut s);
    let again = s.preview.as_ref().unwrap().seq;
    arrived_media(&mut s, again, Err("the server said no".into()));
    assert!(matches!(&s.preview.as_ref().unwrap().shown, Shown::Failed(why) if why == "the server said no"));
}

/// A video or audio format this system's player doesn't open says so, nothing read or played:
/// Flash video everywhere but Linux; on macOS, WebM video and Windows Media too (while Ogg and
/// WebM/Matroska audio are enabled via Rune's `ogg-audio`).
#[test]
fn a_format_the_player_doesnt_open_says_so() {
    let names = ["a.flv", "a.webm", "a.wma", "a.ogg"];
    let rejected: Vec<&str> = names.into_iter().filter(|n| !plays(&entry(n))).collect();
    let expected: &[&str] = if cfg!(target_os = "macos") {
        &["a.flv", "a.webm", "a.wma"]
    } else if cfg!(windows) {
        &["a.flv"]
    } else {
        &[]
    };
    assert_eq!(rejected, expected);
    assert!(plays(&entry("a.mp4")) && plays(&entry("a.mp3")) && plays(&entry("a.ogg")) && !plays(&entry("a.png")) && !plays(&entry("a.zip")));
    let dir = media_folder("openexplorer-preview-test-media-formats");
    for name in rejected {
        std::fs::write(dir.join(name), "not played").unwrap();
        let mut s = set_up_here(dir.clone(), name);
        assert!(press(&mut s, 0, space()), "Space opens on {name}");
        let lb = s.preview.as_ref().unwrap();
        assert!(matches!(&lb.shown, Shown::Failed(why) if why == t!("preview.no_preview_for_this_format")), "{name}");
        assert!(!lb.reading && !lb.asked_shell, "{name}");
    }
}

/// A press on the video plays or pauses it and keeps the preview, and the keys stay with it:
/// Space then closes it.
#[test]
fn a_press_on_the_video_keeps_the_keys() {
    let mut rt = windowed(media_folder("openexplorer-preview-test-media-press"), "a.mp4");
    rt.update(|s, _| s.waker = Some(Arc::new(|| {})));
    hit(&mut rt, space());
    let state = |rt: &mut Rt| {
        let mut out = (false, false);
        rt.update(|s, _| out = player(s).map(|p| (p.is_playing(), matches!(p.state(), PlayerState::Failed(_)))).expect("the video shows"));
        out
    };
    let (before, _) = state(&mut rt);
    let (x, y) = rt.find("preview-media-video").expect("the video shows");
    click_at(&mut rt, x, y);
    assert!(is_open(&mut rt), "a press on the video keeps it");
    let (after, failed) = state(&mut rt);
    // Elsewhere the test machine may lack the system's player (GStreamer in WSL): the clip
    // then can't open, and play or pause changes nothing.
    assert!(before != after || (failed && !cfg!(windows)), "the press plays or pauses it (failed: {failed})");
    hit(&mut rt, space());
    assert!(!is_open(&mut rt), "Space closes it");
}

#[test]
fn media_time_formats_cleanly() {
    assert_eq!(format_media_time(0.0), "0:00");
    assert_eq!(format_media_time(2.9), "0:02");
    assert_eq!(format_media_time(65.0), "1:05");
    assert_eq!(format_media_time(3661.0), "1:01:01");
    assert_eq!(format_media_time(-5.0), "0:00");
    assert_eq!(format_media_time(f64::NAN), "0:00");
}

/// Volume and mute act on the player right away and carry across arrow steps.
#[test]
fn volume_and_mute_controls_and_carry_across_steps() {
    let dir = media_folder("openexplorer-preview-test-volume");
    let mut s = set_up_here(dir, "a.mp4");
    assert!(press(&mut s, 0, space()));
    let p = player(&s).unwrap();
    assert!((p.volume() - 1.0).abs() < 1e-4 && !p.muted());

    set_volume(&mut s, 0.35);
    assert!((player(&s).unwrap().volume() - 0.35).abs() < 1e-4);
    assert!(!player(&s).unwrap().muted());

    toggle_mute(&mut s);
    assert!(player(&s).unwrap().muted());

    toggle_mute(&mut s);
    assert!(!player(&s).unwrap().muted());
    assert!((player(&s).unwrap().volume() - 0.35).abs() < 1e-4);

    set_volume(&mut s, 0.0);
    assert!(player(&s).unwrap().muted(), "sliding to 0 mutes");

    toggle_mute(&mut s);
    assert!(!player(&s).unwrap().muted() && player(&s).unwrap().volume() > 0.0, "unmuting from 0 restores sound");

    set_volume(&mut s, 0.6);
    step(&mut s, 1);
    assert_eq!(cursor(&s), "b.wav");
    let audio = player(&s).unwrap();
    assert!((audio.volume() - 0.6).abs() < 1e-4 && !audio.muted(), "volume carries to next file");
}

/// An audio file opens on its clean card with the bottom bar (play, seek, mute, volume, close),
/// and its mute and close buttons work without dismissing unexpectedly.
#[test]
fn media_bar_and_audio_card_controls_work() {
    let mut rt = windowed(media_folder("openexplorer-preview-test-audio-bar"), "b.wav");
    rt.update(|s, _| s.waker = Some(Arc::new(|| {})));
    hit(&mut rt, space());
    frames(&mut rt);
    for key in ["preview-media-audio", "preview-media-play", "preview-media-seek", "preview-media-mute", "preview-media-volume", rune_kit::image_zoom::CLOSE_KEY] {
        assert!(rt.find(key).is_some(), "missing media bar / card element {key}");
    }
    let (mx, my) = rt.find("preview-media-mute").unwrap();
    click_at(&mut rt, mx, my);
    assert!(is_open(&mut rt));
    let mut muted = false;
    rt.update(|s, _| muted = player(s).unwrap().muted());
    assert!(muted, "mute button mutes the player");
    click_at(&mut rt, mx, my);
    rt.update(|s, _| muted = player(s).unwrap().muted());
    assert!(!muted, "mute button unmutes the player");

    let (cx, cy) = rt.find(rune_kit::image_zoom::CLOSE_KEY).unwrap();
    click_at(&mut rt, cx, cy);
    assert!(!is_open(&mut rt), "close button closes preview");
}

#[test]
fn remote_media_stream_coalesces_short_probes_seeks_and_handles_eof() {
    let data: Vec<u8> = (0..1500u32).map(|i| (i * 29 % 251) as u8).collect();
    let fetched = Arc::new(Mutex::new(Vec::<(u64, u64)>::new()));
    let (data_srv, fetched_srv) = (data.clone(), fetched.clone());
    let latest = Arc::new(AtomicU64::new(7));
    let stream = RemoteMediaStream::new(
        MediaRangeSource::Custom(Arc::new(move |start, end, keep_going| {
            assert!(keep_going());
            fetched_srv.lock().unwrap().push((start, end));
            Ok(data_srv[start as usize..end as usize].to_vec())
        })),
        data.len() as u64,
        "mp4".into(),
        latest,
        7,
        512,
        4,
    );

    // Multiple short probes inside block 0 trigger only 1 fetch.
    let mut buf = [0u8; 8];
    assert_eq!(stream.read_at(0, &mut buf).unwrap(), 8);
    assert_eq!(&buf, &data[0..8]);
    assert_eq!(stream.read_at(16, &mut buf).unwrap(), 8);
    assert_eq!(&buf, &data[16..24]);
    assert_eq!(stream.read_at(400, &mut buf).unwrap(), 8);
    assert_eq!(&buf, &data[400..408]);
    assert_eq!(fetched.lock().unwrap().as_slice(), &[(0, 512)]);

    // Out-of-order seek to tail block (clamped to len) and back to block 0 (still cached).
    let mut tail = [0u8; 64];
    assert_eq!(stream.read_at(1480, &mut tail).unwrap(), 20);
    assert_eq!(&tail[..20], &data[1480..1500]);
    assert_eq!(stream.read_at(100, &mut buf).unwrap(), 8);
    assert_eq!(&buf, &data[100..108]);
    assert_eq!(fetched.lock().unwrap().as_slice(), &[(0, 512), (1024, 1500)]);

    // Cross-block read spanning block 0 and block 1.
    let mut span = [0u8; 32];
    assert_eq!(stream.read_at(500, &mut span).unwrap(), 32);
    assert_eq!(&span, &data[500..532]);
    assert_eq!(fetched.lock().unwrap().as_slice(), &[(0, 512), (1024, 1500), (512, 1024)]);

    // EOF and beyond-EOF return 0; empty dst returns 0.
    assert_eq!(stream.read_at(1500, &mut buf).unwrap(), 0);
    assert_eq!(stream.read_at(99_999, &mut buf).unwrap(), 0);
    assert_eq!(stream.read_at(0, &mut []).unwrap(), 0);
}

#[test]
fn remote_media_stream_evicts_lru_bounded_cache() {
    let data: Vec<u8> = (0..512u32).map(|i| i as u8).collect();
    let fetches = Arc::new(Mutex::new(Vec::<u64>::new()));
    let (data_srv, fetches_srv) = (data.clone(), fetches.clone());
    let stream = RemoteMediaStream::new(
        MediaRangeSource::Custom(Arc::new(move |start, end, _| {
            fetches_srv.lock().unwrap().push(start);
            Ok(data_srv[start as usize..end as usize].to_vec())
        })),
        data.len() as u64,
        "mp4".into(),
        Arc::new(AtomicU64::new(1)),
        1,
        64,
        2,
    );

    let mut b = [0u8; 4];
    // Fill cache with blocks 0 and 1.
    stream.read_at(0, &mut b).unwrap();
    stream.read_at(64, &mut b).unwrap();
    // Touch block 0 again so block 1 becomes least recently used.
    stream.read_at(8, &mut b).unwrap();
    // Read block 2 -> evicts block 1, keeps block 0 and block 2.
    stream.read_at(128, &mut b).unwrap();
    assert_eq!(stream.cache.lock().unwrap().entries.len(), 2);
    // Block 0 is still cached (no new fetch), block 1 must be fetched again.
    let before = fetches.lock().unwrap().len();
    stream.read_at(12, &mut b).unwrap();
    assert_eq!(fetches.lock().unwrap().len(), before);
    stream.read_at(68, &mut b).unwrap();
    assert_eq!(fetches.lock().unwrap().len(), before + 1);
}

#[test]
fn remote_media_stream_cancels_immediately_when_latest_changes() {
    let latest = Arc::new(AtomicU64::new(10));
    let calls = Arc::new(AtomicU64::new(0));
    let calls_srv = calls.clone();
    let latest_srv = latest.clone();
    let stream = RemoteMediaStream::new(
        MediaRangeSource::Custom(Arc::new(move |_, _, keep_going| {
            calls_srv.fetch_add(1, Ordering::Relaxed);
            latest_srv.store(11, Ordering::Relaxed);
            if !keep_going() {
                return Err(openexplorer_remote::CANCELLED.into());
            }
            Ok(vec![1; 64])
        })),
        1024,
        "mp4".into(),
        latest.clone(),
        10,
        64,
        4,
    );

    // Cancelled during fetch -> Interrupted, nothing cached.
    let mut buf = [0u8; 16];
    let err = stream.read_at(0, &mut buf).unwrap_err();
    assert_eq!(err.kind(), io::ErrorKind::Interrupted);
    assert_eq!(calls.load(Ordering::Relaxed), 1);
    assert!(stream.cache.lock().unwrap().entries.is_empty());

    // Subsequent read_at while latest != seq fails immediately without calling source.
    let err = stream.read_at(0, &mut buf).unwrap_err();
    assert_eq!(err.kind(), io::ErrorKind::Interrupted);
    assert_eq!(calls.load(Ordering::Relaxed), 1);
}

#[test]
fn provider_routing_over_and_under_cap() {
    use openexplorer_remote::{Protocol, Server};
    let server = |protocol: Protocol| Server {
        id: "s".into(),
        name: "s".into(),
        protocol,
        brand: None,
        host: "h".into(),
        port: protocol.default_port(),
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
    };
    let sized = |name: &str, size: Option<u64>| Entry { size, ..entry(name) };
    let over = sized("movie.mp4", Some(CAP + 1));
    let under = sized("clip.mp4", Some(CAP));
    let no_size = sized("stream.mp4", None);

    assert_eq!(media_plan(&over, &Location::Local(PathBuf::from("C:\\v"))), MediaPlan::Local);
    assert_eq!(media_plan(&over, &Location::Mock(Vec::new())), MediaPlan::TooLarge);
    assert_eq!(media_plan(&under, &Location::Mock(Vec::new())), MediaPlan::Buffered);

    // Google Drive: binary files > CAP stream; <= CAP or None buffer; Google Docs > CAP refuse.
    let drive = Location::drive("ana@gmail.com", crate::model::Space::MyDrive);
    assert_eq!(media_plan(&over, &drive), MediaPlan::Stream(CAP + 1));
    assert_eq!(media_plan(&under, &drive), MediaPlan::Buffered);
    assert_eq!(media_plan(&no_size, &drive), MediaPlan::Buffered);
    let gdoc = Entry { mime: Some("application/vnd.google-apps.document".into()), ..over.clone() };
    assert_eq!(media_plan(&gdoc, &drive), MediaPlan::TooLarge);

    // Streaming servers/clouds: > CAP stream; <= CAP or None buffer.
    for p in [Protocol::Sftp, Protocol::Smb, Protocol::Dav, Protocol::Davs, Protocol::Mega, Protocol::Dropbox, Protocol::B2, Protocol::Box, Protocol::OneDrive, Protocol::S3] {
        let loc = Location::Server { server: Box::new(server(p)), path: Vec::new(), find: None };
        assert_eq!(media_plan(&over, &loc), MediaPlan::Stream(CAP + 1), "{p:?}");
        assert_eq!(media_plan(&under, &loc), MediaPlan::Buffered, "{p:?}");
        assert_eq!(media_plan(&no_size, &loc), MediaPlan::Buffered, "{p:?}");
    }

    // Non-streaming servers/wrappers: keep CAP = 64 MB limit.
    for p in [Protocol::Crypt, Protocol::Ftp, Protocol::Ftps, Protocol::Telegram, Protocol::Seafile] {
        let loc = Location::Server { server: Box::new(server(p)), path: Vec::new(), find: None };
        assert_eq!(media_plan(&over, &loc), MediaPlan::TooLarge, "{p:?}");
        assert_eq!(media_plan(&under, &loc), MediaPlan::Buffered, "{p:?}");
    }
}

#[test]
fn player_stream_smoke_over_clip_mp4_and_debug_redacts_secrets() {
    let clip = include_bytes!("../../tests/data/clip.mp4");
    let stream_impl = Arc::new(RemoteMediaStream::new(
        MediaRangeSource::Custom(Arc::new(move |start, end, _| Ok(clip[start as usize..end as usize].to_vec()))),
        clip.len() as u64,
        "mp4".into(),
        Arc::new(AtomicU64::new(1)),
        1,
        4096,
        8,
    ));
    let dbg = format!("{stream_impl:?}");
    assert!(dbg.contains("RemoteMediaStream") && !dbg.contains("Bearer") && !dbg.contains("Basic"), "{dbg}");
    let ms = MediaStream::new(stream_impl);
    assert_eq!((ms.len(), ms.mime(), ms.ext()), (clip.len() as u64, "video/mp4", "mp4"));
    let player = Player::stream(ms);
    player.play();
    assert!(!player.is_audio());
    player.pause();
}

#[test]
fn stale_webp_export_or_copy_does_not_surface_error_or_copy_after_close_or_step() {
    let valid_webp = crate::preview_webp::encode_rgba_to_webp(2, 2, &[255u8; 16]).unwrap();

    // 1. Preview closed (`s.preview = None`): stale errors and stale copy payload are ignored.
    let mut rt = rune::Runtime::new(init(), ui::view, (1280.0, 800.0), rune::Env::new(false, 1.0));
    rt.update(|s, tx| {
        assert!(s.preview.is_none());
        webp_saved(s, 1, PathBuf::from("closed.webp"), Err("cancelled".into()));
        assert!(s.status.is_empty(), "stale save error must not set status after close: {}", s.status);
        assert!(s.status_alert.is_empty(), "stale save error must not set status_alert after close: {}", s.status_alert);

        webp_ready_for_copy(s, 1, Err("cancelled".into()), tx);
        assert!(s.status.is_empty(), "stale copy error must not set status after close: {}", s.status);
        assert!(s.status_alert.is_empty(), "stale copy error must not set status_alert after close: {}", s.status_alert);

        webp_ready_for_copy(s, 1, Ok((valid_webp.clone(), None)), tx);
    });
    rt.frame(1.0 / 60.0);
    rt.update(|s, _| {
        assert!(
            s.status.is_empty(),
            "stale copy payload must not emit clipboard copy after close: {}",
            s.status
        );
    });

    // 2. Preview stepped to another file (`lb.seq != stale_seq`): stale errors and copy are ignored.
    let mut s = state_on(0, &["a.pdf", "b.txt"], "a.pdf");
    open(&mut s, 0);
    let first_seq = s.preview.as_ref().unwrap().seq;
    step(&mut s, 1);
    let second_seq = s.preview.as_ref().unwrap().seq;
    assert_ne!(first_seq, second_seq);
    s.status.clear();
    s.status_alert.clear();

    let mut rt = rune::Runtime::new(s, ui::view, (1280.0, 800.0), rune::Env::new(false, 1.0));
    rt.update(|s, tx| {
        webp_saved(s, first_seq, PathBuf::from("stepped.webp"), Err("cancelled".into()));
        assert!(s.status.is_empty(), "stale save error must not set status after step: {}", s.status);
        assert!(s.status_alert.is_empty(), "stale save error must not set status_alert after step: {}", s.status_alert);

        webp_ready_for_copy(s, first_seq, Err("cancelled".into()), tx);
        assert!(s.status.is_empty(), "stale copy error must not set status after step: {}", s.status);
        assert!(s.status_alert.is_empty(), "stale copy error must not set status_alert after step: {}", s.status_alert);

        webp_ready_for_copy(s, first_seq, Ok((valid_webp, None)), tx);
    });
    rt.frame(1.0 / 60.0);
    rt.update(|s, _| {
        assert!(
            s.status.is_empty(),
            "stale copy payload must not emit clipboard copy after step: {}",
            s.status
        );
    });
}

#[test]
fn preview_transform_rotation_fill_fit_and_zoom_bar_width() {
    assert_eq!(ZOOM_BAR_W, 157.0);

    let dir = std::env::temp_dir().join(format!("openexplorer-preview-rot-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    // 8x4 non-square PNG so rotation swaps intrinsic dimensions [8, 4] <-> [4, 8].
    let mut img_bytes = Vec::new();
    image::RgbaImage::from_fn(8, 4, |x, y| {
        if x < 4 && y < 2 {
            image::Rgba([255, 0, 0, 255])
        } else {
            image::Rgba([0, 128, 255, 255])
        }
    })
    .write_to(&mut std::io::Cursor::new(&mut img_bytes), image::ImageFormat::Png)
    .unwrap();
    std::fs::write(dir.join("rect.png"), &img_bytes).unwrap();
    std::fs::write(dir.join("other.png"), &img_bytes).unwrap();

    let mut rt = windowed(dir.clone(), "rect.png");
    hit(&mut rt, space());
    for _ in 0..200 {
        let mut ready = false;
        rt.update(|s, tx| {
            crate::poll(s, 0.0, tx);
            ready = settled(s)
                && matches!(
                    s.preview.as_ref().map(|lb| &lb.shown),
                    Some(Shown::Image(img)) if img.is_ready() && img.error().is_none()
                );
        });
        frames(&mut rt);
        if ready {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(5));
    }

    // Verify zoom bar stays 157pt and transform pill sits 8pt to its right.
    let bar = rect(&rt, "image-preview-controls");
    assert_eq!(bar[2], ZOOM_BAR_W);
    let tf_bar = rect(&rt, "image-preview-transform-bar");
    assert!((tf_bar[0] - (bar[0] + bar[2] + 8.0)).abs() < 1.0, "transform bar {tf_bar:?} beside {bar:?}");

    // Rotate CW (0 -> 1) via UI button click swaps intrinsic size [8, 4] -> [4, 8].
    let _cw = rect(&rt, "image-preview-rotate-cw");
    rt.click("image-preview-rotate-cw");
    frames(&mut rt);
    rt.update(|s, _| {
        let lb = s.preview.as_ref().unwrap();
        assert_eq!(lb.transform.quarter_turns, 1);
        let Shown::Image(base) = &lb.shown else { panic!("expected image") };
        assert_eq!(active_image(lb, base).intrinsic_size(), Some([4.0, 8.0]));
    });

    // Rotate CCW (1 -> 0) via UI button click restores [8, 4].
    let _ccw = rect(&rt, "image-preview-rotate-ccw");
    rt.click("image-preview-rotate-ccw");
    frames(&mut rt);
    rt.update(|s, _| {
        let lb = s.preview.as_ref().unwrap();
        assert_eq!(lb.transform.quarter_turns, 0);
        let Shown::Image(base) = &lb.shown else { panic!("expected image") };
        assert_eq!(active_image(lb, base).intrinsic_size(), Some([8.0, 4.0]));
    });

    // Keyboard `r` / `Shift+R` rotate CW and CCW cleanly.
    rt.key(KeyEvent { key: Key::Text("r".into()), mods: Mods::default() });
    frames(&mut rt);
    assert_eq!(rt.state.preview.as_ref().unwrap().transform.quarter_turns, 1);
    rt.key(KeyEvent {
        key: Key::Text("R".into()),
        mods: Mods { shift: true, ..Mods::default() },
    });
    frames(&mut rt);
    assert_eq!(rt.state.preview.as_ref().unwrap().transform.quarter_turns, 0);

    // Fill -> manual zoom-out (`0` / fit) clears fill_mode in tick -> single Fill click re-fills!
    rt.update(|s, _| {
        s.settings.animations = false;
        s.preview_zoom.set_reduced_motion(true);
    });
    let _fill_btn = rect(&rt, "image-preview-fill-fit");
    rt.click("image-preview-fill-fit");
    frames(&mut rt);
    rt.update(|s, tx| {
        let lb = s.preview.as_ref().unwrap();
        assert!(lb.transform.fill_mode);
        assert!(s.preview_zoom.zoomed());
        // Manual zoom reset (e.g., `0` / `-` / `Escape` / double-click / Ctrl+Wheel).
        s.preview_zoom.fit(tx);
        let _ = tick(s, 0.2, tx);
        assert!(!s.preview_zoom.zoomed());
        assert!(!s.preview.as_ref().unwrap().transform.fill_mode, "tick must clear stale fill_mode when unzoomed");
    });
    frames(&mut rt);
    let _fill_btn2 = rect(&rt, "image-preview-fill-fit");
    rt.click("image-preview-fill-fit");
    frames(&mut rt);
    assert!(rt.state.preview.as_ref().unwrap().transform.fill_mode, "single Fill click must re-fill after manual zoom out");
    assert!(rt.state.preview_zoom.zoomed());

    // Save dialog options include CB_OPEN_AFTER_SAVE defaulting to `false`, and `webp_saved` clears `open_after_save`.
    rt.update(|s, _| {
        let lb = s.preview.as_ref().unwrap();
        let opts = save_webp_dialog_options(lb).expect("save options available for ready image");
        assert_eq!(opts.checkboxes.len(), 1);
        assert_eq!(opts.checkboxes[0].id, CB_OPEN_AFTER_SAVE);
        assert!(!opts.checkboxes[0].checked, "Open after saving must default to false");
        let seq = lb.seq;
        let lb_mut = s.preview.as_mut().unwrap();
        lb_mut.open_after_save = true;
        webp_saved(s, seq, dir.join("out.webp"), Err("disk full".into()));
        assert!(!s.preview.as_ref().unwrap().open_after_save);
    });

    // Stepping resets PreviewTransform back to (0, false).
    rt.update(|s, _| rotate(s, 1));
    rt.update(|s, _| step(s, 1));
    rt.update(|s, _| {
        let lb = s.preview.as_ref().unwrap();
        assert_eq!(lb.transform, crate::preview_svg::PreviewTransform::new());
    });

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn cloud_image_failure_uses_fetch_keyed_and_retry_evicts_failed_handle() {
    let srv = openexplorer_remote::Server {
        id: "oe-test-retry-nonexistent-id".into(),
        name: "WebDAV".into(),
        protocol: openexplorer_remote::Protocol::Dav,
        brand: None,
        host: "127.0.0.1".into(),
        port: 1,
        user: String::new(),
        root: "/".into(),
        key: None,
        host_key: None,
        cert: None,
        connections: 1,
        implicit: false,
        base_id: String::new(),
        base_path: Vec::new(),
        base: None,
    };
    let mut s = init();
    s.previews.start(ImageCache::new(Arc::new(|| {})));
    s.waker = Some(Arc::new(|| {}));
    s.panes[0] = Pane::new(Location::Server {
        server: Box::new(srv),
        path: vec!["photos".into()],
        find: None,
    });
    s.panes[0].set_entries(Ok(vec![entry("cloud.png")]));
    s.panes[0].cursor = Some("cloud.png".into());
    s.panes[0].selected = ["cloud.png".to_string()].into();

    assert!(open(&mut s, 0));
    let first_id = match &s.preview.as_ref().unwrap().shown {
        Shown::Image(img) => img.id(),
        other => panic!("expected Shown::Image via fetch_keyed_with_limits, got failed={}", matches!(other, Shown::Failed(_))),
    };
    // Wait for the background fetch against invalid port 1 to fail.
    for _ in 0..200 {
        crate::poll(&mut s, 0.0, &mut Tx::default());
        if matches!(&s.preview.as_ref().unwrap().shown, Shown::Image(img) if img.is_ready()) {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }

    let mut rt = rune::Runtime::new(s, ui::view, (1280.0, 800.0), rune::Env::new(false, 1.0));
    rt.frame(0.0);
    let retry_btn = rect(&rt, "image-preview-retry");
    assert!(retry_btn[2] > 0.0 && retry_btn[3] > 0.0, "Retry button must render on failed cloud image");

    // Clicking Retry evicts the failed entry and starts a fresh fetch (same key, new State handle).
    rt.update(|s, _| {
        let Shown::Image(failed_img) = &s.preview.as_ref().unwrap().shown else { panic!("expected image") };
        assert!(failed_img.error().is_some());
        assert_eq!(failed_img.id(), first_id);
    });
    rt.click("image-preview-retry");
    rt.frame(1.0 / 60.0);
    rt.update(|s, _| {
        let lb = s.preview.as_ref().unwrap();
        assert_eq!(lb.seq, 2);
        let Shown::Image(new_img) = &lb.shown else { panic!("expected re-fetched Shown::Image") };
        assert_eq!(new_img.id(), first_id);
    });
}

#[test]
#[ignore = "benchmark"]
fn tiff_decode_cost() {
    let picture = image::RgbImage::from_fn(2048, 1536, |x, y| {
        image::Rgb([(x & 255) as u8, (y & 255) as u8, ((x ^ y) & 255) as u8])
    });
    let mut tiff_bytes = Vec::new();
    picture.write_to(&mut std::io::Cursor::new(&mut tiff_bytes), image::ImageFormat::Tiff).unwrap();
    let bytes: Arc<[u8]> = Arc::from(tiff_bytes);
    let limits = ImageLimits::new().with_max_encoded_bytes(CAP);
    let run_once = || {
        let cache = ImageCache::new(Arc::new(|| {}));
        let t = std::time::Instant::now();
        let img = load_tiff_bytes(&cache, bytes.clone(), MAX_SIDE as u32, (MAX_SIDE * MAX_SIDE) as u64, None, limits);
        while !img.is_ready() {
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
        let rgba = img.to_rgba().expect("tiff decoded");
        let ms = t.elapsed().as_secs_f64() * 1000.0;
        assert_eq!((rgba.0, rgba.1), (2048, 1536));
        ms
    };
    let _ = run_once();
    let mut samples: Vec<f64> = (0..9).map(|_| run_once()).collect();
    samples.sort_by(f64::total_cmp);
    println!("tiff_decode_cost: 2048x1536 ({} KB), {:.2} ms best, {:.2} ms median of 9", bytes.len() >> 10, samples[0], samples[4]);
}

#[test]
#[ignore = "benchmark"]
fn svg_preview_cost() {
    let mut svg = String::from(r#"<svg xmlns="http://www.w3.org/2000/svg" width="1280" height="800" viewBox="0 0 1280 800">"#);
    for i in 0..100 {
        let x = (i % 10) * 120 + 20;
        let y = (i / 10) * 75 + 15;
        let hue = (i * 37) % 255;
        svg.push_str(&format!(r##"<rect x="{x}" y="{y}" width="100" height="55" rx="6" fill="rgb({hue},120,200)" stroke="#333" stroke-width="1"/>"##));
    }
    for i in 0..20 {
        let x = (i % 5) * 240 + 40;
        let y = (i / 5) * 180 + 60;
        svg.push_str(&format!(r##"<text x="{x}" y="{y}" font-size="16" fill="#111">Label {i} Exemplo</text>"##));
    }
    svg.push_str("</svg>");
    let bytes = svg.into_bytes();
    let limits = ImageLimits::new().with_max_encoded_bytes(CAP);
    let _ = crate::preview_svg::rasterize_svg_png(&bytes, 1600, crate::settings::TextFont::System, limits).unwrap();
    let run_once = || {
        let cache = ImageCache::new(Arc::new(|| {}));
        let t = std::time::Instant::now();
        let png = crate::preview_svg::rasterize_svg_png(&bytes, 1600, crate::settings::TextFont::System, limits).unwrap();
        let img = cache.load(png);
        while !img.is_ready() {
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
        let rgba = img.to_rgba().expect("svg decoded");
        let ms = t.elapsed().as_secs_f64() * 1000.0;
        assert!(rgba.0 > 0 && rgba.1 > 0);
        ms
    };
    let _ = run_once();
    let mut samples: Vec<f64> = (0..9).map(|_| run_once()).collect();
    samples.sort_by(f64::total_cmp);
    println!("svg_preview_cost: 100 rects + 20 text, {:.2} ms best, {:.2} ms median of 9", samples[0], samples[4]);
}

#[test]
#[ignore = "benchmark"]
fn preview_step_cost() {
    let dir = std::env::temp_dir().join(format!("oe-bench-preview-step-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let (w, h) = (1600u32, 1200u32);
    let mut buf = vec![0u8; (w * h * 4) as usize];
    for i in 0..12u32 {
        for y in 0..h {
            for x in 0..w {
                let idx = ((y * w + x) * 4) as usize;
                buf[idx] = ((x + i * 23) & 255) as u8;
                buf[idx + 1] = ((y + i * 17) & 255) as u8;
                buf[idx + 2] = (((x ^ y) + i * 41) & 255) as u8;
                buf[idx + 3] = 255;
            }
        }
        let png = rune::encode_png_rgba8(w, h, &buf).unwrap();
        std::fs::write(dir.join(format!("img_{i:02}.png")), png).unwrap();
    }
    for dwell_ms in [0u64, 150u64] {
        let mut s = opened_here(dir.clone(), "img_00.png");
        pump(&mut s);
        let mut steps = Vec::with_capacity(10);
        let total_start = std::time::Instant::now();
        for _ in 0..10 {
            if dwell_ms > 0 {
                std::thread::sleep(std::time::Duration::from_millis(dwell_ms));
            }
            let t = std::time::Instant::now();
            step(&mut s, 1);
            pump(&mut s);
            steps.push(t.elapsed().as_secs_f64() * 1000.0);
        }
        let total_ms = total_start.elapsed().as_secs_f64() * 1000.0;
        steps.sort_by(f64::total_cmp);
        println!("preview_step_cost (dwell {dwell_ms}ms): 10 steps, total {total_ms:.1} ms, step median {:.2} ms, best {:.2} ms", steps[4], steps[0]);
    }
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
#[ignore = "benchmark"]
fn remote_media_stream_cost() {
    use std::sync::atomic::AtomicUsize;
    let total_len: usize = 16 << 20;
    let backing: Arc<Vec<u8>> = Arc::new((0..total_len).map(|i| (i.wrapping_mul(31) ^ (i >> 7)) as u8).collect());
    let mut probe_ms = Vec::with_capacity(5);
    let mut seq_ms = Vec::with_capacity(5);
    let (mut probe_rpcs, mut seq_rpcs) = (0usize, 0usize);
    for _ in 0..5 {
        let rpcs = Arc::new(AtomicUsize::new(0));
        let (data, counter) = (backing.clone(), rpcs.clone());
        let latest = Arc::new(AtomicU64::new(1));
        let reader: super::media::RangeReader = Arc::new(move |start, end, keep_going| {
            if !keep_going() {
                return Err(openexplorer_gdrive::CANCELLED.into());
            }
            counter.fetch_add(1, Ordering::Relaxed);
            std::thread::sleep(std::time::Duration::from_millis(15));
            Ok(data[start as usize..end as usize].to_vec())
        });
        let stream = RemoteMediaStream::new(MediaRangeSource::Custom(reader), total_len as u64, "mp4".into(), latest, 1, super::media::STREAM_BLOCK, super::media::STREAM_CACHE_BLOCKS);

        // (a) Startup probe: offset 0 (64 KiB), near EOF moov (128 KiB), offset 64 KiB (64 KiB).
        let mut buf64 = vec![0u8; 64 << 10];
        let mut buf128 = vec![0u8; 128 << 10];
        let t0 = std::time::Instant::now();
        assert_eq!(stream.read_at(0, &mut buf64).unwrap(), buf64.len());
        assert_eq!(stream.read_at((total_len - (128 << 10)) as u64, &mut buf128).unwrap(), buf128.len());
        assert_eq!(stream.read_at(64 << 10, &mut buf64).unwrap(), buf64.len());
        probe_ms.push(t0.elapsed().as_secs_f64() * 1000.0);
        probe_rpcs = rpcs.swap(0, Ordering::Relaxed);

        // (b) Sequential playback: 64 x 64 KiB (4 MiB) with 5 ms simulated frame decode per read.
        let t1 = std::time::Instant::now();
        for i in 0..64u64 {
            let off = (1 << 20) + i * (64 << 10);
            assert_eq!(stream.read_at(off, &mut buf64).unwrap(), buf64.len());
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        seq_ms.push(t1.elapsed().as_secs_f64() * 1000.0);
        seq_rpcs = rpcs.load(Ordering::Relaxed);
    }
    probe_ms.sort_by(f64::total_cmp);
    seq_ms.sort_by(f64::total_cmp);
    println!("remote_media_stream_cost: probe {:.1} ms ({probe_rpcs} RPCs), seq_4MiB {:.1} ms ({seq_rpcs} RPCs) [median of 5, RTT=15ms, decode=5ms]", probe_ms[2], seq_ms[2]);
}

#[test]
fn stepping_prefetches_adjacent_local_images_and_bounds_cache() {
    let dir = std::env::temp_dir().join(format!("oe-prefetch-test-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let rgba = [10u8, 20, 30, 255].repeat(16 * 16);
    let png = rune::encode_png_rgba8(16, 16, &rgba).unwrap();
    for name in ["a.png", "b.png", "c.png", "d.png"] {
        std::fs::write(dir.join(name), &png).unwrap();
    }

    let mut s = opened_here(dir.clone(), "a.png");
    pump(&mut s);
    let (prefetched_ids, next_id) = {
        let lb = s.preview.as_ref().unwrap();
        assert_eq!(lb.prefetch.len(), 2);
        let idxs: Vec<usize> = lb.prefetch.iter().map(|p| p.idx).collect();
        let next = lb.prefetch.iter().find(|p| p.idx == 1).unwrap().image.id();
        (idxs, next)
    };
    assert_eq!(prefetched_ids, vec![1, 3]);

    step(&mut s, 1);
    let current_id = match &s.preview.as_ref().unwrap().shown {
        Shown::Image(im) => im.id(),
        other => panic!("expected image, got {}", matches!(other, Shown::Failed(_))),
    };
    assert_eq!(current_id, next_id, "step reuses prefetched image handle");
    pump(&mut s);
    let idxs_after: Vec<usize> = s.preview.as_ref().unwrap().prefetch.iter().map(|p| p.idx).collect();
    assert_eq!(idxs_after, vec![2, 0]);

    // Replacing a prefetched file on disk and refreshing the pane invalidates the stale prefetch
    // handle and reloads it without calling `std::fs::metadata` on the UI thread.
    let replaced_rgba = [200u8, 50, 80, 255].repeat(24 * 12);
    let replaced_png = rune::encode_png_rgba8(24, 12, &replaced_rgba).unwrap();
    std::fs::write(dir.join("c.png"), &replaced_png).unwrap();
    let refreshed = crate::model::read_local(&dir, true).unwrap();
    s.panes[0].set_entries(Ok(refreshed));
    step(&mut s, 1);
    pump(&mut s);
    let reloaded = match &s.preview.as_ref().unwrap().shown {
        Shown::Image(im) => im.clone(),
        other => panic!("expected image after replace, got {}", matches!(other, Shown::Failed(_))),
    };
    assert_eq!(reloaded.intrinsic_size(), Some([24.0, 12.0]), "replaced file must reload new dimensions instead of stale prefetch");
    let got_px = reloaded.pixels().to_rgba().unwrap();
    assert_eq!((got_px.0, got_px.1), (24, 12));
    assert_eq!(&got_px.2[..4], &[200, 50, 80, 255]);

    // Oversized neighbors (> CAP) are not prefetched.
    let big_id = s.preview.as_ref().unwrap().items[3].id.clone();
    s.panes[0].entries.iter_mut().find(|e| e.id == big_id).unwrap().size = Some(CAP + 1);
    s.preview.as_mut().unwrap().items[3].size = Some(CAP + 1);
    s.preview.as_mut().unwrap().prefetch.clear();
    prefetch_neighbors(&mut s);
    let idxs_capped: Vec<usize> = s.preview.as_ref().unwrap().prefetch.iter().map(|p| p.idx).collect();
    assert_eq!(idxs_capped, vec![1]);

    // Non-local locations never prefetch.
    let mut mock_s = state_on(0, &["a.png", "b.png", "c.png"], "a.png");
    mock_s.previews.start(ImageCache::new(Arc::new(|| {})));
    assert!(open(&mut mock_s, 0));
    prefetch_neighbors(&mut mock_s);
    assert!(mock_s.preview.as_ref().unwrap().prefetch.is_empty());

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn encode_rgba_for_cache_preserves_straight_alpha_and_falls_back_to_png() {
    let pixels: [[u8; 4]; 6] = [
        [10, 20, 30, 0],
        [200, 100, 50, 128],
        [12, 34, 56, 255],
        [0, 0, 0, 0],
        [255, 0, 128, 255],
        [64, 192, 32, 200],
    ];
    let raw: Vec<u8> = pixels.iter().flatten().copied().collect();

    let bmp = encode_rgba_for_cache(3, 2, &raw, 122 + raw.len()).unwrap();
    assert!(bmp.starts_with(b"BM"), "expected BMP header");
    let cache = ImageCache::new(Arc::new(|| {}));
    let img = cache.load(bmp);
    let _ = img.wait().expect("BMP V4 decodes through ImageCache");
    let (w, h, got) = img.to_rgba().expect("decoded RGBA");
    assert_eq!((w, h), (3, 2));
    for (i, &want) in pixels.iter().enumerate() {
        let px = &got[i * 4..i * 4 + 4];
        assert_eq!(px[3], want[3], "pixel {i} alpha must match exactly (no zero-alpha promotion)");
        if want[3] == 255 {
            assert_eq!(px, &want, "opaque pixel {i} must match verbatim");
        } else if want[3] > 0 {
            for c in 0..3 {
                assert!((px[c] as i32 - want[c] as i32).abs() <= 2, "pixel {i} ch {c}: got {} want {}", px[c], want[c]);
            }
        }
    }

    let png = encode_rgba_for_cache(3, 2, &raw, 122 + raw.len() - 1).unwrap();
    assert!(png.starts_with(b"\x89PNG"), "expected PNG fallback when raw BMP exceeds cap");
}

#[test]
fn remote_media_stream_prefetches_tail_and_reads_ahead_sequentially() {
    use std::collections::HashMap;
    use std::sync::Condvar;
    let block_size = 4096usize;
    let total_blocks = 16usize;
    let tail_block = (total_blocks - 1) as u64;
    let data: Arc<Vec<u8>> = Arc::new((0..(total_blocks * block_size)).map(|i| (i.wrapping_mul(37) ^ (i >> 5)) as u8).collect());
    let fetches: Arc<Mutex<HashMap<u64, usize>>> = Arc::new(Mutex::new(HashMap::new()));
    let rendezvous = Arc::new((Mutex::new(0u8), Condvar::new()));
    let overlapped = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let latest = Arc::new(AtomicU64::new(1));
    let (data_srv, fetches_srv, rv_srv, ov_srv) = (data.clone(), fetches.clone(), rendezvous.clone(), overlapped.clone());
    let stream = RemoteMediaStream::new(
        MediaRangeSource::Custom(Arc::new(move |start, end, keep_going| {
            if !keep_going() {
                return Err(openexplorer_remote::CANCELLED.into());
            }
            let block = start / block_size as u64;
            *fetches_srv.lock().unwrap().entry(block).or_default() += 1;
            if block == 0 || block == tail_block {
                let (lock, cv) = &*rv_srv;
                let mut arrived = lock.lock().unwrap();
                *arrived += 1;
                cv.notify_all();
                let (arrived, _) = cv
                    .wait_timeout_while(arrived, std::time::Duration::from_secs(2), |n| *n < 2)
                    .unwrap();
                if *arrived >= 2 {
                    ov_srv.store(true, Ordering::Release);
                }
            }
            Ok(data_srv[start as usize..end as usize].to_vec())
        })),
        data.len() as u64,
        "mp4".into(),
        latest.clone(),
        1,
        block_size as u64,
        16,
    );

    // 1. Reading block 0 overlaps prefetch of tail block (15) in parallel (deterministic rendezvous).
    let mut buf = vec![0u8; 512];
    assert_eq!(stream.read_at(0, &mut buf).unwrap(), 512);
    assert_eq!(&buf[..], &data[0..512]);
    let tail_off = tail_block * block_size as u64;
    assert_eq!(stream.read_at(tail_off, &mut buf).unwrap(), 512);
    assert_eq!(&buf[..], &data[tail_off as usize..tail_off as usize + 512]);
    assert!(overlapped.load(Ordering::Acquire), "head (block 0) and tail (block 15) must fetch concurrently");

    // 2. Sequential reads across blocks 2..6 return exact bytes with zero duplicate RPCs.
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    for i in 0..8usize {
        // A slow machine would still be busy with earlier blocks, and skip the next ones.
        while stream.reading_ahead() {
            assert!(std::time::Instant::now() < deadline, "read-ahead must end");
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
        let off = 2 * block_size + i * (block_size / 2);
        let mut sbuf = vec![0u8; block_size / 2];
        assert_eq!(stream.read_at(off as u64, &mut sbuf).unwrap(), sbuf.len());
        assert_eq!(&sbuf[..], &data[off..off + sbuf.len()]);
    }
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
    loop {
        if fetches.lock().unwrap().contains_key(&6) {
            break;
        }
        assert!(std::time::Instant::now() < deadline, "read-ahead must prefetch block 6 ahead of block 5");
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    {
        let map = fetches.lock().unwrap();
        assert_eq!(map.get(&0).copied(), Some(1), "block 0 fetched once");
        assert_eq!(map.get(&15).copied(), Some(1), "tail block 15 fetched once");
        for (&blk, &cnt) in map.iter() {
            assert_eq!(cnt, 1, "block {blk} fetched {cnt} times");
        }
    }

    // 3. Changing `latest` cancels subsequent reads cleanly.
    latest.store(2, Ordering::Relaxed);
    let err = stream.read_at(10 * block_size as u64, &mut buf).unwrap_err();
    assert_eq!(err.kind(), io::ErrorKind::Interrupted);
}
