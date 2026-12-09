CREATE TABLE torrents (
  hash       TEXT PRIMARY KEY NOT NULL,
  run        TEXT NOT NULL CHECK (run IN ('active', 'paused')),
  peers_json TEXT NOT NULL
);

CREATE TABLE files (
  hash              TEXT NOT NULL REFERENCES torrents(hash) ON DELETE CASCADE,
  idx               INTEGER NOT NULL CHECK (idx BETWEEN 0 AND 4294967295),
  path              TEXT NOT NULL,
  len               INTEGER NOT NULL CHECK (len > 0),
  kind              TEXT NOT NULL,
  content_id        TEXT NOT NULL,
  source_id         TEXT NOT NULL,
  intent            TEXT NOT NULL CHECK (intent IN ('playback', 'prefetch')),
  prefetch_parent   TEXT,
  last_access       INTEGER NOT NULL,
  added_at          INTEGER NOT NULL,
  progress          TEXT NOT NULL CHECK (progress IN ('downloading', 'complete', 'failed')),
  failure           TEXT,
  paused_downloaded INTEGER NOT NULL DEFAULT 0 CHECK (paused_downloaded >= 0),
  PRIMARY KEY (hash, idx),
  CHECK ((intent = 'prefetch') = (prefetch_parent IS NOT NULL)),
  CHECK ((progress = 'failed') = (failure IS NOT NULL))
);

CREATE TABLE playback_cursor (
  singleton       INTEGER PRIMARY KEY CHECK (singleton = 1),
  kind            TEXT NOT NULL,
  content_id      TEXT NOT NULL,
  hash            TEXT NOT NULL,
  source_id       TEXT NOT NULL,
  metadata_source TEXT
);
