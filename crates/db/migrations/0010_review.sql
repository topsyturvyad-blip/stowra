-- A generated pallet number must never have been used before.
CREATE INDEX ON movement (organization_id, stock_owner_id, to_hu) WHERE to_hu IS NOT NULL;
CREATE INDEX ON delivery_line (organization_id, hu) WHERE hu IS NOT NULL;
-- What is due, for each webhook.
CREATE INDEX ON webhook_delivery (organization_id, webhook_id, next_attempt_at)
    WHERE next_attempt_at IS NOT NULL;
