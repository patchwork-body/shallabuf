use std::sync::Arc;

use axum::{
    Json,
    extract::State,
    http::header::CONTENT_TYPE,
    response::{IntoResponse, Response},
};
use axum_extra::{TypedHeader, headers::CacheControl};
use jose::{
    jwk::{JwkSet, Key},
    signing::SigningKey,
};

use crate::config::ServerConfig;

#[derive(Debug)]
pub struct JwksResponse(pub JwkSet);

pub const JWK_SET_CONTENT_TYPE: &str = "application/jwk-set+json";

impl IntoResponse for JwksResponse {
    fn into_response(self) -> Response {
        ([(CONTENT_TYPE, JWK_SET_CONTENT_TYPE)], Json(self.0)).into_response()
    }
}

#[allow(clippy::unused_async)]
pub async fn jwks(
    State(signing_key): State<Arc<SigningKey>>,
    State(server): State<&'static ServerConfig>,
) -> (TypedHeader<CacheControl>, JwksResponse) {
    let cache_control = CacheControl::new()
        .with_private()
        .with_max_age(server.jwks_max_age());

    let body = JwksResponse(JwkSet {
        keys: vec![Key::Ed25519(signing_key.jwk.clone())],
    });

    (TypedHeader(cache_control), body)
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use axum::{
        extract::State,
        http::header::{CACHE_CONTROL, CONTENT_TYPE},
        response::IntoResponse,
    };
    use cfg::load_config;
    use jose::jwk::JwkSet;
    use secrecy::ExposeSecret;

    use super::{JWK_SET_CONTENT_TYPE, JwksResponse, jwks};
    use crate::{config::ServerConfig, domain::keys::signing_key_from_base64_pkcs8};

    #[test]
    fn sets_jwk_set_content_type() {
        let response = JwksResponse(JwkSet { keys: vec![] }).into_response();

        assert_eq!(response.headers()[CONTENT_TYPE], JWK_SET_CONTENT_TYPE);
    }

    #[tokio::test]
    async fn sets_private_max_age_from_config() {
        let server: &'static ServerConfig = Box::leak(Box::new(
            testkit::with_test_env!(&[("SERVER_JWKS_MAX_AGE_SECS", "90")], || {
                load_config("SERVER")
            })
            .unwrap(),
        ));

        let signing_key =
            Arc::new(signing_key_from_base64_pkcs8(server.signing_key().expose_secret()).unwrap());

        let response = jwks(State(signing_key), State(server))
            .await
            .into_response();

        assert_eq!(response.headers()[CACHE_CONTROL], "private, max-age=90");
    }
}
