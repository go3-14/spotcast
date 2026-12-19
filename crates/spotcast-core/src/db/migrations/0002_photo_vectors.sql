-- Nothing has written to image_vectors yet, so it is replaced. A vector gets a new
-- seq each time it is written, so that a search can see what changed.
DROP TABLE image_vectors;

CREATE TABLE image_vectors (
  seq INTEGER PRIMARY KEY AUTOINCREMENT,
  file_id INTEGER NOT NULL REFERENCES files(id) ON DELETE CASCADE,
  model TEXT NOT NULL,
  scale REAL NOT NULL,
  vector BLOB NOT NULL,
  UNIQUE (file_id, model)
);

CREATE TABLE thumbnails (
  file_id INTEGER PRIMARY KEY REFERENCES files(id) ON DELETE CASCADE,
  jpeg BLOB NOT NULL
);
