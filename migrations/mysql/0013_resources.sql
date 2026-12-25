-- What each site used, added up per minute, hour and day (see
-- pro_db::metrics). `grain` is m | h | d, `at` the start of that time in UTC.
CREATE TABLE site_metrics (
    tenant_id     VARCHAR(24) NOT NULL,
    grain         VARCHAR(1) NOT NULL,
    at            VARCHAR(32) NOT NULL,
    requests      BIGINT NOT NULL DEFAULT 0,
    -- Pages shown to people, leaving out the admin and known robots.
    pages         BIGINT NOT NULL DEFAULT 0,
    bytes_in      BIGINT NOT NULL DEFAULT 0,
    bytes_out     BIGINT NOT NULL DEFAULT 0,
    -- Answers that said the visitor asked for something wrong (4xx), and
    -- answers that said the site failed (5xx).
    refused       BIGINT NOT NULL DEFAULT 0,
    errors        BIGINT NOT NULL DEFAULT 0,
    -- Added up over the requests; divide for the average.
    answer_ms     BIGINT NOT NULL DEFAULT 0,
    slowest_ms    BIGINT NOT NULL DEFAULT 0,
    -- Starts a visitor had to wait for, and how long in all.
    wakes         BIGINT NOT NULL DEFAULT 0,
    wake_ms       BIGINT NOT NULL DEFAULT 0,
    crashes       BIGINT NOT NULL DEFAULT 0,
    up_secs       BIGINT NOT NULL DEFAULT 0,
    cpu_ms        BIGINT NOT NULL DEFAULT 0,
    -- Memory times seconds; divide by up_secs for the average.
    memory_secs   BIGINT NOT NULL DEFAULT 0,
    memory_peak   BIGINT NOT NULL DEFAULT 0,
    files_peak    BIGINT NOT NULL DEFAULT 0,
    PRIMARY KEY (tenant_id, grain, at),
    FOREIGN KEY (tenant_id) REFERENCES tenants(id) ON DELETE CASCADE
) ENGINE=InnoDB DEFAULT CHARSET=utf8mb4 COLLATE=utf8mb4_unicode_ci;
CREATE INDEX site_metrics_time ON site_metrics (grain, at);

-- The same for the server itself.
CREATE TABLE server_metrics (
    grain         VARCHAR(1) NOT NULL,
    at            VARCHAR(32) NOT NULL,
    -- How many readings are added up in the *_sum columns.
    readings      BIGINT NOT NULL DEFAULT 0,
    -- Processor use in hundredths of a percent of the whole server.
    cpu_sum       BIGINT NOT NULL DEFAULT 0,
    cpu_peak      BIGINT NOT NULL DEFAULT 0,
    -- Load average times 100.
    load_sum      BIGINT NOT NULL DEFAULT 0,
    memory_sum    BIGINT NOT NULL DEFAULT 0,
    memory_peak   BIGINT NOT NULL DEFAULT 0,
    memory_total  BIGINT NOT NULL DEFAULT 0,
    disk_used     BIGINT NOT NULL DEFAULT 0,
    disk_total    BIGINT NOT NULL DEFAULT 0,
    net_in        BIGINT NOT NULL DEFAULT 0,
    net_out       BIGINT NOT NULL DEFAULT 0,
    running_sum   BIGINT NOT NULL DEFAULT 0,
    running_peak  BIGINT NOT NULL DEFAULT 0,
    PRIMARY KEY (grain, at)
) ENGINE=InnoDB DEFAULT CHARSET=utf8mb4 COLLATE=utf8mb4_unicode_ci;

-- What a site's storage is made of, as last measured from outside.
CREATE TABLE site_storage (
    tenant_id     VARCHAR(24) PRIMARY KEY,
    images        BIGINT NOT NULL DEFAULT 0,
    media         BIGINT NOT NULL DEFAULT 0,
    files         BIGINT NOT NULL DEFAULT 0,
    themes        BIGINT NOT NULL DEFAULT 0,
    database_bytes BIGINT NOT NULL DEFAULT 0,
    backups       BIGINT NOT NULL DEFAULT 0,
    other         BIGINT NOT NULL DEFAULT 0,
    -- JSON: [{"path": "...", "bytes": n}], the biggest first.
    largest       VARCHAR(8000) NOT NULL DEFAULT '[]',
    measured_at   VARCHAR(32) NOT NULL,
    FOREIGN KEY (tenant_id) REFERENCES tenants(id) ON DELETE CASCADE
) ENGINE=InnoDB DEFAULT CHARSET=utf8mb4 COLLATE=utf8mb4_unicode_ci;

-- What a site last said about itself (JSON): version, theme, counts, apps.
CREATE TABLE site_reports (
    tenant_id     VARCHAR(24) PRIMARY KEY,
    report        VARCHAR(8000) NOT NULL DEFAULT '{}',
    reported_at   VARCHAR(32) NOT NULL,
    FOREIGN KEY (tenant_id) REFERENCES tenants(id) ON DELETE CASCADE
) ENGINE=InnoDB DEFAULT CHARSET=utf8mb4 COLLATE=utf8mb4_unicode_ci;

-- Money that came in, or was given back, as the payment provider said.
CREATE TABLE payments (
    id                        VARCHAR(24) PRIMARY KEY,
    account_id                VARCHAR(24) NOT NULL,
    tenant_id                 VARCHAR(24) NULL,
    provider                  VARCHAR(32) NOT NULL,
    -- The provider's own id. A refund is a row of its own.
    provider_payment_id       VARCHAR(255) NOT NULL,
    provider_subscription_id  VARCHAR(255) NULL,
    -- payment | refund
    kind                      VARCHAR(32) NOT NULL DEFAULT 'payment',
    -- paid | failed
    status                    VARCHAR(32) NOT NULL DEFAULT 'paid',
    -- In the currency's smallest unit, tax included.
    amount                    BIGINT NOT NULL DEFAULT 0,
    tax                       BIGINT NOT NULL DEFAULT 0,
    discount                  BIGINT NOT NULL DEFAULT 0,
    currency                  VARCHAR(32) NOT NULL DEFAULT 'USD',
    invoice_number            VARCHAR(255) NULL,
    invoice_url               VARCHAR(1000) NULL,
    paid_at                   VARCHAR(32) NOT NULL,
    created_at                VARCHAR(32) NOT NULL,
    FOREIGN KEY (account_id) REFERENCES accounts(id)
) ENGINE=InnoDB DEFAULT CHARSET=utf8mb4 COLLATE=utf8mb4_unicode_ci;
CREATE UNIQUE INDEX payments_provider ON payments (provider, kind, provider_payment_id);
CREATE INDEX payments_account ON payments (account_id, paid_at);

-- Emails the platform sent to its customers. The subject only: what was in
-- them can hold sign-in links.
CREATE TABLE sent_emails (
    id            VARCHAR(24) PRIMARY KEY,
    account_id    VARCHAR(24) NOT NULL,
    address       VARCHAR(255) NOT NULL,
    subject       VARCHAR(1000) NOT NULL,
    -- Empty when it was sent.
    problem       VARCHAR(1000) NOT NULL DEFAULT '',
    created_at    VARCHAR(32) NOT NULL
) ENGINE=InnoDB DEFAULT CHARSET=utf8mb4 COLLATE=utf8mb4_unicode_ci;
CREATE INDEX sent_emails_account ON sent_emails (account_id, created_at);

-- What staff wrote down about a customer.
CREATE TABLE account_notes (
    id            VARCHAR(24) PRIMARY KEY,
    account_id    VARCHAR(24) NOT NULL,
    staff_id      VARCHAR(24) NOT NULL,
    body          VARCHAR(4000) NOT NULL,
    created_at    VARCHAR(32) NOT NULL,
    FOREIGN KEY (account_id) REFERENCES accounts(id) ON DELETE CASCADE
) ENGINE=InnoDB DEFAULT CHARSET=utf8mb4 COLLATE=utf8mb4_unicode_ci;
CREATE INDEX account_notes_account ON account_notes (account_id, created_at);
ALTER TABLE accounts ADD COLUMN labels VARCHAR(255) NOT NULL DEFAULT '';

-- Lists of subscribers staff look at often.
CREATE TABLE saved_filters (
    id            VARCHAR(24) PRIMARY KEY,
    name          VARCHAR(255) NOT NULL,
    query         VARCHAR(1000) NOT NULL,
    created_at    VARCHAR(32) NOT NULL
) ENGINE=InnoDB DEFAULT CHARSET=utf8mb4 COLLATE=utf8mb4_unicode_ci;

-- Something the owner should know about. Open until `closed_at` is set, which
-- happens by itself when it is over.
CREATE TABLE alerts (
    id            VARCHAR(24) PRIMARY KEY,
    kind          VARCHAR(32) NOT NULL,
    -- The site it is about, or empty for the server.
    tenant_id     VARCHAR(24) NOT NULL DEFAULT '',
    message       VARCHAR(1000) NOT NULL,
    -- 1 when somebody pressed “Hide”.
    hidden        BIGINT NOT NULL DEFAULT 0,
    emailed_at    VARCHAR(32) NULL,
    opened_at     VARCHAR(32) NOT NULL,
    seen_at       VARCHAR(32) NOT NULL,
    closed_at     VARCHAR(32) NULL
) ENGINE=InnoDB DEFAULT CHARSET=utf8mb4 COLLATE=utf8mb4_unicode_ci;
CREATE INDEX alerts_open ON alerts (closed_at, opened_at);
