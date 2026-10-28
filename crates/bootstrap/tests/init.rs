#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::{
    env, panic,
    process::{Command, Output},
};

use bootstrap::init;

/// Tells `child` what to do; `child` does nothing when it's unset.
const CHILD: &str = "BOOTSTRAP_INIT_CHILD";

/// Runs `child` in a new process of this test binary, doing `what`.
fn run_child(what: &str, rust_log: Option<&str>) -> Output {
    let mut command = Command::new(env::current_exe().unwrap());
    command
        .args(["child", "--exact", "--nocapture"])
        .env(CHILD, what)
        .env_remove("RUST_LOG");

    if let Some(rust_log) = rust_log {
        command.env("RUST_LOG", rust_log);
    }

    command.output().unwrap()
}

fn assert_succeeded(output: &Output) {
    assert!(
        output.status.success(),
        "child failed with {}\nstdout:\n{}\nstderr:\n{}",
        output.status,
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr),
    );
}

#[test]
fn child() {
    let Ok(what) = env::var(CHILD) else {
        return;
    };

    match what.as_str() {
        "twice" => {
            let _guard = init().unwrap();

            assert_eq!(init().unwrap_err().to_string(), "logger setup failed");
        }
        "invalid-rust-log" => {
            assert_eq!(init().unwrap_err().to_string(), "invalid RUST_LOG");
        }
        "panic" => {
            let guard = init().unwrap();

            panic::catch_unwind(|| panic!("boom after init")).unwrap_err();

            // flushes the log writer
            drop(guard);
        }
        other => panic!("unknown child {other:?}"),
    }
}

#[test]
fn fails_when_called_twice() {
    assert_succeeded(&run_child("twice", None));
}

#[test]
fn fails_on_invalid_rust_log() {
    assert_succeeded(&run_child("invalid-rust-log", Some("foo=notalevel")));
}

#[test]
fn logs_panics_after_init() {
    let output = run_child("panic", None);
    assert_succeeded(&output);

    let stdout = String::from_utf8_lossy(&output.stdout);

    assert!(
        stdout.contains("ERROR"),
        "not logged as an error:\n{stdout}"
    );
    assert!(
        stdout.contains("panicked: boom after init"),
        "panic not logged:\n{stdout}"
    );
}
