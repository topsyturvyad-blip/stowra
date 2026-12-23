CREATE EXTENSION IF NOT EXISTS btree_gist;

CREATE TABLE outbound_order (
    organization_id uuid NOT NULL,
    id              uuid NOT NULL,
    warehouse_id    uuid NOT NULL,
    stock_owner_id  uuid NOT NULL,
    number          text NOT NULL,
    recipient       text NOT NULL,
    planned_date    date NOT NULL,
    status          text NOT NULL DEFAULT 'new' CHECK (status IN ('new', 'reserved', 'issued')),
    created_at      timestamptz NOT NULL DEFAULT now(),
    PRIMARY KEY (organization_id, id),
    UNIQUE (organization_id, stock_owner_id, number),
    FOREIGN KEY (organization_id, warehouse_id) REFERENCES warehouse,
    FOREIGN KEY (organization_id, stock_owner_id) REFERENCES stock_owner
);

CREATE TABLE order_line (
    organization_id uuid NOT NULL,
    id              uuid NOT NULL,
    order_id        uuid NOT NULL,
    line            integer NOT NULL,
    material_id     uuid NOT NULL,
    batch           text,
    quantity        bigint NOT NULL CHECK (quantity > 0),
    PRIMARY KEY (organization_id, id),
    UNIQUE (organization_id, order_id, line),
    FOREIGN KEY (organization_id, order_id) REFERENCES outbound_order,
    FOREIGN KEY (organization_id, material_id) REFERENCES material
);

-- A row is never reused: once issued, a serial number stays taken.
CREATE TABLE serial (
    organization_id uuid NOT NULL,
    stock_owner_id  uuid NOT NULL,
    serial          text NOT NULL,
    order_line_id   uuid NOT NULL,
    scanned_by      text NOT NULL,
    created_at      timestamptz NOT NULL DEFAULT now(),
    PRIMARY KEY (organization_id, stock_owner_id, serial),
    FOREIGN KEY (organization_id, stock_owner_id) REFERENCES stock_owner,
    FOREIGN KEY (organization_id, order_line_id) REFERENCES order_line
);
CREATE INDEX ON serial (organization_id, order_line_id);

-- Requests already carried out, so that a phone can safely repeat one.
CREATE TABLE request (
    organization_id uuid NOT NULL REFERENCES organization,
    id              uuid NOT NULL,
    payload         jsonb NOT NULL,
    created_at      timestamptz NOT NULL DEFAULT now(),
    PRIMARY KEY (organization_id, id)
);

ALTER TABLE stock_owner ADD COLUMN last_pallet_number bigint NOT NULL DEFAULT 0;

-- Reservations and movements now name a real order line instead of free text.
-- Nothing could write order_ref through the API before this.
ALTER TABLE reservation
    DROP COLUMN order_ref,
    ADD COLUMN order_line_id uuid NOT NULL,
    -- Set once picked: where to return the goods if they are not issued.
    ADD COLUMN picked_from_location_id uuid,
    ADD COLUMN picked_from_hu text,
    ADD FOREIGN KEY (organization_id, order_line_id) REFERENCES order_line,
    ADD FOREIGN KEY (organization_id, picked_from_location_id) REFERENCES location;
CREATE INDEX ON reservation (organization_id, order_line_id);

-- hu is the pallet the goods come from, to_hu the one they arrive on.
ALTER TABLE movement
    DROP CONSTRAINT movement_shape,
    DROP COLUMN order_ref,
    ADD COLUMN order_line_id uuid,
    ADD COLUMN to_hu text,
    ADD FOREIGN KEY (organization_id, order_line_id) REFERENCES order_line;

-- Until now goods always stayed on their pallet. The owner has to step around
-- its own protection once to write that down.
ALTER TABLE movement NO FORCE ROW LEVEL SECURITY;
ALTER TABLE movement DISABLE TRIGGER append_only;
UPDATE movement SET to_hu = hu WHERE to_location_id IS NOT NULL AND hu IS NOT NULL;
ALTER TABLE movement ENABLE TRIGGER append_only;
ALTER TABLE movement FORCE ROW LEVEL SECURITY;

ALTER TABLE movement ADD CONSTRAINT movement_shape CHECK (CASE kind
    WHEN 'receipt'    THEN from_location_id IS NULL
    WHEN 'move'       THEN from_location_id IS NOT NULL AND to_location_id IS NOT NULL
    WHEN 'pick'       THEN from_location_id IS NOT NULL AND to_location_id IS NOT NULL
                           AND order_line_id IS NOT NULL
    WHEN 'issue'      THEN to_location_id IS NULL AND order_line_id IS NOT NULL
    WHEN 'correction' THEN (from_location_id IS NULL OR to_location_id IS NULL)
                           AND reason IS NOT NULL
    ELSE false
END);
CREATE INDEX ON movement (organization_id, order_line_id) WHERE order_line_id IS NOT NULL;

-- Checked at commit, because a mixed pallet moves one ledger line at a time.
ALTER TABLE stock ADD CONSTRAINT pallet_in_one_place EXCLUDE USING gist (
    organization_id WITH =, stock_owner_id WITH =, hu WITH =, location_id WITH <>
) WHERE (hu IS NOT NULL AND quantity > 0) DEFERRABLE INITIALLY DEFERRED;
CREATE INDEX ON stock (organization_id, stock_owner_id, hu) WHERE hu IS NOT NULL;

CREATE OR REPLACE FUNCTION apply_movement() RETURNS trigger
LANGUAGE plpgsql SECURITY DEFINER SET search_path = public, pg_temp
AS $$
BEGIN
    IF NEW.from_location_id IS NOT NULL THEN
        UPDATE stock SET quantity = quantity - NEW.quantity
        WHERE organization_id = NEW.organization_id
          AND location_id = NEW.from_location_id
          AND material_id = NEW.material_id
          AND hu IS NOT DISTINCT FROM NEW.hu
          AND batch IS NOT DISTINCT FROM NEW.batch
          AND expiry IS NOT DISTINCT FROM NEW.expiry;
        IF NOT FOUND THEN
            RAISE check_violation USING
                MESSAGE = 'no such stock to take from', CONSTRAINT = 'stock_not_negative';
        END IF;
    END IF;
    IF NEW.to_location_id IS NOT NULL THEN
        INSERT INTO stock (organization_id, warehouse_id, location_id, stock_owner_id,
                           material_id, hu, batch, expiry, quantity)
        VALUES (NEW.organization_id, NEW.warehouse_id, NEW.to_location_id, NEW.stock_owner_id,
                NEW.material_id, NEW.to_hu, NEW.batch, NEW.expiry, NEW.quantity)
        ON CONFLICT ON CONSTRAINT stock_line
        DO UPDATE SET quantity = stock.quantity + excluded.quantity;
    END IF;
    RETURN NULL;
END $$;

DO $$
DECLARE
    t text;
BEGIN
    FOREACH t IN ARRAY ARRAY['outbound_order', 'order_line', 'serial', 'request'] LOOP
        EXECUTE format('ALTER TABLE %I ENABLE ROW LEVEL SECURITY', t);
        EXECUTE format('ALTER TABLE %I FORCE ROW LEVEL SECURITY', t);
        EXECUTE format('CREATE POLICY tenant ON %I USING (organization_id = current_organization())', t);
    END LOOP;
END $$;

GRANT SELECT, INSERT ON outbound_order, order_line, request TO stowra_app;
GRANT UPDATE (status) ON outbound_order TO stowra_app;
GRANT SELECT, INSERT, DELETE ON serial TO stowra_app;
GRANT UPDATE (last_pallet_number) ON stock_owner TO stowra_app;
