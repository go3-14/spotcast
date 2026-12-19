//! App icons for the result rows. The page asks for `appicon://localhost/<app id>` and gets
//! a PNG back. The page never sends a path: the icon comes from the application's own
//! desktop entry, looked up by its id. Answers are kept in a small cache, so a list of
//! applications costs one lookup each, not one per redraw.

use std::collections::{HashMap, VecDeque};
use std::sync::{Arc, LazyLock, Mutex, PoisonError};

use spotcast_platform::apps;
use tauri::http::{Request, Response};
use tauri::{AppHandle, Manager, UriSchemeContext, UriSchemeResponder, Wry};

use crate::gtk_side;

/// The most icons kept. The oldest answer goes first.
const CACHE_SIZE: usize = 256;
const LAUNCHER: &str = "launcher";
/// Longest id the scheme accepts.
const MAX_ID_BYTES: usize = 255;

type Key = (String, i32);

/// A bounded map from (app id, scale) to its PNG, or to `None` when there is no icon.
#[derive(Default)]
pub struct Cache {
    map: HashMap<Key, Option<Arc<[u8]>>>,
    order: VecDeque<Key>,
}

impl Cache {
    /// `Some(answer)` when the key is known, where the answer may be `None` for no icon.
    pub fn get(&self, key: &Key) -> Option<Option<Arc<[u8]>>> {
        self.map.get(key).cloned()
    }

    pub fn put(&mut self, key: Key, value: Option<Arc<[u8]>>) {
        if self.map.insert(key.clone(), value).is_none() {
            self.order.push_back(key);
        }
        while self.order.len() > CACHE_SIZE {
            if let Some(oldest) = self.order.pop_front() {
                self.map.remove(&oldest);
            }
        }
    }

    #[cfg(test)]
    pub fn len(&self) -> usize {
        self.map.len()
    }
}

static CACHE: LazyLock<Mutex<Cache>> = LazyLock::new(|| Mutex::new(Cache::default()));

/// The scheme's handler. It answers on a thread of its own, so the UI thread never waits.
pub fn serve(
    ctx: UriSchemeContext<'_, Wry>,
    request: Request<Vec<u8>>,
    responder: UriSchemeResponder,
) {
    let id = request.uri().path().trim_start_matches('/').to_string();
    let app = ctx.app_handle().clone();
    std::thread::spawn(move || {
        let png = png_for(&app, &id);
        let response = match png {
            Some(bytes) => Response::builder()
                .status(200)
                .header("Content-Type", "image/png")
                .body(bytes.to_vec()),
            None => Response::builder().status(404).body(Vec::new()),
        };
        if let Ok(response) = response {
            responder.respond(response);
        }
    });
}

/// Only ids that look like desktop file names are looked up at all.
fn plain(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= MAX_ID_BYTES
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-' | b'+' | b'@'))
}

fn png_for(app: &AppHandle, id: &str) -> Option<Arc<[u8]>> {
    if !plain(id) {
        return None;
    }
    let scale = app
        .get_webview_window(LAUNCHER)
        .and_then(|w| w.scale_factor().ok())
        .map(|s| s.ceil() as i32)
        .unwrap_or(1)
        .clamp(1, 4);
    let key = (id.to_string(), scale);
    let cached = CACHE
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .get(&key);
    if let Some(answer) = cached {
        return answer;
    }
    let icon = apps::list()
        .into_iter()
        .find(|app| app.id == id)
        .and_then(|app| app.icon);
    let png = icon
        .and_then(|icon| gtk_side::icon_png(app, &icon, scale))
        .map(Arc::<[u8]>::from);
    CACHE
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .put(key, png.clone());
    png
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_cache_holds_at_most_256_answers_and_forgets_the_oldest() {
        let mut cache = Cache::default();
        for n in 0..(CACHE_SIZE + 40) {
            cache.put((format!("app{n}.desktop"), 1), None);
        }
        assert_eq!(cache.len(), CACHE_SIZE);
        assert_eq!(cache.get(&("app0.desktop".to_string(), 1)), None);
        assert_eq!(
            cache.get(&(format!("app{}.desktop", CACHE_SIZE + 39), 1)),
            Some(None)
        );
    }

    #[test]
    fn a_known_no_icon_answer_is_kept_as_an_answer() {
        let mut cache = Cache::default();
        let key = ("x.desktop".to_string(), 2);
        cache.put(key.clone(), None);
        assert_eq!(cache.get(&key), Some(None));
        assert_eq!(cache.get(&("x.desktop".to_string(), 1)), None);
    }

    #[test]
    fn only_desktop_file_names_are_looked_up() {
        assert!(plain("org.gnome.Calculator.desktop"));
        assert!(plain("kde4-foo_bar+1@x.desktop"));
        assert!(!plain("../x.desktop"));
        assert!(!plain("a%2F.desktop"));
        assert!(!plain("a b.desktop"));
        assert!(!plain(""));
    }
}
