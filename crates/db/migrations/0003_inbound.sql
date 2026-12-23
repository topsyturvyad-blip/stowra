CREATE TABLE delivery (
    organization_id uuid NOT NULL,
    id              uuid NOT NULL,
    warehouse_id    uuid NOT NULL,
    stock_owner_id  uuid NOT NULL,
    number          text NOT NULL,
    supplier        text,
    planned_date    date,
    status          text NOT NULL DEFAULT 'open' CHECK (status IN ('open', 'closed')),
    created_at      timestamptz NOT NULL DEFAULT now(),
    PRIMARY KEY (organization_id, id),
    UNIQUE (organization_id, stock_owner_id, number),
    FOREIGN KEY (organization_id, warehouse_id) REFERENCES warehouse,
    FOREIGN KEY (organization_id, stock_owner_id) REFERENCES stock_owner
);

-- quantity is what was announced; 0 for goods that came without notice.
CREATE TABLE delivery_line (
    organization_id uuid NOT NULL,
    id              uuid NOT NULL,
    delivery_id     uuid NOT NULL,
    line            integer NOT NULL,
    material_id     uuid NOT NULL,
    batch           text,
    expiry          date,
    hu              text,
    quantity        bigint NOT NULL CHECK (quantity >= 0),
    PRIMARY KEY (organization_id, id),
    UNIQUE (organization_id, delivery_id, line),
    FOREIGN KEY (organization_id, delivery_id) REFERENCES delivery,
    FOREIGN KEY (organization_id, material_id) REFERENCES material
);

ALTER TABLE movement
    ADD COLUMN delivery_line_id uuid,
    ADD FOREIGN KEY (organization_id, delivery_line_id) REFERENCES delivery_line;
CREATE INDEX ON movement (organization_id, delivery_line_id) WHERE delivery_line_id IS NOT NULL;

-- A serial number may now be known before it is sold: announced, then received.
ALTER TABLE serial
    ALTER COLUMN order_line_id DROP NOT NULL,
    ALTER COLUMN scanned_by DROP NOT NULL,
    ADD COLUMN material_id uuid,
    ADD COLUMN delivery_line_id uuid,
    -- The pallet it was received on.
    ADD COLUMN hu text,
    ADD COLUMN received_at timestamptz,
    ADD FOREIGN KEY (organization_id, delivery_line_id) REFERENCES delivery_line,
    ADD FOREIGN KEY (organization_id, material_id) REFERENCES material;
ALTER TABLE serial NO FORCE ROW LEVEL SECURITY;
ALTER TABLE order_line NO FORCE ROW LEVEL SECURITY;
UPDATE serial s SET material_id = l.material_id FROM order_line l
WHERE l.organization_id = s.organization_id AND l.id = s.order_line_id;
ALTER TABLE serial FORCE ROW LEVEL SECURITY;
ALTER TABLE order_line FORCE ROW LEVEL SECURITY;
ALTER TABLE serial ALTER COLUMN material_id SET NOT NULL;
CREATE INDEX ON serial (organization_id, delivery_line_id) WHERE delivery_line_id IS NOT NULL;

DO $$
DECLARE
    t text;
BEGIN
    FOREACH t IN ARRAY ARRAY['delivery', 'delivery_line'] LOOP
        EXECUTE format('ALTER TABLE %I ENABLE ROW LEVEL SECURITY', t);
        EXECUTE format('ALTER TABLE %I FORCE ROW LEVEL SECURITY', t);
        EXECUTE format('CREATE POLICY tenant ON %I USING (organization_id = current_organization())', t);
    END LOOP;
END $$;

GRANT SELECT, INSERT ON delivery, delivery_line TO stowra_app;
GRANT UPDATE (status) ON delivery TO stowra_app;
GRANT UPDATE (order_line_id, scanned_by, hu, received_at) ON serial TO stowra_app;
