-- One row per hostname and source. `issued` rows are ordered from Let's
-- Encrypt by the platform; `uploaded` ones were bought by somebody and added
-- by hand, and win while they are valid.
--
-- The chain is public. The key is sealed with the platform's credential key
-- (see pro_core::secret_box), so a copy of this table serves nobody.
CREATE TABLE certificates (
    id            TEXT PRIMARY KEY,
    -- A hostname, or `*.zone` for a wildcard.
    hostname      TEXT NOT NULL,
    -- 'issued' | 'uploaded'
    source        TEXT NOT NULL,
    -- 'pending' | 'active' | 'failed'. A failed renewal leaves the old
    -- certificate in place, and in use, until it expires.
    status        TEXT NOT NULL DEFAULT 'pending',
    chain_pem     TEXT NOT NULL DEFAULT '',
    key_sealed    TEXT NOT NULL DEFAULT '',
    names         TEXT NOT NULL DEFAULT '',
    issuer        TEXT NOT NULL DEFAULT '',
    not_before    TEXT,
    not_after     TEXT,
    attempts      INTEGER NOT NULL DEFAULT 0,
    next_try_at   TEXT,
    last_error    TEXT,
    -- When the owner of the domain was last told it is about to expire.
    warned_at     TEXT,
    created_at    TEXT NOT NULL,
    updated_at    TEXT NOT NULL
);
CREATE UNIQUE INDEX certificates_hostname ON certificates (hostname, source);
