-- Builds of the CMS (kind 'cms') and of this platform (kind 'platform'). The
-- files are in data/versions/<id>/.
CREATE TABLE versions (
    id          VARCHAR(24) NOT NULL PRIMARY KEY,
    kind        VARCHAR(32) NOT NULL DEFAULT 'cms',
    -- What the program says of itself, such as 7.0.0.
    number      VARCHAR(64) NOT NULL DEFAULT '',
    commit_id   VARCHAR(64) NOT NULL DEFAULT '',
    -- What changed, one line each.
    notes       VARCHAR(8000) NOT NULL DEFAULT '',
    size_bytes  BIGINT NOT NULL DEFAULT 0,
    sha256      VARCHAR(64) NOT NULL DEFAULT '',
    -- 1 for the one new sites start with.
    is_current  BIGINT NOT NULL DEFAULT 0,
    created_at  VARCHAR(32) NOT NULL
) ENGINE=InnoDB DEFAULT CHARSET=utf8mb4 COLLATE=utf8mb4_unicode_ci;

-- NULL is the build at paths.vuuutBinary.
ALTER TABLE tenants ADD COLUMN version_id VARCHAR(24) NULL;
-- The hour (UTC) from which its owner wants updates, or NULL for any.
ALTER TABLE tenants ADD COLUMN update_hour BIGINT NULL;

-- One version on its way to every site, in stages: the owner's own sites, a
-- few customers', everybody's.
CREATE TABLE rollouts (
    id          VARCHAR(24) NOT NULL PRIMARY KEY,
    version_id  VARCHAR(24) NOT NULL,
    -- running | paused | done | cancelled
    state       VARCHAR(32) NOT NULL DEFAULT 'running',
    -- own | few | all
    stage       VARCHAR(32) NOT NULL DEFAULT 'own',
    -- Nothing happens before this: the time to notice trouble between stages.
    resume_at   VARCHAR(32) NULL,
    -- 1 goes through every stage at once, whatever hour somebody chose.
    urgent      BIGINT NOT NULL DEFAULT 0,
    problem     VARCHAR(1000) NOT NULL DEFAULT '',
    created_by  VARCHAR(191) NOT NULL DEFAULT '',
    created_at  VARCHAR(32) NOT NULL,
    finished_at VARCHAR(32) NULL,
    FOREIGN KEY (version_id) REFERENCES versions(id) ON DELETE CASCADE
) ENGINE=InnoDB DEFAULT CHARSET=utf8mb4 COLLATE=utf8mb4_unicode_ci;
CREATE TABLE rollout_sites (
    rollout_id   VARCHAR(24) NOT NULL,
    tenant_id    VARCHAR(24) NOT NULL,
    stage        VARCHAR(32) NOT NULL,
    -- waiting | working | done | failed | skipped
    state        VARCHAR(32) NOT NULL DEFAULT 'waiting',
    from_version VARCHAR(24) NULL,
    backup_id    VARCHAR(24) NULL,
    detail       VARCHAR(1000) NOT NULL DEFAULT '',
    finished_at  VARCHAR(32) NULL,
    PRIMARY KEY (rollout_id, tenant_id),
    FOREIGN KEY (rollout_id) REFERENCES rollouts(id) ON DELETE CASCADE,
    FOREIGN KEY (tenant_id) REFERENCES tenants(id) ON DELETE CASCADE
) ENGINE=InnoDB DEFAULT CHARSET=utf8mb4 COLLATE=utf8mb4_unicode_ci;

-- How the programs of the platform tell each other that something they keep
-- in memory has changed: they look at the numbers once a second.
CREATE TABLE signals (
    name        VARCHAR(64) NOT NULL PRIMARY KEY,
    n           BIGINT NOT NULL DEFAULT 0
) ENGINE=InnoDB DEFAULT CHARSET=utf8mb4 COLLATE=utf8mb4_unicode_ci;

-- “theme:<name>:<the one before>” did not fit.
ALTER TABLE restores MODIFY COLUMN what VARCHAR(191) NOT NULL;
