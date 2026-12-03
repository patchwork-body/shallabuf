#![allow(clippy::unwrap_used, clippy::expect_used)]

#[path = "helpers/jwks.rs"]
mod jwks;
#[path = "helpers/nats.rs"]
mod nats;
#[path = "helpers/redis.rs"]
mod redis;

use std::{
    io::{BufRead, BufReader},
    net::TcpListener,
    process::{Child, Command, Output, Stdio},
    sync::mpsc,
    time::{Duration, Instant},
};

use jwks::serve_jwks_once;
use nats::TestNats;
use redis::TestRedis;
use testkit::jwks::gen_signing_key;

fn node_command(overrides: &[(&str, &str)]) -> Command {
    let jwks_url = serve_jwks_once(&gen_signing_key().jwk);
    let mut command = Command::new(env!("CARGO_BIN_EXE_realtime"));

    command
        .current_dir(std::env::temp_dir())
        .env_clear()
        .envs(testkit::test_env!())
        // short, so a node that can't connect exits quickly
        .env("NATS_CONNECT_TIMEOUT_SECS", "1")
        .env("REDIS_CONNECT_TIMEOUT_SECS", "1")
        .env("AUTH_JWKS_URL", jwks_url)
        .envs(overrides.iter().copied());

    command
}

/// A running node, killed if the test ends before it exits, so a failing test can't leave it behind.
struct KillOnDrop(Child);

impl Drop for KillOnDrop {
    fn drop(&mut self) {
        // already exited, the usual case: nothing to kill
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn assert_exits_logging(output: &Output, error: &str) {
    let stdout = String::from_utf8_lossy(&output.stdout);

    assert_eq!(output.status.code(), Some(1), "stdout:\n{stdout}");
    assert!(
        stdout
            .lines()
            .any(|line| line.contains("ERROR") && line.contains(&format!("exiting: {error}"))),
        "fatal error missing from the log:\n{stdout}"
    );
}

#[tokio::test]
async fn fatal_error_is_logged_before_exit() {
    let nats = TestNats::start().await;
    let redis = TestRedis::start().await;
    let taken = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = taken.local_addr().unwrap().port();

    // blocks the runtime until the node exits: nothing else runs on it meanwhile
    let output = node_command(&[
        ("SERVER_PORT", &port.to_string()),
        ("NATS_URL", &nats.url),
        ("REDIS_URL", &redis.url),
    ])
    .output()
    .unwrap();

    assert_exits_logging(&output, &format!("binding port {port}"));
}

#[test]
fn unreachable_nats_is_fatal_at_startup() {
    // held for the whole test, so no other test's NATS can be given this port,
    // and it never sends NATS's greeting, so every connect attempt times out
    let silent = TcpListener::bind("127.0.0.1:0").unwrap();
    let nats_port = silent.local_addr().unwrap().port();
    let output = node_command(&[("NATS_URL", &format!("nats://127.0.0.1:{nats_port}"))])
        .output()
        .unwrap();

    assert_exits_logging(&output, "no connection to NATS within the connect timeout");
}

#[tokio::test]
async fn unreachable_redis_is_fatal_at_startup() {
    let nats = TestNats::start().await;
    // held for the whole test, so no other test's Redis can be given this port,
    // and it never answers, so every connect attempt times out
    let silent = TcpListener::bind("127.0.0.1:0").unwrap();
    let redis_port = silent.local_addr().unwrap().port();
    // blocks the runtime until the node exits: nothing else runs on it meanwhile
    let output = node_command(&[
        ("NATS_URL", &nats.url),
        ("REDIS_URL", &format!("redis://127.0.0.1:{redis_port}")),
    ])
    .output()
    .unwrap();

    assert_exits_logging(&output, "no connection to Redis within the connect timeout");
}

#[test]
fn failing_nats_is_fatal_once_the_connect_timeout_passes() {
    // closes every connection as soon as it's made, so each attempt fails at once;
    // held for the whole test, so no other test's NATS can be given this port
    let hanging_up = TcpListener::bind("127.0.0.1:0").unwrap();
    let nats_port = hanging_up.local_addr().unwrap().port();

    std::thread::spawn(move || {
        for connection in hanging_up.incoming() {
            drop(connection);
        }
    });

    let started = Instant::now();
    let output = node_command(&[
        ("NATS_URL", &format!("nats://127.0.0.1:{nats_port}")),
        ("NATS_CONNECT_TIMEOUT_SECS", "2"),
    ])
    .output()
    .unwrap();
    let elapsed = started.elapsed();

    assert_exits_logging(
        &output,
        "no connection to NATS within the connect timeout, last error: Some",
    );

    // each failed attempt is reported as an error, and none of them may push the deadline back:
    // with the client's growing delays between attempts, that would take about 4s
    assert!(elapsed < Duration::from_secs(3), "exited after {elapsed:?}");
}

#[tokio::test]
async fn losing_nats_is_fatal_once_the_grace_period_passes() {
    let nats = TestNats::start().await;
    let redis = TestRedis::start().await;
    let mut node = KillOnDrop(
        node_command(&[
            ("NATS_URL", &nats.url),
            ("REDIS_URL", &redis.url),
            ("NATS_GRACE_PERIOD_SECS", "2"),
        ])
        .stdout(Stdio::piped())
        .spawn()
        .unwrap(),
    );

    // the node's log, line by line, as it's written
    let stdout = node.0.stdout.take().unwrap();
    let (lines_tx, lines) = mpsc::channel();

    let reader = std::thread::spawn(move || {
        for line in BufReader::new(stdout).lines().map_while(Result::ok) {
            let _ = lines_tx.send(line);
        }
    });

    let mut log = Vec::new();

    // these waits block the runtime: nothing else runs on it meanwhile
    loop {
        let line = lines
            .recv_timeout(Duration::from_secs(30))
            .expect("the node never started listening");
        let listening = line.contains("listening...");

        log.push(line);

        if listening {
            break;
        }
    }

    let removed_at = Instant::now();
    nats.remove().await;

    // a node that never exits fails the test instead of hanging it, and is killed on the way out
    let deadline = Instant::now() + Duration::from_secs(30);

    let status = loop {
        if let Some(status) = node.0.try_wait().unwrap() {
            break status;
        }

        assert!(
            Instant::now() <= deadline,
            "the node was still running after 30s"
        );

        std::thread::sleep(Duration::from_millis(20));
    };
    let elapsed = removed_at.elapsed();

    reader.join().unwrap();
    log.extend(lines.try_iter());

    let output = Output {
        status,
        stdout: log.join("\n").into_bytes(),
        stderr: Vec::new(),
    };

    assert_exits_logging(&output, "NATS unreachable for longer than the grace period");
    assert!(
        elapsed >= Duration::from_secs(2),
        "exited {elapsed:?} after NATS went away, within the grace period"
    );
}
