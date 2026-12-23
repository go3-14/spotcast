//! Running from an AppImage.
//!
//! The AppImage wrapper (`packaging/appimage/AppRun`) changes some environment variables, so
//! that its own libraries and programs are found. Before it changes one, it saves the user's
//! value as `SPOTCAST_APPIMAGE_ORIG_<NAME>`, or `SPOTCAST_APPIMAGE_UNSET_<NAME>=1` when the user
//! had none. Programs that Spotcast starts get the user's values back, so a program opened
//! from the launcher does not load the AppImage's libraries.
//!
//! The AppImage runtime sets `APPDIR`, `APPIMAGE`, `ARGV0` and `OWD` itself, before the
//! wrapper runs, so the user's values of those are not known. Programs started from an
//! AppImage do not get them at all.

use std::collections::BTreeMap;
use std::ffi::{OsStr, OsString};
use std::path::{Path, PathBuf};
use std::process::Command;

/// Variables the wrapper may change. Each one's user value is saved in a marker variable.
pub const MANAGED: &[&str] = &[
    "PATH",
    "LD_LIBRARY_PATH",
    "XDG_DATA_DIRS",
    "GDK_PIXBUF_MODULE_FILE",
    "GDK_PIXBUF_MODULEDIR",
    "GIO_MODULE_DIR",
    "GIO_EXTRA_MODULES",
    "GST_PLUGIN_SYSTEM_PATH",
    "GST_PLUGIN_SYSTEM_PATH_1_0",
    "GSETTINGS_SCHEMA_DIR",
    "GTK_PATH",
    "GTK_EXE_PREFIX",
    "GTK_DATA_PREFIX",
    "WEBKIT_EXEC_PATH",
    "PYTHONHOME",
    "PYTHONPATH",
    "PERLLIB",
];

/// Set by the AppImage runtime. Programs Spotcast starts do not get them.
pub const RUNTIME_VARS: &[&str] = &["APPDIR", "APPIMAGE", "ARGV0", "OWD"];

/// Prefix of the marker that holds the user's value of a managed variable.
pub const ORIG_PREFIX: &str = "SPOTCAST_APPIMAGE_ORIG_";
/// Prefix of the marker that says a managed variable had no value for the user.
pub const UNSET_PREFIX: &str = "SPOTCAST_APPIMAGE_UNSET_";

/// The changes that give a started program the user's environment back. Each entry sets the
/// variable to the value, or removes it when the value is `None`. Markers are always removed.
/// Empty when `vars` says we are not in an AppImage, so ordinary runs change nothing.
pub fn restores<I>(vars: I) -> Vec<(OsString, Option<OsString>)>
where
    I: IntoIterator<Item = (OsString, OsString)>,
{
    let now: BTreeMap<OsString, OsString> = vars.into_iter().collect();
    if !now.contains_key(OsStr::new("APPDIR")) {
        return Vec::new();
    }
    let mut changes = Vec::new();
    for name in MANAGED {
        let orig = OsString::from(format!("{ORIG_PREFIX}{name}"));
        let unset = OsString::from(format!("{UNSET_PREFIX}{name}"));
        if let Some(value) = now.get(&orig) {
            changes.push((OsString::from(name), Some(value.clone())));
        } else if now.contains_key(&unset) {
            changes.push((OsString::from(name), None));
        }
        for marker in [orig, unset] {
            if now.contains_key(&marker) {
                changes.push((marker, None));
            }
        }
    }
    for name in RUNTIME_VARS {
        if now.contains_key(OsStr::new(name)) {
            changes.push((OsString::from(name), None));
        }
    }
    changes
}

/// Gives `command` the user's environment, as `restores` says, when this process runs in an
/// AppImage. Call it after any changes of the caller, so these win for the managed names.
pub fn restore_env(command: &mut Command) {
    for (name, value) in restores(std::env::vars_os()) {
        match value {
            Some(value) => command.env(name, value),
            None => command.env_remove(name),
        };
    }
}

/// The AppImage file that runs this program, when it is running from one. It is trusted only
/// when `exe` lies inside `APPDIR` and `APPIMAGE` is an absolute path to a file. Anything else
/// returns `None`, so a stray `APPIMAGE` variable is never written into a service.
pub fn appimage_file(
    exe: &Path,
    appdir: Option<&OsStr>,
    appimage: Option<&OsStr>,
) -> Option<PathBuf> {
    let appdir = Path::new(appdir?);
    let appimage = Path::new(appimage?);
    if !appimage.is_absolute() || !exe.starts_with(appdir) || !appimage.is_file() {
        return None;
    }
    Some(appimage.to_path_buf())
}

/// The name of the AppImage file, for messages, such as `Spotcast-0.1.0-x86_64.AppImage`.
pub fn file_name(appimage: &Path) -> String {
    appimage
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_else(|| "the Spotcast AppImage".to_string())
}

/// How to start the engine, for a message to the user. Outside an AppImage it is `spotcastd`.
/// Inside one, `spotcastd` is not on the user's search path, so the AppImage file is named.
pub fn engine_hint(appimage: Option<&Path>) -> String {
    match appimage {
        Some(file) => format!("{} engine", file_name(file)),
        None => "spotcastd".to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn vars(list: &[(&str, &str)]) -> Vec<(OsString, OsString)> {
        list.iter()
            .map(|(k, v)| (OsString::from(k), OsString::from(v)))
            .collect()
    }

    fn change(list: &[(&str, Option<&str>)]) -> Vec<(OsString, Option<OsString>)> {
        list.iter()
            .map(|(k, v)| (OsString::from(k), v.map(OsString::from)))
            .collect()
    }

    #[test]
    fn outside_an_appimage_nothing_is_restored() {
        let env = vars(&[
            ("PATH", "/usr/bin"),
            ("SPOTCAST_APPIMAGE_ORIG_PATH", "/usr/bin"),
        ]);
        assert!(restores(env).is_empty());
    }

    #[test]
    fn a_saved_value_is_put_back_and_the_markers_are_removed() {
        let env = vars(&[
            ("APPDIR", "/tmp/.mount_x"),
            ("PATH", "/tmp/.mount_x/usr/bin:/usr/bin"),
            ("SPOTCAST_APPIMAGE_ORIG_PATH", "/home/u/bin:/usr/bin"),
        ]);
        assert_eq!(
            restores(env),
            change(&[
                ("PATH", Some("/home/u/bin:/usr/bin")),
                ("SPOTCAST_APPIMAGE_ORIG_PATH", None),
                ("APPDIR", None),
            ])
        );
    }

    #[test]
    fn a_value_that_was_empty_is_kept_empty() {
        let env = vars(&[
            ("APPDIR", "/tmp/.mount_x"),
            ("GTK_PATH", "/tmp/.mount_x/usr/lib/gtk"),
            ("SPOTCAST_APPIMAGE_ORIG_GTK_PATH", ""),
        ]);
        assert_eq!(
            restores(env),
            change(&[
                ("GTK_PATH", Some("")),
                ("SPOTCAST_APPIMAGE_ORIG_GTK_PATH", None),
                ("APPDIR", None),
            ])
        );
    }

    #[test]
    fn a_variable_the_user_did_not_have_is_removed() {
        let env = vars(&[
            ("APPDIR", "/tmp/.mount_x"),
            ("LD_LIBRARY_PATH", "/tmp/.mount_x/usr/lib"),
            ("SPOTCAST_APPIMAGE_UNSET_LD_LIBRARY_PATH", "1"),
        ]);
        assert_eq!(
            restores(env),
            change(&[
                ("LD_LIBRARY_PATH", None),
                ("SPOTCAST_APPIMAGE_UNSET_LD_LIBRARY_PATH", None),
                ("APPDIR", None),
            ])
        );
    }

    #[test]
    fn runtime_variables_are_removed_because_their_user_values_are_unknown() {
        let env = vars(&[
            ("APPDIR", "/tmp/.mount_x"),
            ("APPIMAGE", "/home/u/Spotcast.AppImage"),
            ("ARGV0", "spotcast"),
            ("OWD", "/home/u"),
        ]);
        assert_eq!(
            restores(env),
            change(&[
                ("APPDIR", None),
                ("APPIMAGE", None),
                ("ARGV0", None),
                ("OWD", None),
            ])
        );
    }

    #[test]
    fn an_appimage_file_is_trusted_only_when_the_program_is_inside_appdir() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("Spotcast.AppImage");
        std::fs::write(&file, b"x").unwrap();
        let appdir = dir.path().join("mount");
        let inside = appdir.join("usr/bin/spotcast");
        let outside = dir.path().join("bin/spotcast");
        let appdir_os = appdir.as_os_str();
        let file_os = file.as_os_str();

        assert_eq!(
            appimage_file(&inside, Some(appdir_os), Some(file_os)),
            Some(file.clone())
        );
        assert_eq!(
            appimage_file(&outside, Some(appdir_os), Some(file_os)),
            None
        );
        assert_eq!(appimage_file(&inside, None, Some(file_os)), None);
        assert_eq!(appimage_file(&inside, Some(appdir_os), None), None);
        assert_eq!(
            appimage_file(
                &inside,
                Some(appdir_os),
                Some(OsStr::new("relative.AppImage"))
            ),
            None
        );
        let missing = dir.path().join("gone.AppImage");
        assert_eq!(
            appimage_file(&inside, Some(appdir_os), Some(missing.as_os_str())),
            None
        );
    }

    /// The wrapper saves the same names, in the same order, so that no variable is missed.
    #[test]
    fn the_wrapper_saves_the_same_names_as_this_module() {
        let script = include_str!("../../../packaging/appimage/AppRun");
        let line = script
            .lines()
            .find(|line| line.starts_with("MANAGED="))
            .expect("AppRun has a MANAGED line");
        let names: Vec<&str> = line
            .trim_start_matches("MANAGED=\"")
            .trim_end_matches('"')
            .split_whitespace()
            .collect();
        assert_eq!(names, MANAGED);
    }

    #[test]
    fn the_engine_hint_names_the_appimage_when_there_is_one() {
        assert_eq!(engine_hint(None), "spotcastd");
        assert_eq!(
            engine_hint(Some(Path::new("/opt/apps/Spotcast-0.1.0-x86_64.AppImage"))),
            "Spotcast-0.1.0-x86_64.AppImage engine"
        );
    }
}
