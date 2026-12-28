-- A site that stands in folders of somebody's other website: example.com is
-- on another server and passes /blog and /store on to this one.
CREATE TABLE site_fronts (
    tenant_id    VARCHAR(24) NOT NULL PRIMARY KEY,
    -- The other website's own hostname.
    host         VARCHAR(255) NOT NULL,
    -- 0 while it is being set up: the site keeps its own address until every
    -- folder has been seen to arrive.
    is_live      BIGINT NOT NULL DEFAULT 0,
    -- What the other website proves itself with: sealed, to show again, and
    -- its SHA-256, to compare.
    secret       VARCHAR(500) NOT NULL,
    key_hash     VARCHAR(64) NOT NULL,
    -- JSON: what was chosen, the folders that makes, and where the blog and
    -- the apps were before.
    wanted       VARCHAR(2000) NOT NULL DEFAULT '{}',
    folders      VARCHAR(3000) NOT NULL DEFAULT '{}',
    was_at       VARCHAR(1500) NOT NULL DEFAULT '{}',
    -- The Cloudflare token, sealed, when it may be kept; and what was made there.
    token        VARCHAR(1000) NULL,
    cloudflare   VARCHAR(1000) NOT NULL DEFAULT '{}',
    -- JSON: how the last look went.
    report       VARCHAR(5000) NOT NULL DEFAULT '{}',
    checked_at   VARCHAR(32) NULL,
    created_at   VARCHAR(32) NOT NULL,
    updated_at   VARCHAR(32) NOT NULL,
    FOREIGN KEY (tenant_id) REFERENCES tenants(id) ON DELETE CASCADE
) ENGINE=InnoDB DEFAULT CHARSET=utf8mb4 COLLATE=utf8mb4_unicode_ci;
