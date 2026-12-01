//! Test database state, inserted by [`seed`].
//!
//! `builder()` takes a row's required columns.
//! Omitted columns get the schema's defaults.

use bon::Builder;
use sqlx::PgPool;
use time::OffsetDateTime;

#[derive(Debug, Builder)]
pub struct State {
    #[builder(default, with = FromIterator::from_iter)]
    organizations: Vec<Organization>,
}

#[derive(Debug, Builder)]
#[builder(on(String, into))]
pub struct Organization {
    #[builder(start_fn)]
    name: String,
    id: Option<String>,
    created_at: Option<OffsetDateTime>,
    updated_at: Option<OffsetDateTime>,
    #[builder(default, with = FromIterator::from_iter)]
    apps: Vec<App>,
}

#[derive(Debug, Builder)]
#[builder(on(String, into))]
pub struct App {
    #[builder(start_fn)]
    name: String,
    id: Option<String>,
    created_at: Option<OffsetDateTime>,
    updated_at: Option<OffsetDateTime>,
    #[builder(default, with = FromIterator::from_iter)]
    secrets: Vec<AppSecret>,
}

#[derive(Debug, Builder)]
#[builder(on(String, into))]
pub struct AppSecret {
    #[builder(start_fn, into)]
    hash: Vec<u8>,
    id: Option<String>,
    created_at: Option<OffsetDateTime>,
    revoked_at: Option<OffsetDateTime>,
    last_used_at: Option<OffsetDateTime>,
}

/// Inserts `state` in one transaction.
///
/// The `COALESCE` fallbacks repeat the columns' schema defaults.
///
/// # Errors
///
/// Returns an error if:
/// - a row breaks a constraint, such as a duplicate id or a hash that isn't 32 bytes;
/// - the database query fails;
pub async fn seed(db: &PgPool, state: &State) -> Result<(), sqlx::Error> {
    let mut tx = db.begin().await?;

    for organization in &state.organizations {
        let organization_id = sqlx::query_scalar!(
            r#"
            INSERT INTO organizations (id, name, created_at, updated_at)
            VALUES (COALESCE($1, typeid('org')), $2, COALESCE($3, now()), COALESCE($4, now()))
            RETURNING id
            "#,
            organization.id,
            organization.name,
            organization.created_at,
            organization.updated_at,
        )
        .fetch_one(&mut *tx)
        .await?;

        for app in &organization.apps {
            let app_id = sqlx::query_scalar!(
                r#"
                INSERT INTO apps (id, organization_id, name, created_at, updated_at)
                VALUES (COALESCE($1, typeid('app')), $2, $3, COALESCE($4, now()), COALESCE($5, now()))
                RETURNING id
                "#,
                app.id,
                organization_id,
                app.name,
                app.created_at,
                app.updated_at,
            )
            .fetch_one(&mut *tx)
            .await?;

            for secret in &app.secrets {
                sqlx::query!(
                    r#"
                    INSERT INTO app_secrets (id, app_id, hash, created_at, revoked_at, last_used_at)
                    VALUES (COALESCE($1, typeid('sk')), $2, $3, COALESCE($4, now()), $5, $6)
                    "#,
                    secret.id,
                    app_id,
                    secret.hash,
                    secret.created_at,
                    secret.revoked_at,
                    secret.last_used_at,
                )
                .execute(&mut *tx)
                .await?;
            }
        }
    }

    tx.commit().await
}
