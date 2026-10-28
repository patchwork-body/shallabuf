use jose::signing::SigningKey;
use ring::{rand::SystemRandom, signature::Ed25519KeyPair};

pub fn gen_signing_key() -> SigningKey {
    let pkcs8 = Ed25519KeyPair::generate_pkcs8(&SystemRandom::new()).unwrap();

    SigningKey::from_pkcs8_der(pkcs8.as_ref()).unwrap()
}
