//! The Mac's own icons, as Finder shows them: NSWorkspace's icon for a file, a folder, a disk or
//! a file type, and AppKit's computer, drawn into bitmaps on the lookup threads.

use std::path::{Path, PathBuf};

use objc2::AnyThread;
use objc2::rc::{Retained, autoreleasepool};
use objc2_app_kit::{NSBitmapImageRep, NSColorSpace, NSCompositingOperation, NSDeviceRGBColorSpace, NSGraphicsContext, NSImage, NSImageInterpolation, NSImageNameComputer, NSWorkspace};
use objc2_foundation::{NSPoint, NSRect, NSSize, NSString};
use objc2_uniform_type_identifiers::{UTType, UTTypeData, UTTypeFolder};

use super::{IconBitmaps, IconKey, JUMBO, LARGE, Rgba, SMALL};

/// The system's icon for `key`; `None` for a folder Finder shows with the plain folder icon.
pub fn lookup(key: &IconKey, big: bool) -> Option<IconBitmaps> {
    // The lookup threads have no pool of their own for what AppKit autoreleases.
    autoreleasepool(|_| {
        let image = image(key)?;
        let small = draw(&image, SMALL)?;
        let large = draw(&image, LARGE);
        let jumbo = if big { draw(&image, JUMBO) } else { None };
        Some(IconBitmaps { small, large, jumbo })
    })
}

fn image(key: &IconKey) -> Option<Retained<NSImage>> {
    let workspace = NSWorkspace::sharedWorkspace();
    match key {
        // SAFETY: AppKit's constant image name.
        IconKey::Computer => NSImage::imageNamed(unsafe { NSImageNameComputer }),
        // SAFETY: the framework's constant types.
        IconKey::Folder => Some(workspace.iconForContentType(unsafe { UTTypeFolder })),
        IconKey::Ext(ext) => {
            let found = (!ext.is_empty()).then(|| UTType::typeWithFilenameExtension(&NSString::from_str(ext))).flatten();
            Some(match found {
                Some(ty) => workspace.iconForContentType(&ty),
                // SAFETY: as above.
                None => workspace.iconForContentType(unsafe { UTTypeData }),
            })
        }
        IconKey::Dir(path) if !has_own_icon(path) => None,
        IconKey::Path(path) | IconKey::Dir(path) => Some(workspace.iconForFile(&NSString::from_str(&path.to_string_lossy()))),
    }
}

/// The home folder's folders Finder draws with their own icon.
const HOME_FOLDERS: &[&str] = &["Desktop", "Documents", "Downloads", "Movies", "Music", "Pictures", "Public", "Library", "Applications", "Sites"];

/// Whether Finder shows folder `path` with an icon other than the plain folder's: the home
/// folder and its standard folders, the system's top folders, a mounted volume, an app, or a
/// folder given an icon of its own (its hidden `Icon\r` file).
fn has_own_icon(path: &Path) -> bool {
    let home = std::env::var_os("HOME").map(PathBuf::from);
    if home.as_deref() == Some(path) || ["/Applications", "/Library", "/System", "/Users"].iter().any(|p| Path::new(p) == path) {
        return true;
    }
    if let (Some(parent), Some(name)) = (path.parent(), path.file_name().and_then(|n| n.to_str())) {
        if home.as_deref() == Some(parent) && HOME_FOLDERS.contains(&name) {
            return true;
        }
        if parent == Path::new("/Volumes") {
            return true;
        }
    }
    path.extension().is_some_and(|e| e.eq_ignore_ascii_case("app")) || path.join("Icon\r").exists()
}

/// `image` drawn `px` pixels square in sRGB; AppKit picks the representation for that size.
fn draw(image: &NSImage, px: u32) -> Option<Rgba> {
    let n = px as isize;
    // SAFETY: no planes, so the rep allocates its buffer: `px` rows of `px` RGBA pixels of 8
    // bits each, alpha last.
    let rep = unsafe {
        NSBitmapImageRep::initWithBitmapDataPlanes_pixelsWide_pixelsHigh_bitsPerSample_samplesPerPixel_hasAlpha_isPlanar_colorSpaceName_bytesPerRow_bitsPerPixel(
            NSBitmapImageRep::alloc(),
            std::ptr::null_mut(),
            n,
            n,
            8,
            4,
            true,
            false,
            NSDeviceRGBColorSpace,
            n * 4,
            32,
        )
    }?;
    // Tagged sRGB, the icon's colours are converted to what the window shows them in.
    let rep = rep.bitmapImageRepByRetaggingWithColorSpace(&NSColorSpace::sRGBColorSpace())?;
    let data = rep.bitmapData();
    let (row, stride) = (px as usize * 4, rep.bytesPerRow() as usize);
    if data.is_null() || stride < row {
        return None;
    }
    // SAFETY: the rep's buffer holds `px` rows of `stride` bytes; AppKit doesn't clear it, and
    // the icon is drawn over it.
    unsafe { std::ptr::write_bytes(data, 0, stride * px as usize) };
    let context = NSGraphicsContext::graphicsContextWithBitmapImageRep(&rep)?;
    NSGraphicsContext::saveGraphicsState_class();
    NSGraphicsContext::setCurrentContext(Some(&context));
    context.setImageInterpolation(NSImageInterpolation::High);
    let rect = NSRect::new(NSPoint::new(0.0, 0.0), NSSize::new(px as f64, px as f64));
    image.drawInRect_fromRect_operation_fraction(rect, NSRect::ZERO, NSCompositingOperation::SourceOver, 1.0);
    context.flushGraphics();
    NSGraphicsContext::restoreGraphicsState_class();

    let mut out = Vec::with_capacity(row * px as usize);
    for y in 0..px as usize {
        // SAFETY: the rep's buffer holds `px` rows of `stride` bytes, the first at the top.
        out.extend_from_slice(unsafe { std::slice::from_raw_parts(data.add(y * stride), row) });
    }
    straighten(&mut out);
    Some((px, px, out))
}

/// Premultiplied RGBA (what AppKit draws) made straight, as the app's images are.
fn straighten(px: &mut [u8]) {
    for p in px.as_chunks_mut::<4>().0 {
        let a = p[3] as u32;
        if a != 0 && a != 255 {
            for c in &mut p[..3] {
                *c = ((*c as u32 * 255 + a / 2) / a).min(255) as u8;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn premultiplied_pixels_are_made_straight() {
        let mut px = [128, 64, 0, 128, 10, 20, 30, 255, 0, 0, 0, 0];
        straighten(&mut px);
        assert_eq!(px, [255, 128, 0, 128, 10, 20, 30, 255, 0, 0, 0, 0]);
    }

    /// The computer, a folder, a disk and common file types come from the system, drawn at the
    /// app's sizes with something in them. It needs no window: NSWorkspace works headless.
    #[test]
    fn the_systems_icons_load() {
        let keys = [IconKey::Computer, IconKey::Folder, IconKey::Path("/".into()), IconKey::Ext("pdf".into()), IconKey::Ext("txt".into()), IconKey::Ext("mkv".into()), IconKey::Ext("".into())];
        for key in keys {
            let icon = lookup(&key, true).unwrap_or_else(|| panic!("no icon for {key:?}"));
            assert_eq!(icon.small.0, SMALL, "{key:?}");
            assert_eq!(icon.large.as_ref().map(|l| l.0), Some(LARGE), "{key:?}");
            assert_eq!(icon.jumbo.as_ref().map(|j| j.0), Some(JUMBO), "{key:?}");
            let drawn = icon.small.2.as_chunks::<4>().0.iter().filter(|p| p[3] > 128).count();
            assert!(drawn > 100, "{key:?}: {drawn} pixels drawn");
        }
        // A plain folder shows the folder icon; the home folder has its own.
        let plain = std::env::temp_dir().join(format!("openexplorer-macos-plain-{}", std::process::id()));
        std::fs::create_dir_all(&plain).unwrap();
        assert!(lookup(&IconKey::Dir(plain.clone()), false).is_none());
        let _ = std::fs::remove_dir(&plain);
        let home = std::env::var_os("HOME").map(PathBuf::from).unwrap();
        assert!(lookup(&IconKey::Dir(home), false).is_some());
    }
}
