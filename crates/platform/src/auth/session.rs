use std::time::{Duration, SystemTime, UNIX_EPOCH};

use jose::verifying::{KeySet, LEEWAY, Verified, VerifyError};
use tokio::time::Instant;

#[derive(Debug, thiserror::Error)]
pub enum RenewError {
    #[error(transparent)]
    Verify(#[from] VerifyError),

    #[error("renewal is for another subject")]
    SubjectChanged,
}

#[derive(Debug)]
pub struct Session {
    kid: String,
    sub: String,
    expires_at: Instant,
}

impl Session {
    /// Verifies `token` against `keys` and starts a session for its subject.
    ///
    /// # Errors
    ///
    /// Returns an error if:
    /// - [`KeySet::verify`] rejects `token`.
    pub fn authenticate(token: &str, keys: &KeySet) -> Result<Self, VerifyError> {
        let Verified { kid, claims } = keys.verify(token)?;

        Ok(Self {
            kid,
            sub: claims.sub,
            expires_at: expires_at(claims.exp),
        })
    }

    /// Replaces this session with one for `token`, if `token` is for the same subject.
    ///
    /// A renewal can change permissions, never identity (ADR 0007, point 3).
    /// On any error, this session stays as it was.
    ///
    /// # Errors
    ///
    /// Returns an error if:
    /// - [`KeySet::verify`] rejects `token`;
    /// - `token` is for another subject;
    pub fn renew(&mut self, token: &str, keys: &KeySet) -> Result<(), RenewError> {
        let renewed = Self::authenticate(token, keys)?;

        if renewed.subject() != self.subject() {
            return Err(RenewError::SubjectChanged);
        }

        *self = renewed;
        Ok(())
    }

    /// Checks that the key that signed this session's token is still in `keys`.
    ///
    /// Only the key is checked: the token was verified when the session started or was renewed.
    ///
    /// # Errors
    ///
    /// Returns an error if:
    /// - [`VerifyError::UnknownKey`]: the key was removed from `keys`.
    pub fn revalidate(&self, keys: &KeySet) -> Result<(), VerifyError> {
        if !keys.contains(self.kid()) {
            return Err(VerifyError::UnknownKey);
        }

        Ok(())
    }

    pub const fn kid(&self) -> &str {
        self.kid.as_str()
    }

    pub const fn subject(&self) -> &str {
        self.sub.as_str()
    }

    pub const fn expires_at(&self) -> Instant {
        self.expires_at
    }
}

fn expires_at(exp: i64) -> Instant {
    let exp = UNIX_EPOCH + Duration::from_secs(u64::try_from(exp).unwrap_or(0));
    let remaining = exp
        .duration_since(SystemTime::now())
        .unwrap_or(Duration::ZERO);

    Instant::now() + remaining + LEEWAY
}

#[cfg(test)]
mod tests {
    use std::time::{Duration, SystemTime, UNIX_EPOCH};

    use jose::{
        claims::Claims, signing::SigningKey, verifying::{KeySet, LEEWAY, VerifyingKey},
    };
    use testkit::jwks::gen_signing_key;
use tokio::time::Instant;

    use super::{Session, expires_at};

    fn unix_now() -> i64 {
        let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap();
        i64::try_from(now.as_secs()).unwrap()
    }

    fn key_set(keys: &[&SigningKey]) -> KeySet {
        keys.iter()
            .map(|key| {
                let public_key = key.jwk.to_public_key().unwrap();

                (
                    key.jwk.kid.clone(),
                    VerifyingKey::from_public_key(&public_key),
                )
            })
            .collect()
    }

    fn token(key: &SigningKey, user_id: &str) -> String {
        let claims = Claims::builder("app_id".to_owned())
            .user_id(Some(user_id.to_owned()))
            .build();

        key.sign(&claims).unwrap()
    }

    #[test]
    fn session_remembers_the_key_that_signed_its_token() {
        let key = gen_signing_key();
        let session = Session::authenticate(&token(&key, "user"), &key_set(&[&key])).unwrap();

        assert_eq!(session.kid(), &key.jwk.kid);
    }

    #[test]
    fn renewal_moves_the_session_to_the_new_tokens_key() {
        let (old, new) = (gen_signing_key(), gen_signing_key());
        let keys = key_set(&[&old, &new]);
        let mut session = Session::authenticate(&token(&old, "user"), &keys).unwrap();

        session.renew(&token(&new, "user"), &keys).unwrap();

        assert_eq!(session.kid(), &new.jwk.kid);
    }

    #[test]
    fn rejected_renewal_keeps_the_old_key() {
        let (old, new) = (gen_signing_key(), gen_signing_key());
        let keys = key_set(&[&old, &new]);
        let mut session = Session::authenticate(&token(&old, "user"), &keys).unwrap();

        session
            .renew(&token(&new, "someone else"), &keys)
            .unwrap_err();

        assert_eq!(session.kid(), &old.jwk.kid);
    }

    #[test]
    fn expires_after_the_time_left_plus_leeway() {
        let left = expires_at(unix_now() + 60) - Instant::now();

        // `exp` is whole seconds, so up to one second of it has already passed
        assert!(
            left > Duration::from_secs(59) + LEEWAY && left <= Duration::from_mins(1) + LEEWAY,
            "{left:?}"
        );
    }

    #[test]
    fn past_or_negative_exp_leaves_only_the_leeway() {
        for exp in [unix_now() - 60, 0, -1] {
            let left = expires_at(exp) - Instant::now();

            assert!(left <= LEEWAY, "exp {exp}: {left:?}");
        }
    }
}
