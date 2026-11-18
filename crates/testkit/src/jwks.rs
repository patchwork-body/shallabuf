use jose::{
    claims::Claims,
    signing::SigningKey,
    verifying::{KeySet, VerifyingKey},
};
use ring::{rand::SystemRandom, signature::Ed25519KeyPair};

pub fn gen_signing_key() -> SigningKey {
    let pkcs8 = Ed25519KeyPair::generate_pkcs8(&SystemRandom::new()).unwrap();

    SigningKey::from_pkcs8_der(pkcs8.as_ref()).unwrap()
}

/// The key set a node would hold after fetching a JWKS with `keys`.
pub fn key_set(keys: &[&SigningKey]) -> KeySet {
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

/// A token for `user_id` of `app_id`, signed with `key`.
pub fn token(key: &SigningKey, app_id: &str, user_id: &str) -> String {
    key.sign(&Claims::new(app_id, user_id)).unwrap()
}
