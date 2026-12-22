-- Nothing has ever written to passage_vectors, so it is replaced. Like image_vectors, a
-- vector gets a new seq each time it is written, so that a search can see what changed.
DROP TABLE passage_vectors;

CREATE TABLE passage_vectors (
  seq INTEGER PRIMARY KEY AUTOINCREMENT,
  passage_id INTEGER NOT NULL REFERENCES passages(id) ON DELETE CASCADE,
  model TEXT NOT NULL,
  scale REAL NOT NULL,
  vector BLOB NOT NULL,
  UNIQUE (passage_id, model)
);

-- One row per file: its passages were cut for `model`. done = 1 means every passage has
-- a vector for that model. Deleting a file deletes the row; deleting its sections does not,
-- so the code that removes sections removes the row too (see embed::forget).
CREATE TABLE embedded_files (
  file_id INTEGER PRIMARY KEY REFERENCES files(id) ON DELETE CASCADE,
  model TEXT NOT NULL,
  done INTEGER NOT NULL DEFAULT 0
);
