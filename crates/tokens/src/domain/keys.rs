use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use jose::signing::SigningKey;
use thiserror::Error;

#[derive(Error, Debug, PartialEq, Eq)]
pub enum SigningKeyError {
    #[error("SERVER_SIGNING_KEY is not valid base64")]
    NotBase64,
    #[error("SERVER_SIGNING_KEY is not a valid Ed25519 PKCS8 key")]
    NotEd25519Pkcs8,
}

/// Loads the signing key from `SERVER_SIGNING_KEY`: base64 of an Ed25519 PKCS8 DER.
///
/// # Errors
///
/// Returns an error if:
/// - `base64_pkcs8` isn't valid base64;
/// - `base64_pkcs8` doesn't decode to an Ed25519 PKCS8 private key;
pub fn signing_key_from_base64_pkcs8(base64_pkcs8: &str) -> Result<SigningKey, SigningKeyError> {
    let der = STANDARD
        .decode(base64_pkcs8)
        .map_err(|_| SigningKeyError::NotBase64)?;

    SigningKey::from_pkcs8_der(&der).map_err(|_| SigningKeyError::NotEd25519Pkcs8)
}
