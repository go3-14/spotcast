//! The PDF library that reads the text of PDFs. It is a pinned build of pdfium from
//! bblanchon/pdfium-binaries (chromium/8179). The archive is checked as a whole, then only
//! the library and its licence are kept, under fixed names. See decision 14 in
//! `docs/DECISIONS.md`.

use std::fs::{self, File};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};

use flate2::read::GzDecoder;
use sha2::{Digest, Sha256};

use crate::catalog::RemoteFile;
use crate::error::{Error, Result};
use crate::store::{Progress, Settings, ensure_file, installed_file};

/// The licence is small. Anything bigger is not what the archive should hold.
const LICENSE_BYTES: u64 = 64 * 1024;
/// Where the licence is written, beside the library.
const LICENSE_NAME: &str = "LICENSE-pdfium.txt";

/// The pinned files for one platform.
pub(crate) struct PdfiumSpec {
    /// The archive as published. Its size and checksum are checked before it is opened.
    pub archive: RemoteFile,
    /// The path of the library inside the archive.
    pub library_member: &'static str,
    /// The library as it is kept. Only its name, size and checksum are used here.
    pub library: RemoteFile,
}

/// The spec for this platform, or None if there is no pinned build for it.
#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
fn spec() -> Option<PdfiumSpec> {
    Some(PdfiumSpec {
        archive: RemoteFile {
            name: "pdfium-linux-x64.tgz",
            url: "https://github.com/bblanchon/pdfium-binaries/releases/download/chromium%2F8179/pdfium-linux-x64.tgz",
            sha256: "b4766a6bf2856efbcc6c3cc7d6ae9022bdc6bb36ddc1acdd92d1f1873f773f4b",
            size: 3_953_118,
        },
        library_member: "lib/libpdfium.so",
        library: RemoteFile {
            name: "libpdfium.so",
            url: "",
            sha256: "2132a56ef078b6f27ba38849ac7ea13cac80f808e9f054dc5a8450075397a393",
            size: 8_283_704,
        },
    })
}

#[cfg(all(target_os = "windows", target_arch = "x86_64"))]
fn spec() -> Option<PdfiumSpec> {
    Some(PdfiumSpec {
        archive: RemoteFile {
            name: "pdfium-win-x64.tgz",
            url: "https://github.com/bblanchon/pdfium-binaries/releases/download/chromium%2F8179/pdfium-win-x64.tgz",
            sha256: "836a77c9053f624839c66010cddea7b675628a36b8831d2330178bb169d241b6",
            size: 4_046_589,
        },
        library_member: "bin/pdfium.dll",
        library: RemoteFile {
            name: "pdfium.dll",
            url: "",
            sha256: "b9324fe77556753e24443b8ff1d03b39a3aa01ccd6e56e7debb82922438e8965",
            size: 7_849_984,
        },
    })
}

#[cfg(not(any(
    all(target_os = "linux", target_arch = "x86_64"),
    all(target_os = "windows", target_arch = "x86_64")
)))]
fn spec() -> Option<PdfiumSpec> {
    None
}

const UNSUPPORTED: &str = "PDF text reading is not supported on this system. Other files are unaffected.";

/// The path of the library if it is on disk and verified. Never downloads.
pub(crate) fn installed(dir: &Path) -> Option<PathBuf> {
    let spec = spec()?;
    installed_file(dir, &spec.library)
}

/// Makes sure the library is in `dir` with the right content, downloading the pinned
/// archive if needed. Returns the library's path.
pub(crate) fn ensure(
    dir: &Path,
    settings: &Settings,
    progress: &mut dyn FnMut(Progress),
) -> Result<PathBuf> {
    let spec = spec().ok_or(Error::Unsupported(UNSUPPORTED))?;
    if let Some(path) = installed_file(dir, &spec.library) {
        return Ok(path);
    }
    let archive = ensure_file(&spec.archive, dir, settings, progress)?;
    let extracted = extract(&archive, dir, &spec);
    // The archive is only needed once. It is removed whatever happened.
    let _ = fs::remove_file(&archive);
    let _ = fs::remove_file(dir.join(format!("{}.ok", spec.archive.name)));
    extracted?;
    installed_file(dir, &spec.library).ok_or_else(|| Error::Archive {
        message: "the library was not written".into(),
    })
}

/// Copies the library and the licence out of the archive into `dir`, under fixed names.
/// The library is checked before it gets its final name, and its marker is written last.
/// Entries are never written at the paths the archive names.
pub(crate) fn extract(archive: &Path, dir: &Path, spec: &PdfiumSpec) -> Result<()> {
    let io = |path: &Path| {
        let path = path.to_path_buf();
        move |source| Error::Io { path, source }
    };
    let file = File::open(archive).map_err(io(archive))?;
    let mut tar = tar::Archive::new(GzDecoder::new(file));
    let library_dest = dir.join(spec.library.name);
    let library_part = dir.join(format!("{}.part", spec.library.name));
    let license_dest = dir.join(LICENSE_NAME);
    let mut have_library = false;
    let mut have_license = false;
    let entries = tar.entries().map_err(|e| archive_error(&e))?;
    for entry in entries {
        if have_library && have_license {
            break;
        }
        let mut entry = entry.map_err(|e| archive_error(&e))?;
        if !entry.header().entry_type().is_file() {
            continue;
        }
        let member = entry.path().map_err(|e| archive_error(&e))?.into_owned();
        // A leading `./` is the same path as none.
        let member = member.strip_prefix(".").unwrap_or(&member).to_path_buf();
        if !have_library && member == Path::new(spec.library_member) {
            let copied = copy_capped(&mut entry, &library_part, spec.library.size)
                .map_err(io(&library_part))?;
            if copied != spec.library.size {
                let _ = fs::remove_file(&library_part);
                return Err(Error::Archive {
                    message: format!(
                        "the library is {copied} bytes, expected {}",
                        spec.library.size
                    ),
                });
            }
            let actual = sha256_hex(&library_part).map_err(io(&library_part))?;
            if actual != spec.library.sha256 {
                let _ = fs::remove_file(&library_part);
                return Err(Error::Checksum {
                    path: library_dest,
                    expected: spec.library.sha256.to_string(),
                    actual,
                });
            }
            fs::rename(&library_part, &library_dest).map_err(io(&library_dest))?;
            let marker = dir.join(format!("{}.ok", spec.library.name));
            let text = format!("{} {}\n", spec.library.sha256, spec.library.size);
            fs::write(&marker, text).map_err(io(&marker))?;
            have_library = true;
        } else if !have_license && member == Path::new("LICENSE") {
            copy_capped(&mut entry, &license_dest, LICENSE_BYTES).map_err(io(&license_dest))?;
            have_license = true;
        }
    }
    if !have_library {
        return Err(Error::Archive {
            message: "the library is missing from the archive".into(),
        });
    }
    Ok(())
}

fn archive_error(e: &std::io::Error) -> Error {
    Error::Archive {
        message: format!("cannot read the archive ({})", e.kind()),
    }
}

/// Writes at most `limit` bytes of `from` to a new file at `to`. Returns how many were
/// written. One byte more than the limit is read, so an over-long entry is noticed.
fn copy_capped(from: &mut impl Read, to: &Path, limit: u64) -> std::io::Result<u64> {
    let mut out = File::create(to)?;
    let mut limited = from.take(limit + 1);
    let mut buf = vec![0u8; 64 * 1024];
    let mut total = 0u64;
    loop {
        let n = limited.read(&mut buf)?;
        if n == 0 {
            break;
        }
        total += n as u64;
        if total > limit {
            break;
        }
        out.write_all(&buf[..n])?;
    }
    out.flush()?;
    Ok(total)
}

fn sha256_hex(path: &Path) -> std::io::Result<String> {
    let mut file = File::open(path)?;
    let mut hasher = Sha256::new();
    let mut buf = vec![0u8; 64 * 1024];
    loop {
        let n = file.read(&mut buf)?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    Ok(hasher
        .finalize()
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Builds a `.tgz` holding the given entries, as `(path, bytes)`.
    fn archive(dir: &Path, entries: &[(&str, &[u8])]) -> PathBuf {
        let path = dir.join("test.tgz");
        let file = File::create(&path).unwrap();
        let mut builder = tar::Builder::new(flate2::write::GzEncoder::new(
            file,
            flate2::Compression::fast(),
        ));
        for (name, bytes) in entries {
            // The name is written as it is, so that names with `..` can be tested too.
            let mut header = tar::Header::new_gnu();
            header.set_size(bytes.len() as u64);
            header.set_mode(0o644);
            let raw = name.as_bytes();
            header.as_old_mut().name[..raw.len()].copy_from_slice(raw);
            header.set_cksum();
            builder.append(&header, *bytes).unwrap();
        }
        builder.into_inner().unwrap().finish().unwrap();
        path
    }

    fn spec_for(library: &[u8], member: &'static str) -> PdfiumSpec {
        let sha: String = Sha256::digest(library)
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect();
        PdfiumSpec {
            archive: RemoteFile {
                name: "unused.tgz",
                url: "",
                sha256: "",
                size: 0,
            },
            library_member: member,
            library: RemoteFile {
                name: "libtest.so",
                url: "",
                sha256: Box::leak(sha.into_boxed_str()),
                size: library.len() as u64,
            },
        }
    }

    #[test]
    fn the_library_and_licence_are_extracted_under_fixed_names() {
        let dir = tempfile::tempdir().unwrap();
        let library = b"fake library bytes";
        let tgz = archive(
            dir.path(),
            &[
                ("../escape.txt", b"nope"),
                ("./LICENSE", b"licence text"),
                ("lib/libpdfium.so", library),
            ],
        );
        let out = dir.path().join("out");
        fs::create_dir_all(&out).unwrap();
        let spec = spec_for(library, "lib/libpdfium.so");
        extract(&tgz, &out, &spec).unwrap();
        assert_eq!(fs::read(out.join("libtest.so")).unwrap(), library);
        assert_eq!(
            fs::read(out.join(LICENSE_NAME)).unwrap(),
            b"licence text"
        );
        assert!(!dir.path().join("escape.txt").exists());
        assert!(!out.join("LICENSE").exists());
        assert!(!out.join("libtest.so.part").exists());
    }

    #[test]
    fn a_library_with_the_wrong_checksum_is_not_put_in_place() {
        let dir = tempfile::tempdir().unwrap();
        let tgz = archive(dir.path(), &[("lib/libpdfium.so", b"wrong contents")]);
        let out = dir.path().join("out");
        fs::create_dir_all(&out).unwrap();
        let spec = spec_for(b"expected bytes", "lib/libpdfium.so");
        let err = extract(&tgz, &out, &spec).unwrap_err();
        assert!(matches!(err, Error::Checksum { .. }), "{err:?}");
        assert!(!out.join("libtest.so").exists());
        assert!(!out.join("libtest.so.ok").exists());
        assert!(!out.join("libtest.so.part").exists());
    }

    #[test]
    fn a_library_longer_than_expected_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let tgz = archive(dir.path(), &[("lib/libpdfium.so", b"0123456789")]);
        let out = dir.path().join("out");
        fs::create_dir_all(&out).unwrap();
        let mut spec = spec_for(b"0123", "lib/libpdfium.so");
        spec.library.size = 4;
        assert!(matches!(
            extract(&tgz, &out, &spec),
            Err(Error::Archive { .. })
        ));
        assert!(!out.join("libtest.so").exists());
    }

    #[test]
    fn an_archive_without_the_library_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let tgz = archive(dir.path(), &[("LICENSE", b"text")]);
        let out = dir.path().join("out");
        fs::create_dir_all(&out).unwrap();
        let spec = spec_for(b"x", "lib/libpdfium.so");
        assert!(matches!(
            extract(&tgz, &out, &spec),
            Err(Error::Archive { .. })
        ));
    }

    #[test]
    fn the_pinned_platform_has_a_spec_or_is_unsupported() {
        // Every platform the workspace builds for either has the pinned files, or says so.
        match spec() {
            Some(spec) => {
                assert_eq!(spec.archive.sha256.len(), 64);
                assert_eq!(spec.library.sha256.len(), 64);
            }
            None => {
                let dir = tempfile::tempdir().unwrap();
                let err = ensure(dir.path(), &Settings::default(), &mut |_| {}).unwrap_err();
                assert!(matches!(err, Error::Unsupported(_)));
            }
        }
    }
}
