-- The application works as this role: it owns nothing, so it cannot switch off
-- row level security or change the ledger. Roles are shared by the whole
-- server, hence the "already exists" handling.
DO $$
BEGIN
    IF NOT EXISTS (SELECT FROM pg_roles WHERE rolname = 'stowra_app') THEN
        CREATE ROLE stowra_app NOLOGIN;
        EXECUTE format('GRANT stowra_app TO %I', current_user);
    END IF;
EXCEPTION WHEN duplicate_object OR unique_violation THEN
    NULL; -- another database on this server created it at the same moment
END $$;

-- The tenant of the running transaction; NULL (sees nothing) when not set.
CREATE FUNCTION current_organization() RETURNS uuid
LANGUAGE sql STABLE
RETURN nullif(current_setting('app.organization_id', true), '')::uuid;

CREATE TABLE organization (
    organization_id uuid PRIMARY KEY,
    name            text NOT NULL,
    api_key_hash    bytea NOT NULL,
    created_at      timestamptz NOT NULL DEFAULT now()
);

CREATE TABLE warehouse (
    organization_id uuid NOT NULL REFERENCES organization,
    id              uuid NOT NULL,
    name            text NOT NULL,
    settings        jsonb NOT NULL,
    created_at      timestamptz NOT NULL DEFAULT now(),
    PRIMARY KEY (organization_id, id),
    UNIQUE (organization_id, name)
);

CREATE TABLE stock_owner (
    organization_id uuid NOT NULL REFERENCES organization,
    id              uuid NOT NULL,
    name            text NOT NULL,
    settings        jsonb NOT NULL,
    created_at      timestamptz NOT NULL DEFAULT now(),
    PRIMARY KEY (organization_id, id),
    UNIQUE (organization_id, name)
);

CREATE TABLE location (
    organization_id uuid NOT NULL,
    warehouse_id    uuid NOT NULL,
    id              uuid NOT NULL,
    code            text NOT NULL,
    created_at      timestamptz NOT NULL DEFAULT now(),
    PRIMARY KEY (organization_id, id),
    UNIQUE (organization_id, warehouse_id, id),
    UNIQUE (organization_id, warehouse_id, code),
    FOREIGN KEY (organization_id, warehouse_id) REFERENCES warehouse
);

CREATE TABLE material (
    organization_id uuid NOT NULL,
    stock_owner_id  uuid NOT NULL,
    id              uuid NOT NULL,
    code            text NOT NULL,
    name            text NOT NULL,
    created_at      timestamptz NOT NULL DEFAULT now(),
    PRIMARY KEY (organization_id, id),
    UNIQUE (organization_id, stock_owner_id, id),
    UNIQUE (organization_id, stock_owner_id, code),
    FOREIGN KEY (organization_id, stock_owner_id) REFERENCES stock_owner
);

-- The ledger. Goods come from one location and go to another; a missing side
-- means they enter or leave the warehouse.
CREATE TABLE movement (
    organization_id  uuid NOT NULL,
    id               uuid NOT NULL,
    seq              bigint GENERATED ALWAYS AS IDENTITY,
    warehouse_id     uuid NOT NULL,
    kind             text NOT NULL,
    stock_owner_id   uuid NOT NULL,
    material_id      uuid NOT NULL,
    hu               text,
    batch            text,
    expiry           date,
    from_location_id uuid,
    to_location_id   uuid,
    quantity         bigint NOT NULL CHECK (quantity > 0),
    order_ref        text,
    reason           text,
    created_at       timestamptz NOT NULL DEFAULT now(),
    PRIMARY KEY (organization_id, id),
    FOREIGN KEY (organization_id, warehouse_id, from_location_id)
        REFERENCES location (organization_id, warehouse_id, id),
    FOREIGN KEY (organization_id, warehouse_id, to_location_id)
        REFERENCES location (organization_id, warehouse_id, id),
    FOREIGN KEY (organization_id, stock_owner_id, material_id)
        REFERENCES material (organization_id, stock_owner_id, id),
    CHECK (from_location_id IS DISTINCT FROM to_location_id),
    CONSTRAINT movement_shape CHECK (CASE kind
        WHEN 'receipt'    THEN from_location_id IS NULL
        WHEN 'move'       THEN from_location_id IS NOT NULL AND to_location_id IS NOT NULL
        WHEN 'pick'       THEN from_location_id IS NOT NULL AND to_location_id IS NOT NULL
                               AND order_ref IS NOT NULL
        WHEN 'issue'      THEN to_location_id IS NULL AND order_ref IS NOT NULL
        WHEN 'correction' THEN (from_location_id IS NULL OR to_location_id IS NULL)
                               AND reason IS NOT NULL
        ELSE false
    END)
);
CREATE INDEX ON movement (organization_id, material_id, seq);

-- Current stock: the running sum of the ledger. Only the trigger below writes
-- it. Empty lines stay at 0 and are reused.
CREATE TABLE stock (
    organization_id uuid NOT NULL,
    id              uuid NOT NULL DEFAULT gen_random_uuid(),
    warehouse_id    uuid NOT NULL,
    location_id     uuid NOT NULL,
    stock_owner_id  uuid NOT NULL,
    material_id     uuid NOT NULL,
    hu              text,
    batch           text,
    expiry          date,
    quantity        bigint NOT NULL CONSTRAINT stock_not_negative CHECK (quantity >= 0),
    PRIMARY KEY (organization_id, id),
    CONSTRAINT stock_line UNIQUE NULLS NOT DISTINCT
        (organization_id, location_id, material_id, hu, batch, expiry),
    FOREIGN KEY (organization_id, warehouse_id, location_id)
        REFERENCES location (organization_id, warehouse_id, id),
    FOREIGN KEY (organization_id, stock_owner_id, material_id)
        REFERENCES material (organization_id, stock_owner_id, id)
);
CREATE INDEX ON stock (organization_id, material_id);

-- Points at the stock line, so following a move means pointing at another one.
CREATE TABLE reservation (
    organization_id uuid NOT NULL,
    id              uuid NOT NULL,
    stock_id        uuid NOT NULL,
    order_ref       text NOT NULL,
    quantity        bigint NOT NULL CHECK (quantity > 0),
    created_at      timestamptz NOT NULL DEFAULT now(),
    PRIMARY KEY (organization_id, id),
    FOREIGN KEY (organization_id, stock_id) REFERENCES stock
);
CREATE INDEX ON reservation (organization_id, stock_id);

CREATE FUNCTION apply_movement() RETURNS trigger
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
                NEW.material_id, NEW.hu, NEW.batch, NEW.expiry, NEW.quantity)
        ON CONFLICT ON CONSTRAINT stock_line
        DO UPDATE SET quantity = stock.quantity + excluded.quantity;
    END IF;
    RETURN NULL;
END $$;

CREATE TRIGGER apply_movement AFTER INSERT ON movement
    FOR EACH ROW EXECUTE FUNCTION apply_movement();

CREATE FUNCTION refuse_change() RETURNS trigger
LANGUAGE plpgsql AS $$
BEGIN
    RAISE EXCEPTION 'the movement ledger is append-only';
END $$;

CREATE TRIGGER append_only BEFORE UPDATE OR DELETE OR TRUNCATE ON movement
    FOR EACH STATEMENT EXECUTE FUNCTION refuse_change();

DO $$
DECLARE
    t text;
BEGIN
    FOREACH t IN ARRAY ARRAY['organization', 'warehouse', 'stock_owner', 'location',
                             'material', 'movement', 'stock', 'reservation'] LOOP
        EXECUTE format('ALTER TABLE %I ENABLE ROW LEVEL SECURITY', t);
        EXECUTE format('ALTER TABLE %I FORCE ROW LEVEL SECURITY', t);
        EXECUTE format('CREATE POLICY tenant ON %I USING (organization_id = current_organization())', t);
    END LOOP;
END $$;

GRANT SELECT, INSERT ON organization, warehouse, stock_owner, location, material, movement
    TO stowra_app;
GRANT SELECT ON stock TO stowra_app;
GRANT SELECT, INSERT, UPDATE, DELETE ON reservation TO stowra_app;
