use std::{
    io::{Read, Write},
    net::TcpListener,
    thread,
};

use jose::jwk::{Jwk, JwkSet, Key};

/// Serves one JWKS response with `jwk` on a random local port, and returns its URL.
pub(crate) fn serve_jwks_once(jwk: &Jwk) -> String {
    let body = serde_json::to_string(&JwkSet {
        keys: vec![Key::Ed25519(jwk.clone())],
    })
    .unwrap();

    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!(
        "http://{}/.well-known/jwks.json",
        listener.local_addr().unwrap()
    );

    thread::spawn(move || {
        let (mut socket, _) = listener.accept().unwrap();
        let mut request = [0; 4096];
        let _ = socket.read(&mut request).unwrap();

        let response = format!(
            "HTTP/1.1 200 OK\r\nCache-Control: private, max-age=60\r\nContent-Type: application/jwk-set+json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len(),
        );
        socket.write_all(response.as_bytes()).unwrap();
    });

    url
}
