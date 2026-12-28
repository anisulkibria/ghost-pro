-- A site that stands in folders of somebody's other website: example.com is
-- on another server and passes /blog and /store on to this one.
CREATE TABLE site_fronts (
    tenant_id    TEXT PRIMARY KEY REFERENCES tenants(id) ON DELETE CASCADE,
    -- The other website's own hostname.
    host         TEXT NOT NULL,
    -- 0 while it is being set up: the site keeps its own address until every
    -- folder has been seen to arrive.
    is_live      INTEGER NOT NULL DEFAULT 0,
    -- What the other website proves itself with: sealed, to show again, and
    -- its SHA-256, to compare.
    secret       TEXT NOT NULL,
    key_hash     TEXT NOT NULL,
    -- JSON: what was chosen, the folders that makes, and where the blog and
    -- the apps were before.
    wanted       TEXT NOT NULL DEFAULT '{}',
    folders      TEXT NOT NULL DEFAULT '{}',
    was_at       TEXT NOT NULL DEFAULT '{}',
    -- The Cloudflare token, sealed, when it may be kept; and what was made there.
    token        TEXT NULL,
    cloudflare   TEXT NOT NULL DEFAULT '{}',
    -- JSON: how the last look went.
    report       TEXT NOT NULL DEFAULT '{}',
    checked_at   TEXT NULL,
    created_at   TEXT NOT NULL,
    updated_at   TEXT NOT NULL
);
