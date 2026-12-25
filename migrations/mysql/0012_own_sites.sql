-- Who pays for a site:
--   subscription   a customer, through a payment provider or a trial
--   complimentary  nobody; given to a customer, perhaps until a date
--   internal       nobody; it is the owner's own
ALTER TABLE tenants ADD COLUMN billing_mode VARCHAR(32) NOT NULL DEFAULT 'subscription';
-- What an own site is for: website | demo | test. Empty for customers'.
ALTER TABLE tenants ADD COLUMN purpose VARCHAR(32) NOT NULL DEFAULT '';
ALTER TABLE tenants ADD COLUMN complimentary_until VARCHAR(32) NULL;
-- Never put to sleep.
ALTER TABLE tenants ADD COLUMN always_on BIGINT NOT NULL DEFAULT 0;
-- Kept out of search engines, by a header the edge adds.
ALTER TABLE tenants ADD COLUMN noindex BIGINT NOT NULL DEFAULT 0;
ALTER TABLE tenants ADD COLUMN labels VARCHAR(255) NOT NULL DEFAULT '';
-- The theme it was built with, by folder name.
ALTER TABLE tenants ADD COLUMN theme VARCHAR(255) NOT NULL DEFAULT '';
-- How it is being built, step by step, and what a demo shows (JSON; see
-- pro_provision::build).
ALTER TABLE tenants ADD COLUMN setup VARCHAR(4000) NOT NULL DEFAULT '{}';
-- When a demo was last put back to its clean copy.
ALTER TABLE tenants ADD COLUMN reset_at VARCHAR(32) NULL;
-- Until when its owner lets platform staff sign in to it.
ALTER TABLE tenants ADD COLUMN support_until VARCHAR(32) NULL;
CREATE INDEX tenants_billing_mode ON tenants (billing_mode);
-- 'house' is the one account that holds the owner's own sites. Nobody can
-- sign in to it, and it is not a customer.
ALTER TABLE accounts ADD COLUMN kind VARCHAR(32) NOT NULL DEFAULT 'customer';
