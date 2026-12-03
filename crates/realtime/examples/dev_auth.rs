//! Stands in for the tokens service, so the node can be tried by hand.
//!
//! It serves a JWKS with a freshly generated key where the node's `.env` expects it,
//! and signs tokens with that key: a few printed at startup, more on request.
//!
//! ```text
//! cargo run -p realtime --example dev_auth -- alice bob
//! curl 'localhost:3000/token?user=carol'
//! ```
//!
//! Start it before the node: the node fetches the JWKS once at startup.
//! Set `DEV_AUTH_ADDR` to serve somewhere else, e.g. while the tokens service runs,
//! and point the node's `AUTH_JWKS_URL` there.
//! For local development only: anyone who can reach it gets a token for any user.

use std::{
    env,
    io::{Read, Write},
    net::{TcpListener, TcpStream},
};

use anyhow::Context;
use jose::{
    claims::{ACCESS_TOKEN_LIFETIME, Claims},
    jwk::{JwkSet, Key},
    signing::SigningKey,
};
use testkit::jwks::gen_signing_key;

/// Where the node's `.env.example` points `AUTH_JWKS_URL`, unless `DEV_AUTH_ADDR` says otherwise.
const DEFAULT_ADDR: &str = "127.0.0.1:3000";

/// The app every token is issued for, so they all reach the same channels.
const APP_ID: &str = "dev";

fn main() -> anyhow::Result<()> {
    let signing_key = gen_signing_key();
    let jwks = serde_json::to_string(&JwkSet {
        keys: vec![Key::Ed25519(signing_key.jwk.clone())],
    })?;

    let addr = env::var("DEV_AUTH_ADDR").unwrap_or_else(|_| DEFAULT_ADDR.to_owned());
    let listener = TcpListener::bind(&addr).with_context(|| {
        format!("binding {addr}: is the tokens service running? Set DEV_AUTH_ADDR to use another address")
    })?;

    println!("JWKS at http://{addr}/.well-known/jwks.json");
    println!(
        "tokens last {} minutes; more with: curl 'http://{addr}/token?user=<id>'\n",
        ACCESS_TOKEN_LIFETIME.whole_minutes()
    );

    let mut users: Vec<String> = env::args().skip(1).collect();

    if users.is_empty() {
        users = vec!["alice".to_owned(), "bob".to_owned()];
    }

    for user in &users {
        let token = signing_key.sign(&Claims::new(APP_ID, user))?;
        println!("{user}:\n{{\"type\":\"auth\",\"token\":\"{token}\"}}\n");
    }

    for stream in listener.incoming() {
        // one bad request mustn't stop the others
        if let Err(e) = stream
            .context("accepting a request")
            .and_then(|stream| answer(stream, &jwks, &signing_key))
        {
            eprintln!("{e:#}");
        }
    }

    Ok(())
}

/// Answers one HTTP request: the JWKS, a token, or 404.
fn answer(mut stream: TcpStream, jwks: &str, signing_key: &SigningKey) -> anyhow::Result<()> {
    let mut request = [0; 4096];
    let read = stream.read(&mut request).context("reading a request")?;
    let request = String::from_utf8_lossy(request.get(..read).unwrap_or_default());

    // e.g. "GET /token?user=carol HTTP/1.1"
    let target = request
        .lines()
        .next()
        .and_then(|line| line.split_whitespace().nth(1))
        .unwrap_or_default();

    let (path, query) = target.split_once('?').unwrap_or((target, ""));

    let (status, content_type, body) = match path {
        // the node refuses a JWKS without a cache lifetime
        "/.well-known/jwks.json" => ("200 OK", "application/jwk-set+json", jwks.to_owned()),
        "/token" => {
            let user = query
                .split('&')
                .find_map(|pair| pair.strip_prefix("user="))
                .filter(|user| !user.is_empty())
                .unwrap_or("alice");

            let token = signing_key.sign(&Claims::new(APP_ID, user))?;
            println!("issued a token for {user}");

            (
                "200 OK",
                "application/json",
                format!("{{\"type\":\"auth\",\"token\":\"{token}\"}}\n"),
            )
        }
        _ => ("404 Not Found", "text/plain", "not found\n".to_owned()),
    };

    let response = format!(
        "HTTP/1.1 {status}\r\nCache-Control: private, max-age=60\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len(),
    );

    stream
        .write_all(response.as_bytes())
        .context("writing a response")
}
