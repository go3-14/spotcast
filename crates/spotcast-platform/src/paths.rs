//! Where the engine keeps its data and its socket.

use std::ffi::OsString;
use std::fmt;
use std::path::{Path, PathBuf};

/// Sockets have a short path limit (about 108 bytes on Linux, 104 on macOS).
pub const MAX_SOCKET_PATH_BYTES: usize = 100;

pub const DATA_DIR_VAR: &str = "SPOTCAST_DATA_DIR";
pub const SOCKET_VAR: &str = "SPOTCAST_SOCKET";
pub const LAUNCHER_SOCKET_VAR: &str = "SPOTCAST_LAUNCHER_SOCKET";

#[derive(Debug, PartialEq, Eq)]
pub enum PathError {
    NoHome,
    SocketPathTooLong { bytes: usize },
}

impl fmt::Display for PathError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            PathError::NoHome => write!(
                f,
                "cannot find the user data folder; set {DATA_DIR_VAR} to a folder"
            ),
            PathError::SocketPathTooLong { bytes } => write!(
                f,
                "the socket path is {bytes} bytes long, but the system allows about \
                 {MAX_SOCKET_PATH_BYTES}; set {SOCKET_VAR} to a shorter path"
            ),
        }
    }
}

impl std::error::Error for PathError {}

/// The data folder: `SPOTCAST_DATA_DIR`, otherwise the user's data folder plus `spotcast`.
/// This is the same place the photos commands use.
pub fn data_dir() -> Result<PathBuf, PathError> {
    choose_data_dir(env_path(DATA_DIR_VAR), default_data_dir())
}

/// The engine's socket: `SPOTCAST_SOCKET`, otherwise `$XDG_RUNTIME_DIR/spotcast/engine.sock`,
/// otherwise `<data folder>/run/engine.sock`.
pub fn socket_path() -> Result<PathBuf, PathError> {
    socket_in_default_places(SOCKET_VAR, "engine.sock")
}

/// The launcher's socket. The same rules as `socket_path`, with `SPOTCAST_LAUNCHER_SOCKET`
/// and the file `launcher.sock` in the same folder.
pub fn launcher_socket_path() -> Result<PathBuf, PathError> {
    socket_in_default_places(LAUNCHER_SOCKET_VAR, "launcher.sock")
}

fn socket_in_default_places(variable: &str, file: &str) -> Result<PathBuf, PathError> {
    let data = data_dir();
    choose_socket(
        env_path(variable),
        env_path("XDG_RUNTIME_DIR"),
        data.as_deref().ok(),
        file,
    )
}

/// Whether the engine's socket path comes from the default rules, so the engine may make
/// its folder private. A path chosen by the user may lie in a folder that is shared.
pub fn socket_is_default() -> bool {
    env_path(SOCKET_VAR).is_none()
}

/// The same for the launcher's socket.
pub fn launcher_socket_is_default() -> bool {
    env_path(LAUNCHER_SOCKET_VAR).is_none()
}

/// Fails if a socket could not be bound at this path.
pub fn check_socket_path(path: &Path) -> Result<(), PathError> {
    let bytes = path.as_os_str().len();
    if bytes > MAX_SOCKET_PATH_BYTES {
        return Err(PathError::SocketPathTooLong { bytes });
    }
    Ok(())
}

fn env_path(name: &str) -> Option<PathBuf> {
    let value: OsString = std::env::var_os(name)?;
    (!value.is_empty()).then(|| PathBuf::from(value))
}

/// The home folder, if the system has one.
pub fn home_dir() -> Option<PathBuf> {
    directories::BaseDirs::new().map(|dirs| dirs.home_dir().to_path_buf())
}

fn default_data_dir() -> Option<PathBuf> {
    directories::BaseDirs::new().map(|dirs| dirs.data_dir().join("spotcast"))
}

fn choose_data_dir(env: Option<PathBuf>, default: Option<PathBuf>) -> Result<PathBuf, PathError> {
    env.or(default).ok_or(PathError::NoHome)
}

fn choose_socket(
    env: Option<PathBuf>,
    runtime_dir: Option<PathBuf>,
    data_dir: Option<&Path>,
    file: &str,
) -> Result<PathBuf, PathError> {
    let path = match (env, runtime_dir, data_dir) {
        (Some(path), _, _) => path,
        (None, Some(runtime), _) => runtime.join("spotcast").join(file),
        (None, None, Some(data)) => data.join("run").join(file),
        (None, None, None) => return Err(PathError::NoHome),
    };
    check_socket_path(&path)?;
    Ok(path)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn p(s: &str) -> Option<PathBuf> {
        Some(PathBuf::from(s))
    }

    #[test]
    fn data_dir_prefers_the_variable() {
        assert_eq!(
            choose_data_dir(p("/tmp/x"), p("/home/u/.local/share/spotcast")).unwrap(),
            PathBuf::from("/tmp/x")
        );
        assert_eq!(
            choose_data_dir(None, p("/home/u/.local/share/spotcast")).unwrap(),
            PathBuf::from("/home/u/.local/share/spotcast")
        );
        assert_eq!(choose_data_dir(None, None), Err(PathError::NoHome));
    }

    #[test]
    fn socket_follows_the_three_rules_in_order() {
        let data = PathBuf::from("/data");
        assert_eq!(
            choose_socket(p("/s/a.sock"), p("/run/user/1"), Some(&data), "engine.sock").unwrap(),
            PathBuf::from("/s/a.sock")
        );
        assert_eq!(
            choose_socket(None, p("/run/user/1"), Some(&data), "engine.sock").unwrap(),
            Path::new("/run/user/1")
                .join("spotcast")
                .join("engine.sock")
        );
        assert_eq!(
            choose_socket(None, None, Some(&data), "engine.sock").unwrap(),
            Path::new("/data").join("run").join("engine.sock")
        );
        assert_eq!(
            choose_socket(None, None, None, "engine.sock"),
            Err(PathError::NoHome)
        );
    }

    #[test]
    fn the_launcher_socket_lives_next_to_the_engine_socket() {
        assert_eq!(
            choose_socket(None, p("/run/user/1"), None, "launcher.sock").unwrap(),
            Path::new("/run/user/1")
                .join("spotcast")
                .join("launcher.sock")
        );
        assert_eq!(
            choose_socket(p("/s/l.sock"), p("/run/user/1"), None, "launcher.sock").unwrap(),
            PathBuf::from("/s/l.sock")
        );
    }

    #[test]
    fn a_socket_path_that_is_too_long_gets_a_clear_error() {
        let long = format!("/{}/engine.sock", "a".repeat(120));
        let err = choose_socket(Some(PathBuf::from(&long)), None, None, "engine.sock").unwrap_err();
        assert_eq!(err, PathError::SocketPathTooLong { bytes: long.len() });
        let text = err.to_string();
        assert!(text.contains("SPOTCAST_SOCKET"), "{text}");
        let exact = format!("/{}", "a".repeat(MAX_SOCKET_PATH_BYTES - 1));
        assert!(check_socket_path(Path::new(&exact)).is_ok());
        assert!(check_socket_path(Path::new(&format!("{exact}a"))).is_err());
    }
}
