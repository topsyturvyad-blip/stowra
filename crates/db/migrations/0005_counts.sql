CREATE TABLE stock_count (
    organization_id uuid NOT NULL,
    id              uuid NOT NULL,
    warehouse_id    uuid NOT NULL,
    stock_owner_id  uuid NOT NULL,
    number          bigint NOT NULL,
    status          text NOT NULL DEFAULT 'open' CHECK (status IN ('open', 'closed')),
    created_at      timestamptz NOT NULL DEFAULT now(),
    PRIMARY KEY (organization_id, id),
    UNIQUE (organization_id, stock_owner_id, number),
    FOREIGN KEY (organization_id, warehouse_id) REFERENCES warehouse,
    FOREIGN KEY (organization_id, stock_owner_id) REFERENCES stock_owner
);

CREATE TABLE count_place (
    organization_id uuid NOT NULL,
    count_id        uuid NOT NULL,
    location_id     uuid NOT NULL,
    counted_at      timestamptz,
    PRIMARY KEY (organization_id, count_id, location_id),
    FOREIGN KEY (organization_id, count_id) REFERENCES stock_count,
    FOREIGN KEY (organization_id, location_id) REFERENCES location
);

-- expected is what the system had at the moment of counting, so that work may
-- go on between counting and closing.
CREATE TABLE count_line (
    organization_id uuid NOT NULL,
    id              uuid NOT NULL,
    count_id        uuid NOT NULL,
    location_id     uuid NOT NULL,
    material_id     uuid NOT NULL,
    hu              text,
    batch           text,
    expiry          date,
    expected        bigint NOT NULL,
    counted         bigint NOT NULL CHECK (counted >= 0),
    serials         text[] NOT NULL DEFAULT '{}',
    PRIMARY KEY (organization_id, id),
    UNIQUE NULLS NOT DISTINCT
        (organization_id, count_id, location_id, material_id, hu, batch, expiry),
    FOREIGN KEY (organization_id, count_id, location_id) REFERENCES count_place,
    FOREIGN KEY (organization_id, material_id) REFERENCES material
);

DO $$
DECLARE
    t text;
BEGIN
    FOREACH t IN ARRAY ARRAY['stock_count', 'count_place', 'count_line'] LOOP
        EXECUTE format('ALTER TABLE %I ENABLE ROW LEVEL SECURITY', t);
        EXECUTE format('ALTER TABLE %I FORCE ROW LEVEL SECURITY', t);
        EXECUTE format('CREATE POLICY tenant ON %I USING (organization_id = current_organization())', t);
    END LOOP;
END $$;

GRANT SELECT, INSERT ON stock_count, count_place, count_line TO stowra_app;
GRANT UPDATE (status) ON stock_count TO stowra_app;
GRANT UPDATE (counted_at) ON count_place TO stowra_app;
GRANT DELETE ON count_line TO stowra_app;
