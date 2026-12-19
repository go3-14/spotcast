//! Tests use their own folders and session values only. They never read the real
//! applications folders or the environment.

use std::ffi::OsString;
use std::fs;
use std::path::{Path, PathBuf};

use super::*;

struct Dirs {
    _root: tempfile::TempDir,
    /// The user's applications folder, first in the search order.
    user: PathBuf,
    /// The system's applications folder, second.
    system: PathBuf,
    /// A folder for programs that `TryExec` may find.
    bin: PathBuf,
}

fn dirs() -> Dirs {
    let root = tempfile::tempdir().unwrap();
    let user = root.path().join("user").join("applications");
    let system = root.path().join("system").join("applications");
    let bin = root.path().join("bin");
    for dir in [&user, &system, &bin] {
        fs::create_dir_all(dir).unwrap();
    }
    Dirs {
        _root: root,
        user,
        system,
        bin,
    }
}

fn env(d: &Dirs) -> Env {
    Env {
        dirs: vec![d.user.clone(), d.system.clone()],
        desktops: vec!["KDE".into()],
        locale: Some("en_US.UTF-8".into()),
        path: vec![d.bin.clone()],
    }
}

fn write(dir: &Path, name: &str, text: &str) {
    if let Some(parent) = dir.join(name).parent() {
        fs::create_dir_all(parent).unwrap();
    }
    fs::write(dir.join(name), text).unwrap();
}

fn ids(env: &Env) -> Vec<String> {
    scan(env).into_iter().map(|e| e.app.id).collect()
}

const BASIC: &str = "[Desktop Entry]\nType=Application\nName=Foo\nExec=foo\n";

#[test]
fn a_plain_entry_is_listed_with_its_fields() {
    let d = dirs();
    write(
        &d.system,
        "foo.desktop",
        "[Desktop Entry]\nType=Application\nName=Foo\nGenericName=Editor\nComment=Edits\n\
         Keywords=text;write;\nIcon=foo-icon\nExec=foo\n",
    );
    let apps = scan(&env(&d));
    assert_eq!(apps.len(), 1);
    let app = &apps[0].app;
    assert_eq!(app.id, "foo.desktop");
    assert_eq!(app.name, "Foo");
    assert_eq!(app.generic_name.as_deref(), Some("Editor"));
    assert_eq!(app.comment.as_deref(), Some("Edits"));
    assert_eq!(app.keywords, vec!["text".to_string(), "write".to_string()]);
    assert_eq!(app.icon.as_deref(), Some("foo-icon"));
}

#[test]
fn only_the_desktop_entry_group_counts() {
    let d = dirs();
    write(
        &d.system,
        "a.desktop",
        "[Desktop Action New]\nName=Other\nExec=other\n\n[Desktop Entry]\nType=Application\n\
         Name=A\nExec=a\n[Desktop Action Other]\nName=Changed\n",
    );
    write(
        &d.system,
        "b.desktop",
        "[Desktop Action New]\nType=Application\nName=B\nExec=b\n",
    );
    assert_eq!(ids(&env(&d)), vec!["a.desktop".to_string()]);
    assert_eq!(scan(&env(&d))[0].app.name, "A");
}

#[test]
fn entries_that_are_not_applications_or_are_incomplete_are_left_out() {
    let d = dirs();
    write(
        &d.system,
        "link.desktop",
        "[Desktop Entry]\nType=Link\nName=L\nURL=x\n",
    );
    write(
        &d.system,
        "dir.desktop",
        "[Desktop Entry]\nType=Directory\nName=D\n",
    );
    write(
        &d.system,
        "untyped.desktop",
        "[Desktop Entry]\nName=U\nExec=u\n",
    );
    write(
        &d.system,
        "noname.desktop",
        "[Desktop Entry]\nType=Application\nExec=n\n",
    );
    write(
        &d.system,
        "noexec.desktop",
        "[Desktop Entry]\nType=Application\nName=E\n",
    );
    write(
        &d.system,
        "emptyexec.desktop",
        "[Desktop Entry]\nType=Application\nName=E\nExec=\n",
    );
    write(&d.system, "ok.desktop", BASIC);
    assert_eq!(ids(&env(&d)), vec!["ok.desktop".to_string()]);
}

#[test]
fn no_display_and_hidden_entries_are_left_out() {
    let d = dirs();
    write(
        &d.system,
        "nodisplay.desktop",
        "[Desktop Entry]\nType=Application\nName=N\nExec=n\nNoDisplay=true\n",
    );
    write(
        &d.system,
        "hidden.desktop",
        "[Desktop Entry]\nType=Application\nName=H\nExec=h\nHidden=true\n",
    );
    write(
        &d.system,
        "shown.desktop",
        "[Desktop Entry]\nType=Application\nName=S\nExec=s\nNoDisplay=false\n",
    );
    assert_eq!(ids(&env(&d)), vec!["shown.desktop".to_string()]);
}

#[test]
fn a_user_entry_with_hidden_true_masks_the_system_entry() {
    let d = dirs();
    write(&d.system, "foo.desktop", BASIC);
    write(
        &d.user,
        "foo.desktop",
        "[Desktop Entry]\nType=Application\nName=Foo\nExec=foo\nHidden=true\n",
    );
    assert!(ids(&env(&d)).is_empty());
}

#[test]
fn the_first_folder_wins_even_when_its_entry_is_not_shown() {
    let d = dirs();
    write(
        &d.user,
        "foo.desktop",
        "[Desktop Entry]\nType=Application\nName=Mine\nExec=mine\nNoDisplay=true\n",
    );
    write(&d.system, "foo.desktop", BASIC);
    assert!(ids(&env(&d)).is_empty());
}

#[test]
fn a_user_entry_replaces_the_system_one_when_shown() {
    let d = dirs();
    write(&d.system, "foo.desktop", BASIC);
    write(
        &d.user,
        "foo.desktop",
        "[Desktop Entry]\nType=Application\nName=Mine\nExec=mine\n",
    );
    let apps = scan(&env(&d));
    assert_eq!(apps.len(), 1);
    assert_eq!(apps[0].app.name, "Mine");
}

#[test]
fn only_show_in_and_not_show_in_use_the_session_desktops() {
    let d = dirs();
    write(
        &d.system,
        "kde.desktop",
        "[Desktop Entry]\nType=Application\nName=K\nExec=k\nOnlyShowIn=GNOME;KDE;\n",
    );
    write(
        &d.system,
        "gnome-only.desktop",
        "[Desktop Entry]\nType=Application\nName=G\nExec=g\nOnlyShowIn=GNOME;\n",
    );
    write(
        &d.system,
        "not-kde.desktop",
        "[Desktop Entry]\nType=Application\nName=N\nExec=n\nNotShowIn=KDE;\n",
    );
    write(
        &d.system,
        "not-gnome.desktop",
        "[Desktop Entry]\nType=Application\nName=M\nExec=m\nNotShowIn=GNOME;\n",
    );
    assert_eq!(
        ids(&env(&d)),
        vec!["kde.desktop".to_string(), "not-gnome.desktop".to_string()]
    );
}

#[test]
fn only_show_in_hides_everything_when_the_session_has_no_desktop() {
    let d = dirs();
    write(
        &d.system,
        "kde.desktop",
        "[Desktop Entry]\nType=Application\nName=K\nExec=k\nOnlyShowIn=KDE;\n",
    );
    write(
        &d.system,
        "any.desktop",
        "[Desktop Entry]\nType=Application\nName=A\nExec=a\nNotShowIn=KDE;\n",
    );
    let mut no_desktop = env(&d);
    no_desktop.desktops.clear();
    assert_eq!(ids(&no_desktop), vec!["any.desktop".to_string()]);
}

#[test]
fn locale_suffixes_are_tried_in_the_specified_order() {
    assert_eq!(
        locale_candidates(Some("de_DE.UTF-8@euro")),
        vec!["de_DE@euro", "de_DE", "de@euro", "de"]
    );
    assert_eq!(locale_candidates(Some("de_DE")), vec!["de_DE", "de"]);
    assert_eq!(locale_candidates(Some("de@euro")), vec!["de@euro", "de"]);
    assert_eq!(locale_candidates(Some("de.UTF-8")), vec!["de"]);
    assert!(locale_candidates(Some("")).is_empty());
    assert!(locale_candidates(None).is_empty());
}

#[test]
fn the_most_specific_translation_wins() {
    let text = "[Desktop Entry]\nType=Application\nName=Base\nName[de]=Nur Sprache\n\
                Name[de_DE]=Land\nName[de_DE@euro]=Euro\nExec=x\n";
    let mut e = Env::default();
    let mut name_for = |locale: &str| {
        e.locale = Some(locale.to_string());
        parse(&e, "x.desktop", Path::new("x.desktop"), text)
            .unwrap()
            .app
            .name
    };
    assert_eq!(name_for("de_DE.UTF-8@euro"), "Euro");
    assert_eq!(name_for("de_DE.UTF-8"), "Land");
    assert_eq!(name_for("de_AT.UTF-8"), "Nur Sprache");
    assert_eq!(name_for("fr_FR.UTF-8"), "Base");
}

#[test]
fn the_locale_picks_the_translation_that_scan_uses() {
    let d = dirs();
    write(
        &d.system,
        "t.desktop",
        "[Desktop Entry]\nType=Application\nName=Base\nName[de]=Deutsch\nExec=t\n",
    );
    let mut e = env(&d);
    e.locale = Some("de".into());
    assert_eq!(scan(&e)[0].app.name, "Deutsch");
    e.locale = None;
    assert_eq!(scan(&e)[0].app.name, "Base");
}

#[test]
fn escapes_in_strings_and_lists_are_undone() {
    assert_eq!(unescape(r"a\sb\nc\td\re\\f"), "a b\nc\td\re\\f");
    assert_eq!(unescape(r"keep\x"), r"keep\x");
    assert_eq!(
        split_list(r"one\;two;three;;"),
        vec!["one;two".to_string(), "three".to_string()]
    );
    assert_eq!(
        split_list(r"a\\;b"),
        vec![r"a\".to_string(), "b".to_string()]
    );
    assert_eq!(split_list(r"a\sb;"), vec!["a b".to_string()]);
}

#[test]
fn name_escapes_are_applied_to_the_name() {
    let d = dirs();
    write(
        &d.system,
        "e.desktop",
        "[Desktop Entry]\nType=Application\nName=My\\sApp\nExec=e\n",
    );
    assert_eq!(scan(&env(&d))[0].app.name, "My App");
}

#[test]
fn an_id_is_relative_to_its_folder_with_dashes() {
    let d = dirs();
    let kde = d.system.join("kde");
    write(&kde, "foo.desktop", BASIC);
    write(&kde.join("deeper"), "bar.desktop", BASIC);
    assert_eq!(
        ids(&env(&d)),
        vec![
            "kde-deeper-bar.desktop".to_string(),
            "kde-foo.desktop".to_string()
        ]
    );
}

#[test]
fn ids_with_path_parts_are_not_found() {
    let d = dirs();
    write(&d.system, "foo.desktop", BASIC);
    for id in [
        "../foo.desktop",
        "../system/applications/foo.desktop",
        "",
        "/foo.desktop",
    ] {
        assert_eq!(command_in(&env(&d), id), Err(AppError::NotFound), "{id}");
    }
    assert!(command_in(&env(&d), "foo.desktop").is_ok());
}

#[test]
fn an_id_that_is_hidden_is_not_found() {
    let d = dirs();
    write(
        &d.system,
        "hidden.desktop",
        "[Desktop Entry]\nType=Application\nName=H\nExec=h\nHidden=true\n",
    );
    assert_eq!(
        command_in(&env(&d), "hidden.desktop"),
        Err(AppError::NotFound)
    );
}

#[test]
fn files_that_are_too_big_or_not_utf8_are_skipped_not_fatal() {
    let d = dirs();
    let big = format!("{BASIC}# {}\n", "x".repeat(256 * 1024));
    write(&d.system, "big.desktop", &big);
    fs::write(
        d.system.join("bad.desktop"),
        b"[Desktop Entry]\nName=\xff\n",
    )
    .unwrap();
    write(&d.system, "good.desktop", BASIC);
    assert_eq!(ids(&env(&d)), vec!["good.desktop".to_string()]);
}

#[test]
fn a_skipped_file_does_not_hide_the_same_id_in_a_later_folder() {
    let d = dirs();
    write(
        &d.user,
        "foo.desktop",
        &format!("{BASIC}# {}", "x".repeat(300 * 1024)),
    );
    write(&d.system, "foo.desktop", BASIC);
    assert_eq!(ids(&env(&d)), vec!["foo.desktop".to_string()]);
}

#[test]
fn a_missing_folder_is_skipped() {
    let d = dirs();
    let mut e = env(&d);
    e.dirs.insert(0, d.bin.join("does-not-exist"));
    write(&d.system, "foo.desktop", BASIC);
    assert_eq!(ids(&e), vec!["foo.desktop".to_string()]);
}

#[cfg(unix)]
#[test]
fn symlink_loops_do_not_hang() {
    let d = dirs();
    write(&d.system, "foo.desktop", BASIC);
    std::os::unix::fs::symlink(&d.system, d.system.join("loop")).unwrap();
    fs::create_dir_all(d.system.join("a")).unwrap();
    std::os::unix::fs::symlink(&d.system, d.system.join("a").join("again")).unwrap();
    let found = ids(&env(&d));
    assert!(found.contains(&"foo.desktop".to_string()));
    // Two links fan out over at most eight levels, so the count stays below 2^8.
    assert!(found.len() <= 256, "{}", found.len());
}

#[cfg(unix)]
#[test]
fn try_exec_must_name_an_executable() {
    use std::os::unix::fs::PermissionsExt;
    let d = dirs();
    let tool = d.bin.join("tool");
    fs::write(&tool, "#!/bin/sh\n").unwrap();
    fs::set_permissions(&tool, fs::Permissions::from_mode(0o755)).unwrap();
    let plain = d.bin.join("plain");
    fs::write(&plain, "text").unwrap();
    fs::set_permissions(&plain, fs::Permissions::from_mode(0o644)).unwrap();
    write(
        &d.system,
        "found.desktop",
        "[Desktop Entry]\nType=Application\nName=F\nExec=f\nTryExec=tool\n",
    );
    write(
        &d.system,
        "absolute.desktop",
        &format!(
            "[Desktop Entry]\nType=Application\nName=A\nExec=a\nTryExec={}\n",
            plain.display()
        ),
    );
    write(
        &d.system,
        "missing.desktop",
        "[Desktop Entry]\nType=Application\nName=M\nExec=m\nTryExec=no-such-program\n",
    );
    write(
        &d.system,
        "not-exec.desktop",
        &format!(
            "[Desktop Entry]\nType=Application\nName=X\nExec=x\nTryExec={}\n",
            plain.display()
        ),
    );
    assert_eq!(ids(&env(&d)), vec!["found.desktop".to_string()]);
}

#[test]
fn exec_quotes_and_percent_codes_are_handled() {
    assert_eq!(
        split_exec(r#"sh -c "echo \"hi\" \$HOME \\ \` x""#).unwrap(),
        vec!["sh", "-c", r#"echo "hi" $HOME \ ` x"#]
    );
    assert_eq!(
        split_exec(r#""my app" --flag "a b""#).unwrap(),
        vec!["my app", "--flag", "a b"]
    );
    // Backslashes that are not escapes inside quotes are kept.
    assert_eq!(split_exec(r#""a\nb""#).unwrap(), vec![r"a\nb"]);
    assert_eq!(split_exec("  a   b  ").unwrap(), vec!["a", "b"]);
    assert_eq!(split_exec(r#""""#).unwrap(), vec![""]);
}

#[test]
fn an_unterminated_quote_or_empty_command_is_an_error() {
    assert!(matches!(
        split_exec(r#"foo "bar"#),
        Err(AppError::Invalid(_))
    ));
    assert!(matches!(split_exec("   "), Err(AppError::Invalid(_))));
    let d = dirs();
    write(
        &d.system,
        "q.desktop",
        "[Desktop Entry]\nType=Application\nName=Q\nExec=\"oops\n",
    );
    assert!(matches!(
        command_in(&env(&d), "q.desktop"),
        Err(AppError::Invalid(_))
    ));
}

#[test]
fn exec_string_escapes_are_undone_before_the_quotes_are_read() {
    // The file text `"echo \\$HOME"` is the string `"echo \$HOME"`, which is one argument
    // `echo $HOME`.
    let d = dirs();
    write(
        &d.system,
        "escape.desktop",
        "[Desktop Entry]\nType=Application\nName=E\nExec=sh -c \"echo \\\\$HOME\"\n",
    );
    let cmd = command_in(&env(&d), "escape.desktop").unwrap();
    assert_eq!(
        cmd.argv,
        ["sh", "-c", "echo $HOME"]
            .iter()
            .map(OsString::from)
            .collect::<Vec<_>>()
    );
}

#[test]
fn four_backslashes_in_the_file_give_one_backslash_in_the_argument() {
    let d = dirs();
    write(
        &d.system,
        "slash.desktop",
        "[Desktop Entry]\nType=Application\nName=S\nExec=show \"a\\\\\\\\b\"\n",
    );
    let cmd = command_in(&env(&d), "slash.desktop").unwrap();
    assert_eq!(
        cmd.argv,
        vec![OsString::from("show"), OsString::from(r"a\b")]
    );
}

#[test]
fn an_empty_quoted_argument_is_kept() {
    let d = dirs();
    write(
        &d.system,
        "empty.desktop",
        "[Desktop Entry]\nType=Application\nName=M\nExec=tool \"\" %f end\n",
    );
    let cmd = command_in(&env(&d), "empty.desktop").unwrap();
    assert_eq!(
        cmd.argv,
        vec![
            OsString::from("tool"),
            OsString::from(""),
            OsString::from("end")
        ]
    );
}

#[test]
fn field_codes_are_filled_or_dropped() {
    let d = dirs();
    write(
        &d.system,
        "codes.desktop",
        "[Desktop Entry]\nType=Application\nName=Edit Me\nIcon=edit\nPath=/work\nTerminal=true\n\
         Exec=editor %U --title %c %i %k 100%% %f %F %u %d %D %n %N %v %m end\n",
    );
    let cmd = command_in(&env(&d), "codes.desktop").unwrap();
    let expected: Vec<OsString> = vec![
        "editor".into(),
        "--title".into(),
        "Edit Me".into(),
        "--icon".into(),
        "edit".into(),
        d.system.join("codes.desktop").into_os_string(),
        "100%".into(),
        "end".into(),
    ];
    assert_eq!(cmd.argv, expected);
    assert_eq!(cmd.working_dir, Some(PathBuf::from("/work")));
    assert!(cmd.terminal);
}

#[test]
fn icon_code_is_dropped_when_there_is_no_icon() {
    let d = dirs();
    write(
        &d.system,
        "noicon.desktop",
        "[Desktop Entry]\nType=Application\nName=N\nExec=run %i now\n",
    );
    let cmd = command_in(&env(&d), "noicon.desktop").unwrap();
    assert_eq!(cmd.argv, vec![OsString::from("run"), OsString::from("now")]);
    assert_eq!(cmd.working_dir, None);
    assert!(!cmd.terminal);
}

#[test]
fn exec_with_only_file_codes_is_an_empty_command() {
    let d = dirs();
    write(
        &d.system,
        "files.desktop",
        "[Desktop Entry]\nType=Application\nName=F\nExec=%f %U\n",
    );
    assert!(matches!(
        command_in(&env(&d), "files.desktop"),
        Err(AppError::Invalid(_))
    ));
}

#[test]
fn the_command_never_goes_through_a_shell() {
    let d = dirs();
    write(
        &d.system,
        "danger.desktop",
        "[Desktop Entry]\nType=Application\nName=D\nExec=echo $(whoami) ; rm x\n",
    );
    let cmd = command_in(&env(&d), "danger.desktop").unwrap();
    assert_eq!(
        cmd.argv,
        ["echo", "$(whoami)", ";", "rm", "x"]
            .iter()
            .map(OsString::from)
            .collect::<Vec<_>>()
    );
}

#[test]
fn k_is_the_desktop_file_path_and_c_the_name() {
    let d = dirs();
    write(
        &d.system,
        "k.desktop",
        "[Desktop Entry]\nType=Application\nName=Kay\nExec=x %k %c\n",
    );
    let cmd = command_in(&env(&d), "k.desktop").unwrap();
    assert_eq!(cmd.argv[1], OsString::from(d.system.join("k.desktop")));
    assert_eq!(cmd.argv[2], OsString::from("Kay"));
}

#[test]
fn the_user_folder_wins_in_command_too() {
    let d = dirs();
    write(
        &d.system,
        "same.desktop",
        "[Desktop Entry]\nType=Application\nName=S\nExec=system\n",
    );
    write(
        &d.user,
        "same.desktop",
        "[Desktop Entry]\nType=Application\nName=U\nExec=user\n",
    );
    let cmd = command_in(&env(&d), "same.desktop").unwrap();
    assert_eq!(cmd.argv, vec![OsString::from("user")]);
}

#[test]
fn a_new_file_is_listed_without_any_restart() {
    let d = dirs();
    let e = env(&d);
    assert!(ids(&e).is_empty());
    write(&d.user, "late.desktop", BASIC);
    assert_eq!(ids(&e), vec!["late.desktop".to_string()]);
}

#[test]
fn the_empty_environment_lists_nothing() {
    assert!(scan(&Env::default()).is_empty());
}
