#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::{process::Command, time::Duration};

use bootstrap::shutdown_listener;
use tokio_util::sync::CancellationToken;

/// Sends `signal` (e.g. `TERM`) to this process.
fn send_to_self(signal: &str) {
    let status = Command::new("kill")
        .args([format!("-{signal}"), std::process::id().to_string()])
        .status()
        .unwrap();

    assert!(status.success(), "kill -{signal} failed with {status}");
}

#[tokio::test]
async fn cancels_the_token_on_sigterm_and_sigint() {
    for signal in ["TERM", "INT"] {
        let token = CancellationToken::new();
        let shutdown = shutdown_listener(token.clone()).unwrap();

        send_to_self(signal);

        tokio::time::timeout(Duration::from_secs(1), shutdown)
            .await
            .unwrap_or_else(|_| panic!("SIG{signal} didn't finish the shutdown future"));

        assert!(token.is_cancelled(), "SIG{signal} didn't cancel the token");
    }
}
