//! Reading the text of PDFs. pdfium is a C++ library, so it never runs inside the engine:
//! `spotcastd --read-pdf LIBRARY` runs as a short-lived child for each file, prints the
//! pages as JSON lines and exits. A crash or a hang costs one file only. See decision 14
//! in `docs/DECISIONS.md`.

pub mod child;
mod handler;
mod process;
mod protocol;
pub mod render;

pub use handler::{Child, LibrarySource, Limits, PdfHandler, StoreLibrary};
pub use protocol::{FLAG, RENDER_FLAG};
