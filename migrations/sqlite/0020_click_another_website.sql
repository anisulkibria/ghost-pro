-- A site that moves into another website, or back out of it, has a new address.
-- Vuuut Click refuses visits from an address it was not told about, so this
-- counts as a change like a new primary domain does.
CREATE TRIGGER click_front_created AFTER INSERT ON site_fronts WHEN NEW.is_live=1
BEGIN
 INSERT INTO click_sync(tenant_id) VALUES(NEW.tenant_id) ON CONFLICT(tenant_id) DO UPDATE SET revision=revision+1,payload=NULL,state='pending',attempts=0,available_at='';
END;
CREATE TRIGGER click_front_changed AFTER UPDATE ON site_fronts WHEN NEW.is_live<>OLD.is_live OR (NEW.is_live=1 AND NEW.host<>OLD.host)
BEGIN
 INSERT INTO click_sync(tenant_id) VALUES(NEW.tenant_id) ON CONFLICT(tenant_id) DO UPDATE SET revision=revision+1,payload=NULL,state='pending',attempts=0,available_at='';
END;
CREATE TRIGGER click_front_removed AFTER DELETE ON site_fronts WHEN OLD.is_live=1
BEGIN
 INSERT INTO click_sync(tenant_id) VALUES(OLD.tenant_id) ON CONFLICT(tenant_id) DO UPDATE SET revision=revision+1,payload=NULL,state='pending',attempts=0,available_at='';
END;
