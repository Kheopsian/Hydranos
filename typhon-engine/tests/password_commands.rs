//! `hash-password` and `reset-password` take the password on standard input,
//! so it need not be on a command line that `ps` shows.

use std::io::Write;
use std::process::{Command, Stdio};

const PASSWORD: &str = "correct horse battery ";

/// Runs the daemon with `args`, typing the password, and returns what it said.
fn run(args: &[&str]) -> String {
    let mut child = Command::new(env!("CARGO_BIN_EXE_hydranos"))
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    writeln!(child.stdin.take().unwrap(), "{PASSWORD}\r").unwrap();
    let out = child.wait_with_output().unwrap();
    assert!(
        out.status.success(),
        "{args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8(out.stdout).unwrap()
}

#[test]
fn hash_password_reads_standard_input() {
    for args in [&["hash-password", "-"][..], &["hash-password"]] {
        let hash = run(args);
        assert!(
            bcrypt::verify(PASSWORD, hash.trim()).unwrap(),
            "{args:?}: {hash}"
        );
    }
}

#[test]
fn reset_password_reads_standard_input_and_writes_the_config_named() {
    let dir = std::env::temp_dir().join(format!("hydranos-reset-pw-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let config = dir.join("default.toml");
    let path = config.to_str().unwrap();
    for args in [
        &["reset-password", "-", path][..],
        &["reset-password", "--config", path],
    ] {
        std::fs::write(&config, include_str!("../../configs/default.toml")).unwrap();
        run(args);
        let written: toml::Value =
            toml::from_str(&std::fs::read_to_string(&config).unwrap()).unwrap();
        let hash = written["auth"]["password_hash"].as_str().unwrap();
        assert!(bcrypt::verify(PASSWORD, hash).unwrap(), "{args:?}");
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// Runs the daemon with `args` and `input` on standard input; returns the exit
/// status and what it said on standard error.
fn run_failing(args: &[&str], input: &str) -> (bool, String) {
    let mut child = Command::new(env!("CARGO_BIN_EXE_hydranos"))
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(input.as_bytes())
        .unwrap();
    let out = child.wait_with_output().unwrap();
    (
        out.status.success(),
        String::from_utf8_lossy(&out.stderr).into_owned(),
    )
}

#[test]
fn reset_password_refuses_a_lone_config_path_and_leaves_the_file_alone() {
    let dir = std::env::temp_dir().join(format!("hydranos-reset-pw-path-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let config = dir.join("default.toml");
    let original = include_str!("../../configs/default.toml");
    std::fs::write(&config, original).unwrap();
    let (ok, err) = run_failing(&["reset-password", config.to_str().unwrap()], PASSWORD);
    assert!(!ok);
    assert!(err.contains("looks like a config path"), "{err}");
    assert_eq!(std::fs::read_to_string(&config).unwrap(), original);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn an_empty_standard_input_says_no_password_was_received() {
    let (ok, err) = run_failing(&["hash-password", "-"], "");
    assert!(!ok);
    assert!(err.contains("no password was received"), "{err}");
}

#[test]
fn a_slash_in_a_password_is_no_reason_to_refuse_it() {
    // base64 has slashes; nothing here names a file.
    let pw = "ab/cd+efgh/ijkl==";
    let out = Command::new(env!("CARGO_BIN_EXE_hydranos"))
        .args(["hash-password", pw])
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let hash = String::from_utf8(out.stdout).unwrap();
    assert!(bcrypt::verify(pw, hash.trim()).unwrap());

    let dir = std::env::temp_dir().join(format!("hydranos-reset-pw-slash-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let config = dir.join("default.toml");
    std::fs::write(&config, include_str!("../../configs/default.toml")).unwrap();
    let out = Command::new(env!("CARGO_BIN_EXE_hydranos"))
        .args(["reset-password", pw, config.to_str().unwrap()])
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let written: toml::Value = toml::from_str(&std::fs::read_to_string(&config).unwrap()).unwrap();
    assert!(bcrypt::verify(pw, written["auth"]["password_hash"].as_str().unwrap()).unwrap());
    let _ = std::fs::remove_dir_all(&dir);
}
