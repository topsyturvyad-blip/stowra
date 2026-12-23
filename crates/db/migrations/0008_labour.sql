-- Work that leaves no other record, written down by whoever did it.
CREATE TABLE work_log (
    organization_id uuid NOT NULL,
    id              uuid NOT NULL,
    warehouse_id    uuid NOT NULL,
    user_id         uuid NOT NULL,
    work            text NOT NULL,
    started_at      timestamptz NOT NULL,
    ended_at        timestamptz NOT NULL,
    PRIMARY KEY (organization_id, id),
    FOREIGN KEY (organization_id, warehouse_id) REFERENCES warehouse,
    FOREIGN KEY (organization_id, user_id) REFERENCES app_user,
    CHECK (started_at < ended_at)
);
CREATE INDEX ON work_log (organization_id, warehouse_id, started_at);
ALTER TABLE work_log ENABLE ROW LEVEL SECURITY;
ALTER TABLE work_log FORCE ROW LEVEL SECURITY;
CREATE POLICY tenant ON work_log USING (organization_id = current_organization());
GRANT SELECT, INSERT, DELETE ON work_log TO stowra_app;
CREATE TRIGGER write_audit AFTER INSERT OR DELETE ON work_log
    FOR EACH ROW EXECUTE FUNCTION write_audit();

CREATE INDEX ON movement (organization_id, warehouse_id, created_at);
CREATE INDEX ON audit (organization_id, at) WHERE record IN ('order_step', 'serial', 'count_place');
