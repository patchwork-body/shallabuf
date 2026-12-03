use serde::{Deserialize, Serialize};
use time::OffsetDateTime;

pub const ISSUER: &str = "shallabuf-auth";
pub const AUDIENCE: &str = "shallabuf-realtime";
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
    pub fn new(app_id: &str, user_id: &str) -> Self {
        let now = OffsetDateTime::now_utc();

        Self {
            iss: ISSUER.to_owned(),
            aud: AUDIENCE.to_owned(),
            sub: format!("{app_id}{SUBJECT_DELIMITER}{user_id}"),
            iat: now.unix_timestamp(),
            exp: (now + ACCESS_TOKEN_LIFETIME).unix_timestamp(),
        }
    }
}
