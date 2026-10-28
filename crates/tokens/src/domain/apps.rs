use argon2::{
    Argon2,
    password_hash::{self, PasswordHash, PasswordVerifier},
};
use thiserror::Error;

#[derive(Debug, Error, PartialEq, Eq)]
pub enum VerifyError {
    #[error("corrupt password hash: {0}")]
    HashFormat(password_hash::Error),

    #[error("secret does not match")]
    Mismatch,
}

/// # Errors
///
/// Returns an error if:
/// - `secret_hash` isn't a valid password hash;
/// - `app_secret` doesn't match `secret_hash`;
pub fn verify_app_secret(app_secret: &str, secret_hash: &str) -> Result<(), VerifyError> {
    let parsed_hash = PasswordHash::new(secret_hash).map_err(VerifyError::HashFormat)?;

    Argon2::default()
        .verify_password(app_secret.as_bytes(), &parsed_hash)
        .map_err(|_| VerifyError::Mismatch)
}

#[cfg(test)]
mod tests {
    use argon2::{
        Argon2,
        password_hash::{self, PasswordHasher, SaltString, rand_core::OsRng},
    };

    use super::{VerifyError, verify_app_secret};

    fn hash(secret: &str) -> String {
        Argon2::default()
            .hash_password(secret.as_bytes(), &SaltString::generate(&mut OsRng))
            .unwrap()
            .to_string()
    }

    #[test]
    fn accepts_the_secret_the_hash_was_made_from() {
        verify_app_secret("secret", &hash("secret")).unwrap();
    }

    #[test]
    fn rejects_any_other_secret() {
        assert_eq!(
            verify_app_secret("other", &hash("secret")),
            Err(VerifyError::Mismatch)
        );
    }

    #[test]
    fn rejects_a_hash_that_is_not_a_password_hash() {
        assert_eq!(
            verify_app_secret("secret", "not a hash"),
            Err(VerifyError::HashFormat(
                password_hash::Error::PhcStringField
            ))
        );
    }
}
