use std::fmt;

/// Names a channel in both NATS and storage: its subject, and the key of its presences.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct ChannelAddress(String);

impl ChannelAddress {
    /// `ch.<app id>.<channel id>`.
    pub fn new(app_id: &str, channel_id: &str) -> Self {
        Self(format!("ch.{app_id}.{channel_id}"))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// `ch.<app id>.<channel id>:listeners`: how many connections each node has in the channel,
    /// one field per node, named by its id, e.g.:
    ///
    /// ```text
    /// ch.app.T0nMGF0mGukMGIjoa3GBYQ:listeners
    ///   Zk9vbmVBcmFuZG9tMTIzNA  →  6001
    ///   Q2xhdWRlQ29kZTIwMjZhYQ  →  3500
    /// ```
    pub fn listeners_key(&self) -> String {
        format!("{}:listeners", self.0)
    }
}

impl fmt::Display for ChannelAddress {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

#[cfg(test)]
mod tests {
    use super::ChannelAddress;

    #[test]
    fn is_the_app_and_channel_under_ch() {
        let address = ChannelAddress::new("app", "T0nMGF0mGukMGIjoa3GBYQ");

        assert_eq!(address.as_str(), "ch.app.T0nMGF0mGukMGIjoa3GBYQ");
    }
}
