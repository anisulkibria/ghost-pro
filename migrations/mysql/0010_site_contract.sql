-- When a sleeping site next has work to do: a scheduled post, a reminder, a
-- retry. The site itself says so just before it is stopped (see
-- pro_web::sleep). NULL means nobody knows, so it is started and asked.
ALTER TABLE tenants ADD COLUMN next_wake_at VARCHAR(32) NULL;
-- The storage level its owner was last told about: 0, 80 or 100 percent.
ALTER TABLE tenants ADD COLUMN storage_warned BIGINT NOT NULL DEFAULT 0;
-- The platform now has a door of its own into each site, so the integration
-- keys it used to keep here in the clear are not needed any more.
UPDATE tenants SET platform_key_id = NULL, platform_key_secret = NULL;
