use std::fs::{self, File, OpenOptions};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::time::Duration;

use sha2::{Digest, Sha256};

use crate::catalog::{self, RemoteFile};
use crate::error::{Error, Result};
use crate::pdfium;
use crate::{OcrModel, PassageModel, PhotoModel, Precision};

/// Bytes of the picture model file, as downloaded.
pub fn image_model_bytes(model: PhotoModel, precision: Precision) -> u64 {
    catalog::image_file(model, precision).size
}

/// Bytes of the text model file and its tokenizer, as downloaded.
pub fn text_model_bytes(model: PhotoModel, precision: Precision) -> u64 {
    catalog::text_file(model, precision).size + catalog::tokenizer_file(model).size
}

/// Bytes of the four OCR files (detector, recogniser and their two yml files), as downloaded.
pub fn ocr_model_bytes(model: OcrModel) -> u64 {
    catalog::ocr_files(model).iter().map(|f| f.size).sum()
}

/// Bytes of the text model file and its tokenizer for the three candidate text models,
/// as downloaded.
pub fn passage_model_bytes(model: PassageModel, precision: Precision) -> u64 {
    catalog::passage_file(model, precision).size + catalog::passage_tokenizer(model).size
}

/// What a download callback is told.
#[derive(Debug, Clone)]
pub struct Progress {
    pub file: String,
    pub phase: Phase,
    pub done: u64,
    pub total: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Phase {
    Downloading,
    Verifying,
}

/// Files needed to embed pictures.
#[derive(Debug, Clone)]
pub struct ImageFiles {
    pub model: PhotoModel,
    pub precision: Precision,
    pub onnx: PathBuf,
}

/// Files needed to embed text.
#[derive(Debug, Clone)]
pub struct TextFiles {
    pub model: PhotoModel,
    pub precision: Precision,
    pub onnx: PathBuf,
    pub tokenizer: PathBuf,
}

/// Files needed to embed passages and queries with a candidate text model.
#[derive(Debug, Clone)]
pub struct PassageModelFiles {
    pub model: PassageModel,
    pub precision: Precision,
    pub onnx: PathBuf,
    pub tokenizer: PathBuf,
}

/// Files needed to read text with an OCR model.
#[derive(Debug, Clone)]
pub struct OcrFiles {
    pub model: OcrModel,
    /// Text detector (finds text lines).
    pub det: PathBuf,
    /// Text recogniser (reads one line).
    pub rec: PathBuf,
    /// The detector's inference.yml: its postprocess settings.
    pub det_yml: PathBuf,
    /// The recogniser's inference.yml: its character list.
    pub rec_yml: PathBuf,
}

/// A folder of downloaded models.
#[derive(Debug, Clone)]
pub struct ModelStore {
    root: PathBuf,
}

impl ModelStore {
    /// `$SPOTCAST_MODELS_DIR` if set, else `<user data dir>/spotcast/models`.
    pub fn default_location() -> Result<Self> {
        if let Some(dir) = std::env::var_os("SPOTCAST_MODELS_DIR").filter(|v| !v.is_empty()) {
            return Ok(Self::at(dir));
        }
        let dirs = directories::BaseDirs::new().ok_or(Error::NoDataDir)?;
        Ok(Self::at(dirs.data_dir().join("spotcast").join("models")))
    }

    pub fn at(path: impl Into<PathBuf>) -> Self {
        Self { root: path.into() }
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    /// Makes sure the picture model is on disk and verified.
    pub fn ensure_image(
        &self,
        model: PhotoModel,
        precision: Precision,
        progress: &mut dyn FnMut(Progress),
    ) -> Result<ImageFiles> {
        let spec = catalog::image_file(model, precision);
        let dir = self.model_dir(model);
        let onnx = ensure_file(&spec, &dir, &Settings::default(), progress)?;
        Ok(ImageFiles {
            model,
            precision,
            onnx,
        })
    }

    /// Makes sure the text model and its tokenizer are on disk and verified.
    pub fn ensure_text(
        &self,
        model: PhotoModel,
        precision: Precision,
        progress: &mut dyn FnMut(Progress),
    ) -> Result<TextFiles> {
        let dir = self.model_dir(model);
        let onnx = ensure_file(
            &catalog::text_file(model, precision),
            &dir,
            &Settings::default(),
            progress,
        )?;
        let tokenizer = ensure_file(
            &catalog::tokenizer_file(model),
            &dir,
            &Settings::default(),
            progress,
        )?;
        Ok(TextFiles {
            model,
            precision,
            onnx,
            tokenizer,
        })
    }

    /// The picture model, if it is already on disk and verified. Never downloads.
    pub fn installed_image(&self, model: PhotoModel, precision: Precision) -> Option<ImageFiles> {
        let onnx = installed_file(
            &self.model_dir(model),
            &catalog::image_file(model, precision),
        )?;
        Some(ImageFiles {
            model,
            precision,
            onnx,
        })
    }

    /// The text model and its tokenizer, if both are already on disk and verified.
    /// Never downloads.
    pub fn installed_text(&self, model: PhotoModel, precision: Precision) -> Option<TextFiles> {
        let dir = self.model_dir(model);
        let onnx = installed_file(&dir, &catalog::text_file(model, precision))?;
        let tokenizer = installed_file(&dir, &catalog::tokenizer_file(model))?;
        Some(TextFiles {
            model,
            precision,
            onnx,
            tokenizer,
        })
    }

    /// Makes sure a candidate text model and its tokenizer are on disk and verified.
    pub fn ensure_passage_model(
        &self,
        model: PassageModel,
        precision: Precision,
        progress: &mut dyn FnMut(Progress),
    ) -> Result<PassageModelFiles> {
        let dir = self.passage_dir(model);
        let onnx = ensure_file(
            &catalog::passage_file(model, precision),
            &dir,
            &Settings::default(),
            progress,
        )?;
        let tokenizer = ensure_file(
            &catalog::passage_tokenizer(model),
            &dir,
            &Settings::default(),
            progress,
        )?;
        Ok(PassageModelFiles {
            model,
            precision,
            onnx,
            tokenizer,
        })
    }

    /// A candidate text model and its tokenizer, if both are already on disk and
    /// verified. Never downloads.
    pub fn installed_passage_model(
        &self,
        model: PassageModel,
        precision: Precision,
    ) -> Option<PassageModelFiles> {
        let dir = self.passage_dir(model);
        let onnx = installed_file(&dir, &catalog::passage_file(model, precision))?;
        let tokenizer = installed_file(&dir, &catalog::passage_tokenizer(model))?;
        Some(PassageModelFiles {
            model,
            precision,
            onnx,
            tokenizer,
        })
    }

    /// Makes sure the four OCR files are on disk and verified.
    pub fn ensure_ocr(
        &self,
        model: OcrModel,
        progress: &mut dyn FnMut(Progress),
    ) -> Result<OcrFiles> {
        let dir = self.ocr_dir(model);
        let [det, rec, det_yml, rec_yml] = catalog::ocr_files(model);
        let settings = Settings::default();
        Ok(OcrFiles {
            model,
            det: ensure_file(&det, &dir, &settings, progress)?,
            rec: ensure_file(&rec, &dir, &settings, progress)?,
            det_yml: ensure_file(&det_yml, &dir, &settings, progress)?,
            rec_yml: ensure_file(&rec_yml, &dir, &settings, progress)?,
        })
    }

    /// The OCR files, if all four are already on disk and verified. Never downloads.
    pub fn installed_ocr(&self, model: OcrModel) -> Option<OcrFiles> {
        let dir = self.ocr_dir(model);
        let [det, rec, det_yml, rec_yml] = catalog::ocr_files(model);
        Some(OcrFiles {
            model,
            det: installed_file(&dir, &det)?,
            rec: installed_file(&dir, &rec)?,
            det_yml: installed_file(&dir, &det_yml)?,
            rec_yml: installed_file(&dir, &rec_yml)?,
        })
    }

    /// Makes sure the PDF library is on disk and verified. Only this crate's own download
    /// path is used, and the library is never loaded here. Returns the library's path.
    pub fn ensure_pdfium(&self, progress: &mut dyn FnMut(Progress)) -> Result<PathBuf> {
        pdfium::ensure(&self.pdfium_dir(), &Settings::default(), progress)
    }

    /// The PDF library, if it is already on disk and verified. Never downloads.
    pub fn installed_pdfium(&self) -> Option<PathBuf> {
        pdfium::installed(&self.pdfium_dir())
    }

    fn pdfium_dir(&self) -> PathBuf {
        self.root.join("pdfium")
    }

    fn ocr_dir(&self, model: OcrModel) -> PathBuf {
        self.root.join(catalog::ocr_dir_name(model))
    }

    fn passage_dir(&self, model: PassageModel) -> PathBuf {
        self.root.join(catalog::passage_dir_name(model))
    }

    fn model_dir(&self, model: PhotoModel) -> PathBuf {
        self.root.join(catalog::dir_name(model))
    }
}

/// The text of the `.ok` marker that says a file was verified.
fn marker_text(file: &RemoteFile) -> String {
    format!("{} {}\n", file.sha256, file.size)
}

/// The path of `dir/<name>` if the file has the expected size and its marker matches.
/// Reads the size and the marker only. Nothing is downloaded, hashed or written.
pub(crate) fn installed_file(dir: &Path, file: &RemoteFile) -> Option<PathBuf> {
    let dest = dir.join(file.name);
    let marker = dir.join(format!("{}.ok", file.name));
    let size_ok = fs::metadata(&dest).is_ok_and(|m| m.len() == file.size);
    let marker_ok = fs::read_to_string(&marker).is_ok_and(|m| m == marker_text(file));
    (size_ok && marker_ok).then_some(dest)
}

/// Makes `dir/<name>` exist with the right content and returns its path.
///
/// After one successful check a small `<name>.ok` marker records the checksum, so
/// later calls only compare sizes instead of re-reading gigabytes.
/// `settings` exists so tests can use a local server and short timeouts.
pub(crate) fn ensure_file(
    file: &RemoteFile,
    dir: &Path,
    settings: &Settings,
    progress: &mut dyn FnMut(Progress),
) -> Result<PathBuf> {
    let io = |path: &Path| {
        let path = path.to_path_buf();
        move |source| Error::Io { path, source }
    };
    fs::create_dir_all(dir).map_err(io(dir))?;
    let dest = dir.join(file.name);
    let marker = dir.join(format!("{}.ok", file.name));
    let part = dir.join(format!("{}.part", file.name));
    let marker_text = marker_text(file);

    if let Ok(meta) = fs::metadata(&dest) {
        if meta.len() == file.size {
            if fs::read_to_string(&marker).is_ok_and(|m| m == marker_text) {
                return Ok(dest);
            }
            // Present but never verified (or the expected hash changed): check it once.
            let actual = hash_file(&dest, file, progress)?;
            if actual == file.sha256 {
                fs::write(&marker, &marker_text).map_err(io(&marker))?;
                return Ok(dest);
            }
        }
        // Wrong size or wrong content: start again.
        let _ = fs::remove_file(&marker);
        fs::remove_file(&dest).map_err(io(&dest))?;
    }

    download(file, &part, settings, progress)?;

    let actual = hash_file(&part, file, progress)?;
    if actual != file.sha256 {
        let _ = fs::remove_file(&part);
        return Err(Error::Checksum {
            path: dest,
            expected: file.sha256.to_string(),
            actual,
        });
    }
    fs::rename(&part, &dest).map_err(io(&dest))?;
    fs::write(&marker, &marker_text).map_err(io(&marker))?;
    Ok(dest)
}

fn hash_file(path: &Path, file: &RemoteFile, progress: &mut dyn FnMut(Progress)) -> Result<String> {
    let io = |source| Error::Io {
        path: path.to_path_buf(),
        source,
    };
    let mut f = File::open(path).map_err(io)?;
    let mut hasher = Sha256::new();
    let mut buf = vec![0u8; 1 << 20];
    let mut done = 0u64;
    loop {
        let n = f.read(&mut buf).map_err(io)?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
        done += n as u64;
        progress(Progress {
            file: file.name.to_string(),
            phase: Phase::Verifying,
            done,
            total: file.size,
        });
    }
    Ok(hasher
        .finalize()
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect())
}

/// Network behaviour. The public API always uses the defaults; tests shorten them.
pub(crate) struct Settings {
    /// Only tests turn this on, to talk to a local server.
    pub allow_http: bool,
    pub connect_timeout: Duration,
    /// How long a connection may go without finishing its headers, and how long one
    /// connection may deliver its body before being replaced. ureq cannot time out
    /// between reads, so this is a whole-request budget; because every retry resumes
    /// from the `.part` file, a slow transfer that keeps making progress just
    /// reconnects now and then, while one that sends nothing fails within this time.
    pub stall_timeout: Duration,
    /// First wait after a failed attempt; it doubles up to eight times this.
    pub backoff: Duration,
    /// Give up after this many attempts in a row that added no bytes.
    pub max_attempts_without_progress: u32,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            allow_http: false,
            connect_timeout: Duration::from_secs(20),
            stall_timeout: Duration::from_secs(60),
            backoff: Duration::from_secs(1),
            max_attempts_without_progress: 5,
        }
    }
}

/// How one attempt ended.
enum Attempt {
    Done,
    /// Worth trying again: the reason, and whether this attempt received new bytes.
    Retry(String, bool),
    /// Trying again cannot help.
    Fatal(String),
}

/// Fetches into `part`, resuming from whatever is already there and retrying after
/// dropped, stalled or 5xx/429 transfers.
fn download(
    file: &RemoteFile,
    part: &Path,
    settings: &Settings,
    progress: &mut dyn FnMut(Progress),
) -> Result<()> {
    let fail = |message: String| Error::Download {
        url: file.url.to_string(),
        message,
    };
    if !settings.allow_http && !file.url.starts_with("https://") {
        return Err(fail("only https downloads are allowed".to_string()));
    }

    let agent: ureq::Agent = ureq::Agent::config_builder()
        .https_only(!settings.allow_http)
        .http_status_as_error(false)
        .user_agent("model-downloader")
        .timeout_connect(Some(settings.connect_timeout))
        .timeout_recv_response(Some(settings.stall_timeout))
        .timeout_recv_body(Some(settings.stall_timeout))
        .build()
        .into();

    let mut failures_in_a_row = 0u32;
    loop {
        match attempt(&agent, file, part, progress) {
            Attempt::Done => return Ok(()),
            Attempt::Fatal(message) => return Err(fail(message)),
            Attempt::Retry(message, progressed) => {
                if progressed {
                    failures_in_a_row = 0;
                }
                let after = fs::metadata(part).map(|m| m.len()).unwrap_or(0);
                failures_in_a_row += 1;
                if failures_in_a_row >= settings.max_attempts_without_progress {
                    return Err(fail(format!(
                        "{message} (gave up after {failures_in_a_row} attempts without new data; the {after} bytes received are kept, so a later run resumes)"
                    )));
                }
                let wait = settings.backoff * (1 << (failures_in_a_row - 1).min(3));
                std::thread::sleep(wait);
            }
        }
    }
}

/// One request, from the end of `part` to the end of the file.
fn attempt(
    agent: &ureq::Agent,
    file: &RemoteFile,
    part: &Path,
    progress: &mut dyn FnMut(Progress),
) -> Attempt {
    let io_fatal =
        |e: std::io::Error| Attempt::Fatal(format!("cannot write {}: {e}", part.display()));

    let mut have = fs::metadata(part).map(|m| m.len()).unwrap_or(0);
    if have > file.size {
        if let Err(e) = fs::remove_file(part) {
            return io_fatal(e);
        }
        have = 0;
    }
    if have == file.size {
        return Attempt::Done;
    }

    let mut request = agent.get(file.url);
    if have > 0 {
        request = request.header("Range", format!("bytes={have}-"));
    }
    let response = match request.call() {
        Ok(r) => r,
        Err(e) => {
            return match e {
                ureq::Error::Timeout(_)
                | ureq::Error::Io(_)
                | ureq::Error::ConnectionFailed
                | ureq::Error::HostNotFound => Attempt::Retry(e.to_string(), false),
                other => Attempt::Fatal(other.to_string()),
            };
        }
    };

    let status = response.status().as_u16();
    let append = match status {
        200 => false, // the server ignored the range and sent everything
        206 => {
            let start = response
                .headers()
                .get("content-range")
                .and_then(|v| v.to_str().ok())
                .and_then(|v| v.strip_prefix("bytes "))
                .and_then(|v| v.split(['-', '/']).next())
                .and_then(|v| v.trim().parse::<u64>().ok());
            if start != Some(have) {
                // The bytes would not line up with what we have: begin this file again.
                return match fs::remove_file(part) {
                    Ok(()) => Attempt::Retry(
                        format!(
                            "the server resumed at {start:?} instead of {have}; starting the file again"
                        ),
                        false,
                    ),
                    Err(e) => io_fatal(e),
                };
            }
            true
        }
        416 if have > 0 => {
            // Our partial file does not fit what the server has.
            return match fs::remove_file(part) {
                Ok(()) => Attempt::Retry("the server rejected the resume range".to_string(), false),
                Err(e) => io_fatal(e),
            };
        }
        429 | 500..=599 => {
            return Attempt::Retry(format!("the server answered with status {status}"), false);
        }
        other => return Attempt::Fatal(format!("the server answered with status {other}")),
    };

    let mut out = match OpenOptions::new()
        .create(true)
        .write(true)
        .append(append)
        .truncate(!append)
        .open(part)
    {
        Ok(f) => f,
        Err(e) => return io_fatal(e),
    };
    let mut done = if append { have } else { 0 };
    // One byte more than expected is read so an over-long body is noticed and the write
    // stops there; a bad server cannot fill the disk.
    let mut body = response
        .into_body()
        .into_reader()
        .take(file.size - done + 1);
    let mut buf = vec![0u8; 64 * 1024];
    let mut last_report = 0u64;
    let read_result = loop {
        let n = match body.read(&mut buf) {
            Ok(0) => break Ok(()),
            Ok(n) => n,
            Err(e) => break Err(e),
        };
        let room = (file.size - done) as usize;
        if n > room {
            if out.write_all(&buf[..room]).is_err() {
                return Attempt::Fatal(format!("cannot write {}", part.display()));
            }
            drop(out);
            let _ = fs::remove_file(part);
            return Attempt::Fatal(format!(
                "the server sent more than the expected {} bytes",
                file.size
            ));
        }
        if let Err(e) = out.write_all(&buf[..n]) {
            return io_fatal(e);
        }
        done += n as u64;
        if done - last_report >= 256 * 1024 || done == file.size {
            last_report = done;
            progress(Progress {
                file: file.name.to_string(),
                phase: Phase::Downloading,
                done,
                total: file.size,
            });
        }
    };
    if let Err(e) = out.flush() {
        return io_fatal(e);
    }
    drop(out);

    if done == file.size {
        return Attempt::Done;
    }
    let reason = match read_result {
        Err(e) => e.to_string(),
        Ok(()) => "the connection closed early".to_string(),
    };
    let progressed = done > if append { have } else { 0 };
    Attempt::Retry(
        format!(
            "the download stopped at {done} of {} bytes: {reason}",
            file.size
        ),
        progressed,
    )
}

#[cfg(test)]
mod tests;
