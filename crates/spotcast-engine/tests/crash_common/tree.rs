//! A made-up tree of files with a fixed seed, and the changes made to it between kills.

use std::fs;
use std::path::{Path, PathBuf};

use spotcast_models::image::{Rgb, RgbImage};

use super::Rng;

const WORDS: &[&str] = &[
    "harbour", "lantern", "meadow", "compass", "granite", "orchard", "velvet", "signal", "quarry",
    "willow", "ember", "glacier", "saddle", "thimble", "beacon", "cistern", "poplar", "anchor",
    "mosaic", "parcel",
];

pub fn words(rng: &mut Rng, count: u64) -> String {
    let mut out = String::new();
    for i in 0..count {
        if i > 0 {
            out.push(if i % 11 == 0 { '\n' } else { ' ' });
        }
        out.push_str(rng.pick(WORDS));
    }
    out
}

/// The kinds of file the tree is made of. The number is how often one is made.
#[derive(Clone, Copy)]
enum Make {
    Text,
    Code,
    Markdown,
    Docx,
    Pptx,
    Picture,
    Icon,
    Empty,
    Broken,
    Pdf,
}

const MIX: &[Make] = &[
    Make::Text,
    Make::Text,
    Make::Text,
    Make::Code,
    Make::Code,
    Make::Markdown,
    Make::Docx,
    Make::Pptx,
    Make::Picture,
    Make::Picture,
    Make::Icon,
    Make::Empty,
    Make::Broken,
    Make::Pdf,
];

pub struct Tree {
    pub root: PathBuf,
    pdfs: bool,
    next: u64,
}

impl Tree {
    /// Makes a few hundred files in nested folders. PDFs only if `pdfs`.
    pub fn create(root: &Path, rng: &mut Rng, files: u64, pdfs: bool) -> Tree {
        fs::create_dir_all(root).unwrap();
        let mut tree = Tree {
            root: root.to_path_buf(),
            pdfs,
            next: 0,
        };
        for dir in ["a", "a/b", "a/b/c", "d", "d/e", "f", "g/h/i", "j"] {
            fs::create_dir_all(root.join(dir)).unwrap();
        }
        for _ in 0..files {
            tree.add(rng);
        }
        // One text file over the limit, which is found by name only.
        let big = "over the limit ".repeat(150_000);
        fs::write(root.join("a/too_big.txt"), big).unwrap();
        tree
    }

    fn dirs(&self) -> Vec<PathBuf> {
        let mut out = vec![self.root.clone()];
        let mut at = 0;
        while at < out.len() {
            let mut inner: Vec<PathBuf> = fs::read_dir(&out[at])
                .unwrap()
                .map(|e| e.unwrap().path())
                .filter(|p| p.is_dir())
                .collect();
            inner.sort();
            out.extend(inner);
            at += 1;
        }
        out
    }

    pub fn files(&self) -> Vec<PathBuf> {
        let mut out: Vec<PathBuf> = self
            .dirs()
            .iter()
            .flat_map(|d| fs::read_dir(d).unwrap().map(|e| e.unwrap().path()))
            .filter(|p| p.is_file())
            .collect();
        out.sort();
        out
    }

    /// Adds one file of a random kind to a random folder.
    pub fn add(&mut self, rng: &mut Rng) {
        let mut make = *rng.pick(MIX);
        if matches!(make, Make::Pdf) && !self.pdfs {
            make = Make::Text;
        }
        let dir = rng.pick(&self.dirs()).clone();
        self.next += 1;
        let extension = match make {
            Make::Text | Make::Empty => "txt",
            Make::Code => "rs",
            Make::Markdown => "md",
            Make::Docx => "docx",
            Make::Pptx => "pptx",
            Make::Picture | Make::Icon => *rng.pick(&["png", "jpg"]),
            // Without the library a PDF waits for ever, broken or not.
            Make::Broken if self.pdfs => *rng.pick(&["docx", "pptx", "png", "pdf"]),
            Make::Broken => *rng.pick(&["docx", "pptx", "png"]),
            Make::Pdf => "pdf",
        };
        let path = dir.join(format!("file{}.{extension}", self.next));
        write_contents(&path, make, rng);
    }

    /// Renames a file within its folder, if it is still there.
    pub fn rename(&mut self, file: &Path, rng: &mut Rng) {
        if !file.is_file() {
            return;
        }
        self.next += 1;
        let extension = file.extension().unwrap().to_str().unwrap();
        let to = match rng.below(2) {
            0 => file.with_file_name(format!("renamed{}.{extension}", self.next)),
            _ => rng
                .pick(&self.dirs())
                .join(format!("moved{}.{extension}", self.next)),
        };
        fs::rename(file, to).unwrap();
    }

    /// Changes one thing: edit, rename, move, delete or add a file, or delete a folder.
    pub fn change(&mut self, rng: &mut Rng) {
        let files = self.files();
        // Deleted folders take many files with them; a long run must not run out.
        if files.len() < 120 {
            for _ in 0..20 {
                self.add(rng);
            }
            return;
        }
        let file = rng.pick(&files).clone();
        match rng.below(16) {
            0..=3 => edit(&file, rng),
            4..=5 => self.rename(&file, rng),
            6..=8 => {
                let dir = rng.pick(&self.dirs()).clone();
                let to = dir.join(file.file_name().unwrap());
                if !to.exists() {
                    fs::rename(&file, to).unwrap();
                }
            }
            9..=10 => fs::remove_file(&file).unwrap(),
            11 => {
                // Edit, then move: what a job queued for the old path then finds.
                edit(&file, rng);
                self.rename(&file, rng);
            }
            12 => {
                let dirs = self.dirs();
                // Never the root, and not always one that exists again.
                if dirs.len() > 4 {
                    let dir = rng.pick(&dirs[1..]).clone();
                    fs::remove_dir_all(&dir).unwrap();
                    fs::create_dir_all(dir.with_file_name(format!("new{}", self.next))).unwrap();
                    self.next += 1;
                }
            }
            _ => {
                for _ in 0..1 + rng.below(6) {
                    self.add(rng);
                }
            }
        }
    }
}

/// New contents of the same kind, chosen by the name.
fn edit(path: &Path, rng: &mut Rng) {
    let make = match path.extension().and_then(|e| e.to_str()) {
        Some("rs") => Make::Code,
        Some("md") => Make::Markdown,
        Some("docx") => Make::Docx,
        Some("pptx") => Make::Pptx,
        Some("png" | "jpg") => Make::Picture,
        Some("pdf") => Make::Pdf,
        _ => Make::Text,
    };
    write_contents(path, make, rng);
}

fn write_contents(path: &Path, make: Make, rng: &mut Rng) {
    let count = 5 + rng.below(400);
    let bytes = match make {
        Make::Text => words(rng, count).into_bytes(),
        Make::Code => format!(
            "fn {}() {{\n    // {}\n}}\n",
            rng.pick(WORDS),
            words(rng, count)
        )
        .into_bytes(),
        Make::Markdown => format!("# {}\n\n{}\n", words(rng, 3), words(rng, count)).into_bytes(),
        Make::Docx => docx(&[words(rng, 4), words(rng, count)]),
        Make::Pptx => pptx(&[words(rng, 12), words(rng, 20)]),
        Make::Picture => return picture(path, 160 + rng.below(100) as u32, rng),
        Make::Icon => return picture(path, 32, rng),
        Make::Empty => Vec::new(),
        Make::Broken => format!("not what the name says {}", words(rng, 5)).into_bytes(),
        Make::Pdf => {
            let mut pages = Vec::new();
            for _ in 0..1 + rng.below(3) {
                pages.push(Some(words(rng, 8)));
            }
            // Pages with only a picture, which are read by OCR.
            for _ in 0..rng.below(3) {
                pages.push(None);
            }
            pdf(&pages, rng.next())
        }
    };
    fs::write(path, bytes).unwrap();
}

fn picture(path: &Path, side: u32, rng: &mut Rng) {
    let shade = rng.next();
    let img = RgbImage::from_fn(side, side * 3 / 4, |x, y| {
        Rgb([
            (x as u64).wrapping_add(shade) as u8,
            (y as u64).wrapping_add(shade >> 8) as u8,
            (shade >> 16) as u8,
        ])
    });
    img.save(path).unwrap();
}

fn crc32(bytes: &[u8]) -> u32 {
    let mut crc = !0u32;
    for &byte in bytes {
        crc ^= u32::from(byte);
        for _ in 0..8 {
            crc = (crc >> 1) ^ (0xEDB8_8320 & 0u32.wrapping_sub(crc & 1));
        }
    }
    !crc
}

/// A zip with its parts stored as they are.
fn zip(parts: &[(&str, String)]) -> Vec<u8> {
    let mut out = Vec::new();
    let mut central = Vec::new();
    for (name, body) in parts {
        let offset = out.len() as u32;
        let size = (body.len() as u32).to_le_bytes();
        // Version, flags, method (stored), time, date, checksum, sizes, name length.
        let mut common = vec![20, 0, 0, 0, 0, 0, 0, 0, 0x21, 0];
        common.extend(crc32(body.as_bytes()).to_le_bytes());
        common.extend(size);
        common.extend(size);
        common.extend((name.len() as u16).to_le_bytes());
        common.extend(0u16.to_le_bytes());
        out.extend(b"PK\x03\x04");
        out.extend(&common);
        out.extend(name.as_bytes());
        out.extend(body.as_bytes());
        central.extend(b"PK\x01\x02");
        central.extend(20u16.to_le_bytes());
        central.extend(&common);
        central.extend([0u8; 10]);
        central.extend(offset.to_le_bytes());
        central.extend(name.as_bytes());
    }
    let start = out.len() as u32;
    let count = (parts.len() as u16).to_le_bytes();
    out.extend(&central);
    out.extend(b"PK\x05\x06\0\0\0\0");
    out.extend(count);
    out.extend(count);
    out.extend((central.len() as u32).to_le_bytes());
    out.extend(start.to_le_bytes());
    out.extend(0u16.to_le_bytes());
    out
}

const PKG: &str = "http://schemas.openxmlformats.org/package/2006/relationships";
const REL: &str = "http://schemas.openxmlformats.org/officeDocument/2006/relationships";

fn rels(items: &[(&str, &str, &str)]) -> String {
    let body: String = items
        .iter()
        .map(|(id, kind, target)| {
            format!("<Relationship Id=\"{id}\" Type=\"{REL}/{kind}\" Target=\"{target}\"/>")
        })
        .collect();
    format!("<Relationships xmlns=\"{PKG}\">{body}</Relationships>")
}

fn docx(paragraphs: &[String]) -> Vec<u8> {
    let ns = "http://schemas.openxmlformats.org/wordprocessingml/2006/main";
    let body: String = paragraphs
        .iter()
        .map(|p| format!("<w:p><w:r><w:t>{p}</w:t></w:r></w:p>"))
        .collect();
    zip(&[
        (
            "_rels/.rels",
            rels(&[("r1", "officeDocument", "word/document.xml")]),
        ),
        (
            "word/document.xml",
            format!("<w:document xmlns:w=\"{ns}\"><w:body>{body}</w:body></w:document>"),
        ),
    ])
}

fn pptx(slides: &[String]) -> Vec<u8> {
    let p = "http://schemas.openxmlformats.org/presentationml/2006/main";
    let a = "http://schemas.openxmlformats.org/drawingml/2006/main";
    let ids: String = (0..slides.len())
        .map(|i| format!("<p:sldId id=\"{}\" r:id=\"s{i}\"/>", 256 + i))
        .collect();
    let names: Vec<(String, String)> = (0..slides.len())
        .map(|i| (format!("s{i}"), format!("slides/slide{i}.xml")))
        .collect();
    let links: Vec<(&str, &str, &str)> = names
        .iter()
        .map(|(id, target)| (id.as_str(), "slide", target.as_str()))
        .collect();
    let mut parts = vec![
        (
            "_rels/.rels".to_string(),
            rels(&[("r1", "officeDocument", "ppt/presentation.xml")]),
        ),
        (
            "ppt/presentation.xml".to_string(),
            format!(
                "<p:presentation xmlns:p=\"{p}\" xmlns:r=\"{REL}\"><p:sldIdLst>{ids}</p:sldIdLst></p:presentation>"
            ),
        ),
        ("ppt/_rels/presentation.xml.rels".to_string(), rels(&links)),
    ];
    for (i, text) in slides.iter().enumerate() {
        parts.push((
            format!("ppt/slides/slide{i}.xml"),
            format!(
                "<p:sld xmlns:p=\"{p}\" xmlns:a=\"{a}\"><p:cSld><p:spTree><p:sp><p:txBody><a:p><a:r><a:t>{text}</a:t></a:r></a:p></p:txBody></p:sp></p:spTree></p:cSld></p:sld>"
            ),
        ));
    }
    let borrowed: Vec<(&str, String)> =
        parts.iter().map(|(n, b)| (n.as_str(), b.clone())).collect();
    zip(&borrowed)
}

/// A PDF with one page per item: a line of Helvetica text, or (for None) a picture that
/// covers the page, whose four pixels come from `shade`.
fn pdf(pages: &[Option<String>], shade: u64) -> Vec<u8> {
    let mut objects: Vec<String> = vec![
        "<< /Type /Catalog /Pages 2 0 R >>".into(),
        String::new(),
        "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>".into(),
    ];
    let mut kids = Vec::new();
    for (i, page) in pages.iter().enumerate() {
        let (content, xobject) = match page {
            Some(text) => (
                format!("BT /F1 10 Tf 72 720 Td ({}) Tj ET", text.replace('\n', " ")),
                String::new(),
            ),
            None => {
                let data = format!("{:024x}>", u128::from(shade.wrapping_add(i as u64)) << 7);
                objects.push(format!(
                    "<< /Type /XObject /Subtype /Image /Width 2 /Height 2 /ColorSpace /DeviceRGB /BitsPerComponent 8 /Filter /ASCIIHexDecode /Length {} >>\nstream\n{data}\nendstream",
                    data.len()
                ));
                (
                    "q 612 0 0 792 0 0 cm /Im1 Do Q".to_string(),
                    format!(" /XObject << /Im1 {} 0 R >>", objects.len()),
                )
            }
        };
        objects.push(format!(
            "<< /Length {} >>\nstream\n{content}\nendstream",
            content.len()
        ));
        let content_id = objects.len();
        objects.push(format!(
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Resources << /Font << /F1 3 0 R >>{xobject} >> /Contents {content_id} 0 R >>"
        ));
        kids.push(format!("{} 0 R", objects.len()));
    }
    objects[1] = format!(
        "<< /Type /Pages /Kids [{}] /Count {} >>",
        kids.join(" "),
        kids.len()
    );
    let mut out = "%PDF-1.4\n".to_string();
    let mut offsets = Vec::new();
    for (i, body) in objects.iter().enumerate() {
        offsets.push(out.len());
        out.push_str(&format!("{} 0 obj\n{body}\nendobj\n", i + 1));
    }
    let xref = out.len();
    out.push_str(&format!(
        "xref\n0 {}\n0000000000 65535 f \n",
        objects.len() + 1
    ));
    for offset in offsets {
        out.push_str(&format!("{offset:010} 00000 n \n"));
    }
    out.push_str(&format!(
        "trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF\n",
        objects.len() + 1
    ));
    out.into_bytes()
}
