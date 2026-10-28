use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

pub const ED25519_PUBLIC_KEY_LEN: usize = 32;

/// Public [Ed25519 JWK](https://www.rfc-editor.org/rfc/rfc8037#section-2).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Jwk {
    pub kty: KeyType,
    pub crv: Curve,

    /// Raw 32-byte public key, base64url without padding.
    pub x: String,

    pub kid: String,
    pub alg: Algorithm,

    #[serde(rename = "use")]
    pub key_use: KeyUse,
}

impl Jwk {
    /// Builds the JWK for a given `public_key`, with its [thumbprint](thumbprint) as `kid`.
    pub fn from_public_key(public_key: &[u8; ED25519_PUBLIC_KEY_LEN]) -> Self {
        let x = URL_SAFE_NO_PAD.encode(public_key);
        let kid = thumbprint(&x);

        Self {
            kty: KeyType::Okp,
            crv: Curve::Ed25519,
            x,
            kid,
            alg: Algorithm::EdDSA,
            key_use: KeyUse::Sig,
        }
    }

    /// Decodes `x` back into the raw public key.
    ///
    /// Returns `None` if `x` isn't base64url or doesn't hold exactly 32 bytes.
    pub fn to_public_key(&self) -> Option<[u8; ED25519_PUBLIC_KEY_LEN]> {
        URL_SAFE_NO_PAD.decode(&self.x).ok()?.try_into().ok()
    }
}

/// [JWK Set](https://www.rfc-editor.org/rfc/rfc7517#section-5).
#[derive(Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct JwkSet {
    pub keys: Vec<Key>,
}

/// A key read from a [`JwkSet`]: an Ed25519 signing key, or any other key, skipped.
#[derive(Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum Key {
    Ed25519(Jwk),
    Other(serde_json::Value),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum KeyType {
    #[serde(rename = "OKP")]
    Okp,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Curve {
    Ed25519,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Algorithm {
    EdDSA,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum KeyUse {
    #[serde(rename = "sig")]
    Sig,
}

/// [JWK Thumbprint](https://www.rfc-editor.org/rfc/rfc7638#section-3) of an Ed25519 public key.
///
/// Hashes the [required members](https://www.rfc-editor.org/rfc/rfc8037#section-2)
/// `crv`, `kty` and `x` in lexicographic order, without whitespace.
pub fn thumbprint(x: &str) -> String {
    let jwk = format!(r#"{{"crv":"Ed25519","kty":"OKP","x":"{x}"}}"#);

    URL_SAFE_NO_PAD.encode(Sha256::digest(jwk))
}

#[cfg(test)]
mod tests {
    use base64::Engine as _;
    use base64::engine::general_purpose::URL_SAFE_NO_PAD;
    use serde_json::json;

    use super::{Jwk, thumbprint};

    // https://www.rfc-editor.org/rfc/rfc8037#appendix-A.2
    const RFC_8037_X: &str = "11qYAYKxCrfVS_7TyWQHOg7hcvPapiMlrwIaaPcHURo";
    // https://www.rfc-editor.org/rfc/rfc8037#appendix-A.3
    const RFC_8037_THUMBPRINT: &str = "kPrK_qmxVWaYVA9wwBF6Iuo3vVzz7TxHCTwXBygrS4k";

    #[test]
    fn thumbprint_matches_rfc_8037_example() {
        assert_eq!(thumbprint(RFC_8037_X), RFC_8037_THUMBPRINT);
    }

    #[test]
    fn serializes_every_member_of_an_ed25519_jwk() {
        let public_key = URL_SAFE_NO_PAD
            .decode(RFC_8037_X)
            .unwrap()
            .try_into()
            .unwrap();

        let jwk = Jwk::from_public_key(&public_key);

        assert_eq!(
            serde_json::to_value(&jwk).unwrap(),
            json!({
                "kty": "OKP",
                "crv": "Ed25519",
                "x": RFC_8037_X,
                "kid": RFC_8037_THUMBPRINT,
                "alg": "EdDSA",
                "use": "sig",
            }),
        );
    }

    #[test]
    fn rejects_any_other_value_for_a_fixed_member() {
        for (member, value) in [
            ("kty", "RSA"),
            ("crv", "X25519"),
            ("alg", "RS256"),
            ("use", "enc"),
        ] {
            let mut jwk = serde_json::to_value(Jwk::from_public_key(&[0; 32])).unwrap();
            jwk[member] = json!(value);

            assert!(
                serde_json::from_value::<Jwk>(jwk).is_err(),
                "{member}: {value} was accepted"
            );
        }
    }

    #[test]
    fn to_public_key_rejects_x_that_is_not_32_bytes() {
        for x in ["AAAA", "not base64!", ""] {
            let jwk = Jwk {
                x: x.to_owned(),
                ..Jwk::from_public_key(&[0; 32])
            };

            assert_eq!(jwk.to_public_key(), None, "x: {x:?}");
        }
    }
}
