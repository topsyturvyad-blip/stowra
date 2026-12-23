-- Empty stock lines used to stay, so a busy place such as the receiving zone
-- got slower with every pallet that ever passed it. Now they go when the
-- transaction ends; until then a reservation may still point at one. Only what is
-- gone from a pallet that still stands there stays, for the putaway list.
CREATE FUNCTION remove_empty_stock() RETURNS trigger
LANGUAGE plpgsql SECURITY DEFINER SET search_path = public, pg_temp
AS $$
BEGIN
    IF NEW.hu IS NULL THEN
        DELETE FROM stock
        WHERE organization_id = NEW.organization_id AND id = NEW.id AND quantity = 0;
    ELSIF NOT EXISTS (SELECT FROM stock WHERE organization_id = NEW.organization_id
                      AND stock_owner_id = NEW.stock_owner_id AND hu = NEW.hu
                      AND location_id = NEW.location_id AND quantity + 0 > 0) THEN
        DELETE FROM stock
        WHERE organization_id = NEW.organization_id AND stock_owner_id = NEW.stock_owner_id
          AND hu = NEW.hu AND location_id = NEW.location_id AND quantity = 0;
    END IF;
    RETURN NULL;
END $$;
CREATE CONSTRAINT TRIGGER remove_empty_stock AFTER UPDATE ON stock
    DEFERRABLE INITIALLY DEFERRED FOR EACH ROW WHEN (NEW.quantity = 0)
    EXECUTE FUNCTION remove_empty_stock();

ALTER TABLE stock NO FORCE ROW LEVEL SECURITY;
DELETE FROM stock s WHERE quantity = 0 AND NOT EXISTS (
    SELECT FROM stock o WHERE o.organization_id = s.organization_id
       AND o.stock_owner_id = s.stock_owner_id AND o.hu = s.hu
       AND o.location_id = s.location_id AND o.quantity > 0);
ALTER TABLE stock FORCE ROW LEVEL SECURITY;

-- Pages of the ledger: all of a warehouse, or of one person.
CREATE INDEX ON movement (organization_id, warehouse_id, seq);
CREATE INDEX ON movement (organization_id, warehouse_id, actor, seq) WHERE actor IS NOT NULL;
CREATE INDEX ON audit (organization_id, record_id, seq);
CREATE INDEX ON audit (organization_id, actor, seq);
