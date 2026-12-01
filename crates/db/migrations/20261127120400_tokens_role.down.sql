-- The role itself stays: in production it's the auth service's login.
REVOKE UPDATE (last_used_at) ON app_secrets FROM tokens;
REVOKE SELECT ON app_secrets FROM tokens;
