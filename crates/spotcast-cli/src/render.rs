//! Turning engine answers into text for people. Nothing here prints, so it is easy to test.

use std::path::{MAIN_SEPARATOR, Path};

use spotcast_proto::{
    AppItem, FailureInfo, FolderInfo, ImageTextStatus, KindProgress, MeaningStatus, Part,
    PdfStatus, PhotoStatus, Reason, ResultItem, SettingsInfo, StatusInfo,
};

use crate::photos::escape_control;

const BOLD: &str = "\x1b[1m";
const RESET: &str = "\x1b[0m";

/// Shows the home folder as `~`.
pub fn shorten_home(path: &str, home: Option<&Path>) -> String {
    let Some(home) = home else {
        return path.to_string();
    };
    match Path::new(path).strip_prefix(home) {
        Ok(rest) if rest.as_os_str().is_empty() => "~".to_string(),
        Ok(rest) => format!("~{MAIN_SEPARATOR}{}", rest.display()),
        Err(_) => path.to_string(),
    }
}

/// The text of the parts. Control characters are made visible, and, if `bold`, the
/// matched parts are written in bold.
pub fn parts_text(parts: &[Part], bold: bool) -> String {
    let mut out = String::new();
    for part in parts {
        let text = escape_control(&part.text);
        if bold && part.hit {
            out.push_str(BOLD);
            out.push_str(&text);
            out.push_str(RESET);
        } else {
            out.push_str(&text);
        }
    }
    out
}

pub fn result_lines(item: &ResultItem, home: Option<&Path>, bold: bool) -> Vec<String> {
    let folder = Path::new(&item.path)
        .parent()
        .map(|p| p.to_string_lossy().into_owned())
        .unwrap_or_default();
    let mut lines = vec![
        parts_text(&item.name_parts, bold),
        format!("  {}", escape_control(&shorten_home(&folder, home))),
    ];
    if let Some(words) = picture_labels(item) {
        lines.push(format!("  {words}"));
    }
    if !item.snippet_parts.is_empty() {
        let mut place = match item.line {
            Some(line) => format!("{line}: "),
            None => place_label(item),
        };
        if item.reason == Reason::Meaning && picture_labels(item).is_none() {
            // Nothing is highlighted, so the row says why it is here.
            place = format!("Similar meaning · {place}");
        }
        lines.push(format!(
            "  {place}{}",
            parts_text(&item.snippet_parts, bold)
        ));
    }
    lines
}

/// The words for a picture: its usual label first (contents is "Text in picture" for a
/// picture), then "looks like it" when it also looks like the query. "Looks like it" has a
/// capital when it stands alone. None when there is nothing to say: a plain name match, or a
/// photo that is only a look. The same rules as the launcher.
pub fn picture_labels(item: &ResultItem) -> Option<String> {
    if item.kind != "image" {
        return None;
    }
    let usual = |way: Reason| match way {
        Reason::Contents => Some("Text in picture"),
        Reason::Meaning => Some("Similar meaning"),
        Reason::SimilarName => Some("Similar name"),
        Reason::Spelling => Some("Spelling"),
        Reason::Path => Some("Path"),
        _ => None,
    };
    // Found by its text: "Similar meaning" is left out, to keep the label short. `also` keeps every reason.
    let by_text = std::iter::once(item.reason)
        .chain(item.also.iter().copied())
        .any(|way| way == Reason::Contents);
    let mut words: Vec<&str> = Vec::new();
    for way in std::iter::once(item.reason).chain(item.also.iter().copied()) {
        if way == Reason::LooksLike || (by_text && way == Reason::Meaning) {
            continue;
        }
        if let Some(word) = usual(way).filter(|w| !words.contains(w)) {
            words.push(word);
        }
    }
    if item.also.contains(&Reason::LooksLike) {
        words.push(if words.is_empty() {
            "Looks like it"
        } else {
            "looks like it"
        });
    }
    (!words.is_empty()).then(|| words.join(", "))
}

/// Where a hit is in a document, as "slide 3 · Results", "page 2", or the heading alone,
/// followed by ": ". Presentations say slide. An empty string when the place is not known.
fn place_label(item: &ResultItem) -> String {
    let mut parts = Vec::new();
    if let Some(page) = item.page {
        let word = if item.kind == "presentation" {
            "slide"
        } else {
            "page"
        };
        parts.push(format!("{word} {page}"));
    }
    if let Some(heading) = item.heading.as_deref() {
        parts.push(escape_control(&short_heading(heading)));
    }
    if parts.is_empty() {
        String::new()
    } else {
        format!("{}: ", parts.join(" · "))
    }
}

/// A heading on one line, at most 60 characters. A longer one ends with an ellipsis.
fn short_heading(heading: &str) -> String {
    let one_line = heading.split_whitespace().collect::<Vec<_>>().join(" ");
    if one_line.chars().count() <= 60 {
        return one_line;
    }
    let mut short: String = one_line.chars().take(59).collect();
    short.push('…');
    short
}

/// The files, then a "Photos" part with the folder of each photo. A blank line stands
/// between results.
pub fn search_lines(
    items: &[ResultItem],
    photos: &[ResultItem],
    home: Option<&Path>,
    bold: bool,
) -> Vec<String> {
    let mut lines = Vec::new();
    for item in items {
        if !lines.is_empty() {
            lines.push(String::new());
        }
        lines.extend(result_lines(item, home, bold));
    }
    if !photos.is_empty() {
        if !lines.is_empty() {
            lines.push(String::new());
        }
        lines.push(if bold {
            format!("{BOLD}Photos{RESET}")
        } else {
            "Photos".to_string()
        });
        lines.push(String::new());
        lines.extend(photo_lines(photos, home, bold));
    }
    lines
}

/// The applications that matched, under a heading. Empty when there are none.
pub fn app_lines(apps: &[AppItem], bold: bool) -> Vec<String> {
    if apps.is_empty() {
        return Vec::new();
    }
    let heading = if bold {
        format!("{BOLD}Applications{RESET}")
    } else {
        "Applications".to_string()
    };
    let mut lines = vec![heading, String::new()];
    for app in apps {
        lines.push(parts_text(&app.name_parts, bold));
        if let Some(comment) = &app.comment {
            lines.push(format!("  {}", escape_control(comment)));
        }
    }
    lines
}

/// Photos with their folders, a blank line between them. No heading.
pub fn photo_lines(photos: &[ResultItem], home: Option<&Path>, bold: bool) -> Vec<String> {
    let mut lines = Vec::new();
    for (i, photo) in photos.iter().enumerate() {
        if i > 0 {
            lines.push(String::new());
        }
        lines.extend(result_lines(photo, home, bold));
    }
    lines
}

pub fn folder_line(folder: &FolderInfo, home: Option<&Path>) -> String {
    let path = escape_control(&shorten_home(&folder.path, home));
    let mut notes = Vec::new();
    if folder.state != "ready" {
        notes.push(escape_control(&folder.state));
    }
    if folder.read_images {
        notes.push("reads text in pictures".to_string());
    }
    if notes.is_empty() {
        path
    } else {
        format!("{path}  ({})", notes.join(", "))
    }
}

/// A folder path that is not from the engine's list, such as one just removed.
pub fn folder_line_for(path: &str, home: Option<&Path>) -> String {
    escape_control(&shorten_home(path, home))
}

pub fn failure_line(failure: &FailureInfo, home: Option<&Path>) -> String {
    format!(
        "{}: {} ({}, tried {} times)",
        escape_control(&shorten_home(&failure.path, home)),
        escape_control(&failure.error),
        escape_control(&failure.job),
        failure.attempts
    )
}

/// 1204 becomes "1,204".
pub fn number(n: u64) -> String {
    let digits = n.to_string();
    let mut out = String::new();
    for (i, c) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(c);
    }
    out
}

fn count(n: u64, one: &str, many: &str) -> String {
    format!("{} {}", number(n), if n == 1 { one } else { many })
}

/// The settings, one per line, in plain words.
pub fn settings_lines(settings: &SettingsInfo, home: Option<&Path>) -> Vec<String> {
    let on_off = |on: bool| if on { "on" } else { "off" };
    let battery = match settings.battery.as_str() {
        "pause" => "no indexing at all",
        "normal" => "full speed, no rests",
        _ => "slow, resting three times as long as the work",
    };
    let mut lines = vec![
        format!("Reading the text of files: {}", on_off(settings.contents)),
        format!("Indexing photos: {}", on_off(settings.photos)),
        format!("On battery: {battery}"),
    ];
    if settings.excluded.is_empty() {
        lines.push("Left out: nothing".to_string());
    } else {
        lines.push("Left out:".to_string());
        lines.extend(
            settings
                .excluded
                .iter()
                .map(|path| format!("  {}", folder_line_for(path, home))),
        );
    }
    lines.push(match settings.max_index_mb {
        Some(mb) => format!("Index size limit: {} MB", number(mb)),
        None => "Index size limit: none".to_string(),
    });
    lines
}

/// One megabyte, as the engine counts a limit: 1,048,576 bytes.
const MEGABYTE: u64 = 1024 * 1024;

/// The size of the index, and its limit when there is one, in whole megabytes.
pub fn index_line(index: &spotcast_proto::IndexStatus) -> String {
    let mb = index.bytes / MEGABYTE;
    match index.limit {
        Some(limit) => format!(
            "Index size: {} MB of {} MB",
            number(mb),
            number(limit / MEGABYTE)
        ),
        None => format!("Index size: {} MB, no limit", number(mb)),
    }
}

/// How long is left, in words, such as "about 4 minutes left".
pub fn time_left(seconds: u64) -> String {
    if seconds < 60 {
        return "less than a minute left".to_string();
    }
    let (n, unit) = if seconds < 3600 {
        ((seconds + 30) / 60, "minute")
    } else {
        ((seconds + 1800) / 3600, "hour")
    };
    let plural = if n == 1 { "" } else { "s" };
    format!("about {n} {unit}{plural} left")
}

/// One line about photos, while some are waiting.
fn photo_line(photos: &PhotoStatus, progress: &KindProgress) -> Option<String> {
    if photos.waiting == 0 {
        None
    } else if photos.model == "ready" {
        let time = progress
            .seconds_left
            .map(|s| format!(", {}", time_left(s)))
            .unwrap_or_default();
        Some(format!(
            "Photos: {} ready, {} left{time}",
            number(photos.indexed),
            number(photos.waiting)
        ))
    } else {
        Some(
            "Photo search is off, because its model is not downloaded. Run `spotcast photos setup` (about 690 MB)."
                .to_string(),
        )
    }
}

/// One line about PDFs, while some are waiting for the library that reads them.
fn pdf_line(pdf: &PdfStatus) -> Option<String> {
    if pdf.waiting == 0 || pdf.library == "ready" {
        None
    } else {
        Some(format!(
            "PDFs are waiting, because their reader is not downloaded: {} waiting. Run `spotcast documents setup` (about 28 MB).",
            number(pdf.waiting)
        ))
    }
}

/// One line about meaning search, while documents wait for their passage vectors.
fn meaning_line(meaning: &MeaningStatus) -> Option<String> {
    if meaning.waiting == 0 {
        None
    } else if meaning.model == "ready" {
        Some(format!(
            "Meaning search: {} waiting to be read in the background.",
            count(meaning.waiting, "file", "files")
        ))
    } else {
        Some(format!(
            "Meaning search is waiting for its model: {} waiting. Run `spotcast documents setup`.",
            count(meaning.waiting, "file", "files")
        ))
    }
}

/// One line about documents whose meaning could not be read. Shown even when nothing waits.
fn meaning_failed_line(meaning: &MeaningStatus) -> Option<String> {
    (meaning.failed > 0).then(|| {
        format!(
            "Meaning search could not read {}. They are still found by name and by their words.",
            count(meaning.failed, "file", "files")
        )
    })
}

/// One line about text in pictures, while a folder has it switched on.
fn image_text_line(image_text: &ImageTextStatus) -> Option<String> {
    if image_text.folders == 0 {
        None
    } else if image_text.model != "ready" {
        Some(format!(
            "Text in pictures and scans is switched on for {}, but its reader is not installed. Run `spotcast ocr setup`.",
            count(image_text.folders, "folder", "folders")
        ))
    } else if image_text.waiting > 0 {
        Some(format!(
            "Text in pictures and scans: {} waiting to be read in the background.",
            count(image_text.waiting, "file", "files")
        ))
    } else {
        Some(format!(
            "Text in pictures and scans is read in {}.",
            count(image_text.folders, "folder", "folders")
        ))
    }
}

/// What the engine is doing, in plain words.
pub fn status_lines(status: &StatusInfo) -> Vec<String> {
    let left = status.waiting + status.retrying + status.running;
    let mut lines = Vec::new();
    let text_time = status
        .progress
        .text
        .seconds_left
        .map(|s| format!(", {}", time_left(s)))
        .unwrap_or_default();
    lines.push(if status.folders == 0 {
        "No folders yet. Add one with `spotcast folders add <path>`.".to_string()
    } else if status.paused {
        format!("Paused: {} left to read", count(left, "file", "files"))
    } else if status.index.full {
        // Held work is not counted as left, so there is no time to give.
        "Index full: new files are found by name only".to_string()
    } else if left > 0 {
        format!("Indexing: {} left{text_time}", count(left, "file", "files"))
    } else if status.scanning {
        format!(
            "Scanning: {} found so far",
            count(status.files, "file", "files")
        )
    } else {
        format!(
            "Up to date: {} in {}",
            count(status.files, "file", "files"),
            count(status.folders, "folder", "folders")
        )
    });
    if let Some(line) = photo_line(&status.photos, &status.progress.photos) {
        lines.push(line);
    }
    if let Some(line) = pdf_line(&status.pdf) {
        lines.push(line);
    }
    if let Some(line) = meaning_line(&status.meaning) {
        lines.push(line);
    }
    if let Some(line) = meaning_failed_line(&status.meaning) {
        lines.push(line);
    }
    if let Some(line) = image_text_line(&status.image_text) {
        lines.push(line);
    }
    if status.on_battery && left > 0 && !status.paused {
        lines.push("On battery, so indexing goes slowly.".to_string());
    }
    if status.unwatched > 0 {
        lines.push(format!(
            "{} not watched for changes. They are checked again now and then.",
            count(status.unwatched, "folder is", "folders are")
        ));
    }
    // Older engines send no index, and then there is no size to show.
    if status.index != spotcast_proto::IndexStatus::default() {
        lines.push(index_line(&status.index));
    }
    for problem in &status.problems {
        lines.push(format!("Problem: {}", escape_control(problem)));
    }
    lines
}

#[cfg(test)]
mod tests {
    use super::*;
    use spotcast_proto::{ProgressInfo, Reason};

    fn item() -> ResultItem {
        ResultItem {
            id: 1,
            path: "/home/u/docs/quarterly.txt".into(),
            name: "quarterly.txt".into(),
            kind: "text".into(),
            modified: 0,
            name_parts: vec![Part::hit("quar"), Part::plain("terly.txt")],
            snippet_parts: vec![
                Part::plain("the "),
                Part::hit("quarter"),
                Part::plain("ly plan"),
            ],
            line: Some(12),
            page: None,
            heading: None,
            reason: Reason::Contents,
            score: None,
            also: Vec::new(),
        }
    }

    fn photo(name: &str) -> ResultItem {
        ResultItem {
            id: 2,
            path: format!("/home/u/Pictures/trip/{name}"),
            name: name.into(),
            kind: "image".into(),
            modified: 0,
            name_parts: vec![Part::plain(name)],
            snippet_parts: vec![],
            line: None,
            page: None,
            heading: None,
            reason: Reason::LooksLike,
            score: Some(0.2),
            also: Vec::new(),
        }
    }

    #[test]
    fn a_picture_says_how_it_was_found_once() {
        let mut picture = photo("trip.jpg");
        picture.reason = Reason::Contents;
        picture.snippet_parts = vec![Part::hit("gate")];
        picture.also = vec![Reason::LooksLike];
        let lines = result_lines(&picture, None, false);
        assert_eq!(lines[2], "  Text in picture, looks like it");
        assert_eq!(lines[3], "  gate");
        picture.also.clear();
        assert_eq!(picture_labels(&picture).as_deref(), Some("Text in picture"));
        let mut by_meaning = photo("trip.jpg");
        by_meaning.reason = Reason::Meaning;
        by_meaning.also = vec![Reason::LooksLike];
        assert_eq!(
            picture_labels(&by_meaning).as_deref(),
            Some("Similar meaning, looks like it")
        );
        // Found by its text too: "Similar meaning" is left out, `also` keeps it.
        let mut text_and_meaning = photo("trip.jpg");
        text_and_meaning.reason = Reason::Meaning;
        text_and_meaning.also = vec![Reason::Contents, Reason::LooksLike];
        assert_eq!(
            picture_labels(&text_and_meaning).as_deref(),
            Some("Text in picture, looks like it")
        );
        assert_eq!(
            text_and_meaning.also,
            vec![Reason::Contents, Reason::LooksLike]
        );
        text_and_meaning.also = vec![Reason::Contents];
        assert_eq!(
            picture_labels(&text_and_meaning).as_deref(),
            Some("Text in picture")
        );
        let mut by_name = photo("trip.jpg");
        by_name.reason = Reason::Name;
        by_name.also = vec![Reason::LooksLike];
        assert_eq!(picture_labels(&by_name).as_deref(), Some("Looks like it"));
        by_name.reason = Reason::Path;
        by_name.also = Vec::new();
        assert_eq!(picture_labels(&by_name).as_deref(), Some("Path"));
        by_name.reason = Reason::SimilarName;
        by_name.also = vec![Reason::LooksLike];
        assert_eq!(
            picture_labels(&by_name).as_deref(),
            Some("Similar name, looks like it")
        );
        // A photo that is only a look, and a text file, keep their lines.
        let only_look = photo("trip.jpg");
        assert_eq!(result_lines(&only_look, None, false).len(), 2);
        assert_eq!(picture_labels(&item()), None);
    }

    #[test]
    fn a_hit_by_meaning_says_so_before_its_line() {
        let mut found = item();
        found.reason = Reason::Meaning;
        found.snippet_parts = vec![Part::plain("feed the levain")];
        let lines = result_lines(&found, None, true);
        assert_eq!(lines[2], "  Similar meaning · 12: feed the levain");
        found.line = None;
        found.page = Some(2);
        assert_eq!(
            result_lines(&found, None, false)[2],
            "  Similar meaning · page 2: feed the levain"
        );
    }

    #[test]
    fn applications_come_first_under_a_heading_with_their_comment() {
        let apps = vec![
            AppItem {
                id: "firefox.desktop".into(),
                name: "Firefox".into(),
                comment: Some("Browse the web".into()),
                icon: None,
                name_parts: vec![Part::hit("Fire"), Part::plain("fox")],
            },
            AppItem {
                id: "fire.desktop".into(),
                name: "Fire".into(),
                comment: None,
                icon: None,
                name_parts: vec![Part::plain("Fire")],
            },
        ];
        assert_eq!(
            app_lines(&apps, false),
            ["Applications", "", "Firefox", "  Browse the web", "Fire",]
        );
        assert!(app_lines(&[], false).is_empty());
        assert!(app_lines(&apps, true)[0].contains("\x1b[1m"));
    }

    #[test]
    fn photos_come_after_the_files_with_their_folders() {
        let home = Path::new("/home/u");
        let lines = search_lines(
            &[item()],
            &[photo("bus.jpg"), photo("car.jpg")],
            Some(home),
            false,
        );
        // Windows shows its own separator after the `~`.
        let lines: Vec<String> = lines.iter().map(|l| l.replace('\\', "/")).collect();
        assert_eq!(
            lines,
            [
                "quarterly.txt",
                "  ~/docs",
                "  12: the quarterly plan",
                "",
                "Photos",
                "",
                "bus.jpg",
                "  ~/Pictures/trip",
                "",
                "car.jpg",
                "  ~/Pictures/trip",
            ]
        );
    }

    #[test]
    fn similar_photos_are_listed_without_a_heading() {
        let lines = photo_lines(&[photo("bus.jpg"), photo("car.jpg")], None, false);
        // Each photo is its name and its folder, with a blank line between the two.
        assert_eq!(lines.len(), 5, "{lines:?}");
        assert_eq!(lines[0], "bus.jpg");
        assert_eq!(lines[2], "");
        assert_eq!(lines[3], "car.jpg");
        assert!(lines[1].starts_with("  ") && lines[4].starts_with("  "));
        assert!(!lines.iter().any(|l| l == "Photos"));
        assert!(photo_lines(&[], None, false).is_empty());
    }

    #[test]
    fn only_photos_still_get_the_heading_and_no_files_means_no_blank_start() {
        let lines = search_lines(&[], &[photo("bus.jpg")], None, false);
        assert_eq!(lines[0], "Photos");
        assert!(search_lines(&[], &[], None, false).is_empty());
        // Files alone have no heading.
        assert!(!search_lines(&[item()], &[], None, false).contains(&"Photos".to_string()));
    }

    #[test]
    fn photo_names_cannot_inject_escape_codes() {
        let lines = search_lines(&[], &[photo("bad\x1b[2Jname.jpg")], None, false);
        assert!(lines.iter().all(|l| !l.contains('\x1b')));
    }

    fn status() -> StatusInfo {
        StatusInfo {
            version: "0.1.0".into(),
            files: 98112,
            folders: 2,
            waiting: 0,
            retrying: 0,
            running: 0,
            failed: 0,
            paused: false,
            on_battery: false,
            scanning: false,
            watched: 10,
            unwatched: 0,
            photos: PhotoStatus {
                indexed: 0,
                waiting: 0,
                model: "ready".into(),
            },
            pdf: PdfStatus::default(),
            meaning: MeaningStatus::default(),
            image_text: ImageTextStatus::default(),
            problems: vec![],
            progress: ProgressInfo::default(),
            index: spotcast_proto::IndexStatus::default(),
        }
    }

    #[test]
    fn time_left_is_said_in_words() {
        assert_eq!(time_left(30), "less than a minute left");
        assert_eq!(time_left(60), "about 1 minute left");
        assert_eq!(time_left(240), "about 4 minutes left");
        assert_eq!(time_left(7200), "about 2 hours left");
    }

    #[test]
    fn the_settings_say_what_is_on_and_what_is_left_out() {
        let settings = SettingsInfo {
            contents: false,
            photos: true,
            battery: "pause".into(),
            excluded: vec!["/data/docs/private".into()],
            max_index_mb: Some(2000),
        };
        let lines = settings_lines(&settings, None);
        assert_eq!(lines[0], "Reading the text of files: off");
        assert_eq!(lines[1], "Indexing photos: on");
        assert!(lines[2].contains("no indexing"));
        assert_eq!(lines[3], "Left out:");
        assert!(lines[4].contains("/data/docs/private"));
    }

    #[test]
    fn the_time_left_is_shown_only_when_known() {
        let mut known = status();
        known.waiting = 500;
        known.progress.text = KindProgress {
            done: 100,
            left: 500,
            seconds_left: Some(240),
        };
        let lines = status_lines(&known);
        assert!(lines[0].ends_with(", about 4 minutes left"), "{lines:?}");
        known.progress.text.seconds_left = None;
        let lines = status_lines(&known);
        assert!(!lines[0].contains("left,"), "{lines:?}");
    }

    #[test]
    fn the_home_folder_is_shown_as_a_tilde() {
        let home = Path::new("/home/u");
        assert_eq!(shorten_home("/home/u", Some(home)), "~");
        assert_eq!(
            shorten_home("/home/u/docs", Some(home)),
            format!("~{MAIN_SEPARATOR}docs")
        );
        // Not "/home/u2".
        assert_eq!(shorten_home("/home/u2/docs", Some(home)), "/home/u2/docs");
        assert_eq!(shorten_home("/srv/x", Some(home)), "/srv/x");
        assert_eq!(shorten_home("/home/u/x", None), "/home/u/x");
    }

    #[test]
    fn a_result_shows_name_folder_and_snippet_with_its_line() {
        let lines = result_lines(&item(), Some(Path::new("/home/u")), false);
        assert_eq!(
            lines,
            [
                "quarterly.txt".to_string(),
                format!("  ~{MAIN_SEPARATOR}docs"),
                "  12: the quarterly plan".to_string()
            ]
        );
    }

    #[test]
    fn matches_are_bold_only_when_asked() {
        let bold = result_lines(&item(), None, true);
        assert_eq!(bold[0], "\x1b[1mquar\x1b[0mterly.txt");
        assert!(bold[2].contains("\x1b[1mquarter\x1b[0m"));
        assert!(!result_lines(&item(), None, false)[0].contains('\x1b'));
    }

    #[test]
    fn a_slide_or_page_is_named_with_its_heading_and_a_heading_can_stand_alone() {
        let mut slide = item();
        slide.line = None;
        slide.kind = "presentation".into();
        slide.page = Some(3);
        slide.heading = Some("Results".into());
        assert!(result_lines(&slide, None, false)[2].starts_with("  slide 3 · Results: "));
        let mut page = item();
        page.line = None;
        page.page = Some(2);
        assert!(result_lines(&page, None, false)[2].starts_with("  page 2: "));
        let mut heading_only = item();
        heading_only.line = None;
        heading_only.heading = Some("Intro   to\nthe plan".into());
        assert!(result_lines(&heading_only, None, false)[2].starts_with("  Intro to the plan: "));
        let mut long = item();
        long.line = None;
        long.kind = "presentation".into();
        long.page = Some(1);
        long.heading = Some("x".repeat(100));
        let line = result_lines(&long, None, false)[2].clone();
        assert!(
            line.starts_with(&format!("  slide 1 · {}…: ", "x".repeat(59))),
            "{line}"
        );
    }

    #[test]
    fn a_name_only_result_has_two_lines_and_a_page_is_named() {
        let mut only_name = item();
        only_name.snippet_parts.clear();
        assert_eq!(result_lines(&only_name, None, false).len(), 2);
        let mut paged = item();
        paged.line = None;
        paged.page = Some(3);
        assert!(result_lines(&paged, None, false)[2].starts_with("  page 3: "));
    }

    #[test]
    fn control_characters_never_reach_the_terminal() {
        let mut bad = item();
        bad.name_parts = vec![Part::plain("evil\x1b[31m.txt"), Part::hit("\u{7}x")];
        bad.snippet_parts = vec![Part::plain("a\x1b]0;title\u{7}b\nc")];
        bad.path = "/tmp/dir\x1b[2J/evil.txt".into();
        for bold in [false, true] {
            for line in result_lines(&bad, None, bold) {
                let without_bold = line.replace(BOLD, "").replace(RESET, "");
                assert!(!without_bold.chars().any(char::is_control), "{line:?}");
            }
        }
        let folder = FolderInfo {
            id: 1,
            path: "/x\x1b[0m".into(),
            state: "ready".into(),
            added_at: 0,
            read_images: false,
        };
        assert!(!folder_line(&folder, None).contains('\x1b'));
    }

    #[test]
    fn numbers_get_separators() {
        assert_eq!(number(0), "0");
        assert_eq!(number(999), "999");
        assert_eq!(number(1000), "1,000");
        assert_eq!(number(1204), "1,204");
        assert_eq!(number(98112), "98,112");
        assert_eq!(number(1_234_567), "1,234,567");
    }

    #[test]
    fn the_index_size_is_shown_against_its_limit_and_full_says_so() {
        let mut s = status();
        s.index = spotcast_proto::IndexStatus {
            bytes: 512 * MEGABYTE,
            limit: Some(2000 * MEGABYTE),
            full: false,
        };
        assert!(status_lines(&s).contains(&"Index size: 512 MB of 2,000 MB".to_string()));
        s.index.full = true;
        s.index.bytes = 2000 * MEGABYTE;
        let lines = status_lines(&s);
        assert_eq!(lines[0], "Index full: new files are found by name only");
        assert!(!lines.iter().any(|l| l.contains("left")), "{lines:?}");
        s.index = spotcast_proto::IndexStatus {
            bytes: 3 * MEGABYTE,
            limit: None,
            full: false,
        };
        assert!(status_lines(&s).contains(&"Index size: 3 MB, no limit".to_string()));
    }

    #[test]
    fn status_speaks_plainly() {
        assert_eq!(
            status_lines(&status()),
            ["Up to date: 98,112 files in 2 folders"]
        );

        let mut busy = status();
        busy.waiting = 1000;
        busy.running = 204;
        assert_eq!(status_lines(&busy), ["Indexing: 1,204 files left"]);
        busy.on_battery = true;
        assert_eq!(
            status_lines(&busy)[1],
            "On battery, so indexing goes slowly."
        );
        busy.paused = true;
        assert_eq!(status_lines(&busy), ["Paused: 1,204 files left to read"]);

        let mut scanning = status();
        scanning.scanning = true;
        assert_eq!(
            status_lines(&scanning),
            ["Scanning: 98,112 files found so far"]
        );

        let mut none = status();
        none.folders = 0;
        assert!(status_lines(&none)[0].starts_with("No folders yet."));

        let mut one = status();
        one.files = 1;
        one.folders = 1;
        assert_eq!(status_lines(&one), ["Up to date: 1 file in 1 folder"]);
    }

    #[test]
    fn photos_say_how_many_are_left_or_that_search_is_off() {
        let mut s = status();
        s.photos = PhotoStatus {
            indexed: 120,
            waiting: 492,
            model: "ready".into(),
        };
        assert_eq!(status_lines(&s)[1], "Photos: 120 ready, 492 left");

        s.photos.model = "missing".into();
        assert_eq!(
            status_lines(&s)[1],
            "Photo search is off, because its model is not downloaded. Run `spotcast photos setup` (about 690 MB)."
        );

        // Nothing waiting: no photo line, whatever the model.
        s.photos.waiting = 0;
        assert_eq!(status_lines(&s).len(), 1);
    }

    #[test]
    fn waiting_pdfs_say_how_to_get_the_reader() {
        let mut s = status();
        s.pdf = PdfStatus {
            waiting: 1204,
            library: "missing".into(),
        };
        assert_eq!(
            status_lines(&s)[1],
            "PDFs are waiting, because their reader is not downloaded: 1,204 waiting. Run `spotcast documents setup` (about 28 MB)."
        );
        // Not counted as work left: the status still says up to date.
        assert_eq!(status_lines(&s)[0], "Up to date: 98,112 files in 2 folders");

        s.pdf.library = "ready".into();
        assert_eq!(status_lines(&s).len(), 1);
    }

    #[test]
    fn meaning_work_has_one_line_and_says_how_to_get_the_model() {
        let mut s = status();
        assert_eq!(status_lines(&s).len(), 1);
        s.meaning = MeaningStatus {
            waiting: 3,
            model: "missing".into(),
            failed: 0,
        };
        assert_eq!(
            status_lines(&s)[1],
            "Meaning search is waiting for its model: 3 files waiting. Run `spotcast documents setup`."
        );
        // Not counted as work left.
        assert_eq!(status_lines(&s)[0], "Up to date: 98,112 files in 2 folders");
        s.meaning.model = "ready".into();
        assert_eq!(
            status_lines(&s)[1],
            "Meaning search: 3 files waiting to be read in the background."
        );
        s.meaning.waiting = 0;
        assert_eq!(status_lines(&s).len(), 1);

        // Failures are said even when nothing waits.
        s.meaning.failed = 2;
        assert_eq!(
            status_lines(&s)[1],
            "Meaning search could not read 2 files. They are still found by name and by their words."
        );
    }

    #[test]
    fn status_lists_problems_and_unwatched_folders() {
        let mut s = status();
        s.unwatched = 3;
        s.problems = vec!["The folder /mnt/usb cannot be read right now.".into()];
        let lines = status_lines(&s);
        assert_eq!(lines.len(), 3);
        assert!(lines[1].starts_with("3 folders are not watched"));
        assert_eq!(
            lines[2],
            "Problem: The folder /mnt/usb cannot be read right now."
        );
    }

    fn ready_copy() -> FolderInfo {
        FolderInfo {
            id: 1,
            path: "/home/u/docs".into(),
            state: "ready".into(),
            added_at: 0,
            read_images: false,
        }
    }

    #[test]
    fn picture_text_has_a_status_line_only_while_a_folder_has_it() {
        let mut status = status();
        assert!(!status_lines(&status).iter().any(|l| l.contains("pictures")));
        status.image_text = ImageTextStatus {
            waiting: 0,
            folders: 1,
            model: "missing".into(),
        };
        let lines = status_lines(&status);
        assert!(lines.iter().any(|l| l.starts_with("Text in pictures and scans is switched on for 1 folder, but its reader is not installed. Run `spotcast ocr setup`.")), "{lines:?}");
        status.image_text = ImageTextStatus {
            waiting: 4,
            folders: 2,
            model: "ready".into(),
        };
        let lines = status_lines(&status);
        assert!(
            lines.contains(
                &"Text in pictures and scans: 4 files waiting to be read in the background."
                    .to_string()
            ),
            "{lines:?}"
        );
        status.image_text = ImageTextStatus {
            waiting: 0,
            folders: 2,
            model: "ready".into(),
        };
        assert!(
            status_lines(&status)
                .contains(&"Text in pictures and scans is read in 2 folders.".to_string())
        );
    }

    #[test]
    fn folders_and_failures_read_well() {
        let ready = FolderInfo {
            id: 1,
            path: "/home/u/docs".into(),
            state: "ready".into(),
            added_at: 0,
            read_images: false,
        };
        assert_eq!(
            folder_line(&ready, Some(Path::new("/home/u"))),
            format!("~{MAIN_SEPARATOR}docs")
        );
        let gone = FolderInfo {
            state: "unavailable".into(),
            ..ready
        };
        assert!(folder_line(&gone, None).ends_with("(unavailable)"));
        let read = FolderInfo {
            read_images: true,
            ..ready_copy()
        };
        assert_eq!(
            folder_line(&read, None),
            "/home/u/docs  (reads text in pictures)"
        );
        let both = FolderInfo {
            state: "emptied".into(),
            ..read
        };
        assert_eq!(
            folder_line(&both, None),
            "/home/u/docs  (emptied, reads text in pictures)"
        );
        let failure = FailureInfo {
            file_id: 1,
            path: "/x/a.txt".into(),
            job: "text".into(),
            attempts: 4,
            error: "could not read".into(),
        };
        assert_eq!(
            failure_line(&failure, None),
            "/x/a.txt: could not read (text, tried 4 times)"
        );
    }
}
