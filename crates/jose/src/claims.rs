use serde::{Deserialize, Serialize};
use time::OffsetDateTime;
use uuid::Uuid;

pub const ISSUER: &str = "shallabuf-auth";
pub const AUDIENCE: &str = "shallabuf-platform";
pub const ACCESS_TOKEN_LIFETIME: time::Duration = time::Duration::minutes(30);
pub const SUBJECT_DELIMITER: char = ':';
pub const MAX_USER_ID_BYTES: usize = 64;
pub const MAX_TOKEN_BYTES: usize = 8 * 1024;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Claims {
    pub iss: String,
    pub aud: String,

    /// `{app_id}:{user_id}`
    pub sub: String,

    pub iat: i64,
    pub exp: i64,
}

impl Claims {
    pub fn builder(app_id: String) -> ClaimsBuilder {
        ClaimsBuilder {
            app_id,
            user_id: None,
        }
    }
}

#[derive(Debug)]
pub struct ClaimsBuilder {
    app_id: String,
    user_id: Option<String>,
}

impl ClaimsBuilder {
    #[must_use]
    pub fn user_id(mut self, user_id: Option<String>) -> Self {
        self.user_id = user_id;
        self
    }

    pub fn build(self) -> Claims {
        let now = OffsetDateTime::now_utc();
        let app_id = self.app_id;
        let user_id = self.user_id.unwrap_or_else(|| Uuid::new_v4().to_string());

        Claims {
            iss: ISSUER.to_owned(),
            aud: AUDIENCE.to_owned(),
            sub: format!("{app_id}{SUBJECT_DELIMITER}{user_id}"),
            iat: now.unix_timestamp(),
            exp: (now + ACCESS_TOKEN_LIFETIME).unix_timestamp(),
        }
    }
}
