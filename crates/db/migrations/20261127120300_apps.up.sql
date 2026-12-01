CREATE TABLE apps (
    id text PRIMARY KEY DEFAULT typeid('app'),
    -- an organization with apps can't be deleted until its apps are.
    organization_id text NOT NULL REFERENCES organizations (id) ON DELETE RESTRICT,
    name text NOT NULL,
    created_at timestamptz NOT NULL DEFAULT now(),
    updated_at timestamptz NOT NULL DEFAULT now()
);

CREATE INDEX apps_organization_id_idx ON apps (organization_id);

CREATE TRIGGER apps_set_updated_at
    BEFORE UPDATE ON apps
    FOR EACH ROW EXECUTE FUNCTION set_updated_at();

CREATE TABLE app_secrets (
    id text PRIMARY KEY DEFAULT typeid('sk'),
    app_id text NOT NULL REFERENCES apps (id) ON DELETE CASCADE,
    hash bytea NOT NULL CHECK (octet_length(hash) = 32),
    created_at timestamptz NOT NULL DEFAULT now(),
    revoked_at timestamptz,
    last_used_at timestamptz
);

CREATE INDEX app_secrets_app_id_idx ON app_secrets (app_id);
