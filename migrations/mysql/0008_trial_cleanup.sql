-- Ending a platform-granted trial used to insert a new row on every hourly
-- pass instead of closing the trial (see pro_db::subscriptions::end_trial).
-- Those rows name no plan and no provider subscription; nothing real does.
-- The trial itself is still there and is ended properly on the next pass.
DELETE FROM subscriptions
WHERE provider = 'manual' AND plan_slug = '' AND provider_subscription_id IS NULL;
