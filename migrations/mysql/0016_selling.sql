-- The plans, in every version somebody may be on. Empty until the first change
-- on the Plans screen; until then the plans are the ones in pro.json.
CREATE TABLE plans (
    slug        VARCHAR(64) NOT NULL,
    version     BIGINT NOT NULL,
    -- 1 for the version that is sold today. A plan without one is not sold.
    is_current  BIGINT NOT NULL DEFAULT 0,
    -- pro_core::Plan as JSON.
    body        VARCHAR(8000) NOT NULL,
    created_at  VARCHAR(32) NOT NULL,
    created_by  VARCHAR(191) NOT NULL DEFAULT '',
    PRIMARY KEY (slug, version)
) ENGINE=InnoDB DEFAULT CHARSET=utf8mb4 COLLATE=utf8mb4_unicode_ci;

ALTER TABLE tenants ADD COLUMN plan_version BIGINT NOT NULL DEFAULT 1;
-- What was added to the plan, added up: {"storage": bytes, "emails": n}.
ALTER TABLE tenants ADD COLUMN extras VARCHAR(1000) NULL;
-- The extra an additional site was sold as.
ALTER TABLE tenants ADD COLUMN sold_as VARCHAR(191) NULL;
ALTER TABLE tenants ADD COLUMN slowed_at VARCHAR(32) NULL;

-- What this subscription costs, in the currency's smallest unit, as the
-- provider says it: the price of the plan may have changed since.
ALTER TABLE subscriptions ADD COLUMN amount BIGINT NULL;
ALTER TABLE subscriptions ADD COLUMN currency VARCHAR(32) NULL;
ALTER TABLE subscriptions ADD COLUMN billing_interval VARCHAR(32) NULL;
ALTER TABLE subscriptions ADD COLUMN coupon VARCHAR(64) NULL;

-- Who invoices are made out to: {"name","company","address","country","tax_id"}.
ALTER TABLE accounts ADD COLUMN billing_details VARCHAR(2000) NULL;
-- The same as it was when the payment came in, and a number of our own.
ALTER TABLE payments ADD COLUMN billed_to VARCHAR(2000) NULL;
ALTER TABLE payments ADD COLUMN number BIGINT NOT NULL DEFAULT 0;

-- More storage, emails and so on for one site. Bought ones have a
-- subscription of their own at the provider.
CREATE TABLE site_extras (
    id                       VARCHAR(24) PRIMARY KEY,
    tenant_id                VARCHAR(24) NOT NULL,
    account_id               VARCHAR(24) NOT NULL,
    slug                     VARCHAR(64) NOT NULL DEFAULT '',
    name                     VARCHAR(191) NOT NULL DEFAULT '',
    -- storage | traffic | emails | domains
    kind                     VARCHAR(32) NOT NULL,
    -- In the unit the plan counts in: bytes, emails, domains.
    adds                     BIGINT NOT NULL DEFAULT 0,
    -- 'manual' when staff gave it.
    provider                 VARCHAR(32) NOT NULL DEFAULT 'manual',
    provider_subscription_id VARCHAR(255) NULL,
    provider_customer_id     VARCHAR(255) NULL,
    -- As in subscriptions.
    status                   VARCHAR(32) NOT NULL DEFAULT 'active',
    amount                   BIGINT NOT NULL DEFAULT 0,
    currency                 VARCHAR(32) NOT NULL DEFAULT 'USD',
    billing_interval         VARCHAR(32) NOT NULL DEFAULT 'month',
    current_period_end       VARCHAR(32) NULL,
    cancel_at_period_end     BIGINT NOT NULL DEFAULT 0,
    past_due_since           VARCHAR(32) NULL,
    created_at               VARCHAR(32) NOT NULL,
    updated_at               VARCHAR(32) NOT NULL,
    FOREIGN KEY (tenant_id) REFERENCES tenants(id) ON DELETE CASCADE
) ENGINE=InnoDB DEFAULT CHARSET=utf8mb4 COLLATE=utf8mb4_unicode_ci;
CREATE INDEX site_extras_tenant ON site_extras (tenant_id, status);
CREATE UNIQUE INDEX site_extras_provider ON site_extras (provider, provider_subscription_id);

CREATE TABLE coupons (
    id            VARCHAR(24) PRIMARY KEY,
    code          VARCHAR(64) NOT NULL,
    -- One of the two.
    percent       BIGINT NULL,
    amount        BIGINT NULL,
    currency      VARCHAR(32) NOT NULL DEFAULT 'USD',
    -- once | months | forever
    lasts         VARCHAR(32) NOT NULL DEFAULT 'once',
    months        BIGINT NULL,
    max_uses      BIGINT NULL,
    ends_at       VARCHAR(32) NULL,
    -- Slugs of plans, as JSON; NULL is all.
    plans         VARCHAR(2000) NULL,
    -- What it is called at each provider, as JSON.
    provider_ids  VARCHAR(2000) NOT NULL DEFAULT '{}',
    is_on         BIGINT NOT NULL DEFAULT 1,
    note          VARCHAR(1000) NOT NULL DEFAULT '',
    created_at    VARCHAR(32) NOT NULL
) ENGINE=InnoDB DEFAULT CHARSET=utf8mb4 COLLATE=utf8mb4_unicode_ci;
CREATE UNIQUE INDEX coupons_code ON coupons (code);

-- Every time what somebody pays in a month changed. Amounts are per month.
CREATE TABLE revenue_changes (
    id             VARCHAR(24) PRIMARY KEY,
    at             VARCHAR(32) NOT NULL,
    account_id     VARCHAR(24) NOT NULL,
    tenant_id      VARCHAR(24) NULL,
    -- The row in subscriptions or site_extras.
    source_id      VARCHAR(24) NOT NULL,
    -- new | back | up | down | lost
    what           VARCHAR(32) NOT NULL,
    plan_slug      VARCHAR(191) NOT NULL DEFAULT '',
    plan_before    VARCHAR(191) NOT NULL DEFAULT '',
    amount_before  BIGINT NOT NULL DEFAULT 0,
    amount_after   BIGINT NOT NULL DEFAULT 0,
    currency       VARCHAR(32) NOT NULL DEFAULT 'USD'
) ENGINE=InnoDB DEFAULT CHARSET=utf8mb4 COLLATE=utf8mb4_unicode_ci;
CREATE INDEX revenue_changes_at ON revenue_changes (at);

-- Paid themes somebody may install and update.
CREATE TABLE theme_rights (
    id          VARCHAR(24) PRIMARY KEY,
    account_id  VARCHAR(24) NOT NULL,
    -- The site that chose it from its plan. NULL is every site of the account.
    tenant_id   VARCHAR(24) NULL,
    theme       VARCHAR(191) NOT NULL,
    -- plan | bought | given
    source      VARCHAR(32) NOT NULL,
    -- The order it was bought with.
    reference   VARCHAR(255) NOT NULL DEFAULT '',
    created_at  VARCHAR(32) NOT NULL
) ENGINE=InnoDB DEFAULT CHARSET=utf8mb4 COLLATE=utf8mb4_unicode_ci;
CREATE INDEX theme_rights_account ON theme_rights (account_id, theme);

-- How far each site is over an allowance, and what its owner was told.
CREATE TABLE overuse (
    tenant_id   VARCHAR(24) NOT NULL,
    -- emails | traffic
    what        VARCHAR(32) NOT NULL,
    -- The billing month this is about.
    period      VARCHAR(32) NOT NULL,
    used        BIGINT NOT NULL DEFAULT 0,
    allowed     BIGINT NOT NULL DEFAULT 0,
    -- 80 or 100: the last thing they were told.
    level       BIGINT NOT NULL DEFAULT 0,
    -- When the allowance was used up.
    over_since  VARCHAR(32) NULL,
    PRIMARY KEY (tenant_id, what),
    FOREIGN KEY (tenant_id) REFERENCES tenants(id) ON DELETE CASCADE
) ENGINE=InnoDB DEFAULT CHARSET=utf8mb4 COLLATE=utf8mb4_unicode_ci;
