-- Scanned pages of a PDF are read with OCR, one page per job. `engine` is the key of the
-- reader that read the page; NULL means not read yet. Rows that exist before this migration
-- are NULL too, so they are read once the folder has the switch on.
ALTER TABLE scanned_pages ADD COLUMN engine TEXT;

-- Text read from a scanned page by OCR. Such a section has ocr = 1, so it can be removed
-- without touching the text the PDF has itself. Triggers on `sections` do not change.
ALTER TABLE sections ADD COLUMN ocr INTEGER NOT NULL DEFAULT 0;
