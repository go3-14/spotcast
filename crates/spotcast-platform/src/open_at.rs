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
    use std::time::{Duration, Instant};

    use super::Location;
    use crate::apps;
    use crate::launch;

    /// How long both `xdg-mime` queries may take together. Longer, the query is killed.
    const QUERY_LIMIT: Duration = Duration::from_secs(1);

    /// What the program of a call needs from its caller: the search path, the runtime folder,
    /// the environment changes, the desktop entries and the user's `TERMINAL`. Tests fill it
    /// with their own folders; the real caller fills it from the system.
    pub(crate) struct Context<'a> {
        pub path_var: Option<&'a OsStr>,
        pub runtime_dir: Option<&'a OsStr>,
        pub env: &'a [(OsString, Option<OsString>)],
        pub apps: &'a apps::Env,
        pub terminal: Option<&'a str>,
    }

    /// How a program takes its position. Each variant is one way of the program's own syntax.
    #[derive(Clone, Copy)]
    enum Style {
        /// `evince --page-index=N -- FILE`. The index counts from 1 (see `EDITORS`).
        EvinceIndex,
        /// `zathura -P N FILE`. Pages are numbered from 1 (see `EDITORS`).
        ZathuraPage,
        /// `code --goto FILE:LINE`.
        Goto,
        /// `vim +N -- FILE`. `+N` starts on line N.
        PlusLine,
    }

    /// A page or a line, with the kind of file it applies to.
    #[derive(Clone, Copy)]
    enum Position {
        Page(u32),
        Line(u32),
    }

    /// One program we can start with its position option. `desktop_ids` are the desktop file
    /// names that distributions use for it. The program named in the desktop entry's `Exec`
    /// must be `program` too, or the entry runs something else and the file is opened normally.
    struct Editor {
        desktop_ids: &'static [&'static str],
        program: &'static str,
        style: Style,
        /// Runs in the user's terminal, like the terminal editors.
        terminal: bool,
    }

    /// The programs we start directly. Each option is checked against the program's own
    /// documentation; a program whose option could not be checked is not here.
    ///
    /// - Evince (`--page-index`): the source (GNOME/evince `shell/ev-application.c`, `ev_spawn`)
    ///   adds 1 to the 0-based page it has, so the option takes the physical page counted from 1.
    /// - Zathura (`-P`/`--page`): zathura(1) says "Pages are numbered starting with 1".
    /// - VS Code (`--goto file:line[:character]`): its command-line documentation, and the
    ///   `code --help` of the installed version.
    /// - Neovim and Vim (`+N`, then `--` before the file): `:help +` / `starting.txt`
    ///   ("+{num}: The cursor will be positioned on line num", "--: All arguments after the -- will
    ///   be interpreted as file names"). Both run in the terminal, as their desktop entries say.
    const EDITORS: &[Editor] = &[
        Editor {
            desktop_ids: &["org.gnome.Evince.desktop", "evince.desktop"],
            program: "evince",
            style: Style::EvinceIndex,
            terminal: false,
        },
        Editor {
            desktop_ids: &["org.pwmt.zathura.desktop", "zathura.desktop"],
            program: "zathura",
            style: Style::ZathuraPage,
            terminal: false,
        },
        Editor {
            desktop_ids: &["code.desktop", "com.microsoft.VSCode.desktop"],
            program: "code",
            style: Style::Goto,
            terminal: false,
        },
        Editor {
            desktop_ids: &["nvim.desktop"],
            program: "nvim",
            style: Style::PlusLine,
            terminal: true,
        },
        Editor {
            desktop_ids: &["vim.desktop"],
            program: "vim",
            style: Style::PlusLine,
            terminal: true,
        },
    ];

    /// Starts the program that opens `path` at `location`, and returns its child process. Returns
    /// `None` for every case the caller must handle by opening the file normally: no page or
    /// line that applies, an unknown app, a desktop entry that runs something else, a program
    /// that is missing, no terminal for a terminal editor, or a failure to start.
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
        let editor = EDITORS
            .iter()
            .find(|e| e.desktop_ids.contains(&desktop_id.as_str()))?;
        if !apps::plain_id(&desktop_id) {
            return None;
        }
        // The desktop entry must start this very program. Flatpak, snap and wrappers are not
        // guessed at: the file is opened normally.
        let command = apps::command_in(ctx.apps, &desktop_id).ok()?;
        let exec_name = Path::new(command.argv.first()?).file_name()?;
        if exec_name != OsStr::new(editor.program) {
            return None;
        }
        launch::find_program(OsStr::new(editor.program), ctx.path_var).ok()?;
        let argv = argv_for(editor.style, editor.program, position, path)?;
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

    /// The whole command for one editor: the program, then its option and the path. The
    /// path is one argument, never split. A style that does not fit the position gives `None`.
    fn argv_for(
        style: Style,
        program: &str,
        position: Position,
        path: &Path,
    ) -> Option<Vec<OsString>> {
        let mut argv: Vec<OsString> = vec![program.into()];
        match (style, position) {
            (Style::EvinceIndex, Position::Page(page)) => {
                argv.push(format!("--page-index={page}").into());
                argv.push("--".into());
                argv.push(path.into());
            }
            (Style::ZathuraPage, Position::Page(page)) => {
                argv.push("-P".into());
                argv.push(page.to_string().into());
                argv.push(path.into());
            }
            (Style::Goto, Position::Line(line)) => {
                // `code --goto` splits at the last colons, so a name with a colon could be read
                // differently. Such a file is opened normally.
                if path.as_os_str().as_bytes().contains(&b':') {
                    return None;
                }
                let mut target = path.as_os_str().to_owned();
                target.push(format!(":{line}"));
                argv.push("--goto".into());
                argv.push(target);
            }
            (Style::PlusLine, Position::Line(line)) => {
                argv.push(format!("+{line}").into());
                argv.push("--".into());
                argv.push(path.into());
            }
            _ => return None,
        }
        Some(argv)
    }

    /// Runs `words` (a program and its arguments) and returns what it printed, trimmed, if it
    /// exits with 0 before `deadline`. A program still running at the deadline is killed and
    /// reaped, and the answer is `None`. The program gets no systemd scope: it is a short query.
    fn query(words: Vec<OsString>, ctx: &Context, deadline: Instant) -> Option<String> {
        let mut child =
            launch::start_with_output(&words, None, ctx.path_var, None, &[], Stdio::piped())
                .ok()?;
        loop {
            match child.try_wait() {
                Ok(Some(status)) => {
                    if !status.success() {
                        return None;
                    }
                    let mut text = String::new();
                    child.stdout.take()?.read_to_string(&mut text).ok()?;
                    return clean_answer(&text);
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
                argv_for(style, "prog", position, path)
                    .unwrap()
                    .into_iter()
                    .map(|a| a.to_string_lossy().into_owned())
                    .collect::<Vec<_>>()
            };
            assert_eq!(
                argv(Style::EvinceIndex, Position::Page(3)),
                ["prog", "--page-index=3", "--", "/d/it's a \"x\"#%.pdf"]
            );
            assert_eq!(
                argv(Style::ZathuraPage, Position::Page(7)),
                ["prog", "-P", "7", "/d/it's a \"x\"#%.pdf"]
            );
            assert_eq!(
                argv(Style::PlusLine, Position::Line(12)),
                ["prog", "+12", "--", "/d/it's a \"x\"#%.pdf"]
            );
            assert_eq!(
                argv(Style::Goto, Position::Line(5)),
                ["prog", "--goto", "/d/it's a \"x\"#%.pdf:5"]
            );
        }

        #[test]
        fn a_style_for_the_other_kind_of_position_is_refused() {
            let path = Path::new("/d/a.txt");
            assert!(argv_for(Style::Goto, "code", Position::Page(1), path).is_none());
            assert!(argv_for(Style::EvinceIndex, "evince", Position::Line(1), path).is_none());
        }

        #[test]
        fn a_path_with_a_colon_is_not_sent_to_code() {
            let path = Path::new("/d/a:12");
            assert!(argv_for(Style::Goto, "code", Position::Line(3), path).is_none());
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

        #[test]
        fn every_table_entry_has_ids_ending_in_desktop() {
            for editor in EDITORS {
                assert!(!editor.desktop_ids.is_empty());
                for id in editor.desktop_ids {
                    assert!(id.ends_with(".desktop"), "{id}");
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
