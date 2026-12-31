//! Runs `sync` against a mock S3 server.

mod common;

use std::path::Path;
use std::process::Output;
use std::time::SystemTime;

use common::{MockObject, Objects, command, list_files, mock_s3, temp_dir};

fn run(directory: &Path, endpoint: &str, access_key: &str, jobs: &str) -> Output {
    command()
        .arg("sync")
        .args(["--bucket", "s3://test-bucket/sdsscore", "--path-style"])
        .args(["--timeout", "10", "--jobs", jobs])
        .arg("--directory")
        .arg(directory)
        .arg("--endpoint-url")
        .arg(endpoint)
        .env("AWS_ACCESS_KEY_ID", access_key)
        .env("AWS_SECRET_ACCESS_KEY", "test-secret")
        .output()
        .unwrap()
}

fn insert(objects: &Objects, key: &str, data: &[u8], last_modified: &str) {
    objects.lock().unwrap().insert(
        format!("test-bucket/{key}"),
        MockObject::new(data, last_modified),
    );
}

fn modified(path: &Path) -> jiff::Timestamp {
    let modified = std::fs::metadata(path).unwrap().modified().unwrap();
    jiff::Timestamp::try_from(modified).unwrap()
}

const SUMMARY: &str = "summary_files/apo/012XXX/0123XX/confSummary-12345.parquet";

#[test]
fn syncs_objects() {
    let (endpoint, objects) = mock_s3();
    insert(
        &objects,
        &format!("sdsscore/{SUMMARY}"),
        b"summary 12345",
        "2026-12-01T10:00:00.250Z",
    );
    insert(
        &objects,
        "sdsscore/summary_files/lco/10029XXX/100291XX/confSummaryF-10029123.parquet",
        b"summary 10029123",
        "2026-12-02T11:00:00Z",
    );
    insert(
        &objects,
        "sdsscore/a & <b>.txt",
        b"escaped",
        "2026-12-03T12:00:00Z",
    );
    insert(
        &objects,
        "sdsscore/empty.txt",
        b"",
        "2026-12-03T12:00:00Z",
    );
    // Skipped: a directory marker, the object written by `check`, and objects outside
    // the prefix.
    insert(
        &objects,
        "sdsscore/marker/",
        b"",
        "2026-12-03T12:00:00Z",
    );
    insert(
        &objects,
        "sdsscore/.sdss-confsummary-s3-check",
        b"check",
        "2026-12-03T12:00:00Z",
    );
    insert(
        &objects,
        "sdsscore2/other.txt",
        b"other",
        "2026-12-03T12:00:00Z",
    );
    insert(
        &objects,
        "other/sdsscore/x",
        b"other",
        "2026-12-03T12:00:00Z",
    );

    let dir = temp_dir("sync");
    let output = run(&dir, &endpoint, "test-key", "3");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success(), "{stderr}");
    assert!(
        stderr.contains("4 object(s) downloaded, 0 up to date"),
        "{stderr}"
    );
    assert_eq!(
        list_files(&dir),
        [
            "a & <b>.txt",
            "empty.txt",
            "summary_files/apo/012XXX/0123XX/confSummary-12345.parquet",
            "summary_files/lco/10029XXX/100291XX/confSummaryF-10029123.parquet",
        ]
    );
    let summary = dir.join(SUMMARY);
    assert_eq!(std::fs::read(&summary).unwrap(), b"summary 12345");
    assert_eq!(
        std::fs::read(dir.join("a & <b>.txt")).unwrap(),
        b"escaped"
    );
    assert_eq!(
        modified(&summary),
        "2026-12-01T10:00:00.250Z".parse().unwrap()
    );

    // Nothing has changed.
    let output = run(&dir, &endpoint, "test-key", "3");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success(), "{stderr}");
    assert!(
        stderr.contains("0 object(s) downloaded, 4 up to date"),
        "{stderr}"
    );

    // A file with the size and modification time of the object is not downloaded,
    // even with other contents, and the modification time is compared to the second.
    let file = std::fs::OpenOptions::new()
        .write(true)
        .open(&summary)
        .unwrap();
    std::io::Write::write_all(&mut &file, b"SUMMARY 12345").unwrap();
    let time: jiff::Timestamp = "2026-12-01T10:00:00.900Z".parse().unwrap();
    file.set_modified(SystemTime::try_from(time).unwrap())
        .unwrap();
    drop(file);
    let output = run(&dir, &endpoint, "test-key", "1");
    assert!(output.status.success());
    assert_eq!(std::fs::read(&summary).unwrap(), b"SUMMARY 12345");

    // It is downloaded if the object is modified,
    insert(
        &objects,
        &format!("sdsscore/{SUMMARY}"),
        b"summary 12345",
        "2026-12-05T10:00:00Z",
    );
    let output = run(&dir, &endpoint, "test-key", "1");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success(), "{stderr}");
    assert!(
        stderr.contains("1 object(s) downloaded, 3 up to date"),
        "{stderr}"
    );
    assert_eq!(std::fs::read(&summary).unwrap(), b"summary 12345");
    assert_eq!(
        modified(&summary),
        "2026-12-05T10:00:00Z".parse().unwrap()
    );

    // or if the modification time of the file changes, even to a later one.
    let file = std::fs::File::open(&summary).unwrap();
    file.set_modified(SystemTime::now()).unwrap();
    drop(file);
    std::fs::write(dir.join("summary_files/local.txt"), b"local").unwrap();
    let output = run(&dir, &endpoint, "test-key", "1");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success(), "{stderr}");
    assert!(
        stderr.contains("1 object(s) downloaded, 3 up to date"),
        "{stderr}"
    );
    assert_eq!(
        modified(&summary),
        "2026-12-05T10:00:00Z".parse().unwrap()
    );
    // Files that are not in the bucket are kept.
    assert!(dir.join("summary_files/local.txt").exists());

    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn reports_failures() {
    let (endpoint, objects) = mock_s3();
    insert(
        &objects,
        "sdsscore/good.txt",
        b"good",
        "2026-12-01T10:00:00Z",
    );
    // Sent with a byte changed, so it does not match its ETag.
    insert(
        &objects,
        "sdsscore/dir/corrupt.txt",
        b"corrupt",
        "2026-12-01T10:00:00Z",
    );
    // Would be written outside the directory.
    insert(
        &objects,
        "sdsscore/../escaped.txt",
        b"escaped",
        "2026-12-01T10:00:00Z",
    );

    let parent = temp_dir("sync-failures");
    let dir = parent.join("sdsscore");
    let output = run(&dir, &endpoint, "test-key", "8");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(!output.status.success());
    assert!(
        stderr.contains("2 object(s) failed; 1 downloaded"),
        "{stderr}"
    );
    assert!(
        stderr.contains("is not the ETag of the object"),
        "{stderr}"
    );
    assert!(
        stderr.contains("the key cannot be copied to a local path"),
        "{stderr}"
    );
    // The good object is still downloaded, and no temporary file is left.
    assert_eq!(list_files(&parent), ["sdsscore/good.txt"]);
    std::fs::remove_dir_all(&parent).unwrap();
}

#[test]
fn fails_if_listing_fails() {
    let (endpoint, objects) = mock_s3();
    insert(
        &objects,
        "sdsscore/good.txt",
        b"good",
        "2026-12-01T10:00:00Z",
    );
    let dir = temp_dir("sync-forbidden");
    let output = run(&dir, &endpoint, "wrong-key", "8");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(!output.status.success());
    assert!(stderr.contains("403"), "{stderr}");
    assert!(list_files(&dir).is_empty());
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn downloads_while_listing() {
    let (endpoint, objects) = mock_s3();
    // The mock server lists two objects per page, and does not send the second page until
    // an object of the first one is downloaded.
    for name in ["streamed-1", "streamed-2", "streamed-3"] {
        insert(
            &objects,
            &format!("sdsscore/{name}"),
            b"data",
            "2026-12-01T10:00:00Z",
        );
    }
    let dir = temp_dir("sync-streamed");
    let output = run(&dir, &endpoint, "test-key", "1");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success(), "{stderr}");
    assert_eq!(
        list_files(&dir),
        ["streamed-1", "streamed-2", "streamed-3"]
    );
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn fails_if_listing_fails_midway() {
    let (endpoint, objects) = mock_s3();
    for name in ["unlistable-1", "unlistable-2", "unlistable-3"] {
        insert(
            &objects,
            &format!("sdsscore/{name}"),
            b"data",
            "2026-12-01T10:00:00Z",
        );
    }
    let dir = temp_dir("sync-unlistable");
    let output = run(&dir, &endpoint, "test-key", "2");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(!output.status.success());
    assert!(stderr.contains("failed to list"), "{stderr}");
    assert!(stderr.contains("2 downloaded"), "{stderr}");
    // The objects already listed are still downloaded.
    assert_eq!(list_files(&dir), ["unlistable-1", "unlistable-2"]);
    std::fs::remove_dir_all(&dir).unwrap();
}
