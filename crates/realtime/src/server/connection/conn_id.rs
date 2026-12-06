use std::{fmt, str::FromStr};

use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use thiserror::Error;

/// A connection's id: 128 random bits, unique without any coordination between nodes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct ConnId([u8; 16]);

impl ConnId {
    pub(crate) fn new() -> Self {
        Self(rand::random())
    }
}

impl fmt::Display for ConnId {
    /// base64url without padding: 22 characters.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&URL_SAFE_NO_PAD.encode(self.0))
    }
}

/// Text that isn't a connection id.
#[derive(Debug, Error)]
#[error("not a connection id: expected 22 characters of base64url")]
pub struct InvalidConnId;

impl FromStr for ConnId {
    type Err = InvalidConnId;

    /// Reads back what `Display` writes.
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        let bytes = URL_SAFE_NO_PAD.decode(s).map_err(|_| InvalidConnId)?;

        bytes.try_into().map(Self).map_err(|_| InvalidConnId)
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
    fn reads_back_what_it_displays() {
        let id = ConnId::new();

        assert_eq!(id.to_string().parse::<ConnId>().unwrap(), id);
    }

    #[test]
    fn anything_else_is_not_an_id() {
        for text in [
            "",
            "AAAA",
            "AAAAAAAAAAAAAAAAAAAAAAAA",
            "AAAAAAAAAAAAAAAAAAAA+/",
        ] {
            assert!(text.parse::<ConnId>().is_err(), "{text}");
        }
    }

    #[test]
    fn random_ids_differ() {
        assert_ne!(ConnId::new(), ConnId::new());
    }
}
