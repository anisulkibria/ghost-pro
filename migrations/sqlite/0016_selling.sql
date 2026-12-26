-- The plans, in every version somebody may be on. Empty until the first change
-- on the Plans screen; until then the plans are the ones in pro.json.
CREATE TABLE plans (
    slug        TEXT NOT NULL,
    version     INTEGER NOT NULL,
    -- 1 for the version that is sold today. A plan without one is not sold.
    is_current  INTEGER NOT NULL DEFAULT 0,
    -- pro_core::Plan as JSON.
    body        TEXT NOT NULL,
    created_at  TEXT NOT NULL,
    created_by  TEXT NOT NULL DEFAULT '',
    PRIMARY KEY (slug, version)
);

ALTER TABLE tenants ADD COLUMN plan_version INTEGER NOT NULL DEFAULT 1;
-- What was added to the plan, added up: {"storage": bytes, "emails": n}.
ALTER TABLE tenants ADD COLUMN extras TEXT NULL;
-- The extra an additional site was sold as.
ALTER TABLE tenants ADD COLUMN sold_as TEXT NULL;
ALTER TABLE tenants ADD COLUMN slowed_at TEXT NULL;

-- What this subscription costs, in the currency's smallest unit, as the
-- provider says it: the price of the plan may have changed since.
ALTER TABLE subscriptions ADD COLUMN amount INTEGER NULL;
ALTER TABLE subscriptions ADD COLUMN currency TEXT NULL;
ALTER TABLE subscriptions ADD COLUMN billing_interval TEXT NULL;
ALTER TABLE subscriptions ADD COLUMN coupon TEXT NULL;

-- Who invoices are made out to: {"name","company","address","country","tax_id"}.
ALTER TABLE accounts ADD COLUMN billing_details TEXT NULL;
-- The same as it was when the payment came in, and a number of our own.
ALTER TABLE payments ADD COLUMN billed_to TEXT NULL;
ALTER TABLE payments ADD COLUMN number INTEGER NOT NULL DEFAULT 0;

-- More storage, emails and so on for one site. Bought ones have a
-- subscription of their own at the provider.
CREATE TABLE site_extras (
    id                       TEXT PRIMARY KEY,
    tenant_id                TEXT NOT NULL REFERENCES tenants(id) ON DELETE CASCADE,
    account_id               TEXT NOT NULL,
    slug                     TEXT NOT NULL DEFAULT '',
    name                     TEXT NOT NULL DEFAULT '',
    -- storage | traffic | emails | domains
    kind                     TEXT NOT NULL,
    -- In the unit the plan counts in: bytes, emails, domains.
    adds                     INTEGER NOT NULL DEFAULT 0,
    -- 'manual' when staff gave it.
    provider                 TEXT NOT NULL DEFAULT 'manual',
    provider_subscription_id TEXT NULL,
    provider_customer_id     TEXT NULL,
    -- As in subscriptions.
    status                   TEXT NOT NULL DEFAULT 'active',
    amount                   INTEGER NOT NULL DEFAULT 0,
    currency                 TEXT NOT NULL DEFAULT 'USD',
    billing_interval         TEXT NOT NULL DEFAULT 'month',
    current_period_end       TEXT NULL,
    cancel_at_period_end     INTEGER NOT NULL DEFAULT 0,
    past_due_since           TEXT NULL,
    created_at               TEXT NOT NULL,
    updated_at               TEXT NOT NULL
);
CREATE INDEX site_extras_tenant ON site_extras (tenant_id, status);
CREATE UNIQUE INDEX site_extras_provider ON site_extras (provider, provider_subscription_id);

CREATE TABLE coupons (
    id            TEXT PRIMARY KEY,
    code          TEXT NOT NULL,
    -- One of the two.
    percent       INTEGER NULL,
    amount        INTEGER NULL,
    currency      TEXT NOT NULL DEFAULT 'USD',
    -- once | months | forever
    lasts         TEXT NOT NULL DEFAULT 'once',
    months        INTEGER NULL,
    max_uses      INTEGER NULL,
    ends_at       TEXT NULL,
    -- Slugs of plans, as JSON; NULL is all.
    plans         TEXT NULL,
    -- What it is called at each provider, as JSON.
    provider_ids  TEXT NOT NULL DEFAULT '{}',
    is_on         INTEGER NOT NULL DEFAULT 1,
    note          TEXT NOT NULL DEFAULT '',
    created_at    TEXT NOT NULL
);
CREATE UNIQUE INDEX coupons_code ON coupons (code);

-- Every time what somebody pays in a month changed. Amounts are per month.
CREATE TABLE revenue_changes (
    id             TEXT PRIMARY KEY,
    at             TEXT NOT NULL,
    account_id     TEXT NOT NULL,
    tenant_id      TEXT NULL,
    -- The row in subscriptions or site_extras.
    source_id      TEXT NOT NULL,
    -- new | back | up | down | lost
    what           TEXT NOT NULL,
    plan_slug      TEXT NOT NULL DEFAULT '',
    plan_before    TEXT NOT NULL DEFAULT '',
    amount_before  INTEGER NOT NULL DEFAULT 0,
    amount_after   INTEGER NOT NULL DEFAULT 0,
    currency       TEXT NOT NULL DEFAULT 'USD'
);
CREATE INDEX revenue_changes_at ON revenue_changes (at);

-- Paid themes somebody may install and update.
CREATE TABLE theme_rights (
    id          TEXT PRIMARY KEY,
    account_id  TEXT NOT NULL,
    -- The site that chose it from its plan. NULL is every site of the account.
    tenant_id   TEXT NULL,
    theme       TEXT NOT NULL,
    -- plan | bought | given
    source      TEXT NOT NULL,
    -- The order it was bought with.
    reference   TEXT NOT NULL DEFAULT '',
    created_at  TEXT NOT NULL
);
CREATE INDEX theme_rights_account ON theme_rights (account_id, theme);

-- How far each site is over an allowance, and what its owner was told.
CREATE TABLE overuse (
    tenant_id   TEXT NOT NULL REFERENCES tenants(id) ON DELETE CASCADE,
    -- emails | traffic
    what        TEXT NOT NULL,
    -- The billing month this is about.
    period      TEXT NOT NULL,
    used        INTEGER NOT NULL DEFAULT 0,
    allowed     INTEGER NOT NULL DEFAULT 0,
    -- 80 or 100: the last thing they were told.
    level       INTEGER NOT NULL DEFAULT 0,
    -- When the allowance was used up.
    over_since  TEXT NULL,
    PRIMARY KEY (tenant_id, what)
);
