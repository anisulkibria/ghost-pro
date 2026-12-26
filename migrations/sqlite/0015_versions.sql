-- Builds of the CMS (kind 'cms') and of this platform (kind 'platform'). The
-- files are in data/versions/<id>/.
CREATE TABLE versions (
    id          TEXT PRIMARY KEY,
    kind        TEXT NOT NULL DEFAULT 'cms',
    -- What the program says of itself, such as 7.0.0.
    number      TEXT NOT NULL DEFAULT '',
    commit_id   TEXT NOT NULL DEFAULT '',
    -- What changed, one line each.
    notes       TEXT NOT NULL DEFAULT '',
    size_bytes  INTEGER NOT NULL DEFAULT 0,
    sha256      TEXT NOT NULL DEFAULT '',
    -- 1 for the one new sites start with.
    is_current  INTEGER NOT NULL DEFAULT 0,
    created_at  TEXT NOT NULL
);

-- NULL is the build at paths.vuuutBinary.
ALTER TABLE tenants ADD COLUMN version_id TEXT NULL;
-- The hour (UTC) from which its owner wants updates, or NULL for any.
ALTER TABLE tenants ADD COLUMN update_hour INTEGER NULL;

-- One version on its way to every site, in stages: the owner's own sites, a
-- few customers', everybody's.
CREATE TABLE rollouts (
    id          TEXT PRIMARY KEY,
    version_id  TEXT NOT NULL REFERENCES versions(id) ON DELETE CASCADE,
    -- running | paused | done | cancelled
    state       TEXT NOT NULL DEFAULT 'running',
    -- own | few | all
    stage       TEXT NOT NULL DEFAULT 'own',
    -- Nothing happens before this: the time to notice trouble between stages.
    resume_at   TEXT NULL,
    -- 1 goes through every stage at once, whatever hour somebody chose.
    urgent      INTEGER NOT NULL DEFAULT 0,
    problem     TEXT NOT NULL DEFAULT '',
    created_by  TEXT NOT NULL DEFAULT '',
    created_at  TEXT NOT NULL,
    finished_at TEXT NULL
);
CREATE TABLE rollout_sites (
    rollout_id   TEXT NOT NULL REFERENCES rollouts(id) ON DELETE CASCADE,
    tenant_id    TEXT NOT NULL REFERENCES tenants(id) ON DELETE CASCADE,
    stage        TEXT NOT NULL,
    -- waiting | working | done | failed | skipped
    state        TEXT NOT NULL DEFAULT 'waiting',
    from_version TEXT NULL,
    backup_id    TEXT NULL,
    detail       TEXT NOT NULL DEFAULT '',
    finished_at  TEXT NULL,
    PRIMARY KEY (rollout_id, tenant_id)
);

-- How the programs of the platform tell each other that something they keep
-- in memory has changed: they look at the numbers once a second.
CREATE TABLE signals (
    name        TEXT PRIMARY KEY,
    n           INTEGER NOT NULL DEFAULT 0
);
