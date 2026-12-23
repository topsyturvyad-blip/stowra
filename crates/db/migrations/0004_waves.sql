CREATE TABLE wave (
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
ALTER TABLE wave ENABLE ROW LEVEL SECURITY;
ALTER TABLE wave FORCE ROW LEVEL SECURITY;
CREATE POLICY tenant ON wave USING (organization_id = current_organization());
GRANT SELECT, INSERT ON wave TO stowra_app;
GRANT UPDATE (status) ON wave TO stowra_app;

ALTER TABLE outbound_order
    ADD COLUMN wave_id uuid,
    ADD FOREIGN KEY (organization_id, wave_id) REFERENCES wave,
    DROP CONSTRAINT outbound_order_status_check,
    ADD CONSTRAINT outbound_order_status_check
        CHECK (status IN ('new', 'reserved', 'issued', 'cancelled'));
GRANT UPDATE (wave_id) ON outbound_order TO stowra_app;
CREATE INDEX ON outbound_order (organization_id, wave_id) WHERE wave_id IS NOT NULL;
CREATE INDEX ON outbound_order (organization_id, warehouse_id, id);

-- False while goods collected for a whole wave wait to be split by order.
ALTER TABLE reservation ADD COLUMN distributed boolean NOT NULL DEFAULT true;

ALTER TABLE movement
    DROP CONSTRAINT movement_shape,
    DROP CONSTRAINT movement_check,
    -- Goods may also change only their pallet.
    ADD CONSTRAINT movement_goes_somewhere
        CHECK ((from_location_id, hu) IS DISTINCT FROM (to_location_id, to_hu)),
    ADD CONSTRAINT movement_shape CHECK (CASE kind
        WHEN 'receipt'    THEN from_location_id IS NULL
        WHEN 'move'       THEN from_location_id IS NOT NULL AND to_location_id IS NOT NULL
        WHEN 'pick'       THEN from_location_id IS NOT NULL AND to_location_id IS NOT NULL
                               AND order_line_id IS NOT NULL
        WHEN 'collect'    THEN from_location_id IS NOT NULL AND to_location_id IS NOT NULL
                               AND order_line_id IS NOT NULL
        WHEN 'distribute' THEN from_location_id IS NOT NULL AND to_location_id IS NOT NULL
                               AND order_line_id IS NOT NULL
        WHEN 'issue'      THEN to_location_id IS NULL AND order_line_id IS NOT NULL
        WHEN 'correction' THEN (from_location_id IS NULL OR to_location_id IS NULL)
                               AND reason IS NOT NULL
        ELSE false
    END);
