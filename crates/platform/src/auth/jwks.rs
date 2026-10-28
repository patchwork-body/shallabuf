use std::{sync::Arc, time::Duration};

use backoff::Backoff;
use futures_util::FutureExt;
use headers::{CacheControl, HeaderMapExt};
use jose::{
    jwk::{JwkSet, Key},
    verifying::{KeySet, VerifyingKey},
};
use reqwest::header::{ACCEPT, CACHE_CONTROL};
use thiserror::Error;
use tokio::{
    sync::{
        Notify,
        watch::{Receiver, Sender},
    },
    time::Instant,
};
use tokio_util::sync::CancellationToken;
use tracing::{info, warn};
use url::Url;

/// How long one JWKS request may take, from connecting to the last byte of the body.
const FETCH_TIMEOUT: Duration = Duration::from_secs(10);

#[derive(Debug, Error)]
pub enum FetchError {
    #[error("requesting the JWKS: {0}")]
    Request(#[from] reqwest::Error),

    #[error("JWKS response has no non-zero Cache-Control max-age")]
    NoMaxAge,

    #[error("parsing the JWKS: {0}")]
    Parse(#[from] serde_json::Error),

    #[error("JWKS has no Ed25519 signing key")]
    NoUsableKey,
}

#[derive(Debug)]
pub struct Jwks {
    /// Ed25519 signing keys, by `kid`.
    pub keys: KeySet,

    /// How long this set stays fresh, from the response's `Cache-Control: max-age`.
    pub max_age: Duration,
}

/// The current key set, shared by the refresh loop and every connection.
pub type Keys = Arc<KeySet>;

/// Fetches the JWKS from the auth service.
#[derive(Debug, Clone)]
pub struct Client {
    http: reqwest::Client,
    url: Url,
}

impl Client {
    /// Builds a client with the default timeout.
    ///
    /// # Errors
    ///
    /// Returns an error if:
    /// - the TLS backend can't be initialized;
    pub fn new(url: Url) -> reqwest::Result<Self> {
        Self::with_timeout(url, FETCH_TIMEOUT)
    }

    /// `timeout` bounds both connecting and the whole request.
    ///
    /// # Errors
    ///
    /// Returns an error if:
    /// - the TLS backend can't be initialized;
    pub fn with_timeout(url: Url, timeout: Duration) -> reqwest::Result<Self> {
        let http = reqwest::Client::builder()
            .connect_timeout(timeout)
            .timeout(timeout)
            .build()?;

        Ok(Self { http, url })
    }

    /// Fetches the JWKS, skipping any cache on the way.
    ///
    /// # Errors
    ///
    /// Returns an error if:
    /// - the auth service can't be reached, or doesn't answer within the timeout;
    /// - the response status isn't 2xx;
    /// - the response has no non-zero `Cache-Control: max-age`;
    /// - the body isn't a JWK Set;
    /// - the set has no Ed25519 signing key;
    pub async fn fetch(&self) -> Result<Jwks, FetchError> {
        let response = self
            .http
            .get(self.url.clone())
            .header(ACCEPT, "application/jwk-set+json, application/json")
            .header(CACHE_CONTROL, "no-cache")
            .send()
            .await?
            .error_for_status()?;

        let max_age = response
            .headers()
            .typed_get::<CacheControl>()
            .and_then(|cache_control| cache_control.max_age())
            .filter(|max_age| !max_age.is_zero())
            .ok_or(FetchError::NoMaxAge)?;

        let body = response.bytes().await?;
        let keys = parse_keys(&body)?;

        Ok(Jwks { keys, max_age })
    }
}

#[derive(Debug)]
pub struct Keyring {
    /// Current `KeySet`
    keys_rx: Receiver<Arc<KeySet>>,
    /// Force refresh jwks
    refresh_request: Arc<Notify>,
}

/// Pairs current keys receiver/reader and keys refresh request.
impl Keyring {
    fn new(keys_tx: &Sender<Arc<KeySet>>, refresh_request: Arc<Notify>) -> Self {
        Self {
            keys_rx: keys_tx.subscribe(),
            refresh_request,
        }
    }

    /// Reads the keys without marking them seen: only [`Keyring::changed`] does,
    /// so a read never swallows a change its caller has yet to handle.
    pub fn current(&self) -> Keys {
        self.keys_rx.borrow().clone()
    }

    pub async fn changed(&mut self) -> Option<Keys> {
        self.keys_rx.changed().await.ok()?;

        Some(self.keys_rx.borrow_and_update().clone())
    }

    pub fn request_refresh(&self) {
        self.refresh_request.notify_one();
    }
}

impl Clone for Keyring {
    /// New connections shouldn't recieve a last `changed()` wake up call.
    fn clone(&self) -> Self {
        let mut keys_rx = self.keys_rx.clone();
        keys_rx.mark_unchanged();

        Self {
            keys_rx,
            refresh_request: Arc::clone(&self.refresh_request),
        }
    }
}

/// Keeps the JWKS fresh.
pub struct RefreshLoop {
    client: Client,
    keys_tx: Sender<Arc<KeySet>>,
    refresh_request: Arc<Notify>,
}

impl std::fmt::Debug for RefreshLoop {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RefreshLoop")
            .field("client", &self.client)
            .finish_non_exhaustive()
    }
}

impl RefreshLoop {
    pub fn new(client: Client, keys: KeySet) -> Self {
        let (keys_tx, _) = tokio::sync::watch::channel(Arc::new(keys));

        Self {
            client,
            keys_tx,
            refresh_request: Arc::new(Notify::new()),
        }
    }

    pub fn keyring(&self) -> Keyring {
        Keyring::new(&self.keys_tx, Arc::clone(&self.refresh_request))
    }

    /// Refetches the JWKS at `jwks.max_age` rate.
    /// A failed fetch retries never breaks the loop.
    pub async fn run(
        self,
        first_wait: Duration,
        min_jwks_refresh_interval: Duration,
        shutdown: CancellationToken,
    ) {
        let mut wait = first_wait;
        // jitter waits half to all of a step: starting at 2N, no retry comes sooner than N
        let mut backoff = Backoff::new().min(min_jwks_refresh_interval.saturating_mul(2));

        let mut last_forced_at = Instant::now();
        let mut last_refreshed_at = Instant::now();

        loop {
            tokio::select! {
                () = shutdown.cancelled() => return,
                () = tokio::time::sleep(wait) => {},
                () = self.refresh_request.notified() => {
                    tokio::select! {
                        () = shutdown.cancelled() => return,
                        () = tokio::time::sleep_until(last_forced_at + min_jwks_refresh_interval) => {
                            last_forced_at = Instant::now();
                        }
                    }
                },
            }

            let result = tokio::select! {
                () = shutdown.cancelled() => return,
                result = self.client.fetch() => result,
            };

            // consume all unresolved notifications made during the jwks fetch
            self.refresh_request.notified().now_or_never();

            wait = match result {
                Ok(jwks) => {
                    let max_age = jwks.max_age;

                    info!(keys = jwks.keys.len(), ?max_age, "refreshed the JWKS");
                    self.keys_tx.send_replace(Arc::new(jwks.keys));
                    backoff.reset();
                    last_refreshed_at = Instant::now();
                    max_age
                }
                Err(e) => {
                    let retry_in = backoff.next_wait();
                    let stale_for = last_refreshed_at.elapsed();
                    warn!(error = %e, ?retry_in, ?stale_for, "refreshing the JWKS failed, keeping the last good keys");
                    retry_in
                }
            };
        }
    }
}

fn parse_keys(body: &[u8]) -> Result<KeySet, FetchError> {
    let set: JwkSet = serde_json::from_slice(body)?;
    let keys: KeySet = set.keys.into_iter().filter_map(usable_key).collect();

    if keys.is_empty() {
        return Err(FetchError::NoUsableKey);
    }

    Ok(keys)
}

fn usable_key(key: Key) -> Option<(String, VerifyingKey)> {
    let Key::Ed25519(jwk) = key else {
        warn!("skipping a JWK that isn't an Ed25519 signing key");
        return None;
    };

    let Some(public_key) = jwk.to_public_key() else {
        warn!(kid = %jwk.kid, "skipping a JWK whose x isn't a 32-byte public key");
        return None;
    };

    Some((jwk.kid, VerifyingKey::from_public_key(&public_key)))
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use serde_json::json;
    use tokio::{net::TcpListener, time::timeout};
    use tokio_util::sync::CancellationToken;
    use url::Url;

    use super::{Client, FetchError, KeySet, Keyring, RefreshLoop, parse_keys};

    // https://www.rfc-editor.org/rfc/rfc8037#appendix-A.2
    const RFC_8037_X: &str = "11qYAYKxCrfVS_7TyWQHOg7hcvPapiMlrwIaaPcHURo";

    fn ed25519_jwk(kid: &str) -> serde_json::Value {
        json!({
            "kty": "OKP",
            "crv": "Ed25519",
            "x": RFC_8037_X,
            "kid": kid,
            "alg": "EdDSA",
            "use": "sig",
        })
    }

    fn jwk_set(keys: &[serde_json::Value]) -> Vec<u8> {
        serde_json::to_vec(&json!({ "keys": keys })).unwrap()
    }

    #[test]
    fn skips_keys_that_are_not_ed25519_signing_keys() {
        let body = jwk_set(&[
            json!({ "kty": "RSA", "kid": "rsa", "n": "AQAB", "e": "AQAB" }),
            json!({ "kty": "EC", "crv": "P-256", "kid": "ec", "x": "AA", "y": "AA" }),
            json!({ "kty": "OKP", "crv": "X25519", "kid": "x25519", "x": RFC_8037_X }),
            json!({ "kty": "OKP", "crv": "Ed25519", "kid": "wrong-alg", "x": RFC_8037_X, "alg": "RS256" }),
            json!({ "kty": "OKP", "crv": "Ed25519", "kid": "enc", "x": RFC_8037_X, "use": "enc" }),
            json!({ "kty": "OKP", "crv": "Ed25519", "kid": "short", "x": "AAAA" }),
            json!({ "kty": "OKP", "crv": "Ed25519", "x": RFC_8037_X }),
            json!({ "kty": "OKP", "crv": "Ed25519", "kid": "bare", "x": RFC_8037_X }),
            json!({ "kty": "OKP", "crv": "Ed25519", "kid": 7, "x": RFC_8037_X }),
            json!("not an object"),
            ed25519_jwk("good"),
        ]);

        let keys = parse_keys(&body).unwrap();

        assert_eq!(keys.len(), 1);
        assert!(keys.contains("good"));
    }

    #[test]
    fn rejects_a_set_without_a_usable_key() {
        for body in [
            jwk_set(&[]),
            jwk_set(&[json!({ "kty": "RSA", "kid": "rsa" })]),
        ] {
            let err = parse_keys(&body).unwrap_err();

            assert!(matches!(err, FetchError::NoUsableKey), "got {err}");
        }
    }

    #[test]
    fn keeps_one_key_for_a_duplicate_kid() {
        let body = jwk_set(&[ed25519_jwk("same"), ed25519_jwk("same")]);

        let keys = parse_keys(&body).unwrap();

        assert_eq!(keys.len(), 1);
        assert!(keys.contains("same"));
    }

    #[test]
    fn rejects_a_body_that_is_not_a_jwk_set() {
        for body in [
            &b"not json"[..],
            br#"{"keys": "nope"}"#,
            br#"{"other": []}"#,
        ] {
            let err = parse_keys(body).unwrap_err();

            assert!(matches!(err, FetchError::Parse(_)), "got {err}");
        }
    }

    /// A URL nothing listens on, so every fetch fails straight away.
    async fn unreachable_url() -> Url {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!(
            "http://{}/.well-known/jwks.json",
            listener.local_addr().unwrap()
        );

        url.parse().unwrap()
    }

    /// A loop that starts with an empty set and whose every fetch fails straight away,
    /// with a keyring that sees whatever it publishes.
    async fn failing_refresh_loop() -> (RefreshLoop, Keyring) {
        let client = Client::new(unreachable_url().await).unwrap();
        let refresh = RefreshLoop::new(client, KeySet::default());
        let keyring = refresh.keyring();

        (refresh, keyring)
    }

    #[tokio::test]
    async fn fetch_fails_when_the_auth_service_is_unreachable() {
        let client = Client::new(unreachable_url().await).unwrap();

        let err = client.fetch().await.unwrap_err();

        assert!(matches!(err, FetchError::Request(_)), "got {err}");
    }

    #[tokio::test]
    async fn refresh_loop_returns_once_shutdown_is_cancelled() {
        let (refresh, _) = failing_refresh_loop().await;
        let shutdown = CancellationToken::new();

        let refresh = tokio::spawn(refresh.run(
            Duration::from_hours(1),
            Duration::from_hours(1),
            shutdown.clone(),
        ));
        shutdown.cancel();

        timeout(Duration::from_secs(1), refresh)
            .await
            .expect("refresh loop kept running after shutdown")
            .unwrap();
    }

    #[tokio::test]
    async fn refresh_loop_keeps_going_when_a_refetch_fails() {
        let (refresh, keyring) = failing_refresh_loop().await;
        let shutdown = CancellationToken::new();

        let refresh =
            tokio::spawn(refresh.run(Duration::ZERO, Duration::from_millis(10), shutdown.clone()));
        tokio::time::sleep(Duration::from_millis(100)).await;

        assert!(
            !keyring.keys_rx.has_changed().unwrap(),
            "a failed refetch was published"
        );
        assert!(
            !refresh.is_finished(),
            "refresh loop gave up after a failed refetch"
        );

        shutdown.cancel();
        refresh.await.unwrap();
    }
}
