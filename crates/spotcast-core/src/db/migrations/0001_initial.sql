-- Application id "SPCT" marks the file as ours.
PRAGMA application_id = 1397769044;

CREATE TABLE settings (key TEXT PRIMARY KEY, value TEXT NOT NULL) WITHOUT ROWID;

CREATE TABLE folders (
  id INTEGER PRIMARY KEY AUTOINCREMENT,
  path TEXT NOT NULL UNIQUE,
  added_at INTEGER NOT NULL,
  state TEXT NOT NULL DEFAULT 'new' CHECK (state IN ('new','ready','unavailable','emptied'))
);

CREATE TABLE files (
  id INTEGER PRIMARY KEY AUTOINCREMENT,
  folder_id INTEGER NOT NULL REFERENCES folders(id) ON DELETE CASCADE,
  parent_id INTEGER REFERENCES files(id) ON DELETE CASCADE,
  path TEXT NOT NULL UNIQUE,
  name TEXT NOT NULL,
  kind TEXT NOT NULL,
  size INTEGER NOT NULL,
  mtime_ns INTEGER NOT NULL,
  content_hash BLOB
);
CREATE INDEX files_folder ON files(folder_id);
CREATE INDEX files_parent ON files(parent_id);

CREATE TABLE sections (
  id INTEGER PRIMARY KEY AUTOINCREMENT,
  file_id INTEGER NOT NULL REFERENCES files(id) ON DELETE CASCADE,
  ord INTEGER NOT NULL,
  start_line INTEGER,
  page INTEGER,
  heading TEXT,
  text TEXT NOT NULL,
  UNIQUE (file_id, ord)
);

-- External-content keyword index. The triggers keep it in step with sections.
CREATE VIRTUAL TABLE sections_fts USING fts5(
  text,
  content='sections',
  content_rowid='id',
  tokenize='unicode61 remove_diacritics 2',
  prefix='2 3'
);

CREATE TRIGGER sections_ai AFTER INSERT ON sections BEGIN
  INSERT INTO sections_fts(rowid, text) VALUES (new.id, new.text);
END;

CREATE TRIGGER sections_ad AFTER DELETE ON sections BEGIN
  INSERT INTO sections_fts(sections_fts, rowid, text) VALUES ('delete', old.id, old.text);
END;

CREATE TRIGGER sections_au AFTER UPDATE OF text ON sections BEGIN
  INSERT INTO sections_fts(sections_fts, rowid, text) VALUES ('delete', old.id, old.text);
  INSERT INTO sections_fts(rowid, text) VALUES (new.id, new.text);
END;

CREATE TABLE passages (
  id INTEGER PRIMARY KEY AUTOINCREMENT,
  section_id INTEGER NOT NULL REFERENCES sections(id) ON DELETE CASCADE,
  ord INTEGER NOT NULL,
  start_byte INTEGER NOT NULL,
  end_byte INTEGER NOT NULL CHECK (end_byte > start_byte),
  UNIQUE (section_id, ord)
);

CREATE TABLE images (
  file_id INTEGER PRIMARY KEY REFERENCES files(id) ON DELETE CASCADE,
  width INTEGER NOT NULL,
  height INTEGER NOT NULL,
  orientation INTEGER NOT NULL DEFAULT 1
);

CREATE TABLE image_vectors (
  file_id INTEGER NOT NULL REFERENCES files(id) ON DELETE CASCADE,
  model TEXT NOT NULL,
  vector BLOB NOT NULL,
  PRIMARY KEY (file_id, model)
);

CREATE TABLE passage_vectors (
  passage_id INTEGER NOT NULL REFERENCES passages(id) ON DELETE CASCADE,
  model TEXT NOT NULL,
  vector BLOB NOT NULL,
  PRIMARY KEY (passage_id, model)
);

CREATE TABLE jobs (
  id INTEGER PRIMARY KEY AUTOINCREMENT,
  file_id INTEGER NOT NULL REFERENCES files(id) ON DELETE CASCADE,
  kind TEXT NOT NULL,
  priority INTEGER NOT NULL DEFAULT 0,
  state TEXT NOT NULL DEFAULT 'queued' CHECK (state IN ('queued','running','failed')),
  attempts INTEGER NOT NULL DEFAULT 0,
  generation INTEGER NOT NULL DEFAULT 1,
  not_before INTEGER NOT NULL DEFAULT 0,
  last_error TEXT,
  UNIQUE (file_id, kind)
);
CREATE INDEX jobs_next ON jobs(state, priority DESC, id);

CREATE TABLE usage (
  target TEXT PRIMARY KEY,
  opens INTEGER NOT NULL DEFAULT 0,
  last_opened_at INTEGER NOT NULL
) WITHOUT ROWID;
