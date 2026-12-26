-- A staging copy names the site it is a copy of.
ALTER TABLE tenants ADD COLUMN staging_of TEXT NULL;
CREATE INDEX tenants_staging ON tenants (staging_of);

-- What the edge does before a site is asked (JSON; see pro_web::rules):
-- maintenance page, password, blocked addresses, redirects.
CREATE TABLE site_rules (
    tenant_id   TEXT PRIMARY KEY REFERENCES tenants(id) ON DELETE CASCADE,
    rules       TEXT NOT NULL DEFAULT '{}',
    updated_at  TEXT NOT NULL
);

-- Backups that were put back over a site, so that it can be undone.
CREATE TABLE restores (
    id          TEXT PRIMARY KEY,
    tenant_id   TEXT NOT NULL REFERENCES tenants(id) ON DELETE CASCADE,
    backup_id   TEXT NOT NULL,
    -- The one taken just before, which undoes it.
    safety_id   TEXT NULL,
    -- everything | database | files | theme
    what        TEXT NOT NULL,
    -- restore | push (from the staging copy)
    kind        TEXT NOT NULL DEFAULT 'restore',
    -- working | done | failed
    status      TEXT NOT NULL DEFAULT 'working',
    problem     TEXT NOT NULL DEFAULT '',
    created_at  TEXT NOT NULL,
    finished_at TEXT NULL
);
CREATE INDEX restores_tenant ON restores (tenant_id, created_at);

-- The last look at each site's health (JSON; see pro_web::health).
CREATE TABLE site_health (
    tenant_id   TEXT PRIMARY KEY REFERENCES tenants(id) ON DELETE CASCADE,
    report      TEXT NOT NULL DEFAULT '{}',
    checked_at  TEXT NOT NULL
);
-- Whether it answered, added up per day.
CREATE TABLE site_uptime (
    tenant_id   TEXT NOT NULL REFERENCES tenants(id) ON DELETE CASCADE,
    day         TEXT NOT NULL,
    checks      INTEGER NOT NULL DEFAULT 0,
    failed      INTEGER NOT NULL DEFAULT 0,
    PRIMARY KEY (tenant_id, day)
);
