use std::{collections::HashMap, time::Duration};

use jsonwebtoken::{Algorithm, DecodingKey, Validation, errors::ErrorKind};
use thiserror::Error;

use crate::{
    claims::{AUDIENCE, Claims, ISSUER},
    jwk::ED25519_PUBLIC_KEY_LEN,
};

/// How far the platform's clock may be behind the auth service's when checking `exp`.
pub const LEEWAY: Duration = Duration::from_secs(5);

/// One of the auth service's public keys, as the platform reads it from the JWKS.
pub struct VerifyingKey {
    decoding_key: DecodingKey,
}

impl std::fmt::Debug for VerifyingKey {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("VerifyingKey").finish_non_exhaustive()
    }
}

impl VerifyingKey {
    pub fn from_public_key(public_key: &[u8; ED25519_PUBLIC_KEY_LEN]) -> Self {
        Self {
            decoding_key: DecodingKey::from_ed_der(public_key),
        }
    }

    /// Verifies `token` and returns its claims.
    ///
    /// # Errors
    ///
    /// Returns an error if:
    /// - `token` isn't a JWT, or isn't signed with `EdDSA`;
    /// - the signature doesn't match this key;
    /// - `iss` or `aud` isn't the auth service's;
    /// - `exp` has passed, beyond [`LEEWAY`];
    /// - the claims aren't [`Claims`];
    pub fn verify(&self, token: &str) -> jsonwebtoken::errors::Result<Claims> {
        let mut validation = Validation::new(Algorithm::EdDSA);
        validation.set_issuer(&[ISSUER]);
        validation.set_audience(&[AUDIENCE]);
        validation.leeway = LEEWAY.as_secs();

        jsonwebtoken::decode::<Claims>(token, &self.decoding_key, &validation)
            .map(|data| data.claims)
    }
}

#[derive(Debug, Error)]
pub enum VerifyError {
    #[error("token expired")]
    Expired,

    #[error("token header has no kid")]
    NoKid,

    #[error("no key with the token's kid")]
    UnknownKey,

    #[error("invalid token: {0}")]
    Invalid(jsonwebtoken::errors::Error),
}

/// A token that passed [`KeySet::verify`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Verified {
    /// The `kid` of the key that signed it.
    pub kid: String,
    pub claims: Claims,
}

/// The auth service's public keys, by `kid`.
#[derive(Debug, Default)]
pub struct KeySet {
    keys: HashMap<String, VerifyingKey>,
}

impl FromIterator<(String, VerifyingKey)> for KeySet {
    /// For a duplicate `kid`, the last key wins.
    fn from_iter<I: IntoIterator<Item = (String, VerifyingKey)>>(iter: I) -> Self {
        Self {
            keys: iter.into_iter().collect(),
        }
    }
}

impl KeySet {
    pub fn len(&self) -> usize {
        self.keys.len()
    }

    pub fn is_empty(&self) -> bool {
        self.keys.is_empty()
    }

    pub fn contains(&self, kid: &str) -> bool {
        self.keys.contains_key(kid)
    }

    /// Verifies `token` with the key its header's `kid` names.
    ///
    /// The token carries a `kid` that is used as a key in `KeySet` inner `HashMap`;
    /// resolves as `KeySet[token.header.kid] => VerifingKey`
    ///
    /// # Errors
    ///
    /// Returns an error if:
    /// - `exp` has passed, beyond [`LEEWAY`];
    /// - the header has no `kid`;
    /// - no key in this set has that `kid`;
    /// - [`VerifyingKey::verify`] rejects it for any other reason;
    pub fn verify(&self, token: &str) -> Result<Verified, VerifyError> {
        let header = jsonwebtoken::decode_header(token).map_err(VerifyError::Invalid)?;
        let kid = header.kid.ok_or(VerifyError::NoKid)?;
        let key = self.keys.get(&kid).ok_or(VerifyError::UnknownKey)?;

        let claims = key.verify(token).map_err(|e| match e.kind() {
            ErrorKind::ExpiredSignature => VerifyError::Expired,
            _ => VerifyError::Invalid(e),
        })?;

        Ok(Verified { kid, claims })
    }
}

#[cfg(test)]
mod tests {
    use jsonwebtoken::{EncodingKey, Header, errors::ErrorKind};
    use ring::{rand::SystemRandom, signature::Ed25519KeyPair};
    use time::OffsetDateTime;

    use super::{KeySet, LEEWAY, Verified, VerifyError, VerifyingKey};
    use crate::{claims::Claims, signing::SigningKey};

    fn key_pair() -> (SigningKey, VerifyingKey) {
        let pkcs8 = Ed25519KeyPair::generate_pkcs8(&SystemRandom::new()).unwrap();
        let signing_key = SigningKey::from_pkcs8_der(pkcs8.as_ref()).unwrap();
        let verifying_key =
            VerifyingKey::from_public_key(&signing_key.jwk.to_public_key().unwrap());

        (signing_key, verifying_key)
    }

    fn claims() -> Claims {
        Claims::builder("app".to_owned())
            .user_id(Some("user".to_owned()))
            .build()
    }

    fn error_kind(result: jsonwebtoken::errors::Result<Claims>) -> ErrorKind {
        result.unwrap_err().into_kind()
    }

    #[test]
    fn rejects_a_token_signed_by_another_key() {
        let (signing_key, _) = key_pair();
        let (_, other_key) = key_pair();
        let token = signing_key.sign(&claims()).unwrap();

        assert_eq!(
            error_kind(other_key.verify(&token)),
            ErrorKind::InvalidSignature
        );
    }

    #[test]
    fn rejects_any_algorithm_but_eddsa() {
        let (_, verifying_key) = key_pair();
        let token = jsonwebtoken::encode(
            &Header::new(jsonwebtoken::Algorithm::HS256),
            &claims(),
            &EncodingKey::from_secret(b"secret"),
        )
        .unwrap();

        assert_eq!(
            error_kind(verifying_key.verify(&token)),
            ErrorKind::InvalidAlgorithm
        );
    }

    #[test]
    fn rejects_a_token_for_another_issuer_or_audience() {
        let (signing_key, verifying_key) = key_pair();

        let other_issuer = Claims {
            iss: "someone-else".to_owned(),
            ..claims()
        };
        let other_audience = Claims {
            aud: "someone-else".to_owned(),
            ..claims()
        };

        assert_eq!(
            error_kind(verifying_key.verify(&signing_key.sign(&other_issuer).unwrap())),
            ErrorKind::InvalidIssuer
        );
        assert_eq!(
            error_kind(verifying_key.verify(&signing_key.sign(&other_audience).unwrap())),
            ErrorKind::InvalidAudience
        );
    }

    #[test]
    fn accepts_exp_within_leeway_and_rejects_it_beyond() {
        let (signing_key, verifying_key) = key_pair();
        let now = OffsetDateTime::now_utc().unix_timestamp();
        let leeway = i64::try_from(LEEWAY.as_secs()).unwrap();

        let just_expired = Claims {
            exp: now - 1,
            ..claims()
        };
        let long_expired = Claims {
            exp: now - leeway - 60,
            ..claims()
        };

        assert!(
            verifying_key
                .verify(&signing_key.sign(&just_expired).unwrap())
                .is_ok()
        );
        assert_eq!(
            error_kind(verifying_key.verify(&signing_key.sign(&long_expired).unwrap())),
            ErrorKind::ExpiredSignature
        );
    }

    #[test]
    fn debug_shows_nothing_of_the_key() {
        let (_, verifying_key) = key_pair();

        assert_eq!(format!("{verifying_key:?}"), "VerifyingKey { .. }");
    }

    fn key_set(keys: impl IntoIterator<Item = (String, VerifyingKey)>) -> KeySet {
        keys.into_iter().collect()
    }

    #[test]
    fn key_set_knows_which_kids_it_holds() {
        let empty = KeySet::default();

        assert!(empty.is_empty());
        assert_eq!(empty.len(), 0);
        assert!(!empty.contains("a"));

        let (_, verifying_key) = key_pair();
        let keys = key_set([("a".to_owned(), verifying_key)]);

        assert!(!keys.is_empty());
        assert_eq!(keys.len(), 1);
        assert!(keys.contains("a"));
        assert!(!keys.contains("b"));
    }

    #[test]
    fn key_set_verifies_with_the_key_the_kid_names() {
        let (signing_a, verifying_a) = key_pair();
        let (signing_b, verifying_b) = key_pair();
        let keys = key_set([
            (signing_a.jwk.kid, verifying_a),
            (signing_b.jwk.kid.clone(), verifying_b),
        ]);

        let verified = keys.verify(&signing_b.sign(&claims()).unwrap()).unwrap();

        assert_eq!(
            verified,
            Verified {
                kid: signing_b.jwk.kid,
                claims: claims()
            }
        );
    }

    #[test]
    fn key_set_rejects_a_kid_it_does_not_hold() {
        let (signing_a, verifying_a) = key_pair();
        let (signing_b, _) = key_pair();
        let keys = key_set([(signing_a.jwk.kid, verifying_a)]);

        let err = keys
            .verify(&signing_b.sign(&claims()).unwrap())
            .unwrap_err();

        assert!(matches!(err, VerifyError::UnknownKey), "got {err}");
    }

    #[test]
    fn key_set_rejects_a_token_without_kid() {
        let pkcs8 = Ed25519KeyPair::generate_pkcs8(&SystemRandom::new()).unwrap();
        let signing_key = SigningKey::from_pkcs8_der(pkcs8.as_ref()).unwrap();
        let verifying_key =
            VerifyingKey::from_public_key(&signing_key.jwk.to_public_key().unwrap());
        let keys = key_set([(signing_key.jwk.kid, verifying_key)]);

        let token = jsonwebtoken::encode(
            &Header::new(jsonwebtoken::Algorithm::EdDSA),
            &claims(),
            &EncodingKey::from_ed_der(pkcs8.as_ref()),
        )
        .unwrap();

        let err = keys.verify(&token).unwrap_err();

        assert!(matches!(err, VerifyError::NoKid), "got {err}");
    }

    #[test]
    fn key_set_rejects_an_expired_token() {
        let (signing_key, verifying_key) = key_pair();
        let keys = key_set([(signing_key.jwk.kid.clone(), verifying_key)]);
        let expired = Claims {
            exp: OffsetDateTime::now_utc().unix_timestamp() - 3600,
            ..claims()
        };

        let err = keys
            .verify(&signing_key.sign(&expired).unwrap())
            .unwrap_err();

        assert!(matches!(err, VerifyError::Expired), "got {err}");
    }

    #[test]
    fn key_set_rejects_a_kid_held_for_another_key() {
        let (signing_a, _) = key_pair();
        let (_, verifying_b) = key_pair();
        let keys = key_set([(signing_a.jwk.kid.clone(), verifying_b)]);

        let err = keys
            .verify(&signing_a.sign(&claims()).unwrap())
            .unwrap_err();

        assert!(
            matches!(&err, VerifyError::Invalid(e) if *e.kind() == ErrorKind::InvalidSignature),
            "got {err}"
        );
    }

    #[test]
    fn key_set_rejects_a_token_that_is_not_a_jwt() {
        let err = KeySet::default().verify("not a jwt").unwrap_err();

        assert!(matches!(err, VerifyError::Invalid(_)), "got {err}");
    }
}
