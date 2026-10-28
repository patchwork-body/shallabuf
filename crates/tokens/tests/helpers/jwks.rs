use jose::{
    jwk::{JwkSet, Key},
    verifying::{KeySet, Verified, VerifyingKey},
};

/// Asserts that `jwks` verifies `token`.
///
/// Panics if `jwks` has a key that isn't Ed25519.
#[track_caller]
pub(crate) fn assert_verified(token: &str, jwks: &JwkSet) -> Verified {
    let keys: KeySet = jwks
        .keys
        .iter()
        .map(|key| {
            let Key::Ed25519(jwk) = key else {
                panic!("expected only Ed25519 keys, got {key:?}");
            };
            let public_key = jwk.to_public_key().unwrap();

            (jwk.kid.clone(), VerifyingKey::from_public_key(&public_key))
        })
        .collect();

    keys.verify(token)
        .unwrap_or_else(|e| panic!("expected the JWKS to verify the token, got {e}"))
}
