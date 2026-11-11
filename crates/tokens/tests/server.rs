#![allow(clippy::unwrap_used, clippy::expect_used)]

mod helpers;

use std::time::Duration;

use base64::{Engine as _, engine::general_purpose::STANDARD};
use helpers::{TestServer, assert_verified, fixtures::app};
use jose::{
    claims::{ACCESS_TOKEN_LIFETIME, MAX_USER_ID_BYTES},
    jwk::{JwkSet, Key},
};
use reqwest::{
    Method, StatusCode,
    header::{AUTHORIZATION, CACHE_CONTROL, CONTENT_TYPE},
};
use serde_json::json;
use tokens::routes::{jwt::IssueResponse, well_known::JWK_SET_CONTENT_TYPE};
use tokio::time::timeout;
use uuid::Uuid;

const SHUTDOWN_LIMIT: Duration = Duration::from_secs(5);

#[tokio::test]
async fn get_jwks() {
    let server = TestServer::start().await;

    let response = reqwest::Client::new()
        .get(server.url("/.well-known/jwks.json"))
        .send()
        .await
        .unwrap();

    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(response.headers()[CONTENT_TYPE], JWK_SET_CONTENT_TYPE);
    assert_eq!(
        response.headers()[CACHE_CONTROL],
        format!(
            "private, max-age={}",
            server.config.jwks_max_age().as_secs()
        ),
    );

    let body: JwkSet = response.json().await.unwrap();

    assert_eq!(body.keys, [Key::Ed25519(server.signing_key.jwk.clone())]);
}

#[tokio::test]
async fn issue_signs_a_token_the_jwks_verifies() {
    let server = TestServer::start().await;
    app::insert(&server.db, app::ID, &app::secret_hash()).await;

    let response = reqwest::Client::new()
        .post(server.url("/jwt/issue"))
        .bearer_auth(app::SECRET)
        .json(&json!({ "appId": app::ID, "userId": "user" }))
        .send()
        .await
        .unwrap();

    assert_eq!(response.status(), StatusCode::OK);

    let body: IssueResponse = response.json().await.unwrap();

    assert_eq!(body.token_type, "Bearer");
    assert_eq!(body.expires_in, ACCESS_TOKEN_LIFETIME.whole_seconds());

    let response = reqwest::Client::new()
        .get(server.url("/.well-known/jwks.json"))
        .send()
        .await
        .unwrap();
    let jwks: JwkSet = response.json().await.unwrap();

    let verified_token = assert_verified(&body.access_token, &jwks);

    assert_eq!(verified_token.kid, server.signing_key.jwk.kid);
    assert_eq!(verified_token.claims.sub, format!("{}:user", app::ID));
    assert_eq!(
        verified_token.claims.exp - verified_token.claims.iat,
        body.expires_in
    );
}

#[tokio::test]
async fn issue_makes_up_a_user_id_when_none_is_given() {
    let server = TestServer::start().await;
    app::insert(&server.db, app::ID, &app::secret_hash()).await;

    let response = reqwest::Client::new()
        .post(server.url("/jwt/issue"))
        .bearer_auth(app::SECRET)
        .json(&json!({ "appId": app::ID }))
        .send()
        .await
        .unwrap();

    assert_eq!(response.status(), StatusCode::OK);

    let body: IssueResponse = response.json().await.unwrap();

    let response = reqwest::Client::new()
        .get(server.url("/.well-known/jwks.json"))
        .send()
        .await
        .unwrap();
    let jwks: JwkSet = response.json().await.unwrap();

    let verified_token = assert_verified(&body.access_token, &jwks);
    let user_id = verified_token
        .claims
        .sub
        .strip_prefix(&format!("{}:", app::ID))
        .unwrap();

    Uuid::parse_str(user_id).unwrap();
}

#[tokio::test]
async fn issue_accepts_a_user_id_at_the_limit() {
    let server = TestServer::start().await;
    app::insert(&server.db, app::ID, &app::secret_hash()).await;
    let user_id = "u".repeat(MAX_USER_ID_BYTES);

    let response = reqwest::Client::new()
        .post(server.url("/jwt/issue"))
        .bearer_auth(app::SECRET)
        .json(&json!({ "appId": app::ID, "userId": user_id }))
        .send()
        .await
        .unwrap();

    assert_eq!(response.status(), StatusCode::OK);
}

#[tokio::test]
async fn issue_rejects_an_empty_user_id() {
    let server = TestServer::start().await;
    app::insert(&server.db, app::ID, &app::secret_hash()).await;

    let response = reqwest::Client::new()
        .post(server.url("/jwt/issue"))
        .bearer_auth(app::SECRET)
        .json(&json!({ "appId": app::ID, "userId": "" }))
        .send()
        .await
        .unwrap();

    assert_eq!(response.status(), StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(response.text().await.unwrap(), "userId must not be empty");
}

#[tokio::test]
async fn issue_rejects_a_user_id_over_the_limit() {
    let server = TestServer::start().await;
    app::insert(&server.db, app::ID, &app::secret_hash()).await;
    let user_id = "u".repeat(MAX_USER_ID_BYTES + 1);

    let response = reqwest::Client::new()
        .post(server.url("/jwt/issue"))
        .bearer_auth(app::SECRET)
        .json(&json!({ "appId": app::ID, "userId": user_id }))
        .send()
        .await
        .unwrap();

    assert_eq!(response.status(), StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(
        response.text().await.unwrap(),
        format!("userId is 65 bytes, max {MAX_USER_ID_BYTES}")
    );
}

#[tokio::test]
async fn issue_rejects_an_unknown_app() {
    let server = TestServer::start().await;
    app::insert(&server.db, app::ID, &app::secret_hash()).await;

    let response = reqwest::Client::new()
        .post(server.url("/jwt/issue"))
        .bearer_auth(app::SECRET)
        .json(&json!({ "appId": "other" }))
        .send()
        .await
        .unwrap();

    assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
    assert_eq!(response.text().await.unwrap(), "invalid app credentials");
}

#[tokio::test]
async fn issue_rejects_a_wrong_secret() {
    let server = TestServer::start().await;
    app::insert(&server.db, app::ID, &app::secret_hash()).await;

    let response = reqwest::Client::new()
        .post(server.url("/jwt/issue"))
        .bearer_auth("other")
        .json(&json!({ "appId": app::ID }))
        .send()
        .await
        .unwrap();

    // same as for an unknown app, so app ids can't be probed
    assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
    assert_eq!(response.text().await.unwrap(), "invalid app credentials");
}

#[tokio::test]
async fn issue_hides_a_corrupt_secret_hash_behind_a_server_error() {
    let server = TestServer::start().await;

    // create an app with a plain stored secret
    app::insert(&server.db, app::ID, app::SECRET).await;

    let response = reqwest::Client::new()
        .post(server.url("/jwt/issue"))
        .bearer_auth(app::SECRET)
        .json(&json!({ "appId": app::ID }))
        .send()
        .await
        .unwrap();

    assert_eq!(response.status(), StatusCode::INTERNAL_SERVER_ERROR);
    assert_eq!(response.text().await.unwrap(), "internal server error");
}

#[tokio::test]
async fn issue_requires_a_bearer_secret() {
    let server = TestServer::start().await;
    let client = reqwest::Client::new();
    let credentials = STANDARD.encode(format!("{}:{}", app::ID, app::SECRET));

    for authorization in [
        // no credentials at all
        None,
        // well-formed credentials, wrong scheme
        Some(format!("Basic {credentials}")),
        // the right secret, without a scheme
        Some(app::SECRET.to_owned()),
    ] {
        let mut request = client
            .post(server.url("/jwt/issue"))
            .json(&json!({ "appId": app::ID }));

        if let Some(authorization) = &authorization {
            request = request.header(AUTHORIZATION, authorization);
        }

        let response = request.send().await.unwrap();

        assert_eq!(
            response.status(),
            StatusCode::BAD_REQUEST,
            "authorization: {authorization:?}",
        );
    }
}

#[tokio::test]
async fn issue_rejects_a_malformed_body() {
    let server = TestServer::start().await;
    let client = reqwest::Client::new();

    for (content_type, body, status) in [
        ("application/json", "not json", StatusCode::BAD_REQUEST),
        ("application/json", "{}", StatusCode::UNPROCESSABLE_ENTITY),
        (
            "application/json",
            r#"{"appId": 7}"#,
            StatusCode::UNPROCESSABLE_ENTITY,
        ),
        (
            "text/plain",
            r#"{"appId": "app"}"#,
            StatusCode::UNSUPPORTED_MEDIA_TYPE,
        ),
    ] {
        let response = client
            .post(server.url("/jwt/issue"))
            .bearer_auth(app::SECRET)
            .header(CONTENT_TYPE, content_type)
            .body(body)
            .send()
            .await
            .unwrap();

        assert_eq!(response.status(), status, "{content_type}: {body}");
    }
}

#[tokio::test]
async fn serves_only_its_routes() {
    let server = TestServer::start().await;
    let client = reqwest::Client::new();

    for (method, path, status) in [
        (Method::GET, "/jwt/issue", StatusCode::METHOD_NOT_ALLOWED),
        (
            Method::POST,
            "/.well-known/jwks.json",
            StatusCode::METHOD_NOT_ALLOWED,
        ),
        (Method::GET, "/", StatusCode::NOT_FOUND),
        (Method::GET, "/jwt", StatusCode::NOT_FOUND),
    ] {
        let response = client
            .request(method.clone(), server.url(path))
            .send()
            .await
            .unwrap();

        assert_eq!(response.status(), status, "{method} {path}");
    }
}

#[tokio::test]
async fn issue_hides_a_database_error_behind_a_server_error() {
    let server = TestServer::start().await;
    sqlx::query("DROP TABLE apps CASCADE")
        .execute(&server.db)
        .await
        .unwrap();

    let response = reqwest::Client::new()
        .post(server.url("/jwt/issue"))
        .bearer_auth(app::SECRET)
        .json(&json!({ "appId": app::ID }))
        .send()
        .await
        .unwrap();

    assert_eq!(response.status(), StatusCode::INTERNAL_SERVER_ERROR);
    assert_eq!(response.text().await.unwrap(), "internal server error");
}

#[tokio::test]
async fn stops_serving_once_shutdown_is_cancelled() {
    let mut server = TestServer::start().await;

    server.shutdown.cancel();

    timeout(SHUTDOWN_LIMIT, &mut server.handle)
        .await
        .expect("shutdown hung")
        .unwrap()
        .unwrap();

    reqwest::get(server.url("/.well-known/jwks.json"))
        .await
        .unwrap_err();
}
