-- Copies of backups kept away from this server (see pro_web::offsite).
-- `path` is empty once only the copy is left.
ALTER TABLE backups ADD COLUMN remote_key VARCHAR(255) NULL;
ALTER TABLE backups ADD COLUMN remote_at VARCHAR(32) NULL;
ALTER TABLE backups ADD COLUMN remote_error VARCHAR(1000) NULL;
-- The platform itself: its database, its settings file and its keys. Without
-- these, backups of the sites have nothing to be restored into.
CREATE TABLE platform_backups (
    id            VARCHAR(24) NOT NULL PRIMARY KEY,
    path          VARCHAR(1024) NOT NULL,
    size_bytes    BIGINT NOT NULL DEFAULT 0,
    created_at    VARCHAR(32) NOT NULL,
    remote_key    VARCHAR(255) NULL,
    remote_at     VARCHAR(32) NULL,
    remote_error  VARCHAR(1000) NULL
) ENGINE=InnoDB DEFAULT CHARSET=utf8mb4 COLLATE=utf8mb4_unicode_ci;
