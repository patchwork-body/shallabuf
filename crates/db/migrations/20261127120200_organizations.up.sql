CREATE TABLE organizations (
    id text PRIMARY KEY DEFAULT typeid('org'),
    name text NOT NULL,
    created_at timestamptz NOT NULL DEFAULT now(),
    updated_at timestamptz NOT NULL DEFAULT now()
);

CREATE TRIGGER organizations_set_updated_at
    BEFORE UPDATE ON organizations
    FOR EACH ROW EXECUTE FUNCTION set_updated_at();

CREATE TABLE memberships (
    organization_id text NOT NULL REFERENCES organizations (id) ON DELETE CASCADE,
    user_id text NOT NULL REFERENCES users (id) ON DELETE CASCADE,
    created_at timestamptz NOT NULL DEFAULT now(),
    -- a user can join an organization at most once
    PRIMARY KEY (organization_id, user_id)
);

-- Look up by user's organizations.
CREATE INDEX memberships_user_id_idx ON memberships (user_id);
