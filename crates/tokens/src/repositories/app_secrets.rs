use time::OffsetDateTime;

#[derive(Debug)]
pub struct StoredSecret {
    pub hash: Vec<u8>,
    pub last_used_at: Option<OffsetDateTime>,
}

/// Finds an unrevoked secret of the app.
///
/// # Errors
///
/// Returns an error if:
/// - the database query fails;
pub async fn find(
    db: impl sqlx::PgExecutor<'_>,
    secret_id: &str,
    app_id: &str,
) -> Result<Option<StoredSecret>, sqlx::Error> {
    sqlx::query_as!(
        StoredSecret,
        r#"
        SELECT hash, last_used_at
        FROM app_secrets
        WHERE id = $1 AND app_id = $2 AND revoked_at IS NULL
        "#,
        secret_id,
        app_id,
    )
    .fetch_optional(db)
    .await
}

/// Sets the secret's `last_used_at`, unless it already holds a later time.
///
/// # Errors
///
/// Returns an error if:
/// - the database query fails;
pub async fn set_last_used_at(
    db: impl sqlx::PgExecutor<'_>,
    secret_id: &str,
    last_used_at: OffsetDateTime,
) -> Result<(), sqlx::Error> {
    sqlx::query!(
        r#"
        UPDATE app_secrets
        SET last_used_at = $2
        WHERE id = $1 AND (last_used_at IS NULL OR last_used_at < $2)
        "#,
        secret_id,
        last_used_at,
    )
    .execute(db)
    .await?;

    Ok(())
}
