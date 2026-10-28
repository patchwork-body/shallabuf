#![allow(clippy::unwrap_used)]

use jose::{
    claims::Claims,
    jwk::Jwk,
    signing::SigningKey,
    verifying::{KeySet, Verified, VerifyingKey},
};
use ring::{rand::SystemRandom, signature::Ed25519KeyPair};

#[test]
fn public_key_verifies_tokens_signed_with_its_private_key() {
    let pkcs8 = Ed25519KeyPair::generate_pkcs8(&SystemRandom::new()).unwrap();

    let signing_key = SigningKey::from_pkcs8_der(pkcs8.as_ref()).unwrap();
    let published = serde_json::to_string(&signing_key.jwk).unwrap();

    let claims = Claims::builder("app".to_owned())
        .user_id(Some("user".to_owned()))
        .build();

    let token = signing_key.sign(&claims).unwrap();

    let jwk: Jwk = serde_json::from_str(&published).unwrap();
    let verifying_key = VerifyingKey::from_public_key(&jwk.to_public_key().unwrap());
    let keys: KeySet = std::iter::once((jwk.kid, verifying_key)).collect();

    assert_eq!(
        keys.verify(&token).unwrap(),
        Verified {
            kid: signing_key.jwk.kid,
            claims
        }
    );
}
