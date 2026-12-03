use std::fmt;

use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};

/// A connection's id: 128 random bits, unique without any coordination between nodes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(super) struct ConnId([u8; 16]);

impl ConnId {
    pub(super) fn new() -> Self {
        Self(rand::random())
    }
}

impl fmt::Display for ConnId {
    /// base64url without padding: 22 characters.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&URL_SAFE_NO_PAD.encode(self.0))
    }
}

#[cfg(test)]
mod tests {
    use super::ConnId;

    #[test]
    fn displays_as_22_characters_of_base64url() {
        let id = ConnId::new().to_string();

        assert_eq!(id.len(), 22);
        assert!(
            id.bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_'),
            "{id}"
        );
    }

    #[test]
    fn random_ids_differ() {
        assert_ne!(ConnId::new(), ConnId::new());
    }
}
