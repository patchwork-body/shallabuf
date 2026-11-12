use std::sync::Arc;

use argon2::password_hash;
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
use tracing::error;

use jose::{
    claims::{ACCESS_TOKEN_LIFETIME, Claims, MAX_TOKEN_BYTES, MAX_USER_ID_BYTES},
    signing::SigningKey,
};

use crate::{
    domain::apps::{VerifyError, verify_app_secret},
    repositories::apps,
};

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

    #[error("corrupt password hash: {0}")]
    HashFormat(#[source] password_hash::Error),

    #[error("signing token: {0}")]
    Signing(#[from] jsonwebtoken::errors::Error),

    #[error("userId must not be empty")]
    EmptyUserId,

    #[error("userId is {len} bytes, max {max}")]
    UserIdTooLong { len: usize, max: usize },

    #[error("token is {len} bytes, max {max}")]
    TokenTooLarge { len: usize, max: usize },
}

impl From<VerifyError> for IssueError {
    fn from(err: VerifyError) -> Self {
        match err {
            VerifyError::HashFormat(e) => Self::HashFormat(e),
            VerifyError::Mismatch => Self::InvalidCredentials,
        }
    }
}

const INTERNAL_ERROR_BODY: &str = "internal server error";

impl IntoResponse for IssueError {
    fn into_response(self) -> Response {
        match &self {
            Self::Database(e) => error!(error = %e, "database error verifying app secret"),
            Self::HashFormat(e) => error!(error = %e, "stored app secret hash is malformed"),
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
            Self::Database(_) | Self::HashFormat(_) | Self::Signing(_) => {
                (StatusCode::INTERNAL_SERVER_ERROR, INTERNAL_ERROR_BODY).into_response()
            }
        }
    }
}

/// # Errors
///
/// Returns an error if:
/// - `user_id` is empty, or longer than [`MAX_USER_ID_BYTES`];
/// - `app_id` is unknown;
/// - `app_secret` doesn't match app's stored hash;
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

    let secret_hash = apps::find_secret_hash(&db, &request.app_id)
        .await?
        .ok_or(IssueError::InvalidCredentials)?;

    verify_app_secret(auth.token(), &secret_hash)?;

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
