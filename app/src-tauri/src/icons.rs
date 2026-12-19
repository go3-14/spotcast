//! App icons for the result rows. The page asks for `appicon://localhost/<app id>` and gets
//! a PNG back. The page never sends a path: the icon comes from the application's own
//! desktop entry, looked up by its id. Answers are kept in a small cache, so a list of
//! applications costs one lookup each, not one per redraw.

use std::collections::{HashMap, VecDeque};
use std::sync::{Arc, LazyLock, Mutex, PoisonError};

use spotcast_platform::apps;
use tauri::http::{Request, Response};
use tauri::{AppHandle, Manager, UriSchemeContext, UriSchemeResponder, Wry};

use crate::gtk_side::{self, Lookup};

/// The most icons kept. The oldest answer goes first.
const CACHE_SIZE: usize = 256;
const LAUNCHER: &str = "launcher";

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
    let raw = request.uri().path().trim_start_matches('/').to_string();
    let app = ctx.app_handle().clone();
    std::thread::spawn(move || {
        let png = png_for(&app, &raw);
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

/// The id from the URL path. The page percent-encodes it; the decoded bytes must be UTF-8 and
/// pass the same check as an id to launch. Anything else is `None`, so nothing is looked up.
pub fn decode_id(raw: &str) -> Option<String> {
    let bytes = raw.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' {
            let hex = bytes.get(i + 1..i + 3)?;
            if !hex.iter().all(u8::is_ascii_hexdigit) {
                return None;
            }
            let digits = std::str::from_utf8(hex).ok()?;
            out.push(u8::from_str_radix(digits, 16).ok()?);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    let id = String::from_utf8(out).ok()?;
    apps::plain_id(&id).then_some(id)
}

/// Whether an answer may be remembered. A timeout may be different next time.
pub fn cacheable(lookup: &Lookup) -> bool {
    !matches!(lookup, Lookup::TryAgain)
}

fn png_for(app: &AppHandle, raw_id: &str) -> Option<Arc<[u8]>> {
    let id = decode_id(raw_id)?;
    let scale = app
        .get_webview_window(LAUNCHER)
        .and_then(|w| w.scale_factor().ok())
        .map(|s| s.ceil() as i32)
        .unwrap_or(1)
        .clamp(1, 4);
    let key = (id.clone(), scale);
    let cached = CACHE
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .get(&key);
    if let Some(answer) = cached {
        return answer;
    }
    let icon = apps::list()
        .into_iter()
        .find(|entry| entry.id == id)
        .and_then(|entry| entry.icon);
    let lookup = match icon {
        Some(icon) => gtk_side::icon_png(app, &icon, scale),
        None => Lookup::NoIcon,
    };
    let answer = match &lookup {
        Lookup::Png(bytes) => Some(Arc::<[u8]>::from(bytes.as_slice())),
        Lookup::NoIcon | Lookup::TryAgain => None,
    };
    if cacheable(&lookup) {
        CACHE
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .put(key, answer.clone());
    }
    answer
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
        assert!(decode_id("org.gnome.Calculator.desktop").is_some());
        assert!(decode_id("kde4-foo_bar+1@x.desktop").is_some());
        assert!(decode_id("..%2Fx.desktop").is_none());
        assert!(decode_id("a%2F.desktop").is_none());
        assert!(decode_id("").is_none());
    }

    #[test]
    fn a_percent_encoded_id_is_decoded_then_checked_like_any_id() {
        // The page encodes the id with encodeURIComponent, so `+`, `@`, spaces and letters
        // outside ASCII all arrive encoded.
        assert_eq!(
            decode_id("tool%2Bx%40y.desktop").as_deref(),
            Some("tool+x@y.desktop")
        );
        assert_eq!(decode_id("a%20b.desktop").as_deref(), Some("a b.desktop"));
        assert_eq!(
            decode_id("%C3%A9t%C3%A9%20x.desktop").as_deref(),
            Some("\u{e9}t\u{e9} x.desktop")
        );
        assert_eq!(decode_id("bad%FFbytes.desktop"), None);
        assert_eq!(decode_id("%zz.desktop"), None);
        assert_eq!(decode_id("%+1.desktop"), None);
        assert_eq!(decode_id("%2E%2E%2Fx.desktop"), None);
    }

    #[test]
    fn a_timeout_is_not_remembered_as_no_icon() {
        assert!(cacheable(&Lookup::NoIcon));
        assert!(cacheable(&Lookup::Png(vec![1])));
        assert!(!cacheable(&Lookup::TryAgain));
    }
}
