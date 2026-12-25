-- What each site used, added up per minute, hour and day (see
-- pro_db::metrics). `grain` is m | h | d, `at` the start of that time in UTC.
CREATE TABLE site_metrics (
    tenant_id     TEXT NOT NULL REFERENCES tenants(id) ON DELETE CASCADE,
    grain         TEXT NOT NULL,
    at            TEXT NOT NULL,
    requests      INTEGER NOT NULL DEFAULT 0,
    -- Pages shown to people, leaving out the admin and known robots.
    pages         INTEGER NOT NULL DEFAULT 0,
    bytes_in      INTEGER NOT NULL DEFAULT 0,
    bytes_out     INTEGER NOT NULL DEFAULT 0,
    -- Answers that said the visitor asked for something wrong (4xx), and
    -- answers that said the site failed (5xx).
    refused       INTEGER NOT NULL DEFAULT 0,
    errors        INTEGER NOT NULL DEFAULT 0,
    -- Added up over the requests; divide for the average.
    answer_ms     INTEGER NOT NULL DEFAULT 0,
    slowest_ms    INTEGER NOT NULL DEFAULT 0,
    -- Starts a visitor had to wait for, and how long in all.
    wakes         INTEGER NOT NULL DEFAULT 0,
    wake_ms       INTEGER NOT NULL DEFAULT 0,
    crashes       INTEGER NOT NULL DEFAULT 0,
    up_secs       INTEGER NOT NULL DEFAULT 0,
    cpu_ms        INTEGER NOT NULL DEFAULT 0,
    -- Memory times seconds; divide by up_secs for the average.
    memory_secs   INTEGER NOT NULL DEFAULT 0,
    memory_peak   INTEGER NOT NULL DEFAULT 0,
    files_peak    INTEGER NOT NULL DEFAULT 0,
    PRIMARY KEY (tenant_id, grain, at)
);
CREATE INDEX site_metrics_time ON site_metrics (grain, at);

-- The same for the server itself.
CREATE TABLE server_metrics (
    grain         TEXT NOT NULL,
    at            TEXT NOT NULL,
    -- How many readings are added up in the *_sum columns.
    readings      INTEGER NOT NULL DEFAULT 0,
    -- Processor use in hundredths of a percent of the whole server.
    cpu_sum       INTEGER NOT NULL DEFAULT 0,
    cpu_peak      INTEGER NOT NULL DEFAULT 0,
    -- Load average times 100.
    load_sum      INTEGER NOT NULL DEFAULT 0,
    memory_sum    INTEGER NOT NULL DEFAULT 0,
    memory_peak   INTEGER NOT NULL DEFAULT 0,
    memory_total  INTEGER NOT NULL DEFAULT 0,
    disk_used     INTEGER NOT NULL DEFAULT 0,
    disk_total    INTEGER NOT NULL DEFAULT 0,
    net_in        INTEGER NOT NULL DEFAULT 0,
    net_out       INTEGER NOT NULL DEFAULT 0,
    running_sum   INTEGER NOT NULL DEFAULT 0,
    running_peak  INTEGER NOT NULL DEFAULT 0,
    PRIMARY KEY (grain, at)
);

-- What a site's storage is made of, as last measured from outside.
CREATE TABLE site_storage (
    tenant_id     TEXT PRIMARY KEY REFERENCES tenants(id) ON DELETE CASCADE,
    images        INTEGER NOT NULL DEFAULT 0,
    media         INTEGER NOT NULL DEFAULT 0,
    files         INTEGER NOT NULL DEFAULT 0,
    themes        INTEGER NOT NULL DEFAULT 0,
    database_bytes INTEGER NOT NULL DEFAULT 0,
    backups       INTEGER NOT NULL DEFAULT 0,
    other         INTEGER NOT NULL DEFAULT 0,
    -- JSON: [{"path": "...", "bytes": n}], the biggest first.
    largest       TEXT NOT NULL DEFAULT '[]',
    measured_at   TEXT NOT NULL
);

-- What a site last said about itself (JSON): version, theme, counts, apps.
CREATE TABLE site_reports (
    tenant_id     TEXT PRIMARY KEY REFERENCES tenants(id) ON DELETE CASCADE,
    report        TEXT NOT NULL DEFAULT '{}',
    reported_at   TEXT NOT NULL
);

-- Money that came in, or was given back, as the payment provider said.
CREATE TABLE payments (
    id                        TEXT PRIMARY KEY,
    account_id                TEXT NOT NULL REFERENCES accounts(id),
    tenant_id                 TEXT NULL,
    provider                  TEXT NOT NULL,
    -- The provider's own id. A refund is a row of its own.
    provider_payment_id       TEXT NOT NULL,
    provider_subscription_id  TEXT NULL,
    -- payment | refund
    kind                      TEXT NOT NULL DEFAULT 'payment',
    -- paid | failed
    status                    TEXT NOT NULL DEFAULT 'paid',
    -- In the currency's smallest unit, tax included.
    amount                    INTEGER NOT NULL DEFAULT 0,
    tax                       INTEGER NOT NULL DEFAULT 0,
    discount                  INTEGER NOT NULL DEFAULT 0,
    currency                  TEXT NOT NULL DEFAULT 'USD',
    invoice_number            TEXT NULL,
    invoice_url               TEXT NULL,
    paid_at                   TEXT NOT NULL,
    created_at                TEXT NOT NULL
);
CREATE UNIQUE INDEX payments_provider ON payments (provider, kind, provider_payment_id);
CREATE INDEX payments_account ON payments (account_id, paid_at);

-- Emails the platform sent to its customers. The subject only: what was in
-- them can hold sign-in links.
CREATE TABLE sent_emails (
    id            TEXT PRIMARY KEY,
    account_id    TEXT NOT NULL,
    address       TEXT NOT NULL,
    subject       TEXT NOT NULL,
    -- Empty when it was sent.
    problem       TEXT NOT NULL DEFAULT '',
    created_at    TEXT NOT NULL
);
CREATE INDEX sent_emails_account ON sent_emails (account_id, created_at);

-- What staff wrote down about a customer.
CREATE TABLE account_notes (
    id            TEXT PRIMARY KEY,
    account_id    TEXT NOT NULL REFERENCES accounts(id) ON DELETE CASCADE,
    staff_id      TEXT NOT NULL,
    body          TEXT NOT NULL,
    created_at    TEXT NOT NULL
);
CREATE INDEX account_notes_account ON account_notes (account_id, created_at);
ALTER TABLE accounts ADD COLUMN labels TEXT NOT NULL DEFAULT '';

-- Lists of subscribers staff look at often.
CREATE TABLE saved_filters (
    id            TEXT PRIMARY KEY,
    name          TEXT NOT NULL,
    query         TEXT NOT NULL,
    created_at    TEXT NOT NULL
);

-- Something the owner should know about. Open until `closed_at` is set, which
-- happens by itself when it is over.
CREATE TABLE alerts (
    id            TEXT PRIMARY KEY,
    kind          TEXT NOT NULL,
    -- The site it is about, or empty for the server.
    tenant_id     TEXT NOT NULL DEFAULT '',
    message       TEXT NOT NULL,
    -- 1 when somebody pressed “Hide”.
    hidden        INTEGER NOT NULL DEFAULT 0,
    emailed_at    TEXT NULL,
    opened_at     TEXT NOT NULL,
    seen_at       TEXT NOT NULL,
    closed_at     TEXT NULL
);
CREATE INDEX alerts_open ON alerts (closed_at, opened_at);
