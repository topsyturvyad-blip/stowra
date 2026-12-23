CREATE TABLE app_user (
    organization_id uuid NOT NULL REFERENCES organization,
    id              uuid NOT NULL,
    login           text NOT NULL,
    name            text NOT NULL,
    role            text NOT NULL CHECK (role IN ('owner', 'admin', 'operator', 'auditor')),
    password_hash   text NOT NULL,
    active          boolean NOT NULL DEFAULT true,
    failed_logins   integer NOT NULL DEFAULT 0,
    locked_until    timestamptz,
    created_at      timestamptz NOT NULL DEFAULT now(),
    PRIMARY KEY (organization_id, id),
    UNIQUE (organization_id, login)
);

-- Bearer tokens. A session belongs to a user and has the rights of the user's
-- role; an API key has its own.
CREATE TABLE credential (
    organization_id uuid NOT NULL REFERENCES organization,
    id              uuid NOT NULL,
    token_hash      bytea NOT NULL,
    name            text,
    permissions     text[],
    user_id         uuid,
    expires_at      timestamptz,
    created_at      timestamptz NOT NULL DEFAULT now(),
    PRIMARY KEY (organization_id, id),
    UNIQUE (organization_id, token_hash),
    FOREIGN KEY (organization_id, user_id) REFERENCES app_user,
    CHECK (CASE WHEN user_id IS NULL THEN name IS NOT NULL AND permissions IS NOT NULL
                ELSE permissions IS NULL AND expires_at IS NOT NULL END)
);
CREATE INDEX ON credential (organization_id, user_id) WHERE user_id IS NOT NULL;

ALTER TABLE organization NO FORCE ROW LEVEL SECURITY;
INSERT INTO credential (organization_id, id, token_hash, name, permissions)
SELECT organization_id, gen_random_uuid(), api_key_hash, 'first key',
       '{read,work,import,manage,audit,users}'
FROM organization;
ALTER TABLE organization FORCE ROW LEVEL SECURITY;
ALTER TABLE organization DROP COLUMN api_key_hash;

-- The user or API key at work in the running transaction.
CREATE FUNCTION current_actor() RETURNS uuid
LANGUAGE sql STABLE
RETURN nullif(current_setting('app.actor', true), '')::uuid;

ALTER TABLE movement ADD COLUMN actor uuid;
ALTER TABLE movement ALTER COLUMN actor SET DEFAULT current_actor();

-- Who changed what, except stock, which has its own ledger.
CREATE TABLE audit (
    organization_id uuid NOT NULL,
    seq             bigint GENERATED ALWAYS AS IDENTITY,
    at              timestamptz NOT NULL DEFAULT now(),
    actor           uuid,
    action          text NOT NULL,
    record          text NOT NULL,
    record_id       text,
    changes         jsonb NOT NULL,
    PRIMARY KEY (organization_id, seq)
);

CREATE FUNCTION write_audit() RETURNS trigger
LANGUAGE plpgsql SECURITY DEFINER SET search_path = public, pg_temp
AS $$
DECLARE
    -- Secrets, and columns that change by themselves.
    hidden  text[] := '{organization_id,password_hash,token_hash,secret,last_pallet_number,failed_logins,locked_until}';
    old_row jsonb := CASE WHEN TG_OP = 'INSERT' THEN '{}' ELSE to_jsonb(OLD) END;
    new_row jsonb := CASE WHEN TG_OP = 'DELETE' THEN '{}' ELSE to_jsonb(NEW) END;
    which   jsonb := CASE WHEN TG_OP = 'DELETE' THEN old_row ELSE new_row END;
    changes jsonb;
BEGIN
    IF TG_OP = 'UPDATE' THEN
        SELECT coalesce(jsonb_object_agg(key, value), '{}') INTO changes
        FROM jsonb_each(new_row) WHERE old_row -> key IS DISTINCT FROM value;
        IF changes ? 'password_hash' THEN
            changes := changes || '{"password": "changed"}';
        END IF;
    ELSE
        changes := which;
    END IF;
    changes := changes - hidden;
    IF TG_OP = 'UPDATE' AND changes = '{}' THEN
        RETURN NULL;
    END IF;
    INSERT INTO audit (organization_id, actor, action, record, record_id, changes)
    VALUES ((which ->> 'organization_id')::uuid, current_actor(), lower(TG_OP), TG_TABLE_NAME,
            coalesce(which ->> 'id', which ->> 'serial', which ->> 'hu', which ->> 'order_id',
                     which ->> 'count_id'),
            changes);
    RETURN NULL;
END $$;

CREATE TRIGGER append_only BEFORE UPDATE OR DELETE OR TRUNCATE ON audit
    FOR EACH STATEMENT EXECUTE FUNCTION refuse_change();
CREATE OR REPLACE FUNCTION refuse_change() RETURNS trigger
LANGUAGE plpgsql AS $$
BEGIN
    RAISE EXCEPTION '% is append-only', TG_TABLE_NAME;
END $$;

CREATE TABLE webhook (
    organization_id uuid NOT NULL REFERENCES organization,
    id              uuid NOT NULL,
    url             text NOT NULL,
    -- Needed in clear to sign with.
    secret          text NOT NULL,
    events          text[] NOT NULL,
    created_at      timestamptz NOT NULL DEFAULT now(),
    PRIMARY KEY (organization_id, id)
);

-- The outbox: written together with the change it tells about, sent later.
CREATE TABLE webhook_delivery (
    organization_id uuid NOT NULL,
    id              uuid NOT NULL DEFAULT gen_random_uuid(),
    webhook_id      uuid NOT NULL,
    event           text NOT NULL,
    data            jsonb NOT NULL,
    created_at      timestamptz NOT NULL DEFAULT now(),
    attempts        integer NOT NULL DEFAULT 0,
    -- NULL once delivered or given up.
    next_attempt_at timestamptz DEFAULT now(),
    delivered_at    timestamptz,
    last_error      text,
    PRIMARY KEY (organization_id, id),
    FOREIGN KEY (organization_id, webhook_id) REFERENCES webhook ON DELETE CASCADE
);
CREATE INDEX ON webhook_delivery (next_attempt_at) WHERE next_attempt_at IS NOT NULL;
CREATE INDEX ON webhook_delivery (organization_id, webhook_id, created_at);

-- order.new, order.reserved, order.issued, delivery.open, stock.moved ...
CREATE FUNCTION announce() RETURNS trigger
LANGUAGE plpgsql SECURITY DEFINER SET search_path = public, pg_temp
AS $$
DECLARE
    what text := TG_ARGV[0];
BEGIN
    IF TG_NARGS = 1 THEN
        IF TG_OP = 'UPDATE' AND OLD.status = NEW.status THEN
            RETURN NULL;
        END IF;
        what := what || '.' || NEW.status;
    ELSE
        what := what || '.' || TG_ARGV[1];
    END IF;
    INSERT INTO webhook_delivery (organization_id, webhook_id, event, data)
    SELECT organization_id, id, what, to_jsonb(NEW) - 'organization_id' FROM webhook
    WHERE organization_id = NEW.organization_id AND what = ANY (events);
    RETURN NULL;
END $$;

CREATE TRIGGER announce AFTER INSERT OR UPDATE OF status ON outbound_order
    FOR EACH ROW EXECUTE FUNCTION announce('order');
CREATE TRIGGER announce AFTER INSERT OR UPDATE OF status ON delivery
    FOR EACH ROW EXECUTE FUNCTION announce('delivery');
CREATE TRIGGER announce AFTER INSERT OR UPDATE OF status ON stock_count
    FOR EACH ROW EXECUTE FUNCTION announce('stock_count');
CREATE TRIGGER announce AFTER INSERT ON movement
    FOR EACH ROW EXECUTE FUNCTION announce('stock', 'moved');

DO $$
DECLARE
    t text;
BEGIN
    FOREACH t IN ARRAY ARRAY['app_user', 'credential', 'audit', 'webhook', 'webhook_delivery'] LOOP
        EXECUTE format('ALTER TABLE %I ENABLE ROW LEVEL SECURITY', t);
        EXECUTE format('ALTER TABLE %I FORCE ROW LEVEL SECURITY', t);
        EXECUTE format('CREATE POLICY tenant ON %I USING (organization_id = current_organization())', t);
    END LOOP;
    FOREACH t IN ARRAY ARRAY['organization', 'warehouse', 'stock_owner', 'location', 'material',
                             'outbound_order', 'order_step', 'serial', 'delivery', 'wave',
                             'stock_count', 'count_place', 'pallet', 'app_user', 'credential',
                             'webhook'] LOOP
        EXECUTE format('CREATE TRIGGER write_audit AFTER INSERT OR UPDATE OR DELETE ON %I
                        FOR EACH ROW EXECUTE FUNCTION write_audit()', t);
    END LOOP;
END $$;

GRANT SELECT, INSERT, UPDATE (name, role, password_hash, active, failed_logins, locked_until)
    ON app_user TO stowra_app;
GRANT SELECT, INSERT, DELETE ON credential, webhook TO stowra_app;
GRANT SELECT ON audit, webhook_delivery TO stowra_app;
GRANT UPDATE (next_attempt_at, attempts) ON webhook_delivery TO stowra_app;

-- The sender of webhooks works for all organizations, but sees nothing else.
DO $$
BEGIN
    IF NOT EXISTS (SELECT FROM pg_roles WHERE rolname = 'stowra_worker') THEN
        CREATE ROLE stowra_worker NOLOGIN;
        EXECUTE format('GRANT stowra_worker TO %I', current_user);
    END IF;
EXCEPTION WHEN duplicate_object OR unique_violation THEN
    NULL;
END $$;
CREATE POLICY worker ON webhook TO stowra_worker USING (true);
CREATE POLICY worker ON webhook_delivery TO stowra_worker USING (true);
GRANT SELECT ON webhook TO stowra_worker;
GRANT SELECT, DELETE, UPDATE (attempts, next_attempt_at, delivered_at, last_error)
    ON webhook_delivery TO stowra_worker;
