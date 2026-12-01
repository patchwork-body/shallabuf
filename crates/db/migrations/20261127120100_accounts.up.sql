-- Users and the ways they sign in.

CREATE TABLE users (
    id text PRIMARY KEY DEFAULT typeid('usr'),
    email text NOT NULL,
    created_at timestamptz NOT NULL DEFAULT now(),
    updated_at timestamptz NOT NULL DEFAULT now()
);

-- Emails are unique regardless of case
CREATE UNIQUE INDEX users_email_key ON users (lower(email));

CREATE TRIGGER users_set_updated_at
    BEFORE UPDATE ON users
    FOR EACH ROW EXECUTE FUNCTION set_updated_at();

CREATE TYPE provider AS ENUM ('password');

-- One row per way to sign in
CREATE TABLE identities (
    id text PRIMARY KEY DEFAULT typeid('idn'),
    user_id text NOT NULL REFERENCES users (id) ON DELETE CASCADE,
    provider provider NOT NULL,
    subject text NOT NULL,
    created_at timestamptz NOT NULL DEFAULT now(),
    UNIQUE (provider, subject),
    UNIQUE (id, provider)
);

CREATE INDEX identities_user_id_idx ON identities (user_id);

CREATE TABLE password_credentials (
    identity_id text PRIMARY KEY,
    provider provider GENERATED ALWAYS AS ('password'::provider) STORED,
    hash text NOT NULL,
    updated_at timestamptz NOT NULL DEFAULT now(),
    FOREIGN KEY (identity_id, provider) REFERENCES identities (id, provider) ON DELETE CASCADE
);

CREATE TRIGGER password_credentials_set_updated_at
    BEFORE UPDATE ON password_credentials
    FOR EACH ROW EXECUTE FUNCTION set_updated_at();
