-- Pages of a PDF that have almost no text but a picture covering the page. They need OCR,
-- which is not done yet; this list is what it will read.
CREATE TABLE scanned_pages (
  file_id INTEGER NOT NULL REFERENCES files(id) ON DELETE CASCADE,
  page INTEGER NOT NULL,
  PRIMARY KEY (file_id, page)
) WITHOUT ROWID;
