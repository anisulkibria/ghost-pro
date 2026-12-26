-- A staging copy names the site it is a copy of.
ALTER TABLE tenants ADD COLUMN staging_of VARCHAR(24) NULL;
CREATE INDEX tenants_staging ON tenants (staging_of);

-- What the edge does before a site is asked (JSON; see pro_web::rules):
-- maintenance page, password, blocked addresses, redirects.
CREATE TABLE site_rules (
    tenant_id   VARCHAR(24) NOT NULL PRIMARY KEY,
    rules       VARCHAR(16000) NOT NULL DEFAULT '{}',
    updated_at  VARCHAR(32) NOT NULL,
    FOREIGN KEY (tenant_id) REFERENCES tenants(id) ON DELETE CASCADE
) ENGINE=InnoDB DEFAULT CHARSET=utf8mb4 COLLATE=utf8mb4_unicode_ci;

-- Backups that were put back over a site, so that it can be undone.
CREATE TABLE restores (
    id          VARCHAR(24) NOT NULL PRIMARY KEY,
    tenant_id   VARCHAR(24) NOT NULL,
    backup_id   VARCHAR(24) NOT NULL,
    -- The one taken just before, which undoes it.
    safety_id   VARCHAR(24) NULL,
    -- everything | database | files | theme
    what        VARCHAR(32) NOT NULL,
    -- restore | push (from the staging copy)
    kind        VARCHAR(32) NOT NULL DEFAULT 'restore',
    -- working | done | failed
    status      VARCHAR(32) NOT NULL DEFAULT 'working',
    problem     VARCHAR(1000) NOT NULL DEFAULT '',
    created_at  VARCHAR(32) NOT NULL,
    finished_at VARCHAR(32) NULL,
    FOREIGN KEY (tenant_id) REFERENCES tenants(id) ON DELETE CASCADE
) ENGINE=InnoDB DEFAULT CHARSET=utf8mb4 COLLATE=utf8mb4_unicode_ci;
CREATE INDEX restores_tenant ON restores (tenant_id, created_at);

-- The last look at each site's health (JSON; see pro_web::health).
CREATE TABLE site_health (
    tenant_id   VARCHAR(24) NOT NULL PRIMARY KEY,
    report      VARCHAR(8000) NOT NULL DEFAULT '{}',
    checked_at  VARCHAR(32) NOT NULL,
    FOREIGN KEY (tenant_id) REFERENCES tenants(id) ON DELETE CASCADE
) ENGINE=InnoDB DEFAULT CHARSET=utf8mb4 COLLATE=utf8mb4_unicode_ci;
-- Whether it answered, added up per day.
CREATE TABLE site_uptime (
    tenant_id   VARCHAR(24) NOT NULL,
    day         VARCHAR(10) NOT NULL,
    checks      BIGINT NOT NULL DEFAULT 0,
    failed      BIGINT NOT NULL DEFAULT 0,
    PRIMARY KEY (tenant_id, day),
    FOREIGN KEY (tenant_id) REFERENCES tenants(id) ON DELETE CASCADE
) ENGINE=InnoDB DEFAULT CHARSET=utf8mb4 COLLATE=utf8mb4_unicode_ci;
