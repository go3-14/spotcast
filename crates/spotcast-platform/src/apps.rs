//! Installed desktop applications, read from freedesktop `.desktop` files.
//!
//! Follows the Desktop Entry specification closely enough for a launcher: the user's
//! folder is read before the system ones, the first file for an id decides, and the
//! entries that should not be shown are left out. Nothing here runs a program. A
//! command is split into arguments, and no shell is ever involved.
//!
//! Only Unix has desktop entries. On other systems the list is empty and launching
//! reports that it is unsupported, see issue #39.

// The parsing code is shared with tests on every system, but only Unix calls it from
// `list` and `command`.
#![cfg_attr(not(unix), allow(dead_code))]

use std::collections::{HashMap, HashSet};
use std::ffi::OsString;
use std::fmt;
use std::fs;
use std::path::{Path, PathBuf};

/// Files over this size are skipped. A real entry is a few kilobytes.
const MAX_FILE_BYTES: u64 = 256 * 1024;
/// How deep the folders below each applications folder are read. Stops symlink loops.
const MAX_DEPTH: usize = 8;

/// An application that can be shown and launched. Strings are localised when a
/// translation exists for the user's language.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct App {
    /// The desktop file's name relative to its `applications` folder, with folders
    /// joined by `-`. For example `kde-foo.desktop`.
    pub id: String,
    pub name: String,
    pub generic_name: Option<String>,
    pub comment: Option<String>,
    pub keywords: Vec<String>,
    pub icon: Option<String>,
}

/// What to run for an application.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LaunchCommand {
    /// The program and its arguments. Run them directly, never through a shell.
    pub argv: Vec<OsString>,
    pub working_dir: Option<PathBuf>,
    /// True if the program needs a terminal to run in.
    pub terminal: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AppError {
    /// The id is not one of the applications shown now. Reload the list.
    NotFound,
    /// The entry cannot be run. The text says why.
    Invalid(String),
    /// This system has no desktop entries.
    Unsupported,
}

impl fmt::Display for AppError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            AppError::NotFound => write!(
                f,
                "that application is not installed any more; refresh the list and try again"
            ),
            AppError::Invalid(why) => write!(f, "the application cannot be started: {why}"),
            AppError::Unsupported => write!(
                f,
                "starting applications is not supported on this system yet"
            ),
        }
    }
}

impl std::error::Error for AppError {}

/// Where to look, and what the user's session is like. Tests build this by hand.
#[derive(Debug, Clone, Default)]
pub(crate) struct Env {
    /// The `applications` folders, the user's first.
    pub dirs: Vec<PathBuf>,
    /// The desktops of the session, from `XDG_CURRENT_DESKTOP`.
    pub desktops: Vec<String>,
    /// The first set of `LC_ALL`, `LC_MESSAGES` and `LANG`, unparsed.
    pub locale: Option<String>,
    /// The folders of `PATH`, used to check `TryExec`.
    pub path: Vec<PathBuf>,
}

impl Env {
    /// The environment of the running user.
    #[cfg(unix)]
    pub(crate) fn system() -> Env {
        let var = |name: &str| std::env::var(name).ok().filter(|v| !v.is_empty());
        let mut dirs = Vec::new();
        let data_home = var("XDG_DATA_HOME")
            .map(PathBuf::from)
            .or_else(|| var("HOME").map(|home| PathBuf::from(home).join(".local").join("share")));
        dirs.extend(data_home.map(|p| p.join("applications")));
        let data_dirs =
            var("XDG_DATA_DIRS").unwrap_or_else(|| "/usr/local/share:/usr/share".into());
        dirs.extend(
            data_dirs
                .split(':')
                .filter(|d| !d.is_empty())
                .map(|d| Path::new(d).join("applications")),
        );
        let desktops = var("XDG_CURRENT_DESKTOP")
            .map(|v| {
                v.split(':')
                    .filter(|d| !d.is_empty())
                    .map(str::to_string)
                    .collect()
            })
            .unwrap_or_default();
        let locale = ["LC_ALL", "LC_MESSAGES", "LANG"]
            .iter()
            .find_map(|v| var(v));
        let path = std::env::split_paths(&std::env::var_os("PATH").unwrap_or_default()).collect();
        Env {
            dirs,
            desktops,
            locale,
            path,
        }
    }
}

/// The applications the user can start, sorted by id. Empty on systems without desktop
/// entries. Problems with single files are skipped, never reported as an error.
pub fn list() -> Vec<App> {
    #[cfg(unix)]
    {
        scan(&Env::system())
            .into_iter()
            .map(|entry| entry.app)
            .collect()
    }
    #[cfg(not(unix))]
    {
        Vec::new()
    }
}

/// Whether `id` has the shape of an application id: the name of one desktop file, with no
/// folders, no control characters and the `.desktop` ending. Anything else is refused
/// before the list is read, both when starting an app and when fetching its icon.
pub fn plain_id(id: &str) -> bool {
    id.len() > ".desktop".len()
        && id.ends_with(".desktop")
        && !id.starts_with('.')
        && !id.chars().any(|c| c == '/' || c == '\\' || c.is_control())
}

/// The command that starts the application `id`. The id must be one `list` returns; any
/// other id, including one with a path in it, is `NotFound`.
pub fn command(id: &str) -> Result<LaunchCommand, AppError> {
    #[cfg(unix)]
    {
        command_in(&Env::system(), id)
    }
    #[cfg(not(unix))]
    {
        let _ = id;
        Err(AppError::Unsupported)
    }
}

/// `command` with the environment given, so tests can use their own folders.
pub(crate) fn command_in(env: &Env, id: &str) -> Result<LaunchCommand, AppError> {
    let entry = scan(env)
        .into_iter()
        .find(|e| e.app.id == id)
        .ok_or(AppError::NotFound)?;
    build_command(&entry)
}

/// A shown application with what is needed to start it.
#[derive(Debug, Clone)]
pub(crate) struct Entry {
    pub app: App,
    /// The desktop file itself, for `%k`.
    pub path: PathBuf,
    pub exec: String,
    pub working_dir: Option<String>,
    pub terminal: bool,
}

/// Every application shown in `env`, sorted by id. The first file for each id decides,
/// even if it is hidden: later files with the same id are then ignored.
pub(crate) fn scan(env: &Env) -> Vec<Entry> {
    let mut seen: HashSet<String> = HashSet::new();
    let mut out = Vec::new();
    for dir in &env.dirs {
        let mut found = Vec::new();
        walk(dir, "", 0, &mut found);
        for (id, path) in found {
            if seen.contains(&id) {
                continue;
            }
            // An unreadable or unusable file is skipped, so it does not hide a later one.
            let Some(text) = read_entry(&path) else {
                continue;
            };
            seen.insert(id.clone());
            if let Some(entry) = parse(env, &id, &path, &text) {
                out.push(entry);
            }
        }
    }
    out.sort_by(|a, b| a.app.id.cmp(&b.app.id));
    out
}

/// Collects `(id, path)` for every `.desktop` file below `dir`, in name order.
fn walk(dir: &Path, prefix: &str, depth: usize, out: &mut Vec<(String, PathBuf)>) {
    let Ok(read) = fs::read_dir(dir) else {
        return;
    };
    let mut names: Vec<PathBuf> = read.flatten().map(|e| e.path()).collect();
    names.sort();
    for path in names {
        let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        // `metadata` follows links, so a link to a folder is read too.
        let Ok(meta) = fs::metadata(&path) else {
            continue;
        };
        if meta.is_dir() {
            if depth + 1 < MAX_DEPTH {
                walk(&path, &format!("{prefix}{name}-"), depth + 1, out);
            }
        } else if meta.is_file() && name.ends_with(".desktop") {
            out.push((format!("{prefix}{name}"), path));
        }
    }
}

/// The text of a desktop file, or None if it is too big, cannot be read or is not UTF-8.
fn read_entry(path: &Path) -> Option<String> {
    let meta = fs::metadata(path).ok()?;
    if meta.len() > MAX_FILE_BYTES {
        return None;
    }
    String::from_utf8(fs::read(path).ok()?).ok()
}

/// The `[Desktop Entry]` group as key and value pairs. Keys keep their locale, such as
/// `Name[de]`. A key that appears twice keeps its first value.
fn main_group(text: &str) -> HashMap<String, String> {
    let mut map = HashMap::new();
    let mut in_main = false;
    let mut seen_main = false;
    for raw in text.lines() {
        let line = raw.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        if let Some(header) = line.strip_prefix('[') {
            // Only the first `[Desktop Entry]` group counts. Actions and others are ignored.
            in_main = !seen_main && header.trim_end_matches(']') == "Desktop Entry";
            seen_main |= in_main;
            continue;
        }
        if !in_main {
            continue;
        }
        if let Some((key, value)) = line.split_once('=') {
            map.entry(key.trim().to_string())
                .or_insert_with(|| value.trim().to_string());
        }
    }
    map
}

/// The language suffixes to try, in the order of the specification:
/// `lang_COUNTRY@MOD`, `lang_COUNTRY`, `lang@MOD`, `lang`. Encodings are dropped.
pub(crate) fn locale_candidates(locale: Option<&str>) -> Vec<String> {
    let Some(locale) = locale else {
        return Vec::new();
    };
    let (base, modifier) = match locale.split_once('@') {
        Some((base, modifier)) if !modifier.is_empty() => (base, Some(modifier)),
        Some((base, _)) => (base, None),
        None => (locale, None),
    };
    let base = base.split('.').next().unwrap_or("");
    let (lang, country) = match base.split_once('_') {
        Some((lang, country)) if !country.is_empty() => (lang, Some(country)),
        _ => (base, None),
    };
    if lang.is_empty() {
        return Vec::new();
    }
    let mut out = Vec::new();
    if let (Some(country), Some(modifier)) = (country, modifier) {
        out.push(format!("{lang}_{country}@{modifier}"));
    }
    if let Some(country) = country {
        out.push(format!("{lang}_{country}"));
    }
    if let Some(modifier) = modifier {
        out.push(format!("{lang}@{modifier}"));
    }
    out.push(lang.to_string());
    out
}

/// A key's value in the user's language, or the plain value if none is translated.
fn localized<'a>(
    group: &'a HashMap<String, String>,
    key: &str,
    candidates: &[String],
) -> Option<&'a String> {
    candidates
        .iter()
        .find_map(|c| group.get(&format!("{key}[{c}]")))
        .or_else(|| group.get(key))
}

/// Turns one file into an entry, or None if it should not be shown.
fn parse(env: &Env, id: &str, path: &Path, text: &str) -> Option<Entry> {
    let group = main_group(text);
    let candidates = locale_candidates(env.locale.as_deref());
    let flag = |key: &str| group.get(key).is_some_and(|v| v == "true");

    if group.get("Type").map(String::as_str) != Some("Application") {
        return None;
    }
    if flag("NoDisplay") || flag("Hidden") {
        return None;
    }
    if !group.contains_key("Name") {
        return None;
    }
    // The Exec value is a string, so its escapes are undone first. The quoting rules
    // are then applied to the result, in `split_exec`.
    let exec = unescape(group.get("Exec").filter(|e| !e.is_empty())?);
    if !shown_in_desktop(&group, &env.desktops) {
        return None;
    }
    if let Some(try_exec) = group.get("TryExec").filter(|t| !t.is_empty())
        && !executable_found(&env.path, try_exec)
    {
        return None;
    }
    let name = unescape(localized(&group, "Name", &candidates)?);
    let app = App {
        id: id.to_string(),
        name,
        generic_name: localized(&group, "GenericName", &candidates).map(|v| unescape(v)),
        comment: localized(&group, "Comment", &candidates).map(|v| unescape(v)),
        keywords: localized(&group, "Keywords", &candidates)
            .map(|v| split_list(v))
            .unwrap_or_default(),
        icon: group.get("Icon").map(|v| unescape(v)),
    };
    Some(Entry {
        app,
        path: path.to_path_buf(),
        exec,
        working_dir: group
            .get("Path")
            .map(|v| unescape(v))
            .filter(|v| !v.is_empty()),
        terminal: flag("Terminal"),
    })
}

/// False if `OnlyShowIn` leaves the session out, or `NotShowIn` names it.
fn shown_in_desktop(group: &HashMap<String, String>, desktops: &[String]) -> bool {
    let named = |key: &str| group.get(key).map(|v| split_list(v)).unwrap_or_default();
    let only = named("OnlyShowIn");
    if !only.is_empty() && !desktops.iter().any(|d| only.contains(d)) {
        return false;
    }
    let not = named("NotShowIn");
    !desktops.iter().any(|d| not.contains(d))
}

/// True if `value` names an executable: an absolute path, or a program in `PATH`.
fn executable_found(path: &[PathBuf], value: &str) -> bool {
    let value = unescape(value);
    let candidate = Path::new(&value);
    if candidate.is_absolute() {
        return is_executable(candidate);
    }
    path.iter().any(|dir| is_executable(&dir.join(&value)))
}

#[cfg(unix)]
fn is_executable(path: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    fs::metadata(path).is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
}

#[cfg(not(unix))]
fn is_executable(_path: &Path) -> bool {
    false
}

/// Undoes the string escapes of the specification: `\s`, `\n`, `\t`, `\r` and `\\`.
/// Any other backslash is kept as it is.
pub(crate) fn unescape(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    let mut chars = value.chars();
    while let Some(c) = chars.next() {
        if c != '\\' {
            out.push(c);
            continue;
        }
        match chars.clone().next() {
            Some(next @ ('s' | 'n' | 't' | 'r' | '\\')) => {
                chars.next();
                out.push(match next {
                    's' => ' ',
                    'n' => '\n',
                    't' => '\t',
                    'r' => '\r',
                    _ => '\\',
                });
            }
            _ => out.push('\\'),
        }
    }
    out
}

/// Splits a list value at `;`. `\;` is a literal semicolon, and the string escapes apply
/// to each item. Empty items are dropped, so a trailing `;` is fine.
pub(crate) fn split_list(value: &str) -> Vec<String> {
    let mut items = Vec::new();
    let mut current = String::new();
    let mut chars = value.chars();
    while let Some(c) = chars.next() {
        match c {
            '\\' => match chars.next() {
                Some(';') => current.push(';'),
                Some(other) => {
                    current.push('\\');
                    current.push(other);
                }
                None => current.push('\\'),
            },
            ';' => items.push(std::mem::take(&mut current)),
            other => current.push(other),
        }
    }
    items.push(current);
    items
        .iter()
        .map(|item| unescape(item))
        .filter(|item| !item.is_empty())
        .collect()
}

/// Splits `Exec` into arguments, and fills in its field codes.
pub(crate) fn build_command(entry: &Entry) -> Result<LaunchCommand, AppError> {
    let words = split_exec(&entry.exec)?;
    let mut argv: Vec<OsString> = Vec::new();
    for word in words {
        // `%i` on its own becomes two arguments, or none when there is no icon.
        if word == "%i" {
            if let Some(icon) = &entry.app.icon {
                argv.push("--icon".into());
                argv.push(icon.clone().into());
            }
            continue;
        }
        let expanded = expand_codes(&word, entry);
        // An empty word such as `""` is kept. A word that only had field codes is dropped.
        if !expanded.is_empty() || word.is_empty() {
            argv.push(expanded.into());
        }
    }
    if argv.is_empty() {
        return Err(AppError::Invalid("its Exec line is empty".into()));
    }
    Ok(LaunchCommand {
        argv,
        working_dir: entry.working_dir.as_ref().map(PathBuf::from),
        terminal: entry.terminal,
    })
}

/// Splits an Exec value into words. Whitespace separates words unless it is inside double
/// quotes. Inside quotes, `\"`, `` \` ``, `\$` and `\\` stand for the character after the
/// backslash.
pub(crate) fn split_exec(exec: &str) -> Result<Vec<String>, AppError> {
    let mut words = Vec::new();
    let mut word = String::new();
    let mut in_word = false;
    let mut quoted = false;
    let mut chars = exec.chars();
    while let Some(c) = chars.next() {
        match c {
            '"' => {
                quoted = !quoted;
                in_word = true;
            }
            '\\' if quoted => {
                in_word = true;
                match chars.clone().next() {
                    Some(next @ ('"' | '`' | '$' | '\\')) => {
                        chars.next();
                        word.push(next);
                    }
                    _ => word.push('\\'),
                }
            }
            c if c.is_whitespace() && !quoted => {
                if in_word {
                    words.push(std::mem::take(&mut word));
                    in_word = false;
                }
            }
            other => {
                word.push(other);
                in_word = true;
            }
        }
    }
    if quoted {
        return Err(AppError::Invalid(
            "its Exec line has a quote that is never closed".into(),
        ));
    }
    if in_word {
        words.push(word);
    }
    if words.is_empty() {
        return Err(AppError::Invalid("its Exec line is empty".into()));
    }
    Ok(words)
}

/// Replaces the field codes of one word. `%%` is `%`. File and URL codes, and the
/// deprecated ones, are removed. `%c` is the name, and `%k` the desktop file's path.
fn expand_codes(word: &str, entry: &Entry) -> String {
    let mut out = String::with_capacity(word.len());
    let mut chars = word.chars();
    while let Some(c) = chars.next() {
        if c != '%' {
            out.push(c);
            continue;
        }
        match chars.next() {
            Some('%') => out.push('%'),
            Some('c') => out.push_str(&entry.app.name),
            Some('k') => out.push_str(&entry.path.to_string_lossy()),
            Some('i') => {
                if let Some(icon) = &entry.app.icon {
                    out.push_str("--icon ");
                    out.push_str(icon);
                }
            }
            // File and URL codes have no files to fill them, and the others are deprecated.
            Some('f' | 'F' | 'u' | 'U' | 'd' | 'D' | 'n' | 'N' | 'v' | 'm') => {}
            Some(_) | None => {}
        }
    }
    out
}

#[cfg(test)]
mod tests;
