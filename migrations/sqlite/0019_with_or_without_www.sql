-- The address its owner chose as the main one before its DNS was right: it
-- takes over as soon as it is connected. At most one per site.
ALTER TABLE domains ADD COLUMN takes_over INTEGER NOT NULL DEFAULT 0;
