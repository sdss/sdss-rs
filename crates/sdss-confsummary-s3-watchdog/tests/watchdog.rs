//! Runs the watchdog with `--once` against a mock S3 server.

use std::collections::HashMap;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use md5::{Digest, Md5};
use parquet::basic::Compression;
use parquet::data_type::{ByteArray, ByteArrayType, Int32Type};
use parquet::file::properties::WriterProperties;
use parquet::file::writer::SerializedFileWriter;
use parquet::schema::parser::parse_message_type;
use sha2::Sha256;

type Objects = Arc<Mutex<HashMap<String, Vec<u8>>>>;

/// A mock S3 server that stores the objects in memory. Like S3, it rejects uploads whose
/// body does not match `Content-MD5` or `x-amz-content-sha256`. Signatures are not
/// checked (the signing is tested against the AWS examples in the unit tests), but the
/// access key must be `test-key`, or `no-delete-key`, which cannot delete objects.
fn mock_s3() -> (String, Objects) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let endpoint = format!("http://{}", listener.local_addr().unwrap());
    let objects = Objects::default();
    let shared = objects.clone();
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let objects = shared.clone();
            std::thread::spawn(move || handle(stream.unwrap(), &objects));
        }
    });
    (endpoint, objects)
}

fn handle(stream: TcpStream, objects: &Objects) {
    let mut reader = BufReader::new(stream.try_clone().unwrap());
    let mut stream = stream;
    loop {
        let mut line = String::new();
        if reader.read_line(&mut line).unwrap_or(0) == 0 {
            return;
        }
        let mut parts = line.split_whitespace();
        let (method, path) = (
            parts.next().unwrap().to_owned(),
            parts.next().unwrap().to_owned(),
        );
        let mut headers = HashMap::new();
        loop {
            let mut line = String::new();
            reader.read_line(&mut line).unwrap();
            let line = line.trim_end();
            if line.is_empty() {
                break;
            }
            let (name, value) = line.split_once(':').unwrap();
            headers.insert(name.to_ascii_lowercase(), value.trim().to_owned());
        }
        let length: usize = headers
            .get("content-length")
            .map_or(0, |v| v.parse().unwrap());
        let mut body = vec![0; length];
        reader.read_exact(&mut body).unwrap();

        let key = path.trim_start_matches('/').to_owned();
        let authorization = headers.get("authorization").map_or("", String::as_str);
        let can_delete = authorization.starts_with("AWS4-HMAC-SHA256 Credential=test-key/");
        let signed =
            can_delete || authorization.starts_with("AWS4-HMAC-SHA256 Credential=no-delete-key/");
        let response = match method.as_str() {
            _ if !signed => "HTTP/1.1 403 Forbidden\r\nContent-Length: 0\r\n\r\n".to_owned(),
            "PUT" => {
                let md5 = Md5::digest(&body);
                let sha256 = hex(&Sha256::digest(&body));
                if headers.get("content-md5") != Some(&base64(&md5))
                    || headers.get("x-amz-content-sha256") != Some(&sha256)
                {
                    let error = "<Error><Code>BadDigest</Code></Error>";
                    format!(
                        "HTTP/1.1 400 Bad Request\r\nContent-Length: {}\r\n\r\n{error}",
                        error.len()
                    )
                } else {
                    objects.lock().unwrap().insert(key, body);
                    format!(
                        "HTTP/1.1 200 OK\r\nETag: \"{}\"\r\nContent-Length: 0\r\n\r\n",
                        hex(&md5)
                    )
                }
            }
            "HEAD" => match objects.lock().unwrap().get(&key) {
                Some(object) => format!(
                    "HTTP/1.1 200 OK\r\nETag: \"{}\"\r\nContent-Length: {}\r\n\r\n",
                    hex(&Md5::digest(object)),
                    object.len()
                ),
                None => "HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\n\r\n".to_owned(),
            },
            "DELETE" if !can_delete => {
                let error =
                    "<Error><Code>AccessDenied</Code><Message>Access Denied</Message></Error>";
                format!(
                    "HTTP/1.1 403 Forbidden\r\nContent-Length: {}\r\n\r\n{error}",
                    error.len()
                )
            }
            "DELETE" => {
                objects.lock().unwrap().remove(&key);
                "HTTP/1.1 204 No Content\r\n\r\n".to_owned()
            }
            _ => "HTTP/1.1 405 Method Not Allowed\r\nContent-Length: 0\r\n\r\n".to_owned(),
        };
        stream.write_all(response.as_bytes()).unwrap();
    }
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

fn base64(bytes: &[u8]) -> String {
    const ALPHABET: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::new();
    for chunk in bytes.chunks(3) {
        let n = (u32::from(chunk[0]) << 16)
            | (u32::from(*chunk.get(1).unwrap_or(&0)) << 8)
            | u32::from(*chunk.get(2).unwrap_or(&0));
        for i in 0..4 {
            out.push(if i <= chunk.len() {
                ALPHABET[(n >> (18 - 6 * i) & 63) as usize] as char
            } else {
                '='
            });
        }
    }
    out
}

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

/// A new empty directory.
fn temp_dir(name: &str) -> PathBuf {
    static COUNTER: AtomicUsize = AtomicUsize::new(0);
    let dir = std::env::temp_dir().join(format!(
        "sdss-confsummary-s3-watchdog-{name}-{}-{}",
        std::process::id(),
        COUNTER.fetch_add(1, Ordering::SeqCst)
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn run(directory: &Path, endpoint: &str) -> Output {
    Command::new(env!("CARGO_BIN_EXE_sdss-confsummary-s3-watchdog"))
        .args(["--bucket", "s3://test-bucket/sdsscore/", "--path-style"])
        .args(["--min-age", "0", "--once", "--timeout", "10"])
        .arg("--directory")
        .arg(directory)
        .arg("--endpoint-url")
        .arg(endpoint)
        .env("AWS_ACCESS_KEY_ID", "test-key")
        .env("AWS_SECRET_ACCESS_KEY", "test-secret")
        .env_remove("AWS_SESSION_TOKEN")
        .env_remove("AWS_REGION")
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
        assert_eq!(objects.get(key), Some(&data), "{key}");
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

/// Runs `--check` with the credentials given in the command line and the environment
/// variables of the watchdog.
fn run_check(endpoint: &str, access_key: &str) -> Output {
    Command::new(env!("CARGO_BIN_EXE_sdss-confsummary-s3-watchdog"))
        .args([
            "--bucket",
            "s3://test-bucket/sdsscore",
            "--path-style",
            "--check",
        ])
        .args(["--timeout", "10", "--access-key", access_key])
        .arg("--endpoint-url")
        .arg(endpoint)
        .env(
            "SDSS_CONFSUMMARY_S3_WATCHDOG_SECRET_KEY",
            "test-secret",
        )
        .env_remove("SDSS_CONFSUMMARY_S3_WATCHDOG_DIRECTORY")
        .env_remove("AWS_ACCESS_KEY_ID")
        .env_remove("AWS_SECRET_ACCESS_KEY")
        .env_remove("AWS_SESSION_TOKEN")
        .env_remove("AWS_REGION")
        .output()
        .unwrap()
}

const CHECK_KEY: &str = "test-bucket/sdsscore/.sdss-confsummary-s3-watchdog-check";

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
