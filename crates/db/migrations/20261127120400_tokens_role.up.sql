-- The tokens service's role, which limits what the service can do with the database.

-- A database admin creates the role by hand, with its login and password.
-- We define it here to keep it documented in the schema.
DO $$
BEGIN
    IF NOT EXISTS (SELECT FROM pg_roles WHERE rolname = 'tokens') THEN
        CREATE ROLE tokens NOLOGIN;
    END IF;
END
$$;

GRANT SELECT ON app_secrets TO tokens;
GRANT UPDATE (last_used_at) ON app_secrets TO tokens;
