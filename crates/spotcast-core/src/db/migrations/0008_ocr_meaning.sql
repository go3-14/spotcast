-- Text read from pictures and scanned pages by OCR was embedded for meaning search even when
-- it was a few stray labels. Such text now needs at least three words of three letters or more
-- to get passages (see embed::enough_ocr_words). The files that already have passages from
-- OCR text are cut again: their passages go with their vectors, and their state goes, so the
-- embed job makes them again in the background. No other file is touched.
DELETE FROM passages WHERE section_id IN (
  SELECT s.id FROM sections s JOIN files f ON f.id = s.file_id
  WHERE f.kind = 'image' OR s.ocr = 1
);
DELETE FROM embedded_files WHERE file_id IN (
  SELECT s.file_id FROM sections s JOIN files f ON f.id = s.file_id
  WHERE f.kind = 'image' OR s.ocr = 1
);
