-- Text found in pictures is opt-in per folder. Off by default, also for folders that
-- were added before this version.
ALTER TABLE folders ADD COLUMN read_images INTEGER NOT NULL DEFAULT 0;

-- One row per picture: its contents (hash) were read with this engine key, even if no
-- text was found. The text itself is in `sections`, like any other text.
CREATE TABLE image_text (
  file_id INTEGER PRIMARY KEY REFERENCES files(id) ON DELETE CASCADE,
  engine TEXT NOT NULL,
  hash BLOB NOT NULL
);
