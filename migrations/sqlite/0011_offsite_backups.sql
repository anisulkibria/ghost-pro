-- Copies of backups kept away from this server (see pro_web::offsite).
-- `path` is empty once only the copy is left.
ALTER TABLE backups ADD COLUMN remote_key TEXT NULL;
ALTER TABLE backups ADD COLUMN remote_at TEXT NULL;
ALTER TABLE backups ADD COLUMN remote_error TEXT NULL;
-- The platform itself: its database, its settings file and its keys. Without
-- these, backups of the sites have nothing to be restored into.
CREATE TABLE platform_backups (
    id            TEXT PRIMARY KEY,
    path          TEXT NOT NULL,
    size_bytes    INTEGER NOT NULL DEFAULT 0,
    created_at    TEXT NOT NULL,
    remote_key    TEXT NULL,
    remote_at     TEXT NULL,
    remote_error  TEXT NULL
);
