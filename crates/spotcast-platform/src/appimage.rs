//! Running from an AppImage.
//!
//! The AppImage ships no libraries and changes no environment variable: `AppRun` only picks the
//! program and starts it. So a program that Spotcast starts needs nothing back. The runtime
//! does set a few variables for the AppImage itself (`APPDIR`, `APPIMAGE`, `ARGV0`, `OWD`,
//! `APPIMAGE_EXTRACT_AND_RUN`). Programs that our own program starts from an AppImage do not get
//! them, because they would then think they are inside the AppImage.

use std::ffi::OsStr;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

/// Set by the AppImage runtime. Removed for programs started from inside an AppImage.
pub const RUNTIME_VARS: &[&str] = &[
    "APPDIR",
    "APPIMAGE",
    "ARGV0",
    "OWD",
    "APPIMAGE_EXTRACT_AND_RUN",
];

/// Whether `exe` is a program inside the AppImage mounted at `appdir`. Both paths are resolved
/// first, so a link to the folder, or a temporary folder behind a link, still matches.
/// Anything that cannot be resolved is not inside an AppImage.
pub fn in_appimage(exe: &Path, appdir: Option<&OsStr>) -> bool {
    let Some(appdir) = appdir else {
        return false;
    };
    match (fs::canonicalize(exe), fs::canonicalize(appdir)) {
        (Ok(exe), Ok(appdir)) => exe.starts_with(appdir),
        _ => false,
    }
}

/// Removes the runtime's variables from `command`, when this process runs inside an AppImage.
/// Outside one, nothing changes.
pub fn restore_env(command: &mut Command) {
    let exe = std::env::current_exe().unwrap_or_default();
    if in_appimage(&exe, std::env::var_os("APPDIR").as_deref()) {
        for name in RUNTIME_VARS {
            command.env_remove(name);
        }
    }
}

/// The AppImage file that runs this program, when it is running from one. It is trusted only
/// when `exe` lies inside `APPDIR`, and `APPIMAGE` is an absolute path to a file. Both folders
/// are resolved first. Anything else returns `None`, so a stray `APPIMAGE` variable is never
/// written into a service.
pub fn appimage_file(
    exe: &Path,
    appdir: Option<&OsStr>,
    appimage: Option<&OsStr>,
) -> Option<PathBuf> {
    let appimage = Path::new(appimage?);
    if !appimage.is_absolute() || !in_appimage(exe, appdir) || !appimage.is_file() {
        return None;
    }
    fs::canonicalize(appimage)
        .ok()
        .or_else(|| Some(appimage.to_path_buf()))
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

/// The command line's name, for a message that also has [`engine_hint`]: `spotcast`, or inside an
/// AppImage the name of its file, so that both commands in the message work without the links.
pub fn command_hint(appimage: Option<&Path>) -> String {
    match appimage {
        Some(file) => file_name(file),
        None => "spotcast".to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn both_hints_name_the_appimage_file_inside_one() {
        let file = Path::new("/apps/Spotcast.AppImage");
        assert_eq!(engine_hint(Some(file)), "Spotcast.AppImage engine");
        assert_eq!(command_hint(Some(file)), "Spotcast.AppImage");
        assert_eq!(engine_hint(None), "spotcastd");
        assert_eq!(command_hint(None), "spotcast");
    }

    #[test]
    fn a_program_inside_appdir_is_in_the_appimage() {
        let dir = tempfile::tempdir().unwrap();
        let appdir = dir.path().join("mount");
        let exe = appdir.join("usr/bin/spotcast");
        fs::create_dir_all(exe.parent().unwrap()).unwrap();
        fs::write(&exe, b"x").unwrap();
        assert!(in_appimage(&exe, Some(appdir.as_os_str())));
        assert!(!in_appimage(&exe, None));
        assert!(!in_appimage(
            &dir.path().join("bin/spotcast"),
            Some(appdir.as_os_str())
        ));
    }

    #[cfg(unix)]
    #[test]
    fn a_link_to_the_appdir_still_matches() {
        let dir = tempfile::tempdir().unwrap();
        let real = dir.path().join("real");
        let exe = real.join("usr/bin/spotcast");
        fs::create_dir_all(exe.parent().unwrap()).unwrap();
        fs::write(&exe, b"x").unwrap();
        let link = dir.path().join("linked");
        std::os::unix::fs::symlink(&real, &link).unwrap();
        // The program path is seen through the link, the AppDir is the real folder.
        assert!(in_appimage(
            &link.join("usr/bin/spotcast"),
            Some(real.as_os_str())
        ));
        // And the other way round.
        assert!(in_appimage(&exe, Some(link.as_os_str())));
    }

    #[test]
    fn a_missing_program_or_folder_is_not_in_an_appimage() {
        let dir = tempfile::tempdir().unwrap();
        let gone = dir.path().join("gone");
        assert!(!in_appimage(
            &gone.join("spotcast"),
            Some(dir.path().as_os_str())
        ));
        assert!(!in_appimage(
            &dir.path().join("spotcast"),
            Some(gone.as_os_str())
        ));
    }

    #[test]
    fn an_appimage_file_is_trusted_only_when_the_program_is_inside_appdir() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("Spotcast.AppImage");
        fs::write(&file, b"x").unwrap();
        let appdir = dir.path().join("mount");
        let inside = appdir.join("usr/bin/spotcast");
        fs::create_dir_all(inside.parent().unwrap()).unwrap();
        fs::write(&inside, b"x").unwrap();
        let outside = dir.path().join("bin/spotcast");
        let appdir_os = appdir.as_os_str();
        let file_os = file.as_os_str();

        let found = appimage_file(&inside, Some(appdir_os), Some(file_os)).unwrap();
        assert_eq!(found, fs::canonicalize(&file).unwrap());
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

    #[cfg(unix)]
    #[test]
    fn a_temporary_mount_behind_a_link_gives_the_file_through_the_link() {
        let dir = tempfile::tempdir().unwrap();
        let real_tmp = dir.path().join("realtmp");
        let tmp_link = dir.path().join("tmplink");
        fs::create_dir_all(&real_tmp).unwrap();
        std::os::unix::fs::symlink(&real_tmp, &tmp_link).unwrap();
        let mount = real_tmp.join(".mount_Spotcast");
        let exe = mount.join("usr/bin/spotcast");
        fs::create_dir_all(exe.parent().unwrap()).unwrap();
        fs::write(&exe, b"x").unwrap();
        let file = dir.path().join("Spotcast.AppImage");
        fs::write(&file, b"x").unwrap();
        let appdir = tmp_link.join(".mount_Spotcast");
        let found = appimage_file(&exe, Some(appdir.as_os_str()), Some(file.as_os_str()));
        assert_eq!(found, Some(fs::canonicalize(&file).unwrap()));
    }

    #[test]
    fn the_engine_hint_names_the_appimage_when_there_is_one() {
        assert_eq!(engine_hint(None), "spotcastd");
        assert_eq!(
            engine_hint(Some(Path::new("/opt/apps/Spotcast-0.1.0-x86_64.AppImage"))),
            "Spotcast-0.1.0-x86_64.AppImage engine"
        );
    }

    #[test]
    fn the_runtime_variables_are_the_ones_the_runtime_sets() {
        assert!(RUNTIME_VARS.contains(&"APPIMAGE_EXTRACT_AND_RUN"));
        assert_eq!(RUNTIME_VARS.len(), 5);
    }
}
