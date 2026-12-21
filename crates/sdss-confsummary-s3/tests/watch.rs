//! Runs `watch --once` against a mock S3 server.

mod common;

use std::collections::HashMap;
use std::net::TcpListener;
use std::path::Path;
use std::process::Output;
use std::sync::Arc;

use common::{command, mock_s3, temp_dir};
use parquet::basic::Compression;
use parquet::data_type::{ByteArray, ByteArrayType, Int32Type};
use parquet::file::properties::WriterProperties;
use parquet::file::writer::SerializedFileWriter;
use parquet::schema::parser::parse_message_type;

/// Writes a Parquet file like those written by jaeger, with only a few of the columns.
fn write_summary(path: &Path, observatory: &str, configuration_id: i32) {
    let schema = parse_message_type(
        "message schema {
            REQUIRED INT32 positionerId;
            OPTIONAL BYTE_ARRAY observatory (STRING);
            OPTIONAL INT32 configuration_id;
        }",
    )
    .unwrap();
    let properties = WriterProperties::builder()
        .set_compression(Compression::ZSTD(Default::default()))
        .build();
    let file = std::fs::File::create(path).unwrap();
    let mut writer =
        SerializedFileWriter::new(file, Arc::new(schema), Arc::new(properties)).unwrap();
    let mut row_group = writer.next_row_group().unwrap();
    let mut column = row_group.next_column().unwrap().unwrap();
    column
        .typed::<Int32Type>()
        .write_batch(&[1, 2], None, None)
        .unwrap();
    column.close().unwrap();
    let mut column = row_group.next_column().unwrap().unwrap();
    column
        .typed::<ByteArrayType>()
        .write_batch(
            &[ByteArray::from(observatory)],
            Some(&[1, 0]),
            None,
        )
        .unwrap();
    column.close().unwrap();
    let mut column = row_group.next_column().unwrap().unwrap();
    column
        .typed::<Int32Type>()
        .write_batch(&[configuration_id; 2], Some(&[1, 1]), None)
        .unwrap();
    column.close().unwrap();
    row_group.close().unwrap();
    writer.close().unwrap();
}

fn run(directory: &Path, endpoint: &str) -> Output {
    command()
        .arg("watch")
        .args(["--bucket", "s3://test-bucket/sdsscore/", "--path-style"])
        .args(["--min-age", "0", "--once", "--timeout", "10"])
        .arg("--directory")
        .arg(directory)
        .arg("--endpoint-url")
        .arg(endpoint)
        .env("AWS_ACCESS_KEY_ID", "test-key")
        .env("AWS_SECRET_ACCESS_KEY", "test-secret")
        .output()
        .unwrap()
}

#[test]
fn moves_files() {
    let (endpoint, objects) = mock_s3();
    let dir = temp_dir("moves");
    write_summary(
        &dir.join("confSummary-12345.parquet"),
        "APO",
        12345,
    );
    write_summary(
        &dir.join("confSummaryF-10029123.parquet"),
        "LCO",
        10029123,
    );
    // Files that are not confSummary Parquet files are ignored.
    std::fs::write(dir.join(".confSummary-1.parquet.tmp"), b"partial").unwrap();
    std::fs::write(dir.join("confSummary-1.par"), b"yanny").unwrap();
    let expected = HashMap::from([
        (
            "test-bucket/sdsscore/summary_files/apo/012XXX/0123XX/confSummary-12345.parquet",
            std::fs::read(dir.join("confSummary-12345.parquet")).unwrap(),
        ),
        (
            "test-bucket/sdsscore/summary_files/lco/10029XXX/100291XX/confSummaryF-10029123.parquet",
            std::fs::read(dir.join("confSummaryF-10029123.parquet")).unwrap(),
        ),
    ]);

    let output = run(&dir, &endpoint);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success(), "{stderr}");

    let objects = objects.lock().unwrap();
    assert_eq!(objects.len(), 2, "{:?}", objects.keys());
    for (key, data) in expected {
        assert_eq!(
            objects.get(key).map(|o| &o.data),
            Some(&data),
            "{key}"
        );
    }
    let mut left: Vec<_> = std::fs::read_dir(&dir)
        .unwrap()
        .map(|entry| entry.unwrap().file_name().into_string().unwrap())
        .collect();
    left.sort();
    assert_eq!(
        left,
        [".confSummary-1.parquet.tmp", "confSummary-1.par"]
    );
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn keeps_invalid_files() {
    let (endpoint, objects) = mock_s3();
    let dir = temp_dir("invalid");
    std::fs::write(dir.join("confSummary-1.parquet"), b"not parquet").unwrap();
    // The configuration ID in the name does not match the one in the file.
    write_summary(&dir.join("confSummary-2.parquet"), "APO", 3);
    write_summary(&dir.join("confSummary-4.parquet"), "APO", 4);

    let output = run(&dir, &endpoint);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(!output.status.success());
    assert!(stderr.contains("2 file(s) failed"), "{stderr}");
    assert!(
        stderr.contains("not a valid Parquet file"),
        "{stderr}"
    );
    assert!(stderr.contains("does not match"), "{stderr}");

    // The valid file is still moved.
    assert_eq!(
        objects.lock().unwrap().keys().collect::<Vec<_>>(),
        ["test-bucket/sdsscore/summary_files/apo/000XXX/0000XX/confSummary-4.parquet"]
    );
    assert!(dir.join("confSummary-1.parquet").exists());
    assert!(dir.join("confSummary-2.parquet").exists());
    assert!(!dir.join("confSummary-4.parquet").exists());
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn keeps_files_if_upload_fails() {
    // Nothing listens on this port once the listener is dropped.
    let endpoint = {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        format!("http://{}", listener.local_addr().unwrap())
    };
    let dir = temp_dir("unreachable");
    write_summary(&dir.join("confSummary-5.parquet"), "LCO", 5);

    let output = run(&dir, &endpoint);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(!output.status.success());
    assert!(stderr.contains("upload failed"), "{stderr}");
    assert!(dir.join("confSummary-5.parquet").exists());
    std::fs::remove_dir_all(&dir).unwrap();
}
