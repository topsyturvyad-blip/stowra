-- How a material is packed: [{"code": "BOX", "pieces": 12}, ...]
ALTER TABLE material ADD COLUMN units jsonb NOT NULL DEFAULT '[]';

-- What was done with an order between picking and issue.
CREATE TABLE order_step (
    organization_id uuid NOT NULL,
    order_id        uuid NOT NULL,
    step            text NOT NULL,
    note            text,
    done_at         timestamptz NOT NULL DEFAULT now(),
    PRIMARY KEY (organization_id, order_id, step),
    FOREIGN KEY (organization_id, order_id) REFERENCES outbound_order
);

-- Pallets of a size other than the ordinary one.
CREATE TABLE pallet (
    organization_id uuid NOT NULL,
    stock_owner_id  uuid NOT NULL,
    hu              text NOT NULL,
    size            text NOT NULL,
    PRIMARY KEY (organization_id, stock_owner_id, hu),
    FOREIGN KEY (organization_id, stock_owner_id) REFERENCES stock_owner
);

DO $$
DECLARE
    t text;
BEGIN
    FOREACH t IN ARRAY ARRAY['order_step', 'pallet'] LOOP
        EXECUTE format('ALTER TABLE %I ENABLE ROW LEVEL SECURITY', t);
        EXECUTE format('ALTER TABLE %I FORCE ROW LEVEL SECURITY', t);
        EXECUTE format('CREATE POLICY tenant ON %I USING (organization_id = current_organization())', t);
    END LOOP;
END $$;

GRANT SELECT, INSERT, DELETE ON order_step TO stowra_app;
GRANT SELECT, INSERT, UPDATE (size) ON pallet TO stowra_app;
GRANT UPDATE (settings) ON warehouse, stock_owner TO stowra_app;
GRANT UPDATE (code, units) ON material TO stowra_app;
