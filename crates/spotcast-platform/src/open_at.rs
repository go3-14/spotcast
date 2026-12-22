//! Opening a file at a page (PDF) or a line (text, Markdown and code).
//!
//! The file's default app is asked through `xdg-mime`. Only a few known editors and viewers
//! are started directly with their own option for the page or line. Every other case returns
//! `None`, and the caller opens the file the normal way: the user always gets the file, and
//! it is never opened twice. A program that is still running, or that exits with 0, counts as
//! opened.

/// A page or line to show. Zero, and numbers over `MAX_POSITION`, mean "no position".
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Location {
    /// The physical page of a PDF, counted from 1. Ignored for other files.
    pub page: Option<u32>,
    /// The line of a text file, counted from 1. Ignored for other files.
    pub line: Option<u32>,
}

/// The largest page or line that is sent to a program. Anything larger is not a real place.
pub const MAX_POSITION: u32 = 1_000_000;

impl Location {
    /// The same location with every number outside `1..=MAX_POSITION` removed.
    pub fn checked(self) -> Location {
        let keep = |n: Option<u32>| n.filter(|n| (1..=MAX_POSITION).contains(n));
        Location {
            page: keep(self.page),
            line: keep(self.line),
        }
    }

    /// True when neither a page nor a line is set.
    pub fn is_none(self) -> bool {
        self.page.is_none() && self.line.is_none()
    }
}

#[cfg(unix)]
pub(crate) use unix::{Context, start_app};

#[cfg(unix)]
mod unix {
    use std::ffi::{OsStr, OsString};
    use std::io::Read;
    use std::os::unix::ffi::OsStrExt;
    use std::path::Path;
    use std::process::{Child, Stdio};
    use std::sync::mpsc;
    use std::time::{Duration, Instant};

    use super::Location;
    use crate::apps;
    use crate::launch;

    /// How long both `xdg-mime` queries may take together, reading their answers included.
    /// Longer, the query is killed and the file opens normally.
    const QUERY_LIMIT: Duration = Duration::from_secs(1);

    /// What a call needs from its caller: the search path, the runtime folder, the environment
    /// changes (for the queries and the program), the desktop entries and `TERMINAL`. Tests
    /// fill it with their own folders; the real caller fills it from the system.
    pub(crate) struct Context<'a> {
        pub path_var: Option<&'a OsStr>,
        pub runtime_dir: Option<&'a OsStr>,
        pub env: &'a [(OsString, Option<OsString>)],
        pub apps: &'a apps::Env,
        pub terminal: Option<&'a str>,
    }

    /// How a program takes its page or line. Each variant is one syntax, as the program
    /// documents it (see `EDITORS` for the sources).
    #[derive(Clone, Copy)]
    enum Style {
        /// `PROG --page-index=N -- FILE`
        PageIndex,
        /// `PROG -P N FILE`
        ZathuraPage,
        /// `PROG --page N -- FILE`
        OkularPage,
        /// `PROG --goto FILE:LINE`
        Goto,
        /// `PROG +N -- FILE`
        PlusLine,
        /// `PROG +N FILE`
        PlusLineFirst,
        /// `PROG FILE:LINE`
        Colon,
        /// `PROG -- FILE:LINE`
        DashColon,
    }

    /// A page or a line.
    #[derive(Clone, Copy)]
    enum Position {
        Page(u32),
        Line(u32),
    }

    /// One app we can start with its position option. `desktop_ids` are the desktop file names
    /// that distributions use for it. `programs` are the names its `Exec` may start: the one the
    /// entry's `Exec` names is started, and only if it is in this list. Its argument can be
    /// absolute, and then that exact program runs; otherwise the program is looked up on `PATH`.
    struct Editor {
        desktop_ids: &'static [&'static str],
        programs: &'static [&'static str],
        style: Style,
        /// Runs in the user's terminal, as the terminal editors do.
        terminal: bool,
    }

    /// The apps we start directly, each with the option it has for a page or a line.
    ///
    /// Sources, as read for this table:
    /// - Evince: `shell/main.c` (saved as `evince.c`): `--page-index` is `ev_link_dest_new_page
    ///   (MAX (0, ev_page_index - 1))`, so the number counts from 1.
    /// - Papers: GNOME/papers `shell/src/application.rs` (saved as `papers_app.rs`):
    ///   `new_page(max(0, page_index - 1))`, so it counts from 1.
    /// - Atril (`mate-desktop/atril shell/main.c`, saved as `atril.c`) and Xreader
    ///   (`linuxmint/xreader shell/main.c`, saved as `xreader.c`): the same
    ///   `ev_link_dest_new_page (MAX (0, ev_page_index - 1))`, so they count from 1.
    /// - Okular (`okular(1)`, `KDE/okular shell/main.cpp`): `--page N`, "Open a page with a given
    ///   number in the document". The saved sources do not show the counting, so it is NOT
    ///   proven to start from 1.
    /// - Zathura: zathura(1): "-P/--page ... Pages are numbered starting with 1".
    /// - VS Code: `code --help` (`-g --goto <file:line[:character]>`) and the VS Code command-line
    ///   documentation.
    /// - VSCodium: a build of VS Code with the same command line, so the same `--goto`. This is by
    ///   descent, not read from its own source.
    /// - Zed: `zed-industries/zed crates/cli/src/main.rs` (saved as `zed.rs`): the trailing
    ///   argument is parsed as a path with `:line`.
    /// - Sublime Text: sublimetext.com command-line docs: "Filenames may be given a :line or
    ///   :line:column suffix".
    /// - Helix: `helix` `args.rs` (saved as `helix.rs`): `--` ends the options, and the remaining
    ///   arguments are files, read with `path:row` (row counted from 1).
    /// - Micro: micro(1): `micro +LINE FILE`.
    /// - Neovim and Vim: `:help +` and `--` in `starting.txt` (vimhelp.org): `+{num}` starts on
    ///   line num, and after `--` every argument is a file name.
    ///
    /// Not listed: GNOME Text Editor. Its `gte.c` reads `FILE +LINE`, but the saved source does not
    /// show whether the line counts from 1. Kate, gedit, Emacs, Sioyek and the browsers are not
    /// verified.
    const EDITORS: &[Editor] = &[
        Editor {
            desktop_ids: &["org.gnome.Evince.desktop", "evince.desktop"],
            programs: &["evince"],
            style: Style::PageIndex,
            terminal: false,
        },
        Editor {
            desktop_ids: &["org.gnome.Papers.desktop"],
            programs: &["papers"],
            style: Style::PageIndex,
            terminal: false,
        },
        Editor {
            desktop_ids: &["atril.desktop"],
            programs: &["atril"],
            style: Style::PageIndex,
            terminal: false,
        },
        Editor {
            desktop_ids: &["xreader.desktop"],
            programs: &["xreader"],
            style: Style::PageIndex,
            terminal: false,
        },
        Editor {
            desktop_ids: &[
                "org.kde.okular.desktop",
                "okular.desktop",
                "okularApplication_pdf.desktop",
            ],
            programs: &["okular"],
            style: Style::OkularPage,
            terminal: false,
        },
        Editor {
            desktop_ids: &["org.pwmt.zathura.desktop", "zathura.desktop"],
            programs: &["zathura"],
            style: Style::ZathuraPage,
            terminal: false,
        },
        Editor {
            desktop_ids: &["code.desktop", "com.microsoft.VSCode.desktop"],
            programs: &["code"],
            style: Style::Goto,
            terminal: false,
        },
        Editor {
            desktop_ids: &["codium.desktop", "vscodium.desktop"],
            programs: &["codium"],
            style: Style::Goto,
            terminal: false,
        },
        Editor {
            desktop_ids: &["dev.zed.Zed.desktop"],
            programs: &["zed", "zeditor", "zedit"],
            style: Style::Colon,
            terminal: false,
        },
        Editor {
            desktop_ids: &["sublime_text.desktop", "sublime-text.desktop"],
            programs: &["subl", "sublime_text"],
            style: Style::Colon,
            terminal: false,
        },
        Editor {
            desktop_ids: &["Helix.desktop"],
            programs: &["hx", "helix"],
            style: Style::DashColon,
            terminal: true,
        },
        Editor {
            desktop_ids: &["micro.desktop"],
            programs: &["micro"],
            style: Style::PlusLineFirst,
            terminal: true,
        },
        Editor {
            desktop_ids: &["nvim.desktop"],
            programs: &["nvim"],
            style: Style::PlusLine,
            terminal: true,
        },
        Editor {
            desktop_ids: &["vim.desktop"],
            programs: &["vim"],
            style: Style::PlusLine,
            terminal: true,
        },
    ];

    /// Starts the program that opens `path` at `location`, and returns its child process.
    /// `None` is for every case the caller must answer by opening the file normally: no page or
    /// line that applies, an unknown app, a desktop entry that runs something else (other
    /// programs, wrappers, or extra arguments), a program that is missing, no terminal for a
    /// terminal editor, a name with a colon for a `path:line` style, or a failure to start.
    pub(crate) fn start_app(path: &Path, location: Location, ctx: &Context) -> Option<Child> {
        let deadline = Instant::now() + QUERY_LIMIT;
        let file_type = query(
            vec![
                "xdg-mime".into(),
                "query".into(),
                "filetype".into(),
                path.into(),
            ],
            ctx,
            deadline,
        )?;
        let position = position_for(&file_type, location)?;
        let desktop_id = query(
            vec![
                "xdg-mime".into(),
                "query".into(),
                "default".into(),
                OsString::from(&file_type),
            ],
            ctx,
            deadline,
        )?;
        if !apps::plain_id(&desktop_id) {
            return None;
        }
        let editor = EDITORS
            .iter()
            .find(|e| e.desktop_ids.contains(&desktop_id.as_str()))?;
        // The entry must start one of the editor's programs with no arguments of its own. Only
        // the field codes that give the file are allowed; anything else would be dropped silently.
        let entry = apps::scan(ctx.apps)
            .into_iter()
            .find(|e| e.app.id == desktop_id)?;
        let words = apps::split_exec(&entry.exec).ok()?;
        let (exec_program, rest) = words.split_first()?;
        let name = Path::new(exec_program).file_name()?;
        if !editor.programs.iter().any(|p| OsStr::new(p) == name) {
            return None;
        }
        if !rest
            .iter()
            .all(|word| matches!(word.as_str(), "%f" | "%F" | "%u" | "%U"))
        {
            return None;
        }
        // The program named by Exec must exist: an absolute path must be an executable file, a
        // name must be on PATH.
        launch::find_program(OsStr::new(exec_program), ctx.path_var).ok()?;
        let argv = argv_for(editor.style, OsStr::new(exec_program), position, path)?;
        let argv = if editor.terminal {
            let prefix = launch::terminal_prefix(ctx.terminal, |name| {
                launch::find_program(OsStr::new(name), ctx.path_var).is_ok()
            })?;
            launch::in_terminal(&prefix, &argv)
        } else {
            argv
        };
        launch::start_with_env(&argv, None, ctx.path_var, ctx.runtime_dir, ctx.env).ok()
    }

    /// The position that applies to a file of this type: a page for a PDF, a line for text.
    /// Other files (presentations, Word documents, photos) get no position.
    fn position_for(file_type: &str, location: Location) -> Option<Position> {
        if file_type == "application/pdf" {
            return location.page.map(Position::Page);
        }
        if is_text(file_type) {
            return location.line.map(Position::Line);
        }
        None
    }

    /// Text, Markdown and source code. Their MIME types are `text/*`, or one of these.
    fn is_text(file_type: &str) -> bool {
        file_type.starts_with("text/")
            || matches!(
                file_type,
                "application/json"
                    | "application/javascript"
                    | "application/x-shellscript"
                    | "application/xml"
                    | "application/x-yaml"
                    | "application/toml"
            )
    }

    /// The whole command for one editor: the program as Exec names it, then its option and the
    /// path. The path is one argument, never split. A style that does not fit the position, or a
    /// name with a colon in a `path:line` style, gives `None`.
    fn argv_for(
        style: Style,
        program: &OsStr,
        position: Position,
        path: &Path,
    ) -> Option<Vec<OsString>> {
        let raw = path.as_os_str().as_bytes();
        let with_line = |line: u32| {
            let mut target = path.as_os_str().to_owned();
            target.push(format!(":{line}"));
            target
        };
        let mut argv: Vec<OsString> = vec![program.to_owned()];
        match (style, position) {
            (Style::PageIndex, Position::Page(page)) => {
                argv.push(format!("--page-index={page}").into());
                argv.push("--".into());
                argv.push(path.into());
            }
            (Style::ZathuraPage, Position::Page(page)) => {
                argv.push("-P".into());
                argv.push(page.to_string().into());
                argv.push(path.into());
            }
            (Style::OkularPage, Position::Page(page)) => {
                argv.push("--page".into());
                argv.push(page.to_string().into());
                argv.push("--".into());
                argv.push(path.into());
            }
            (Style::Goto, Position::Line(line)) => {
                // `code --goto` splits the target at its colons, so a name with one could be
                // read differently. Such a file is opened normally.
                if raw.contains(&b':') {
                    return None;
                }
                argv.push("--goto".into());
                argv.push(with_line(line));
            }
            (Style::PlusLine, Position::Line(line)) => {
                argv.push(format!("+{line}").into());
                argv.push("--".into());
                argv.push(path.into());
            }
            (Style::PlusLineFirst, Position::Line(line)) => {
                argv.push(format!("+{line}").into());
                argv.push(path.into());
            }
            (Style::Colon, Position::Line(line)) => {
                if raw.contains(&b':') {
                    return None;
                }
                argv.push(with_line(line));
            }
            (Style::DashColon, Position::Line(line)) => {
                if raw.contains(&b':') {
                    return None;
                }
                argv.push("--".into());
                argv.push(with_line(line));
            }
            _ => return None,
        }
        Some(argv)
    }

    /// Runs `words` (a program and its arguments) and returns what it printed, if it exits with
    /// 0 and its output is read, all before `deadline`. The output is read on a thread, so an
    /// inherited pipe (a child of the query that keeps running) cannot hold the answer past the
    /// deadline. A program still running at the deadline is killed and reaped. The program gets
    /// the environment changes of the caller and no systemd scope: it is a short query.
    fn query(words: Vec<OsString>, ctx: &Context, deadline: Instant) -> Option<String> {
        let mut child =
            launch::start_with_output(&words, None, ctx.path_var, None, ctx.env, Stdio::piped())
                .ok()?;
        let mut stdout = child.stdout.take()?;
        let (tx, rx) = mpsc::channel();
        std::thread::spawn(move || {
            let mut text = String::new();
            let result = stdout.read_to_string(&mut text).map(|_| text);
            let _ = tx.send(result);
        });
        loop {
            match child.try_wait() {
                Ok(Some(status)) => {
                    if !status.success() {
                        return None;
                    }
                    let remaining = deadline.saturating_duration_since(Instant::now());
                    return match rx.recv_timeout(remaining) {
                        Ok(Ok(text)) => clean_answer(&text),
                        _ => None,
                    };
                }
                Ok(None) => {}
                Err(_) => {
                    let _ = child.kill();
                    let _ = child.wait();
                    return None;
                }
            }
            if Instant::now() >= deadline {
                let _ = child.kill();
                let _ = child.wait();
                return None;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    /// The one word an answer holds, without the line end. Anything with a space or a control
    /// character, or that is empty or long, is not an answer.
    fn clean_answer(text: &str) -> Option<String> {
        let word = text.trim();
        if word.is_empty()
            || word.len() > 255
            || word.chars().any(|c| c.is_whitespace() || c.is_control())
        {
            return None;
        }
        Some(word.to_string())
    }

    #[cfg(test)]
    mod tests {
        use std::path::Path;

        use super::*;

        #[test]
        fn the_program_argument_lists_are_exact() {
            let path = Path::new("/d/it's a \"x\"#%.pdf");
            let argv = |style, position| {
                argv_for(style, OsStr::new("prog"), position, path)
                    .unwrap()
                    .into_iter()
                    .map(|a| a.to_string_lossy().into_owned())
                    .collect::<Vec<_>>()
            };
            assert_eq!(
                argv(Style::PageIndex, Position::Page(3)),
                ["prog", "--page-index=3", "--", "/d/it's a \"x\"#%.pdf"]
            );
            assert_eq!(
                argv(Style::ZathuraPage, Position::Page(7)),
                ["prog", "-P", "7", "/d/it's a \"x\"#%.pdf"]
            );
            assert_eq!(
                argv(Style::OkularPage, Position::Page(2)),
                ["prog", "--page", "2", "--", "/d/it's a \"x\"#%.pdf"]
            );
            assert_eq!(
                argv(Style::PlusLine, Position::Line(12)),
                ["prog", "+12", "--", "/d/it's a \"x\"#%.pdf"]
            );
            assert_eq!(
                argv(Style::PlusLineFirst, Position::Line(4)),
                ["prog", "+4", "/d/it's a \"x\"#%.pdf"]
            );
            assert_eq!(
                argv(Style::Goto, Position::Line(5)),
                ["prog", "--goto", "/d/it's a \"x\"#%.pdf:5"]
            );
        }

        #[test]
        fn a_style_for_the_other_kind_of_position_is_refused() {
            let path = Path::new("/d/a.txt");
            assert!(argv_for(Style::Goto, OsStr::new("code"), Position::Page(1), path).is_none());
            assert!(
                argv_for(
                    Style::PageIndex,
                    OsStr::new("evince"),
                    Position::Line(1),
                    path
                )
                .is_none()
            );
        }

        #[test]
        fn a_path_with_a_colon_is_refused_by_every_path_line_style() {
            let path = Path::new("/d/a:12");
            for style in [Style::Goto, Style::Colon, Style::DashColon] {
                assert!(argv_for(style, OsStr::new("x"), Position::Line(3), path).is_none());
            }
        }

        #[test]
        fn only_pdfs_get_pages_and_only_text_gets_lines() {
            let both = Location {
                page: Some(2),
                line: Some(9),
            };
            assert!(matches!(
                position_for("application/pdf", both),
                Some(Position::Page(2))
            ));
            assert!(matches!(
                position_for("text/markdown", both),
                Some(Position::Line(9))
            ));
            assert!(matches!(
                position_for("application/x-shellscript", both),
                Some(Position::Line(9))
            ));
            let pptx = "application/vnd.openxmlformats-officedocument.presentationml.presentation";
            assert!(position_for(pptx, both).is_none());
            assert!(position_for("application/vnd.oasis.opendocument.text", both).is_none());
        }

        #[test]
        fn an_answer_must_be_one_word() {
            assert_eq!(
                clean_answer("evince.desktop\n"),
                Some("evince.desktop".to_string())
            );
            assert_eq!(clean_answer("\n"), None);
            assert_eq!(clean_answer("two words\n"), None);
            assert_eq!(clean_answer(&"a".repeat(300)), None);
        }

        /// One line per table entry, in table order: its first desktop id, the program, the
        /// position, and the exact arguments after the program. Every entry must be here.
        #[test]
        fn every_entry_has_its_exact_argv() {
            let path = Path::new("/d/it's a \"x\"#%.txt");
            let file = "/d/it's a \"x\"#%.txt";
            let line_target = "/d/it's a \"x\"#%.txt:5";
            let cases: Vec<(&str, &str, Position, Vec<&str>)> = vec![
                (
                    "org.gnome.Evince.desktop",
                    "evince",
                    Position::Page(3),
                    vec!["--page-index=3", "--", file],
                ),
                (
                    "org.gnome.Papers.desktop",
                    "papers",
                    Position::Page(3),
                    vec!["--page-index=3", "--", file],
                ),
                (
                    "atril.desktop",
                    "atril",
                    Position::Page(3),
                    vec!["--page-index=3", "--", file],
                ),
                (
                    "xreader.desktop",
                    "xreader",
                    Position::Page(3),
                    vec!["--page-index=3", "--", file],
                ),
                (
                    "org.kde.okular.desktop",
                    "okular",
                    Position::Page(3),
                    vec!["--page", "3", "--", file],
                ),
                (
                    "org.pwmt.zathura.desktop",
                    "zathura",
                    Position::Page(3),
                    vec!["-P", "3", file],
                ),
                (
                    "code.desktop",
                    "code",
                    Position::Line(5),
                    vec!["--goto", line_target],
                ),
                (
                    "codium.desktop",
                    "codium",
                    Position::Line(5),
                    vec!["--goto", line_target],
                ),
                (
                    "dev.zed.Zed.desktop",
                    "zed",
                    Position::Line(5),
                    vec![line_target],
                ),
                (
                    "sublime_text.desktop",
                    "subl",
                    Position::Line(5),
                    vec![line_target],
                ),
                (
                    "Helix.desktop",
                    "hx",
                    Position::Line(5),
                    vec!["--", line_target],
                ),
                (
                    "micro.desktop",
                    "micro",
                    Position::Line(5),
                    vec!["+5", file],
                ),
                (
                    "nvim.desktop",
                    "nvim",
                    Position::Line(5),
                    vec!["+5", "--", file],
                ),
                (
                    "vim.desktop",
                    "vim",
                    Position::Line(5),
                    vec!["+5", "--", file],
                ),
            ];
            assert_eq!(cases.len(), EDITORS.len(), "every entry needs a case");
            for (editor, (id, program, position, expected)) in EDITORS.iter().zip(cases) {
                assert_eq!(editor.desktop_ids[0], id);
                let mut want: Vec<OsString> = vec![program.into()];
                want.extend(expected.iter().map(|a| OsString::from(*a)));
                let got = argv_for(editor.style, OsStr::new(program), position, path).unwrap();
                assert_eq!(got, want, "{id}");
            }
        }

        /// A terminal editor is a terminal entry, and the GUI apps are not.
        #[test]
        fn terminal_editors_are_the_terminal_entries() {
            let terminal: Vec<&str> = EDITORS
                .iter()
                .filter(|e| e.terminal)
                .map(|e| e.desktop_ids[0])
                .collect();
            assert_eq!(
                terminal,
                [
                    "Helix.desktop",
                    "micro.desktop",
                    "nvim.desktop",
                    "vim.desktop"
                ]
            );
        }

        #[test]
        fn every_desktop_id_belongs_to_one_editor_only() {
            let mut seen = std::collections::HashSet::new();
            for editor in EDITORS {
                assert!(!editor.desktop_ids.is_empty());
                assert!(!editor.programs.is_empty());
                for id in editor.desktop_ids {
                    assert!(id.ends_with(".desktop"), "{id}");
                    assert!(seen.insert(*id), "{id} is listed twice");
                }
            }
        }
    }
}
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn zero_and_huge_numbers_are_dropped() {
        let location = Location {
            page: Some(0),
            line: Some(MAX_POSITION + 1),
        };
        assert_eq!(location.checked(), Location::default());
        let good = Location {
            page: Some(1),
            line: Some(MAX_POSITION),
        };
        assert_eq!(good.checked(), good);
    }

    #[test]
    fn a_location_with_no_numbers_is_none() {
        assert!(Location::default().is_none());
        assert!(
            !Location {
                page: Some(2),
                line: None
            }
            .is_none()
        );
    }
}
