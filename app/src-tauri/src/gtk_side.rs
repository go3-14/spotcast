//! The parts that need GTK: the clipboard and icon themes. GTK is used from the main thread
//! only, so each call is handed to it with `run_on_main_thread` and waited for. On systems
//! other than Linux these say the feature is not there.

use std::time::Duration;

/// How long a worker waits for the main thread to answer.
const MAIN_THREAD_WAIT: Duration = Duration::from_secs(2);

/// The answer for one icon. `TryAgain` means the main thread did not answer in time, which
/// says nothing about the icon, so it must not be remembered.
// Only Linux makes a png or asks the theme in time; elsewhere only `NoIcon` is built.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
#[derive(Debug, PartialEq, Eq)]
pub enum Lookup {
    Png(Vec<u8>),
    NoIcon,
    TryAgain,
}

#[cfg(target_os = "linux")]
mod linux {
    use std::fs;
    use std::path::Path;
    use std::sync::mpsc;

    use gtk::prelude::IconThemeExt;
    use tauri::AppHandle;

    use super::{Lookup, MAIN_THREAD_WAIT};

    /// The largest icon file that is read. Real icons are a few kilobytes.
    const MAX_ICON_FILE_BYTES: u64 = 2 * 1024 * 1024;
    /// The size of an icon in logical pixels. The row shows 28.
    const ICON_PX: i32 = 32;

    /// Puts `text` on the clipboard. The launcher stays alive, so it keeps the copy.
    pub fn copy_text(app: &AppHandle, text: &str) -> Result<(), String> {
        let (done, answer) = mpsc::channel();
        let text = text.to_string();
        app.run_on_main_thread(move || {
            let clipboard = gtk::Clipboard::get(&gtk::gdk::SELECTION_CLIPBOARD);
            clipboard.set_text(&text);
            let _ = done.send(());
        })
        .map_err(|_| "The launcher cannot use the clipboard right now.".to_string())?;
        answer
            .recv_timeout(MAIN_THREAD_WAIT)
            .map_err(|_| "The clipboard did not answer in time.".to_string())
    }

    /// The PNG for an icon, at `ICON_PX` times `scale`. An absolute path to a small png, svg
    /// or xpm file is read directly; anything else is looked up in the icon theme.
    pub fn icon_png(app: &AppHandle, icon: &str, scale: i32) -> Lookup {
        let px = ICON_PX * scale.max(1);
        if let Some(png) = file_png(Path::new(icon), px) {
            return Lookup::Png(png);
        }
        let (done, answer) = mpsc::channel();
        let name = icon.to_string();
        if app
            .run_on_main_thread(move || {
                let _ = done.send(theme_png(&name, ICON_PX, scale));
            })
            .is_err()
        {
            return Lookup::TryAgain;
        }
        match answer.recv_timeout(MAIN_THREAD_WAIT) {
            Ok(Some(png)) => Lookup::Png(png),
            Ok(None) => Lookup::NoIcon,
            Err(_) => Lookup::TryAgain,
        }
    }

    /// A regular file of a picture kind, under the size limit, rendered by GTK's pixbuf.
    fn file_png(path: &Path, px: i32) -> Option<Vec<u8>> {
        if !path.is_absolute() {
            return None;
        }
        let ending = path.extension()?.to_str()?.to_ascii_lowercase();
        if !matches!(ending.as_str(), "png" | "svg" | "xpm") {
            return None;
        }
        let meta = fs::metadata(path).ok()?;
        if !meta.is_file() || meta.len() > MAX_ICON_FILE_BYTES {
            return None;
        }
        let pixbuf = gtk::gdk_pixbuf::Pixbuf::from_file_at_scale(path, px, px, true).ok()?;
        pixbuf.save_to_bufferv("png", &[]).ok()
    }

    /// Must run on the main thread: the icon theme belongs to GTK's main loop.
    fn theme_png(name: &str, size: i32, scale: i32) -> Option<Vec<u8>> {
        let theme = gtk::IconTheme::default()?;
        let info = theme.lookup_icon_for_scale(name, size, scale, gtk::IconLookupFlags::empty())?;
        let pixbuf = info.load_icon().ok()?;
        pixbuf.save_to_bufferv("png", &[]).ok()
    }
}

#[cfg(target_os = "linux")]
pub use linux::{copy_text, icon_png};

/// Not on this system yet: there is no clipboard here.
#[cfg(not(target_os = "linux"))]
use tauri::AppHandle;

#[cfg(not(target_os = "linux"))]
pub fn copy_text(_app: &AppHandle, _text: &str) -> Result<(), String> {
    Err("Copying a path is not supported on this system yet.".to_string())
}

/// Not on this system yet: applications have no icons here.
#[cfg(not(target_os = "linux"))]
pub fn icon_png(_app: &AppHandle, _icon: &str, _scale: i32) -> Lookup {
    Lookup::NoIcon
}
