use argon2::{
    Argon2,
    password_hash::{PasswordHasher, SaltString, rand_core::OsRng},
};
use sqlx::PgPool;

pub(crate) const ID: &str = "app";
pub(crate) const SECRET: &str = "secret";

pub(crate) fn secret_hash() -> String {
    Argon2::default()
        .hash_password(SECRET.as_bytes(), &SaltString::generate(&mut OsRng))
        .unwrap()
        .to_string()
}

pub(crate) async fn insert(db: &PgPool, app_id: &str, secret_hash: &str) {
    sqlx::query!(
        r#"
        WITH organization AS (
            INSERT INTO organizations (name) VALUES ($1) RETURNING id
        )
        INSERT INTO apps (app_id, app_secret_hash, name, organization_id)
        SELECT $1, $2, $1, id FROM organization
        "#,
        app_id,
        secret_hash,
    )
    .execute(db)
    .await
    .unwrap();
}
