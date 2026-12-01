#![allow(clippy::unwrap_used, clippy::expect_used)]

mod helpers;

use std::time::Duration;

use base64::{Engine as _, engine::general_purpose::STANDARD};
use db::seed::{App, AppSecret, Organization, State};
use helpers::{TestServer, assert_verified};
use jose::{
    claims::{ACCESS_TOKEN_LIFETIME, MAX_USER_ID_BYTES},
    jwk::{JwkSet, Key},
};
use reqwest::{
    Method, StatusCode,
    header::{AUTHORIZATION, CACHE_CONTROL, CONTENT_TYPE},
};
use serde_json::json;
use time::OffsetDateTime;
use tokens::{
    domain::secret::Secret,
    repositories::app_secrets,
    routes::{jwt::IssueResponse, well_known::JWK_SET_CONTENT_TYPE},
};
use tokio::time::timeout;

const SHUTDOWN_LIMIT: Duration = Duration::from_secs(5);

/// How long the tests poll for `last_used_at` to change.
const LAST_USED_AT_UPDATE_LIMIT: Duration = Duration::from_secs(5);

/// How long the tests wait before asserting `last_used_at` stayed the same.
const LAST_USED_AT_UNCHANGED_WAIT: Duration = Duration::from_millis(500);

const APP_ID_WITH_SECRET: &str = "app_01h455vb4pex5vsknk084sn02q";
const APP_ID_WITHOUT_SECRET: &str = "app_01h455vb4pex5vsknk084sn02r";
const SECRET_ID: &str = "sk_01h455vb4pex5vsknk084sn02q";
const SECRET: &str = "sk_01h455vb4pex5vsknk084sn02q_random";
const USER_ID: &str = "user";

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
    db::seed(
        &server.db,
        &State::builder()
            .organizations([Organization::builder("organization")
                .apps([App::builder("app")
                    .id(APP_ID_WITH_SECRET)
                    .secrets([AppSecret::builder(Secret::parse(SECRET).unwrap().hash())
                        .id(SECRET_ID)
                        .build()])
                    .build()])
                .build()])
            .build(),
    )
    .await
    .unwrap();

    let response = reqwest::Client::new()
        .post(server.url("/jwt/issue"))
        .bearer_auth(SECRET)
        .json(&json!({ "appId": APP_ID_WITH_SECRET, "userId": USER_ID }))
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
    assert_eq!(
        verified_token.claims.sub,
        format!("{APP_ID_WITH_SECRET}:{USER_ID}")
    );
    assert_eq!(
        verified_token.claims.exp - verified_token.claims.iat,
        body.expires_in
    );
}

#[tokio::test]
async fn issue_requires_a_user_id() {
    let server = TestServer::start().await;
    db::seed(
        &server.db,
        &State::builder()
            .organizations([Organization::builder("organization")
                .apps([App::builder("app")
                    .id(APP_ID_WITH_SECRET)
                    .secrets([AppSecret::builder(Secret::parse(SECRET).unwrap().hash())
                        .id(SECRET_ID)
                        .build()])
                    .build()])
                .build()])
            .build(),
    )
    .await
    .unwrap();

    let response = reqwest::Client::new()
        .post(server.url("/jwt/issue"))
        .bearer_auth(SECRET)
        .json(&json!({ "appId": APP_ID_WITH_SECRET }))
        .send()
        .await
        .unwrap();

    assert_eq!(response.status(), StatusCode::UNPROCESSABLE_ENTITY);
}

#[tokio::test]
async fn issue_accepts_a_user_id_at_the_limit() {
    let server = TestServer::start().await;
    db::seed(
        &server.db,
        &State::builder()
            .organizations([Organization::builder("organization")
                .apps([App::builder("app")
                    .id(APP_ID_WITH_SECRET)
                    .secrets([AppSecret::builder(Secret::parse(SECRET).unwrap().hash())
                        .id(SECRET_ID)
                        .build()])
                    .build()])
                .build()])
            .build(),
    )
    .await
    .unwrap();
    let user_id = "u".repeat(MAX_USER_ID_BYTES);

    let response = reqwest::Client::new()
        .post(server.url("/jwt/issue"))
        .bearer_auth(SECRET)
        .json(&json!({ "appId": APP_ID_WITH_SECRET, "userId": user_id }))
        .send()
        .await
        .unwrap();

    assert_eq!(response.status(), StatusCode::OK);
}

#[tokio::test]
async fn issue_rejects_an_empty_user_id() {
    let server = TestServer::start().await;
    db::seed(
        &server.db,
        &State::builder()
            .organizations([Organization::builder("organization")
                .apps([App::builder("app")
                    .id(APP_ID_WITH_SECRET)
                    .secrets([AppSecret::builder(Secret::parse(SECRET).unwrap().hash())
                        .id(SECRET_ID)
                        .build()])
                    .build()])
                .build()])
            .build(),
    )
    .await
    .unwrap();

    let response = reqwest::Client::new()
        .post(server.url("/jwt/issue"))
        .bearer_auth(SECRET)
        .json(&json!({ "appId": APP_ID_WITH_SECRET, "userId": "" }))
        .send()
        .await
        .unwrap();

    assert_eq!(response.status(), StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(response.text().await.unwrap(), "userId must not be empty");
}

#[tokio::test]
async fn issue_rejects_a_user_id_over_the_limit() {
    let server = TestServer::start().await;
    db::seed(
        &server.db,
        &State::builder()
            .organizations([Organization::builder("organization")
                .apps([App::builder("app")
                    .id(APP_ID_WITH_SECRET)
                    .secrets([AppSecret::builder(Secret::parse(SECRET).unwrap().hash())
                        .id(SECRET_ID)
                        .build()])
                    .build()])
                .build()])
            .build(),
    )
    .await
    .unwrap();
    let user_id = "u".repeat(MAX_USER_ID_BYTES + 1);

    let response = reqwest::Client::new()
        .post(server.url("/jwt/issue"))
        .bearer_auth(SECRET)
        .json(&json!({ "appId": APP_ID_WITH_SECRET, "userId": user_id }))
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
    db::seed(
        &server.db,
        &State::builder()
            .organizations([Organization::builder("organization")
                .apps([App::builder("app")
                    .id(APP_ID_WITH_SECRET)
                    .secrets([AppSecret::builder(Secret::parse(SECRET).unwrap().hash())
                        .id(SECRET_ID)
                        .build()])
                    .build()])
                .build()])
            .build(),
    )
    .await
    .unwrap();

    let response = reqwest::Client::new()
        .post(server.url("/jwt/issue"))
        .bearer_auth(SECRET)
        .json(&json!({ "appId": "other", "userId": USER_ID }))
        .send()
        .await
        .unwrap();

    assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
    assert_eq!(response.text().await.unwrap(), "invalid app credentials");
}

#[tokio::test]
async fn issue_rejects_a_wrong_secret() {
    let server = TestServer::start().await;
    db::seed(
        &server.db,
        &State::builder()
            .organizations([Organization::builder("organization")
                .apps([App::builder("app")
                    .id(APP_ID_WITH_SECRET)
                    .secrets([AppSecret::builder(Secret::parse(SECRET).unwrap().hash())
                        .id(SECRET_ID)
                        .build()])
                    .build()])
                .build()])
            .build(),
    )
    .await
    .unwrap();
    let client = reqwest::Client::new();

    for secret in [
        // not shaped like a secret
        "other".to_owned(),
        // the right id, the wrong random part
        format!("{SECRET_ID}_other"),
        // an id with no secret behind it
        "sk_01h455vb4pex5vsknk084sn02r_random".to_owned(),
    ] {
        let response = client
            .post(server.url("/jwt/issue"))
            .bearer_auth(&secret)
            .json(&json!({ "appId": APP_ID_WITH_SECRET, "userId": USER_ID }))
            .send()
            .await
            .unwrap();

        // same as for an unknown app, so app ids can't be probed
        assert_eq!(response.status(), StatusCode::UNAUTHORIZED, "{secret}");
        assert_eq!(response.text().await.unwrap(), "invalid app credentials");
    }
}

#[tokio::test]
async fn issue_rejects_a_secret_of_another_app() {
    let server = TestServer::start().await;
    db::seed(
        &server.db,
        &State::builder()
            .organizations([Organization::builder("organization")
                .apps([
                    App::builder("app")
                        .id(APP_ID_WITH_SECRET)
                        .secrets([AppSecret::builder(Secret::parse(SECRET).unwrap().hash())
                            .id(SECRET_ID)
                            .build()])
                        .build(),
                    App::builder("other app").id(APP_ID_WITHOUT_SECRET).build(),
                ])
                .build()])
            .build(),
    )
    .await
    .unwrap();

    let response = reqwest::Client::new()
        .post(server.url("/jwt/issue"))
        .bearer_auth(SECRET)
        .json(&json!({ "appId": APP_ID_WITHOUT_SECRET, "userId": USER_ID }))
        .send()
        .await
        .unwrap();

    assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
    assert_eq!(response.text().await.unwrap(), "invalid app credentials");
}

#[tokio::test]
async fn issue_rejects_a_revoked_secret() {
    let server = TestServer::start().await;
    db::seed(
        &server.db,
        &State::builder()
            .organizations([Organization::builder("organization")
                .apps([App::builder("app")
                    .id(APP_ID_WITH_SECRET)
                    .secrets([AppSecret::builder(Secret::parse(SECRET).unwrap().hash())
                        .id(SECRET_ID)
                        .revoked_at(OffsetDateTime::now_utc())
                        .build()])
                    .build()])
                .build()])
            .build(),
    )
    .await
    .unwrap();

    let response = reqwest::Client::new()
        .post(server.url("/jwt/issue"))
        .bearer_auth(SECRET)
        .json(&json!({ "appId": APP_ID_WITH_SECRET, "userId": USER_ID }))
        .send()
        .await
        .unwrap();

    assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
    assert_eq!(response.text().await.unwrap(), "invalid app credentials");
}

#[tokio::test]
async fn issue_records_a_secrets_first_use() {
    let server = TestServer::start().await;
    db::seed(
        &server.db,
        &State::builder()
            .organizations([Organization::builder("organization")
                .apps([App::builder("app")
                    .id(APP_ID_WITH_SECRET)
                    .secrets([AppSecret::builder(Secret::parse(SECRET).unwrap().hash())
                        .id(SECRET_ID)
                        .build()])
                    .build()])
                .build()])
            .build(),
    )
    .await
    .unwrap();

    let response = reqwest::Client::new()
        .post(server.url("/jwt/issue"))
        .bearer_auth(SECRET)
        .json(&json!({ "appId": APP_ID_WITH_SECRET, "userId": USER_ID }))
        .send()
        .await
        .unwrap();

    assert_eq!(response.status(), StatusCode::OK);

    timeout(LAST_USED_AT_UPDATE_LIMIT, async {
        while app_secrets::find(&server.db, SECRET_ID, APP_ID_WITH_SECRET)
            .await
            .unwrap()
            .unwrap()
            .last_used_at
            .is_none()
        {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("last_used_at never changed");
}

#[tokio::test]
async fn issue_records_a_use_over_an_hour_after_the_last() {
    let server = TestServer::start().await;
    let before = OffsetDateTime::now_utc() - time::Duration::minutes(61);
    db::seed(
        &server.db,
        &State::builder()
            .organizations([Organization::builder("organization")
                .apps([App::builder("app")
                    .id(APP_ID_WITH_SECRET)
                    .secrets([AppSecret::builder(Secret::parse(SECRET).unwrap().hash())
                        .id(SECRET_ID)
                        .last_used_at(before)
                        .build()])
                    .build()])
                .build()])
            .build(),
    )
    .await
    .unwrap();

    let response = reqwest::Client::new()
        .post(server.url("/jwt/issue"))
        .bearer_auth(SECRET)
        .json(&json!({ "appId": APP_ID_WITH_SECRET, "userId": USER_ID }))
        .send()
        .await
        .unwrap();

    assert_eq!(response.status(), StatusCode::OK);

    timeout(LAST_USED_AT_UPDATE_LIMIT, async {
        while app_secrets::find(&server.db, SECRET_ID, APP_ID_WITH_SECRET)
            .await
            .unwrap()
            .unwrap()
            .last_used_at
            .is_none_or(|last_used_at| last_used_at <= before)
        {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("last_used_at never changed");
}

#[tokio::test]
async fn issue_skips_recording_a_use_within_an_hour_of_the_last() {
    let server = TestServer::start().await;

    // Postgres keeps microseconds, so `before` drops its nanoseconds to compare equal after the round trip
    let before = (OffsetDateTime::now_utc() - time::Duration::minutes(59))
        .replace_nanosecond(0)
        .unwrap();

    db::seed(
        &server.db,
        &State::builder()
            .organizations([Organization::builder("organization")
                .apps([App::builder("app")
                    .id(APP_ID_WITH_SECRET)
                    .secrets([AppSecret::builder(Secret::parse(SECRET).unwrap().hash())
                        .id(SECRET_ID)
                        .last_used_at(before)
                        .build()])
                    .build()])
                .build()])
            .build(),
    )
    .await
    .unwrap();

    let response = reqwest::Client::new()
        .post(server.url("/jwt/issue"))
        .bearer_auth(SECRET)
        .json(&json!({ "appId": APP_ID_WITH_SECRET, "userId": USER_ID }))
        .send()
        .await
        .unwrap();

    assert_eq!(response.status(), StatusCode::OK);

    // the use would be recorded in the background, so give it time to land
    tokio::time::sleep(LAST_USED_AT_UNCHANGED_WAIT).await;
    let after = app_secrets::find(&server.db, SECRET_ID, APP_ID_WITH_SECRET)
        .await
        .unwrap()
        .unwrap()
        .last_used_at;

    assert_eq!(after, Some(before));
}

#[tokio::test]
async fn set_last_used_at_keeps_a_later_time() {
    let server = TestServer::start().await;
    db::seed(
        &server.db,
        &State::builder()
            .organizations([Organization::builder("organization")
                .apps([App::builder("app")
                    .id(APP_ID_WITH_SECRET)
                    .secrets([AppSecret::builder(Secret::parse(SECRET).unwrap().hash())
                        .id(SECRET_ID)
                        .build()])
                    .build()])
                .build()])
            .build(),
    )
    .await
    .unwrap();

    // Postgres keeps microseconds, so `later` drops its nanoseconds to compare equal after the round trip
    let later = OffsetDateTime::now_utc().replace_nanosecond(0).unwrap();
    let earlier = later - time::Duration::seconds(1);

    app_secrets::set_last_used_at(&server.db, SECRET_ID, later)
        .await
        .unwrap();
    app_secrets::set_last_used_at(&server.db, SECRET_ID, earlier)
        .await
        .unwrap();

    let last_used_at = app_secrets::find(&server.db, SECRET_ID, APP_ID_WITH_SECRET)
        .await
        .unwrap()
        .unwrap()
        .last_used_at;

    assert_eq!(last_used_at, Some(later));
}

#[tokio::test]
async fn issue_requires_a_bearer_secret() {
    let server = TestServer::start().await;
    let client = reqwest::Client::new();
    let credentials = STANDARD.encode(format!("{APP_ID_WITH_SECRET}:{SECRET}"));

    for authorization in [
        // no credentials at all
        None,
        // well-formed credentials, wrong scheme
        Some(format!("Basic {credentials}")),
        // the right secret, without a scheme
        Some(SECRET.to_owned()),
    ] {
        let mut request = client
            .post(server.url("/jwt/issue"))
            .json(&json!({ "appId": APP_ID_WITH_SECRET, "userId": USER_ID }));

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
            r#"{"appId": "app", "userId": "user"}"#,
            StatusCode::UNSUPPORTED_MEDIA_TYPE,
        ),
    ] {
        let response = client
            .post(server.url("/jwt/issue"))
            .bearer_auth(SECRET)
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
    sqlx::query("DROP TABLE app_secrets")
        .execute(&server.db)
        .await
        .unwrap();

    let response = reqwest::Client::new()
        .post(server.url("/jwt/issue"))
        .bearer_auth(SECRET)
        .json(&json!({ "appId": APP_ID_WITH_SECRET, "userId": USER_ID }))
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
