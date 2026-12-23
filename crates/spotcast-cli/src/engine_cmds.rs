//! Commands that talk to the engine.

use std::io::{IsTerminal, Write};
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use clap::{Args, Subcommand};
use spotcast_platform::{appimage, service};
use spotcast_proto::{Body, DEFAULT_LIMIT, MAX_SEARCH_LIMIT, ReplyBody};

use crate::client::Client;
use crate::render;

#[derive(Args)]
pub struct SearchArgs {
    /// What to look for. Words are joined, so quotes are not needed. Filters: type:pdf,
    /// is:image, in:Documents, modified:week (see the README).
    #[arg(required = true)]
    pub text: Vec<String>,
    /// Most results to show.
    #[arg(long, default_value_t = DEFAULT_LIMIT, value_parser = clap::value_parser!(u32).range(1..=i64::from(MAX_SEARCH_LIMIT)))]
    pub limit: u32,
    /// Print the results as JSON: files first, then photos, which have the reason
    /// "looks_like" and a score.
    #[arg(long)]
    pub json: bool,
    /// Do not look for photos that match the text.
    #[arg(long)]
    pub no_photos: bool,
    /// Show the applications that match the text first. Not used with filters.
    #[arg(long)]
    pub apps: bool,
}

#[derive(Args)]
pub struct SimilarArgs {
    /// The photo to compare with. Its folder must be searched.
    #[arg(value_name = "PHOTO")]
    pub photo: PathBuf,
    /// Most photos to show.
    #[arg(long, default_value_t = DEFAULT_LIMIT, value_parser = clap::value_parser!(u32).range(1..=i64::from(MAX_SEARCH_LIMIT)))]
    pub limit: u32,
    /// Print the photos as a JSON array.
    #[arg(long)]
    pub json: bool,
}

#[derive(Args)]
pub struct StatusArgs {
    /// Print the status as JSON.
    #[arg(long)]
    pub json: bool,
}

#[derive(Subcommand)]
pub enum FoldersCommand {
    /// Show the folders that are searched.
    List,
    /// Search a folder too.
    Add { path: PathBuf },
    /// Stop searching a folder, and forget its files.
    Remove { path: PathBuf },
    /// Read the text in the pictures and scanned PDF pages of a folder, so that it can be
    /// searched. Turning it off removes the text read so far.
    ReadImages {
        path: PathBuf,
        /// `on` or `off`.
        #[arg(value_name = "on|off")]
        state: String,
    },
}

#[derive(Args)]
pub struct RescanArgs {
    /// Accept that this folder is now empty, and forget its files.
    #[arg(long, value_name = "PATH")]
    pub accept_empty: Option<PathBuf>,
}

#[derive(Args)]
pub struct SettingsArgs {
    #[command(subcommand)]
    pub command: Option<SettingsCommand>,
}

#[derive(Subcommand)]
pub enum SettingsCommand {
    /// Change one setting: `contents` or `photos` as on or off, `battery` as slow,
    /// pause or normal, and `max-index` as a size in megabytes (at least 100) or off.
    Set {
        #[arg(value_parser = ["contents", "photos", "battery", "max-index"])]
        name: String,
        value: String,
    },
    /// Leave a folder inside a chosen folder out of the index, and remove what is in it.
    Exclude { path: PathBuf },
    /// Index a folder that was left out again.
    Include { path: PathBuf },
}

#[derive(Subcommand)]
pub enum ServiceCommand {
    /// Start the engine at login, and now.
    Install,
    /// Stop the engine and do not start it at login.
    Uninstall,
    /// Say whether the engine starts at login and is running.
    Status,
    /// Show the service file, without installing it.
    Print,
}

fn home() -> Option<PathBuf> {
    directories::BaseDirs::new().map(|dirs| dirs.home_dir().to_path_buf())
}

/// A path as the engine needs it: absolute.
fn absolute(path: &Path) -> Result<String> {
    let path = std::path::absolute(path).context("cannot make the path absolute")?;
    path.to_str()
        .map(str::to_string)
        .context("the path is not valid Unicode")
}

fn say(lines: impl IntoIterator<Item = String>) -> Result<()> {
    let mut out = std::io::stdout().lock();
    for line in lines {
        writeln!(out, "{line}")?;
    }
    Ok(())
}

pub fn search(args: SearchArgs) -> Result<()> {
    let query = args.text.join(" ");
    if query.trim().is_empty() {
        bail!("type something to search for");
    }
    let body = Client::connect()?.call(Body::Search {
        query,
        limit: args.limit,
        photos: !args.no_photos,
        apps: args.apps,
    })?;
    let ReplyBody::Results {
        items,
        photos,
        apps,
        ..
    } = body
    else {
        bail!("the engine gave an unexpected answer");
    };
    if args.json {
        let all: Vec<_> = items.iter().chain(&photos).collect();
        return say([serde_json::to_string(&all)?]);
    }
    if items.is_empty() && photos.is_empty() && apps.is_empty() {
        return say(["No matches.".to_string()]);
    }
    let bold = std::io::stdout().is_terminal();
    let mut lines = render::app_lines(&apps, bold);
    if !lines.is_empty() && !(items.is_empty() && photos.is_empty()) {
        lines.push(String::new());
    }
    lines.extend(render::search_lines(
        &items,
        &photos,
        home().as_deref(),
        bold,
    ));
    say(lines)
}

pub fn similar(args: SimilarArgs) -> Result<()> {
    let path = absolute(&args.photo)?;
    let body = Client::connect()?.call(Body::Similar {
        path,
        limit: args.limit,
    })?;
    let ReplyBody::Results { photos, .. } = body else {
        bail!("the engine gave an unexpected answer");
    };
    if args.json {
        return say([serde_json::to_string(&photos)?]);
    }
    if photos.is_empty() {
        return say(["No similar photos.".to_string()]);
    }
    let bold = std::io::stdout().is_terminal();
    say(render::photo_lines(&photos, home().as_deref(), bold))
}

pub fn status(args: StatusArgs) -> Result<()> {
    let ReplyBody::Status(status) = Client::connect()?.call(Body::Status)? else {
        bail!("the engine gave an unexpected answer");
    };
    if args.json {
        return say([serde_json::to_string(&status)?]);
    }
    say(render::status_lines(&status))
}

pub fn folders(command: FoldersCommand) -> Result<()> {
    let mut client = Client::connect()?;
    let home = home();
    match command {
        FoldersCommand::List => {
            let ReplyBody::Folders { folders } = client.call(Body::Folders)? else {
                bail!("the engine gave an unexpected answer");
            };
            if folders.is_empty() {
                return say(["No folders yet. Add one with `spotcast folders add <path>`.".into()]);
            }
            say(folders
                .iter()
                .map(|f| render::folder_line(f, home.as_deref())))
        }
        FoldersCommand::Add { path } => {
            let ReplyBody::Folder { folder } = client.call(Body::AddFolder {
                path: absolute(&path)?,
            })?
            else {
                bail!("the engine gave an unexpected answer");
            };
            say([format!(
                "Added {}. Indexing has started.",
                render::folder_line_for(&folder.path, home.as_deref())
            )])
        }
        FoldersCommand::Remove { path } => {
            let path = absolute(&path)?;
            client.call(Body::RemoveFolder { path: path.clone() })?;
            say([format!(
                "Removed {}.",
                render::folder_line_for(&path, home.as_deref())
            )])
        }
        FoldersCommand::ReadImages { path, state } => {
            let on = match state.as_str() {
                "on" => true,
                "off" => false,
                _ => bail!("read-images is on or off, not {state:?}"),
            };
            let path = absolute(&path)?;
            let ReplyBody::Folder { folder } = client.call(Body::SetFolder {
                path: path.clone(),
                read_images: on,
            })?
            else {
                bail!("the engine gave an unexpected answer");
            };
            let shown = render::folder_line_for(&folder.path, home.as_deref());
            say([if on {
                format!(
                    "Text in the pictures and scans of {shown} will be read and can be searched."
                )
            } else {
                format!(
                    "Text in the pictures and scans of {shown} will not be read. The text already read has been removed."
                )
            }])
        }
    }
}

pub fn rescan(args: RescanArgs) -> Result<()> {
    let accept_empty = args.accept_empty.as_deref().map(absolute).transpose()?;
    Client::connect()?.call(Body::Rescan { accept_empty })?;
    say(["Scanning the folders again.".to_string()])
}

pub fn pause() -> Result<()> {
    Client::connect()?.call(Body::Pause)?;
    say(["Indexing is paused. Run `spotcast resume` to go on.".to_string()])
}

pub fn resume() -> Result<()> {
    Client::connect()?.call(Body::Resume)?;
    say(["Indexing has resumed.".to_string()])
}

pub fn settings(args: SettingsArgs) -> Result<()> {
    let mut client = Client::connect()?;
    let home = home();
    match args.command {
        None => {
            let settings = current_settings(&mut client)?;
            say(render::settings_lines(&settings, home.as_deref()))
        }
        Some(SettingsCommand::Set { name, value }) => {
            let change = change_for(&name, &value)?;
            let ReplyBody::Settings { settings } = client.call(change)? else {
                bail!("the engine gave an unexpected answer");
            };
            say(render::settings_lines(&settings, home.as_deref()))
        }
        Some(SettingsCommand::Exclude { path }) => {
            let path = absolute(&path)?;
            let mut list = current_settings(&mut client)?.excluded;
            if list.iter().any(|e| same_path(e, &path)) {
                return say([format!(
                    "{} is already left out.",
                    render::folder_line_for(&path, home.as_deref())
                )]);
            }
            list.push(path.clone());
            client.call(Body::ChangeSettings {
                contents: None,
                photos: None,
                battery: None,
                excluded: Some(list),
                max_index_mb: None,
            })?;
            say([format!(
                "Left out {}. Its files are removed from the index.",
                render::folder_line_for(&path, home.as_deref())
            )])
        }
        Some(SettingsCommand::Include { path }) => {
            let path = absolute(&path)?;
            let mut list = current_settings(&mut client)?.excluded;
            let before = list.len();
            list.retain(|e| !same_path(e, &path));
            if list.len() == before {
                return say([format!("{path} was not left out.")]);
            }
            client.call(Body::ChangeSettings {
                contents: None,
                photos: None,
                battery: None,
                excluded: Some(list),
                max_index_mb: None,
            })?;
            say([format!(
                "Indexing {} again. Its files come back in a moment.",
                render::folder_line_for(&path, home.as_deref())
            )])
        }
    }
}

fn current_settings(client: &mut Client) -> Result<spotcast_proto::SettingsInfo> {
    let ReplyBody::Settings { settings } = client.call(Body::Settings)? else {
        bail!("the engine gave an unexpected answer");
    };
    Ok(settings)
}

/// The request that sets one named setting. Checks the value here, so that a typo
/// gets a plain message before anything is sent.
fn change_for(name: &str, value: &str) -> Result<Body> {
    let on_off = |value: &str| match value {
        "on" => Ok(true),
        "off" => Ok(false),
        _ => bail!("{name} is on or off, not {value:?}"),
    };
    Ok(match name {
        "contents" => Body::ChangeSettings {
            contents: Some(on_off(value)?),
            photos: None,
            battery: None,
            excluded: None,
            max_index_mb: None,
        },
        "photos" => Body::ChangeSettings {
            contents: None,
            photos: Some(on_off(value)?),
            battery: None,
            excluded: None,
            max_index_mb: None,
        },
        "max-index" => Body::ChangeSettings {
            contents: None,
            photos: None,
            battery: None,
            excluded: None,
            max_index_mb: Some(max_index_value(value)?),
        },
        _ => match value {
            "slow" | "pause" | "normal" => Body::ChangeSettings {
                contents: None,
                photos: None,
                battery: Some(value.to_string()),
                excluded: None,
                max_index_mb: None,
            },
            _ => bail!("battery is slow, pause or normal, not {value:?}"),
        },
    })
}

/// The smallest index limit, in megabytes. The engine refuses less.
const MIN_INDEX_MB: u64 = 100;

/// The index limit in megabytes, or None for "off". Under 100 is refused here, so that a typo
/// gets a plain message before anything is sent.
fn max_index_value(value: &str) -> Result<Option<u64>> {
    if value == "off" {
        return Ok(None);
    }
    match value.parse::<u64>() {
        Ok(mb) if mb >= MIN_INDEX_MB => Ok(Some(mb)),
        _ => bail!(
            "max-index is a number of megabytes of at least {}, or off, not {value:?}",
            MIN_INDEX_MB
        ),
    }
}

/// Two paths name the same folder when their components are the same.
fn same_path(a: &str, b: &str) -> bool {
    Path::new(a).components().eq(Path::new(b).components())
}

pub fn failures() -> Result<()> {
    let ReplyBody::Failures { failures } =
        Client::connect()?.call(Body::Failures { limit: 200 })?
    else {
        bail!("the engine gave an unexpected answer");
    };
    if failures.is_empty() {
        return say(["No files failed.".to_string()]);
    }
    let home = home();
    say(failures
        .iter()
        .map(|f| render::failure_line(f, home.as_deref())))
}

pub fn retry() -> Result<()> {
    let ReplyBody::Done { count } = Client::connect()?.call(Body::RetryFailed)? else {
        bail!("the engine gave an unexpected answer");
    };
    let n = count.unwrap_or(0);
    say([format!(
        "Queued {} again.",
        if n == 1 {
            "1 file".to_string()
        } else {
            format!("{n} files")
        }
    )])
}

/// What the service runs: `spotcastd` next to this program, or inside an AppImage the AppImage
/// file with `engine`. The mount folder of an AppImage is gone after it exits, so it is never used.
fn engine_command() -> Result<(PathBuf, Vec<&'static str>)> {
    let me = std::env::current_exe().context("cannot find the spotcast program")?;
    engine_command_for(
        &me,
        std::env::var_os("APPDIR").as_deref(),
        std::env::var_os("APPIMAGE").as_deref(),
    )
}

/// `engine_command` for a given program and AppImage variables. Inside an AppImage the
/// AppImage file must be known: the program's folder is a temporary mount that is gone after
/// the program exits, so it is never written into a service.
fn engine_command_for(
    me: &Path,
    appdir: Option<&std::ffi::OsStr>,
    appimage_var: Option<&std::ffi::OsStr>,
) -> Result<(PathBuf, Vec<&'static str>)> {
    let in_appimage = appimage::in_appimage(me, appdir);
    if let Some(file) = appimage::appimage_file(me, appdir, appimage_var) {
        return Ok((file, vec!["engine"]));
    }
    if in_appimage {
        bail!(
            "This Spotcast runs from an AppImage, but the AppImage file is not known, so a service \
             cannot start it. Run the AppImage file itself with `service` (for example \
             `./Spotcast-<version>-x86_64.AppImage service install`)."
        );
    }
    let name = if cfg!(windows) {
        "spotcastd.exe"
    } else {
        "spotcastd"
    };
    let path = me
        .parent()
        .map(|dir| dir.join(name))
        .filter(|path| path.is_file())
        .context("cannot find `spotcastd` next to `spotcast`")?;
    Ok((path, Vec::new()))
}

#[cfg(test)]
mod engine_command_tests {
    use super::*;

    #[test]
    fn the_service_never_names_a_temporary_appimage_folder() {
        let dir = tempfile::tempdir().unwrap();
        let mount = dir.path().join(".mount_Spotcast");
        let me = mount.join("usr/bin/spotcast");
        std::fs::create_dir_all(me.parent().unwrap()).unwrap();
        std::fs::write(&me, b"x").unwrap();
        std::fs::write(mount.join("usr/bin/spotcastd"), b"x").unwrap();
        let appdir = mount.as_os_str();

        // The AppImage file is not known: a clear error, never the mount folder.
        let err = engine_command_for(&me, Some(appdir), None).unwrap_err();
        assert!(
            err.to_string().contains("AppImage file is not known"),
            "{err}"
        );

        // The file is known: the file and `engine`.
        let file = dir.path().join("Spotcast.AppImage");
        std::fs::write(&file, b"x").unwrap();
        let (program, args) =
            engine_command_for(&me, Some(appdir), Some(file.as_os_str())).unwrap();
        assert_eq!(program, std::fs::canonicalize(&file).unwrap());
        assert_eq!(args, vec!["engine"]);
    }

    #[test]
    fn outside_an_appimage_the_engine_next_to_us_is_used() {
        let dir = tempfile::tempdir().unwrap();
        let me = dir.path().join("spotcast");
        std::fs::write(&me, b"x").unwrap();
        let engine = dir
            .path()
            .join(format!("spotcastd{}", std::env::consts::EXE_SUFFIX));
        std::fs::write(&engine, b"x").unwrap();
        let (program, args) = engine_command_for(&me, None, None).unwrap();
        assert_eq!(program, engine);
        assert!(args.is_empty());
    }
}

fn unit_dir() -> Result<PathBuf> {
    service::default_unit_dir().context("cannot find the user's config folder")
}

pub fn service(command: ServiceCommand) -> Result<()> {
    match command {
        ServiceCommand::Print => {
            let (program, args) = engine_command()?;
            say([service::unit_text_with_args(&program, &args)?])
        }
        ServiceCommand::Install => {
            let (program, args) = engine_command()?;
            service::install(&service::SystemRunner, &unit_dir()?, &program, &args)?;
            say(["The engine is installed, and will start at login. It is running now.".into()])
        }
        ServiceCommand::Uninstall => {
            service::uninstall(&service::SystemRunner, &unit_dir()?)?;
            say(["The engine will no longer start at login.".to_string()])
        }
        ServiceCommand::Status => {
            let status = service::status(&service::SystemRunner, &unit_dir()?)?;
            say(service_lines(&status))
        }
    }
}

fn service_lines(status: &service::ServiceStatus) -> Vec<String> {
    if !status.installed {
        return vec![
            "Not installed. Run `spotcast service install` to start the engine at login.".into(),
        ];
    }
    vec![
        format!("Starts at login: {}", status.enabled),
        format!("Running: {}", status.active),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn service_status_in_words() {
        let missing = service::ServiceStatus {
            installed: false,
            enabled: "disabled".into(),
            active: "inactive".into(),
        };
        assert!(service_lines(&missing)[0].starts_with("Not installed."));
        let on = service::ServiceStatus {
            installed: true,
            enabled: "enabled".into(),
            active: "active".into(),
        };
        assert_eq!(
            service_lines(&on),
            ["Starts at login: enabled", "Running: active"]
        );
    }

    #[test]
    fn relative_paths_become_absolute() {
        let abs = absolute(Path::new("some/dir")).unwrap();
        assert!(Path::new(&abs).is_absolute());
        assert!(abs.ends_with("dir"));
    }
}
