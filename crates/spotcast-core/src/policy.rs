//! What the scanner skips, and which files may have their contents read.
//!
//! The checks are pure functions of names and paths. Only the marker check looks at disk.

use std::path::{Component, Path};

/// Folders that hold keys or passwords. Skipped wherever they are.
const KEY_NAMES: &[&str] = &[
    ".ssh",
    ".gnupg",
    ".aws",
    ".azure",
    ".kube",
    ".docker",
    ".password-store",
    ".pki",
    ".mozilla",
    ".thunderbird",
];

/// Browser profiles and keyrings. Skipped only inside a dot folder or AppData, where
/// they are real profile data. A source folder with the same name is indexed.
const PROFILE_NAMES: &[&str] = &[
    "google-chrome",
    "chromium",
    "BraveSoftware",
    "microsoft-edge",
    "vivaldi",
    "keyrings",
    "kwalletd",
];

/// Version control folders. They are skipped, but they do not make a path sensitive.
const VERSION_CONTROL_NAMES: &[&str] = &[".git", ".hg", ".svn"];

/// Dependency, cache and system folders, recognised by name.
const DEPENDENCY_NAMES: &[&str] = &[
    "node_modules",
    "bower_components",
    "__pycache__",
    "site-packages",
    "lost+found",
    "$RECYCLE.BIN",
    "System Volume Information",
    "AppData",
];

/// Dependency folders recognised by their last two names, such as Android/Sdk.
const DEPENDENCY_ENDINGS: &[(&str, &str)] = &[("Android", "Sdk"), ("go", "pkg")];

/// Files that mark a folder as a cache, virtual environment or SDK.
const MARKER_FILES: &[&str] = &["CACHEDIR.TAG", "pyvenv.cfg", "bin/internal/engine.version"];
const MARKER_DIRS: &[&str] = &["conda-meta"];

const SECRET_EXTENSIONS: &[&str] = &[
    "pem", "key", "p12", "pfx", "p8", "der", "kdbx", "kdb", "jks", "keystore", "ppk", "gpg", "asc",
    "ovpn",
];
/// Lower-case name prefixes. ".env" also covers ".env.local" and the bare ".env".
const SECRET_PREFIXES: &[&str] = &["id_rsa", "id_dsa", "id_ecdsa", "id_ed25519", ".env"];
const SECRET_SUFFIXES: &[&str] = &[".env"];
/// Lower-case whole names.
const SECRET_NAMES: &[&str] = &[
    "credentials",
    "credentials.json",
    "secrets.json",
    "secrets.yaml",
    "secrets.yml",
    "secrets.toml",
    ".netrc",
    ".npmrc",
    ".pypirc",
    ".pgpass",
    ".git-credentials",
];

/// True if the scanner must not open this folder. It is checked by the folder's own name
/// (and the names above it where that matters), so a folder under a skipped name is
/// never reached.
pub fn skip_folder(path: &Path) -> bool {
    let names = normal_names(path);
    let Some(last_index) = names.len().checked_sub(1) else {
        return false;
    };
    let last = names[last_index];
    if contains(KEY_NAMES, last)
        || contains(VERSION_CONTROL_NAMES, last)
        || contains(DEPENDENCY_NAMES, last)
        || is_profile_folder(&names, last_index)
        || is_home_snap(&names)
    {
        return true;
    }
    if last_index >= 1 {
        let previous = names[last_index - 1];
        if DEPENDENCY_ENDINGS.iter().any(|(first, second)| {
            previous.eq_ignore_ascii_case(first) && last.eq_ignore_ascii_case(second)
        }) {
            return true;
        }
    }
    has_marker(path)
}

/// True if any part of the path is a folder that holds keys or browser data.
pub fn is_sensitive_path(path: &Path) -> bool {
    let names = normal_names(path);
    (0..names.len()).any(|i| contains(KEY_NAMES, names[i]) || is_profile_folder(&names, i))
}

/// False for files whose contents must never be read, judged by name alone.
pub fn may_read_contents(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    let extension = lower.rsplit_once('.').map(|(_, ext)| ext);
    let secret_extension = extension.is_some_and(|ext| SECRET_EXTENSIONS.contains(&ext));
    let secret_prefix = SECRET_PREFIXES.iter().any(|p| lower.starts_with(p));
    let secret_suffix = SECRET_SUFFIXES.iter().any(|s| lower.ends_with(s));
    let secret_name = SECRET_NAMES.contains(&lower.as_str());
    !(secret_extension || secret_prefix || secret_suffix || secret_name)
}

/// A browser or keyring name counts only when a folder above it is a dot folder or AppData.
fn is_profile_folder(names: &[&str], index: usize) -> bool {
    contains(PROFILE_NAMES, names[index])
        && names[..index]
            .iter()
            .any(|above| above.starts_with('.') || above.eq_ignore_ascii_case("AppData"))
}

/// /home/<user>/snap or /root/snap: a snap folder directly inside a home folder.
fn is_home_snap(names: &[&str]) -> bool {
    match names {
        [home, _user, snap] => {
            home.eq_ignore_ascii_case("home") && snap.eq_ignore_ascii_case("snap")
        }
        [root, snap] => root.eq_ignore_ascii_case("root") && snap.eq_ignore_ascii_case("snap"),
        _ => false,
    }
}

fn has_marker(path: &Path) -> bool {
    MARKER_FILES.iter().any(|m| path.join(m).is_file())
        || MARKER_DIRS.iter().any(|d| path.join(d).is_dir())
}

/// The normal parts of a path. A part that is not valid Unicode becomes an empty name,
/// which matches nothing.
fn normal_names(path: &Path) -> Vec<&str> {
    path.components()
        .filter_map(|part| match part {
            Component::Normal(name) => Some(name.to_str().unwrap_or("")),
            _ => None,
        })
        .collect()
}

fn contains(list: &[&str], name: &str) -> bool {
    list.iter().any(|item| item.eq_ignore_ascii_case(name))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn skips_key_and_dependency_names_at_any_depth() {
        for path in [
            "/work/.ssh",
            "/work/a/b/.GnuPG",
            "/work/.git",
            "/work/project/node_modules",
            "/work/__pycache__",
            "/work/$RECYCLE.BIN",
            "/work/AppData",
        ] {
            assert!(skip_folder(Path::new(path)), "{path}");
        }
    }

    #[test]
    fn keeps_ordinary_folders_and_names_inside_them() {
        for path in ["/work/src", "/work/notes", "/work/.ssh-notes"] {
            assert!(!skip_folder(Path::new(path)), "{path}");
        }
        // Only the folder's own name counts, so a child of a skipped name is not skipped.
        assert!(!skip_folder(Path::new("/work/node_modules/left-pad")));
    }

    #[test]
    fn browser_and_keyring_names_count_only_inside_a_dot_folder_or_appdata() {
        for path in [
            "/home/u/.config/chromium",
            "/home/u/.local/share/keyrings",
            "/home/u/AppData/Local/BraveSoftware",
            "/home/u/.mozilla/x/vivaldi",
        ] {
            assert!(skip_folder(Path::new(path)), "{path}");
        }
        for path in [
            "/work/projects/chromium",
            "/work/keyrings",
            "/home/u/projects/google-chrome",
        ] {
            assert!(!skip_folder(Path::new(path)), "{path}");
        }
    }

    #[test]
    fn snap_counts_only_directly_inside_a_home_folder() {
        for path in ["/home/u/snap", "/root/snap"] {
            assert!(skip_folder(Path::new(path)), "{path}");
        }
        for path in [
            "/home/u/projects/snap",
            "/work/snap",
            "/srv/snap",
            "/home/snap/x/snap",
        ] {
            assert!(!skip_folder(Path::new(path)), "{path}");
        }
    }

    #[test]
    fn skips_two_part_endings() {
        assert!(skip_folder(Path::new("/opt/Android/Sdk")));
        assert!(skip_folder(Path::new("/home/x/go/pkg")));
        assert!(!skip_folder(Path::new("/opt/Android")));
        assert!(!skip_folder(Path::new("/home/x/go/pkgs")));
    }

    #[test]
    fn skips_folders_with_markers() {
        let dir = tempfile::tempdir().unwrap();
        let plain = dir.path().join("plain");
        fs::create_dir(&plain).unwrap();
        assert!(!skip_folder(&plain));

        for (name, marker_dir) in [("cache", false), ("venv", false), ("conda", true)] {
            let folder = dir.path().join(name);
            fs::create_dir(&folder).unwrap();
            if marker_dir {
                fs::create_dir(folder.join("conda-meta")).unwrap();
            } else if name == "cache" {
                fs::write(folder.join("CACHEDIR.TAG"), b"Signature").unwrap();
            } else {
                fs::write(folder.join("pyvenv.cfg"), b"home = x").unwrap();
            }
            assert!(skip_folder(&folder), "{name}");
        }

        let flutter = dir.path().join("flutter");
        fs::create_dir_all(flutter.join("bin/internal")).unwrap();
        fs::write(flutter.join("bin/internal/engine.version"), b"abc").unwrap();
        assert!(skip_folder(&flutter));
    }

    #[test]
    fn sensitive_paths_name_keys_and_browsers_but_not_version_control() {
        assert!(is_sensitive_path(Path::new("/home/u/.ssh")));
        assert!(is_sensitive_path(Path::new("/home/u/.config/Chromium/x")));
        assert!(is_sensitive_path(Path::new("/home/u/.GNUPG")));
        assert!(is_sensitive_path(Path::new(
            "/home/u/AppData/Local/vivaldi"
        )));
        assert!(!is_sensitive_path(Path::new("/home/u/.git/x")));
        assert!(!is_sensitive_path(Path::new("/home/u/projects/notes")));
        // The same browser name, with no dot folder or AppData above it, is a source folder.
        assert!(!is_sensitive_path(Path::new("/home/u/projects/chromium")));
    }

    #[test]
    fn secret_names_are_not_read() {
        for name in [
            "server.pem",
            "KEY.PEM",
            "wallet.kdbx",
            "id_rsa",
            "id_ed25519.bak",
            ".env",
            ".env.local",
            "prod.env",
            "credentials",
            "Credentials.JSON",
            "secrets.yaml",
            ".netrc",
            ".git-credentials",
            "vpn.ovpn",
        ] {
            assert!(!may_read_contents(name), "{name}");
        }
    }

    #[test]
    fn ordinary_names_are_read() {
        for name in [
            "notes.txt",
            "main.rs",
            "environment.md",
            "id_notes.txt",
            "keys.json",
        ] {
            assert!(may_read_contents(name), "{name}");
        }
    }
}
