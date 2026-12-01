use std::sync::Arc;

use axum::{
    Json,
    extract::State,
    http::StatusCode,
    response::{IntoResponse, Response},
};
use axum_extra::{
    TypedHeader,
    headers::{Authorization, authorization::Bearer},
};
use serde::{Deserialize, Serialize};
use sqlx::PgPool;
use thiserror::Error;
use time::{Duration, OffsetDateTime};
use tracing::error;

use jose::{
    claims::{ACCESS_TOKEN_LIFETIME, Claims, MAX_TOKEN_BYTES, MAX_USER_ID_BYTES},
    signing::SigningKey,
};

use crate::{domain::secret::Secret, repositories::app_secrets};

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct IssueRequest {
    pub app_id: String,
    pub user_id: String,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct IssueResponse {
    pub access_token: String,
    pub expires_in: i64,
    pub token_type: String,
}

#[derive(Debug, Error)]
pub enum IssueError {
    #[error("database error: {0}")]
    Database(#[from] sqlx::Error),

    #[error("invalid app credentials")]
    InvalidCredentials,

    #[error("signing token: {0}")]
    Signing(#[from] jsonwebtoken::errors::Error),

    #[error("userId must not be empty")]
    EmptyUserId,

    #[error("userId is {len} bytes, max {max}")]
    UserIdTooLong { len: usize, max: usize },

    #[error("token is {len} bytes, max {max}")]
    TokenTooLarge { len: usize, max: usize },
}

const INTERNAL_ERROR_BODY: &str = "internal server error";

const RECORD_USAGE_INTERVAL: Duration = Duration::hours(1);

impl IntoResponse for IssueError {
    fn into_response(self) -> Response {
        match &self {
            Self::Database(e) => error!(error = %e, "database error verifying app secret"),
            Self::Signing(e) => error!(error = %e, "signing access token failed"),
            Self::TokenTooLarge { len, max } => {
                error!(len, max, "per-field limits no longer fit the token cap");
            }
            Self::InvalidCredentials | Self::EmptyUserId | Self::UserIdTooLong { .. } => {}
        }

        match self {
            Self::InvalidCredentials => {
                (StatusCode::UNAUTHORIZED, self.to_string()).into_response()
            }
            // the customer still gets a clear error, even when the fault is ours (TokenTooLarge)
            Self::EmptyUserId | Self::UserIdTooLong { .. } | Self::TokenTooLarge { .. } => {
                (StatusCode::UNPROCESSABLE_ENTITY, self.to_string()).into_response()
            }
            Self::Database(_) | Self::Signing(_) => {
                (StatusCode::INTERNAL_SERVER_ERROR, INTERNAL_ERROR_BODY).into_response()
            }
        }
    }
}

/// # Errors
///
/// Returns an error if:
/// - `user_id` is empty, or longer than [`MAX_USER_ID_BYTES`];
/// - the bearer secret is malformed, unknown, revoked, or belongs to another app;
/// - the bearer secret doesn't match its stored hash;
/// - JWT signing with private key fails;
/// - the signed token is longer than [`MAX_TOKEN_BYTES`];
pub async fn issue(
    State(db): State<PgPool>,
    State(signing_key): State<Arc<SigningKey>>,
    auth: TypedHeader<Authorization<Bearer>>,
    Json(request): Json<IssueRequest>,
) -> Result<Json<IssueResponse>, IssueError> {
    // ensure user id fits
    if request.user_id.is_empty() {
        return Err(IssueError::EmptyUserId);
    }

    if request.user_id.len() > MAX_USER_ID_BYTES {
        return Err(IssueError::UserIdTooLong {
            len: request.user_id.len(),
            max: MAX_USER_ID_BYTES,
        });
    }

    let secret = Secret::parse(auth.token()).ok_or(IssueError::InvalidCredentials)?;

    let stored_app_secret = app_secrets::find(&db, secret.id, &request.app_id)
        .await?
        .ok_or(IssueError::InvalidCredentials)?;

    if !secret.matches(&stored_app_secret.hash) {
        return Err(IssueError::InvalidCredentials);
    }

    // Fire-and-forget, best effort: records the secret's usage at most once per `RECORD_USAGE_INTERVAL`.
    let now = OffsetDateTime::now_utc();

    if stored_app_secret
        .last_used_at
        .is_none_or(|last_used_at| now - last_used_at > RECORD_USAGE_INTERVAL)
    {
        let secret_id = secret.id.to_owned();

        tokio::spawn(async move {
            if let Err(e) = app_secrets::set_last_used_at(&db, &secret_id, now).await {
                error!(error = %e, secret_id, "recording an app secret's usage failed");
            }
        });
    }

    let claims = Claims::new(&request.app_id, &request.user_id);
    let access_token = signing_key.sign(&claims)?;

    // ensure token fits
    if access_token.len() > MAX_TOKEN_BYTES {
        return Err(IssueError::TokenTooLarge {
            len: access_token.len(),
            max: MAX_TOKEN_BYTES,
        });
    }

    Ok(Json(IssueResponse {
        access_token,
        expires_in: ACCESS_TOKEN_LIFETIME.whole_seconds(),
        token_type: "Bearer".to_owned(),
    }))
}
