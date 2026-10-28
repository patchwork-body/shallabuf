/// # Errors
///
/// Returns an error if:
/// - the database query fails;
pub async fn find_secret_hash(
    db: impl sqlx::PgExecutor<'_>,
    app_id: &str,
) -> Result<Option<String>, sqlx::Error> {
    let app = sqlx::query!(
        r#"
        SELECT app_secret_hash
        FROM apps
        WHERE app_id = $1
        "#,
        app_id
    )
    .fetch_optional(db)
    .await?;

    Ok(app.map(|row| row.app_secret_hash))
}
