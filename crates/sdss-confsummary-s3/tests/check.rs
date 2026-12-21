//! Runs `check` against a mock S3 server.

mod common;

use std::process::Output;

use common::{command, mock_s3};

/// Runs `check` with the access key given in the command line and the secret key in
/// the environment variable of the tool.
fn run_check(endpoint: &str, access_key: &str) -> Output {
    command()
        .arg("check")
        .args(["--bucket", "s3://test-bucket/sdsscore", "--path-style"])
        .args(["--timeout", "10", "--access-key", access_key])
        .arg("--endpoint-url")
        .arg(endpoint)
        .env("SDSS_CONFSUMMARY_S3_SECRET_KEY", "test-secret")
        .output()
        .unwrap()
}

const CHECK_KEY: &str = "test-bucket/sdsscore/.sdss-confsummary-s3-check";

#[test]
fn check() {
    let (endpoint, objects) = mock_s3();
    let output = run_check(&endpoint, "test-key");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success(), "{stderr}");
    assert!(
        stderr.contains("Uploaded and verified"),
        "{stderr}"
    );
    assert!(
        stderr.contains("is reachable and writable"),
        "{stderr}"
    );
    assert!(objects.lock().unwrap().is_empty());
}

#[test]
fn check_without_delete_permission() {
    let (endpoint, objects) = mock_s3();
    let output = run_check(&endpoint, "no-delete-key");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success(), "{stderr}");
    assert!(stderr.contains("AccessDenied"), "{stderr}");
    assert!(stderr.contains("left in the bucket"), "{stderr}");
    assert!(objects.lock().unwrap().contains_key(CHECK_KEY));
}

#[test]
fn check_fails_without_write_permission() {
    let (endpoint, objects) = mock_s3();
    let output = run_check(&endpoint, "wrong-key");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(!output.status.success());
    assert!(stderr.contains("upload failed"), "{stderr}");
    assert!(stderr.contains("403"), "{stderr}");
    assert!(objects.lock().unwrap().is_empty());
}
