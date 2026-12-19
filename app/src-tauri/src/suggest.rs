//! The folders the welcome suggests: the usual places in the home folder, and home itself,
//! only those that exist. Read from the home folder the platform reports, so the page needs no
//! native dialog (a dialog would take the focus and hide the launcher).

use std::path::Path;

use serde::Serialize;
use spotcast_platform::paths;

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct CommonFolder {
    /// A name for the page to show. Home is named "Home".
    pub name: &'static str,
    pub path: String,
}

/// The usual folders, in the order they are suggested. Home comes after them.
const USUAL: [&str; 4] = ["Documents", "Pictures", "Downloads", "Desktop"];

/// The folders of `home` that exist, the usual ones first, then home itself.
pub fn existing(home: &Path) -> Vec<CommonFolder> {
    let mut found = Vec::new();
    for name in USUAL {
        let path = home.join(name);
        if path.is_dir() {
            found.push(CommonFolder {
                name,
                path: path.to_string_lossy().into_owned(),
            });
        }
    }
    if home.is_dir() {
        found.push(CommonFolder {
            name: "Home",
            path: home.to_string_lossy().into_owned(),
        });
    }
    found
}

/// The suggestions for this user. Empty when the home folder cannot be found.
#[tauri::command]
pub fn common_folders() -> Vec<CommonFolder> {
    paths::home_dir()
        .map(|home| existing(&home))
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_folders_that_exist_are_suggested_in_order_with_home_last() {
        let home = tempfile::tempdir().unwrap();
        std::fs::create_dir(home.path().join("Desktop")).unwrap();
        std::fs::create_dir(home.path().join("Documents")).unwrap();
        let found = existing(home.path());
        let names: Vec<&str> = found.iter().map(|f| f.name).collect();
        assert_eq!(names, ["Documents", "Desktop", "Home"]);
        assert_eq!(
            found[0].path,
            home.path().join("Documents").to_string_lossy()
        );
        assert_eq!(found[2].path, home.path().to_string_lossy());
    }

    #[test]
    fn a_missing_home_suggests_nothing() {
        let home = tempfile::tempdir().unwrap();
        let gone = home.path().join("gone");
        assert!(existing(&gone).is_empty());
    }
}
