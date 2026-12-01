use sha2::{Digest, Sha256};
use subtle::ConstantTimeEq;

const SECRET_ID_PREFIX: &str = "sk_"; // `app_secrets.id`: typeid('sk')` in crates/db/migrations/20261127120300_apps.up.sql

/// 26 characters of base32.
const TYPEID_SUFFIX_LEN: usize = 26;

/// An app secret split into the id that names its row and the random part checked against that row's hash.
#[derive(Debug, PartialEq, Eq)]
pub struct Secret<'a> {
    pub id: &'a str,
    pub random: &'a str,
}

impl<'a> Secret<'a> {
    /// Splits a secret that reads `sk_<26 characters>_<random part>`.
    pub fn parse(secret: &'a str) -> Option<Self> {
        let (id, rest) = secret.split_at_checked(SECRET_ID_PREFIX.len() + TYPEID_SUFFIX_LEN)?;
        let random = rest.strip_prefix('_')?;

        (id.starts_with(SECRET_ID_PREFIX) && !random.is_empty()).then_some(Self { id, random })
    }

    /// The SHA-256 of the random part, as stored in the secret's row.
    pub fn hash(&self) -> [u8; 32] {
        Sha256::digest(self.random.as_bytes()).into()
    }

    pub fn matches(&self, stored_hash: &[u8]) -> bool {
        self.hash().ct_eq(stored_hash).into()
    }
}

#[cfg(test)]
mod tests {
    use sha2::{Digest, Sha256};

    use super::Secret;

    const SECRET: &str = "sk_01h455vb4pex5vsknk084sn02q_random";

    #[test]
    fn splits_the_id_from_the_random_part() {
        assert_eq!(
            Secret::parse(SECRET),
            Some(Secret {
                id: "sk_01h455vb4pex5vsknk084sn02q",
                random: "random",
            })
        );
    }

    #[test]
    fn rejects_malformed_secrets() {
        for secret in [
            "",
            "sk_01h455vb4pex5vsknk084sn02q",
            "sk_01h455vb4pex5vsknk084sn02q_",
            "sk_01h455vb4pex5vsknk084sn02qrandom",
            "ak_01h455vb4pex5vsknk084sn02q_random",
            "sk_01h455vb4pex5vsknk084sn0_random",
        ] {
            assert_eq!(Secret::parse(secret), None, "{secret:?}");
        }
    }

    #[test]
    fn matches_the_hash_of_the_random_part() {
        let secret = Secret::parse(SECRET).unwrap();

        assert!(secret.matches(&Sha256::digest("random")));
    }

    #[test]
    fn rejects_the_hash_of_the_whole_secret() {
        let secret = Secret::parse(SECRET).unwrap();

        assert!(!secret.matches(&Sha256::digest(SECRET)));
    }

    #[test]
    fn rejects_a_hash_of_another_length() {
        let secret = Secret::parse(SECRET).unwrap();

        assert!(!secret.matches(&Sha256::digest("random")[..16]));
    }
}
