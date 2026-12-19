-- The table from the first version was never written to, so it is replaced. Scores
-- decay with a 14 day half-life, see usage.rs.
DROP TABLE usage;

CREATE TABLE usage (
  kind TEXT NOT NULL CHECK (kind IN ('app','file')),
  key TEXT NOT NULL,
  score REAL NOT NULL,
  used_at INTEGER NOT NULL,
  PRIMARY KEY (kind, key)
) WITHOUT ROWID;
