//! A mock S3 server and helpers shared by the integration tests.

#![allow(dead_code)]

use std::collections::{BTreeMap, HashMap};
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use md5::{Digest, Md5};
use sha2::Sha256;

/// An object stored by the mock server.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MockObject {
    pub data: Vec<u8>,
    pub last_modified: jiff::Timestamp,
}

impl MockObject {
    pub fn new(data: &[u8], last_modified: &str) -> Self {
        Self {
            data: data.to_vec(),
            last_modified: last_modified.parse().unwrap(),
        }
    }
}

/// The objects of the mock server, by `<bucket>/<key>`.
pub type Objects = Arc<Mutex<BTreeMap<String, MockObject>>>;

/// Number of objects listed per page, small to test the pagination.
const PAGE_SIZE: usize = 2;

/// A mock S3 server that stores the objects in memory. Like S3, it rejects uploads whose
/// body does not match `Content-MD5` or `x-amz-content-sha256`. Signatures are not
/// checked (the signing is tested against the AWS examples in the unit tests), but the
/// access key must be `test-key`, or `no-delete-key`, which cannot delete objects.
/// Objects whose key contains `corrupt` are sent with a byte changed. It expects
/// path-style requests. Uploads whose key contains `concurrent` fail unless two of them
/// are received at the same time. After a key that contains `streamed`, the next page of a
/// listing is only sent once an object with `streamed` in its key is downloaded, and after
/// one that contains `unlistable` it fails.
pub fn mock_s3() -> (String, Objects) {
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
        let (method, target) = (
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

        let (path, query) = target.split_once('?').unwrap_or((&target, ""));
        let key = percent_decode(path.trim_start_matches('/'));
        let query: HashMap<String, String> = query
            .split('&')
            .filter(|pair| !pair.is_empty())
            .map(|pair| {
                let (name, value) = pair.split_once('=').unwrap_or((pair, ""));
                (percent_decode(name), percent_decode(value))
            })
            .collect();
        let authorization = headers.get("authorization").map_or("", String::as_str);
        let can_delete = authorization.starts_with("AWS4-HMAC-SHA256 Credential=test-key/");
        let signed =
            can_delete || authorization.starts_with("AWS4-HMAC-SHA256 Credential=no-delete-key/");
        let response = match method.as_str() {
            _ if !signed => "HTTP/1.1 403 Forbidden\r\nContent-Length: 0\r\n\r\n"
                .as_bytes()
                .to_vec(),
            "PUT" => {
                let md5 = Md5::digest(&body);
                let sha256 = hex(&Sha256::digest(&body));
                if headers.get("content-md5") != Some(&base64(&md5))
                    || headers.get("x-amz-content-sha256") != Some(&sha256)
                {
                    error(400, "BadDigest")
                } else if key.contains("concurrent") && {
                    UPLOADS.fetch_add(1, Ordering::SeqCst);
                    !wait_for(&UPLOADS, 2)
                } {
                    error(400, "NotConcurrent")
                } else {
                    objects.lock().unwrap().insert(
                        key,
                        MockObject {
                            data: body,
                            last_modified: jiff::Timestamp::now(),
                        },
                    );
                    format!(
                        "HTTP/1.1 200 OK\r\nETag: \"{}\"\r\nContent-Length: 0\r\n\r\n",
                        hex(&md5)
                    )
                    .into_bytes()
                }
            }
            "HEAD" => match objects.lock().unwrap().get(&key) {
                Some(object) => format!(
                    "HTTP/1.1 200 OK\r\nETag: \"{}\"\r\nContent-Length: {}\r\n\r\n",
                    hex(&Md5::digest(&object.data)),
                    object.data.len()
                )
                .into_bytes(),
                None => "HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\n\r\n"
                    .as_bytes()
                    .to_vec(),
            },
            "GET" if query.get("list-type").is_some_and(|v| v == "2") => {
                let after = query.get("continuation-token").map_or("", String::as_str);
                if after.contains("unlistable")
                    || (after.contains("streamed") && !wait_for(&STREAMED, 1))
                {
                    error(500, "InternalError")
                } else {
                    list(&objects.lock().unwrap(), &key, &query)
                }
            }
            "GET" => match objects.lock().unwrap().get(&key) {
                Some(object) => {
                    if key.contains("streamed") {
                        STREAMED.fetch_add(1, Ordering::SeqCst);
                    }
                    let mut data = object.data.clone();
                    if key.contains("corrupt")
                        && let Some(byte) = data.last_mut()
                    {
                        *byte ^= 0xff;
                    }
                    let mut response = format!(
                        "HTTP/1.1 200 OK\r\nETag: \"{}\"\r\nContent-Length: {}\r\n\r\n",
                        hex(&Md5::digest(&object.data)),
                        data.len()
                    )
                    .into_bytes();
                    response.extend(data);
                    response
                }
                None => error(404, "NoSuchKey"),
            },
            "DELETE" if !can_delete => error(403, "AccessDenied"),
            "DELETE" => {
                objects.lock().unwrap().remove(&key);
                "HTTP/1.1 204 No Content\r\n\r\n".as_bytes().to_vec()
            }
            _ => "HTTP/1.1 405 Method Not Allowed\r\nContent-Length: 0\r\n\r\n"
                .as_bytes()
                .to_vec(),
        };
        stream.write_all(&response).unwrap();
    }
}

/// Uploads received of objects with `concurrent` in their keys.
static UPLOADS: AtomicUsize = AtomicUsize::new(0);

/// Downloads of objects with `streamed` in their keys.
static STREAMED: AtomicUsize = AtomicUsize::new(0);

/// Waits until `counter` reaches `count`. Returns `false` if it times out.
fn wait_for(counter: &AtomicUsize, count: usize) -> bool {
    let start = Instant::now();
    while counter.load(Ordering::SeqCst) < count {
        if start.elapsed() > Duration::from_secs(5) {
            return false;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    true
}

/// A `ListObjectsV2` response for the objects of `bucket` whose keys start with the
/// `prefix` of the query, `PAGE_SIZE` at a time. The continuation token is the last key
/// of the previous page.
fn list(
    objects: &BTreeMap<String, MockObject>,
    bucket: &str,
    query: &HashMap<String, String>,
) -> Vec<u8> {
    let bucket_prefix = format!("{bucket}/");
    let prefix = query.get("prefix").map_or("", String::as_str);
    let after = query.get("continuation-token");
    let mut keys = objects
        .iter()
        .filter_map(|(key, object)| Some((key.strip_prefix(&bucket_prefix)?, object)))
        .filter(|(key, _)| key.starts_with(prefix))
        .filter(|(key, _)| after.is_none_or(|after| *key > after.as_str()));
    let page: Vec<_> = keys.by_ref().take(PAGE_SIZE).collect();
    let truncated = keys.next().is_some();
    let mut xml = format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<ListBucketResult \
         xmlns=\"http://s3.amazonaws.com/doc/2006-03-01/\"><Name>{bucket}</Name>\
         <Prefix>{}</Prefix><KeyCount>{}</KeyCount><IsTruncated>{truncated}</IsTruncated>",
        escape(prefix),
        page.len()
    );
    if truncated {
        let (last, _) = page.last().unwrap();
        xml.push_str(&format!(
            "<NextContinuationToken>{}</NextContinuationToken>",
            escape(last)
        ));
    }
    for (key, object) in page {
        xml.push_str(&format!(
            "<Contents><Key>{}</Key><LastModified>{}</LastModified>\
             <ETag>&quot;{}&quot;</ETag><Size>{}</Size><StorageClass>STANDARD</StorageClass>\
             </Contents>",
            escape(key),
            object.last_modified.strftime("%Y-%m-%dT%H:%M:%S.%3fZ"),
            hex(&Md5::digest(&object.data)),
            object.data.len()
        ));
    }
    xml.push_str("</ListBucketResult>");
    let mut response = format!(
        "HTTP/1.1 200 OK\r\nContent-Type: application/xml\r\nContent-Length: {}\r\n\r\n",
        xml.len()
    )
    .into_bytes();
    response.extend(xml.into_bytes());
    response
}

fn error(status: u16, code: &str) -> Vec<u8> {
    let reason = match status {
        400 => "Bad Request",
        403 => "Forbidden",
        404 => "Not Found",
        _ => "Error",
    };
    let message = if code == "AccessDenied" {
        "<Message>Access Denied</Message>"
    } else {
        ""
    };
    let body = format!("<Error><Code>{code}</Code>{message}</Error>");
    format!(
        "HTTP/1.1 {status} {reason}\r\nContent-Length: {}\r\n\r\n{body}",
        body.len()
    )
    .into_bytes()
}

fn escape(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

fn percent_decode(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            out.push(u8::from_str_radix(&text[i + 1..i + 3], 16).unwrap());
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8(out).unwrap()
}

pub fn hex(bytes: &[u8]) -> String {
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

/// A new empty directory.
pub fn temp_dir(name: &str) -> PathBuf {
    static COUNTER: AtomicUsize = AtomicUsize::new(0);
    let dir = std::env::temp_dir().join(format!(
        "sdss-confsummary-s3-{name}-{}-{}",
        std::process::id(),
        COUNTER.fetch_add(1, Ordering::SeqCst)
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

/// A command for the binary, without any of the environment variables it reads.
pub fn command() -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_sdss-confsummary-s3"));
    for (name, _) in std::env::vars_os() {
        let name = name.to_string_lossy();
        if name.starts_with("SDSS_CONFSUMMARY_S3_") || name.starts_with("AWS_") {
            command.env_remove(&*name);
        }
    }
    command
}

/// The files in a directory, recursively, relative to it and sorted.
pub fn list_files(directory: &Path) -> Vec<String> {
    fn walk(root: &Path, directory: &Path, files: &mut Vec<String>) {
        for entry in std::fs::read_dir(directory).unwrap() {
            let entry = entry.unwrap();
            let path = entry.path();
            if entry.file_type().unwrap().is_dir() {
                walk(root, &path, files);
            } else {
                let relative = path.strip_prefix(root).unwrap();
                files.push(relative.to_str().unwrap().to_owned());
            }
        }
    }
    let mut files = Vec::new();
    walk(directory, directory, &mut files);
    files.sort();
    files
}
