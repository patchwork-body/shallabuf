use jsonwebtoken::{Algorithm, EncodingKey, Header};
use ring::signature::{Ed25519KeyPair, KeyPair};
use thiserror::Error;

use crate::{
    claims::Claims,
    jwk::{ED25519_PUBLIC_KEY_LEN, Jwk},
};

#[derive(Error, Debug, PartialEq, Eq)]
#[error("not an Ed25519 PKCS8 private key")]
pub struct NotEd25519Pkcs8;

pub struct SigningKey {
    pub jwk: Jwk,
    encoding_key: EncodingKey,
}

impl std::fmt::Debug for SigningKey {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SigningKey")
            .field("kid", &self.jwk.kid)
            .finish_non_exhaustive()
    }
}

impl SigningKey {
    /// # Errors
    ///
    /// Returns an error if:
    /// - `der` isn't an Ed25519 private key in PKCS8 DER;
    pub fn from_pkcs8_der(der: &[u8]) -> Result<Self, NotEd25519Pkcs8> {
        let public_key: [u8; ED25519_PUBLIC_KEY_LEN] =
            Ed25519KeyPair::from_pkcs8_maybe_unchecked(der)
                .ok()
                .and_then(|pair| pair.public_key().as_ref().try_into().ok())
                .ok_or(NotEd25519Pkcs8)?;

        Ok(Self {
            jwk: Jwk::from_public_key(&public_key),
            encoding_key: EncodingKey::from_ed_der(der),
        })
    }

    /// Signs `claims` as an `EdDSA` JWT, naming this key's `kid` in the header.
    ///
    /// # Errors
    ///
    /// Returns an error if:
    /// - `claims` can't be serialized;
    /// - signing fails;
    pub fn sign(&self, claims: &Claims) -> jsonwebtoken::errors::Result<String> {
        let mut header = Header::new(Algorithm::EdDSA);
        header.kid = Some(self.jwk.kid.clone());

        jsonwebtoken::encode(&header, claims, &self.encoding_key)
    }
}

#[cfg(test)]
mod tests {
    use jsonwebtoken::{Algorithm, decode_header};
    use ring::{rand::SystemRandom, signature::Ed25519KeyPair};

    use super::{NotEd25519Pkcs8, SigningKey};
    use crate::claims::Claims;

    fn signing_key() -> SigningKey {
        let pkcs8 = Ed25519KeyPair::generate_pkcs8(&SystemRandom::new()).unwrap();

        SigningKey::from_pkcs8_der(pkcs8.as_ref()).unwrap()
    }

    #[test]
    fn rejects_der_that_is_not_an_ed25519_pkcs8_key() {
        for der in [&b""[..], b"hello world"] {
            assert_eq!(
                SigningKey::from_pkcs8_der(der).unwrap_err(),
                NotEd25519Pkcs8
            );
        }
    }

    #[test]
    fn signs_with_eddsa_and_names_the_kid() {
        let signing_key = signing_key();
        let token = signing_key
            .sign(&Claims::builder("app".to_owned()).build())
            .unwrap();

        let header = decode_header(&token).unwrap();

        assert_eq!(header.alg, Algorithm::EdDSA);
        assert_eq!(header.kid, Some(signing_key.jwk.kid));
    }

    #[test]
    fn debug_shows_only_the_kid() {
        let signing_key = signing_key();

        assert_eq!(
            format!("{signing_key:?}"),
            format!("SigningKey {{ kid: {:?}, .. }}", signing_key.jwk.kid)
        );
    }
}
