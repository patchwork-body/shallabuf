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
    claims::{ACCESS_TOKEN_LIFETIME, Claims},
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
    pub user_id: Option<String>,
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
            Self::InvalidCredentials => {}
        }

        match self {
            Self::InvalidCredentials => {
                (StatusCode::UNAUTHORIZED, self.to_string()).into_response()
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
/// - `app_id` is unknown;
/// - `app_secret` doesn't match app's stored hash;
/// - JWT signing with private key fails;
pub async fn issue(
    State(db): State<PgPool>,
    State(signing_key): State<Arc<SigningKey>>,
    auth: TypedHeader<Authorization<Bearer>>,
    Json(request): Json<IssueRequest>,
) -> Result<Json<IssueResponse>, IssueError> {
    let secret_hash = apps::find_secret_hash(&db, &request.app_id)
        .await?
        .ok_or(IssueError::InvalidCredentials)?;

    verify_app_secret(auth.token(), &secret_hash)?;

    let claims = Claims::builder(request.app_id)
        .user_id(request.user_id)
        .build();

    let access_token = signing_key.sign(&claims)?;

    Ok(Json(IssueResponse {
        access_token,
        expires_in: ACCESS_TOKEN_LIFETIME.whole_seconds(),
        token_type: "Bearer".to_owned(),
    }))
}
