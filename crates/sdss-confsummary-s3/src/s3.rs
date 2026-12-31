//! A minimal S3 client, with the requests the tool needs: `PUT`, `HEAD`, `GET` and
//! `DELETE` an object, and list the objects under a prefix. Requests are signed with AWS
//! Signature Version 4, which is supported by AWS and by most S3-compatible services.

use std::fmt;
use std::io::Write;
use std::str::FromStr;
use std::time::Duration;

use anyhow::{Context, bail};
use hmac::{Hmac, KeyInit, Mac};
use md5::Md5;
use sha2::{Digest, Sha256};
use ureq::tls::{RootCerts, TlsConfig, TlsProvider};
use ureq::unversioned::transport::DefaultConnector;

use crate::cli::MAX_JOBS;
use crate::resolver::CachingResolver;

/// The SHA-256 of an empty payload, for requests without a body.
const EMPTY_SHA256: &str = "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855";

/// Credentials to sign the requests.
#[derive(Clone)]
pub struct Credentials {
    pub access_key_id: String,
    pub secret_access_key: String,
    pub session_token: Option<String>,
}

impl Credentials {
    /// Builds the credentials from the access and secret keys given in the command line
    /// (or their environment variables) or, if not given, from `AWS_ACCESS_KEY_ID` and
    /// `AWS_SECRET_ACCESS_KEY`. The session token is read from `AWS_SESSION_TOKEN`.
    pub fn new(access_key: Option<String>, secret_key: Option<String>) -> anyhow::Result<Self> {
        Self::resolve(access_key, secret_key, |name| {
            std::env::var(name).ok()
        })
    }

    fn resolve(
        access_key: Option<String>,
        secret_key: Option<String>,
        env: impl Fn(&str) -> Option<String>,
    ) -> anyhow::Result<Self> {
        let var = |name: &str| env(name).filter(|value| !value.is_empty());
        let access_key_id = access_key
            .filter(|value| !value.is_empty())
            .or_else(|| var("AWS_ACCESS_KEY_ID"));
        let secret_access_key = secret_key
            .filter(|value| !value.is_empty())
            .or_else(|| var("AWS_SECRET_ACCESS_KEY"));
        let (Some(access_key_id), Some(secret_access_key)) = (access_key_id, secret_access_key)
        else {
            bail!(
                "no credentials: use --access-key and --secret-key, or set \
                 AWS_ACCESS_KEY_ID and AWS_SECRET_ACCESS_KEY"
            );
        };
        Ok(Self {
            access_key_id,
            secret_access_key,
            session_token: var("AWS_SESSION_TOKEN"),
        })
    }
}

impl fmt::Debug for Credentials {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Credentials")
            .field("access_key_id", &self.access_key_id)
            .finish_non_exhaustive()
    }
}

/// A bucket and an optional prefix for the keys, given as `s3://bucket[/prefix]`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BucketUrl {
    pub bucket: String,
    /// Prefix of the keys, without leading or trailing slashes. May be empty.
    pub prefix: String,
}

impl BucketUrl {
    /// The key of `path` under the prefix.
    pub fn key(&self, path: &str) -> String {
        if self.prefix.is_empty() {
            path.to_owned()
        } else {
            format!("{}/{path}", self.prefix)
        }
    }
}

impl FromStr for BucketUrl {
    type Err = anyhow::Error;

    fn from_str(url: &str) -> anyhow::Result<Self> {
        let Some(rest) = url.strip_prefix("s3://") else {
            bail!("invalid bucket URL {url:?}: it must start with s3://");
        };
        let (bucket, prefix) = rest.split_once('/').unwrap_or((rest, ""));
        let valid = |c: char| c.is_ascii_lowercase() || c.is_ascii_digit() || ".-_".contains(c);
        if bucket.is_empty() || !bucket.chars().all(valid) {
            bail!("invalid bucket name in {url:?}");
        }
        Ok(Self {
            bucket: bucket.to_owned(),
            prefix: prefix.trim_matches('/').to_owned(),
        })
    }
}

impl fmt::Display for BucketUrl {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "s3://{}", self.bucket)?;
        if !self.prefix.is_empty() {
            write!(f, "/{}", self.prefix)?;
        }
        Ok(())
    }
}

/// The scheme and authority (host and, if not the default, port) of the S3 service.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Endpoint {
    scheme: &'static str,
    authority: String,
}

impl Endpoint {
    /// The AWS endpoint of a region.
    pub fn aws(region: &str) -> Self {
        Self {
            scheme: "https",
            authority: format!("s3.{region}.amazonaws.com"),
        }
    }
}

impl FromStr for Endpoint {
    type Err = anyhow::Error;

    fn from_str(url: &str) -> anyhow::Result<Self> {
        let (scheme, rest) = if let Some(rest) = url.strip_prefix("https://") {
            ("https", rest)
        } else if let Some(rest) = url.strip_prefix("http://") {
            ("http", rest)
        } else {
            bail!("invalid endpoint URL {url:?}: it must start with https:// or http://");
        };
        let authority = rest.trim_end_matches('/');
        if authority.is_empty() || authority.contains(['/', '?', '#', '@']) {
            bail!("invalid endpoint URL {url:?}: it must be only a scheme, host and port");
        }
        // The Host header, and thus the signature, omit the default port.
        let default_port = if scheme == "https" { ":443" } else { ":80" };
        let authority = authority.strip_suffix(default_port).unwrap_or(authority);
        Ok(Self {
            scheme,
            authority: authority.to_ascii_lowercase(),
        })
    }
}

/// Metadata of a stored object.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ObjectInfo {
    pub size: u64,
    /// The ETag, without quotes.
    pub etag: Option<String>,
}

/// An object listed in the bucket.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Object {
    pub key: String,
    pub size: u64,
    /// The ETag, without quotes.
    pub etag: Option<String>,
    pub last_modified: jiff::Timestamp,
}

/// A page of the objects listed in the bucket.
#[derive(Debug)]
struct ListPage {
    objects: Vec<Object>,
    /// The token to list the next page, if the listing is truncated.
    next_token: Option<String>,
}

/// A client for a bucket.
pub struct Client {
    agent: ureq::Agent,
    bucket: BucketUrl,
    endpoint: Endpoint,
    path_style: bool,
    region: String,
    credentials: Credentials,
}

impl Client {
    /// Creates a client. With `path_style`, objects are addressed as
    /// `<endpoint>/<bucket>/<key>`, otherwise as `<bucket>.<endpoint>/<key>`.
    pub fn new(
        bucket: BucketUrl,
        endpoint: Endpoint,
        path_style: bool,
        region: String,
        credentials: Credentials,
        timeout: Duration,
    ) -> Self {
        let tls = TlsConfig::builder()
            .provider(TlsProvider::NativeTls)
            .root_certs(RootCerts::PlatformVerifier)
            .build();
        let config = ureq::Agent::config_builder()
            .tls_config(tls)
            .timeout_global(Some(timeout))
            .http_status_as_error(false)
            // Keep a connection for each job: by default only a few are kept, and the
            // other jobs would have to connect again for each request.
            .max_idle_connections(MAX_JOBS as usize)
            .max_idle_connections_per_host(MAX_JOBS as usize)
            .user_agent(concat!(
                env!("CARGO_PKG_NAME"),
                "/",
                env!("CARGO_PKG_VERSION")
            ))
            .build();
        let agent = ureq::Agent::with_parts(
            config,
            DefaultConnector::default(),
            CachingResolver::default(),
        );
        Self {
            agent,
            bucket,
            endpoint,
            path_style,
            region,
            credentials,
        }
    }

    pub fn bucket(&self) -> &BucketUrl {
        &self.bucket
    }

    /// The host and the encoded path of an object, or of the bucket if `key` is `None`.
    fn locate(&self, key: Option<&str>) -> (String, String) {
        let key = key.map(|key| uri_encode(key, false));
        if self.path_style {
            let path = match key {
                Some(key) => format!("/{}/{key}", self.bucket.bucket),
                None => format!("/{}", self.bucket.bucket),
            };
            (self.endpoint.authority.clone(), path)
        } else {
            (
                format!(
                    "{}.{}",
                    self.bucket.bucket, self.endpoint.authority
                ),
                format!("/{}", key.unwrap_or_default()),
            )
        }
    }

    /// Signs a request for `key` (or for the bucket if `None`) with the parameters
    /// `query`, returning its URL and headers.
    fn prepare(
        &self,
        method: &str,
        key: Option<&str>,
        query: &[(&str, &str)],
        payload_sha256: &str,
        extra_headers: &[(&str, String)],
    ) -> (String, Vec<(String, String)>) {
        let (host, path) = self.locate(key);
        let query = canonical_query(query);
        let amz_date = jiff::Timestamp::now()
            .strftime("%Y%m%dT%H%M%SZ")
            .to_string();
        let mut headers: Vec<(String, String)> = vec![
            ("host".to_owned(), host.clone()),
            (
                "x-amz-content-sha256".to_owned(),
                payload_sha256.to_owned(),
            ),
            ("x-amz-date".to_owned(), amz_date.clone()),
        ];
        if let Some(token) = &self.credentials.session_token {
            headers.push(("x-amz-security-token".to_owned(), token.clone()));
        }
        headers.extend(
            extra_headers
                .iter()
                .map(|(name, value)| (name.to_ascii_lowercase(), value.clone())),
        );
        headers.sort();
        let authorization = authorization(
            &self.credentials,
            &self.region,
            method,
            &path,
            &query,
            &headers,
            payload_sha256,
            &amz_date,
        );
        headers.push(("authorization".to_owned(), authorization));
        // ureq sets the Host header from the URL.
        headers.retain(|(name, _)| name != "host");
        let mut url = format!("{}://{host}{path}", self.endpoint.scheme);
        if !query.is_empty() {
            url.push('?');
            url.push_str(&query);
        }
        (url, headers)
    }

    /// Uploads an object. `md5` is sent as `Content-MD5` and `sha256` as the signed
    /// payload hash, so the server rejects the upload if the body does not match them.
    pub fn put_object(
        &self,
        key: &str,
        body: &[u8],
        md5: &[u8],
        sha256: &str,
    ) -> anyhow::Result<()> {
        let (url, headers) = self.prepare(
            "PUT",
            Some(key),
            &[],
            sha256,
            &[("content-md5", base64(md5))],
        );
        let mut request = self.agent.put(&url);
        for (name, value) in &headers {
            request = request.header(name, value);
        }
        let mut response = request
            .send(body)
            .with_context(|| format!("PUT {url} failed"))?;
        let status = response.status();
        if !status.is_success() {
            let body = response.body_mut().read_to_string().unwrap_or_default();
            bail!(
                "PUT {url} failed with status {status}: {}",
                error_message(&body)
            );
        }
        Ok(())
    }

    /// The `s3://` URL of an object.
    pub fn url(&self, key: &str) -> String {
        format!("s3://{}/{key}", self.bucket.bucket)
    }

    /// Uploads an object and checks that the stored object has the size of `data` and an
    /// ETag equal to its MD5. Returns the `s3://` URL of the object.
    pub fn upload(&self, key: &str, data: &[u8]) -> anyhow::Result<String> {
        let url = self.url(key);
        let md5 = Md5::digest(data);
        let sha256 = hex(&Sha256::digest(data));
        self.put_object(key, data, &md5, &sha256)
            .context("upload failed")?;

        let Some(info) = self.head_object(key)? else {
            bail!("{url} does not exist after uploading it");
        };
        if info.size != data.len() as u64 {
            bail!(
                "{url} has {} bytes after uploading it, but the file has {}",
                info.size,
                data.len()
            );
        }
        // The ETag of an object uploaded in a single request is the MD5 of its contents,
        // unless the bucket encrypts with KMS keys (SSE-KMS).
        let md5 = hex(&md5);
        if let Some(etag) = &info.etag
            && etag != &md5
        {
            bail!("the ETag of {url} ({etag}) is not the MD5 of the file ({md5})");
        }
        Ok(url)
    }

    /// Deletes an object. Deleting an object that does not exist succeeds.
    pub fn delete_object(&self, key: &str) -> anyhow::Result<()> {
        let (url, headers) = self.prepare("DELETE", Some(key), &[], EMPTY_SHA256, &[]);
        let mut request = self.agent.delete(&url);
        for (name, value) in &headers {
            request = request.header(name, value);
        }
        let mut response = request
            .call()
            .with_context(|| format!("DELETE {url} failed"))?;
        let status = response.status();
        if !status.is_success() {
            let body = response.body_mut().read_to_string().unwrap_or_default();
            bail!(
                "DELETE {url} failed with status {status}: {}",
                error_message(&body)
            );
        }
        Ok(())
    }

    /// Returns the metadata of an object, or `None` if it does not exist.
    pub fn head_object(&self, key: &str) -> anyhow::Result<Option<ObjectInfo>> {
        let (url, headers) = self.prepare("HEAD", Some(key), &[], EMPTY_SHA256, &[]);
        let mut request = self.agent.head(&url);
        for (name, value) in &headers {
            request = request.header(name, value);
        }
        let response = request
            .call()
            .with_context(|| format!("HEAD {url} failed"))?;
        let status = response.status();
        if status == 404 {
            return Ok(None);
        }
        if !status.is_success() {
            bail!("HEAD {url} failed with status {status}");
        }
        let header = |name: &str| {
            response
                .headers()
                .get(name)
                .and_then(|value| value.to_str().ok())
        };
        let size = header("content-length")
            .and_then(|value| value.parse().ok())
            .with_context(|| format!("HEAD {url}: no valid Content-Length in the response"))?;
        let etag = header("etag").map(|etag| etag.trim_matches('"').to_owned());
        Ok(Some(ObjectInfo { size, etag }))
    }

    /// Downloads an object, writing its contents to `writer`. Returns the number of bytes
    /// written.
    pub fn get_object(&self, key: &str, writer: &mut impl Write) -> anyhow::Result<u64> {
        let (url, headers) = self.prepare("GET", Some(key), &[], EMPTY_SHA256, &[]);
        let mut request = self.agent.get(&url);
        for (name, value) in &headers {
            request = request.header(name, value);
        }
        let mut response = request
            .call()
            .with_context(|| format!("GET {url} failed"))?;
        let status = response.status();
        if !status.is_success() {
            let body = response.body_mut().read_to_string().unwrap_or_default();
            bail!(
                "GET {url} failed with status {status}: {}",
                error_message(&body)
            );
        }
        let mut reader = response.into_body().into_reader();
        std::io::copy(&mut reader, writer).with_context(|| format!("GET {url}: download failed"))
    }

    /// Lists the objects whose keys start with `prefix`, sorted by key. Calls `on_page`
    /// with the objects of each page as soon as it is received, and stops if it returns
    /// `false`.
    pub fn list_objects(
        &self,
        prefix: &str,
        mut on_page: impl FnMut(Vec<Object>) -> bool,
    ) -> anyhow::Result<()> {
        let mut token: Option<String> = None;
        loop {
            let mut query = vec![("list-type", "2"), ("prefix", prefix)];
            if let Some(token) = &token {
                query.push(("continuation-token", token));
            }
            let (url, headers) = self.prepare("GET", None, &query, EMPTY_SHA256, &[]);
            let mut request = self.agent.get(&url);
            for (name, value) in &headers {
                request = request.header(name, value);
            }
            let mut response = request
                .call()
                .with_context(|| format!("GET {url} failed"))?;
            let status = response.status();
            let body = response
                .body_mut()
                .read_to_string()
                .with_context(|| format!("GET {url}: failed to read the response"))?;
            if !status.is_success() {
                bail!(
                    "GET {url} failed with status {status}: {}",
                    error_message(&body)
                );
            }
            let page = parse_list(&body).with_context(|| format!("GET {url}: invalid response"))?;
            if !on_page(page.objects) {
                return Ok(());
            }
            match page.next_token {
                Some(next) => token = Some(next),
                None => return Ok(()),
            }
        }
    }
}

/// Parses a `ListObjectsV2` response.
fn parse_list(body: &str) -> anyhow::Result<ListPage> {
    let mut objects = Vec::new();
    let mut rest = body;
    while let Some(contents) = xml_element(rest, "Contents") {
        let end = contents.as_ptr() as usize - rest.as_ptr() as usize + contents.len();
        rest = &rest[end..];
        let key = xml_element(contents, "Key").context("an object has no Key")?;
        let key = xml_unescape(key);
        let size = xml_element(contents, "Size")
            .and_then(|size| size.trim().parse().ok())
            .with_context(|| format!("{key}: no valid Size"))?;
        let last_modified = xml_element(contents, "LastModified")
            .and_then(|date| date.trim().parse().ok())
            .with_context(|| format!("{key}: no valid LastModified"))?;
        let etag = xml_element(contents, "ETag")
            .map(|etag| xml_unescape(etag).trim_matches('"').to_owned());
        objects.push(Object {
            key,
            size,
            etag,
            last_modified,
        });
    }
    let next_token = if xml_element(body, "IsTruncated").is_some_and(|value| value == "true") {
        let token = xml_element(body, "NextContinuationToken")
            .context("the listing is truncated but has no NextContinuationToken")?;
        Some(xml_unescape(token))
    } else {
        None
    };
    Ok(ListPage {
        objects,
        next_token,
    })
}

/// Whether an ETag is the MD5 of the contents of the object. It is not for objects
/// uploaded in parts, whose ETag ends with `-<number of parts>`.
pub fn is_md5_etag(etag: &str) -> bool {
    etag.len() == 32 && etag.bytes().all(|b| b.is_ascii_hexdigit())
}

/// The `Authorization` header of a request. `headers` are the signed headers, with
/// lowercase names and sorted by name; `canonical_uri` is the encoded path and
/// `canonical_query` the encoded query string, from [`canonical_query`].
#[allow(clippy::too_many_arguments)]
fn authorization(
    credentials: &Credentials,
    region: &str,
    method: &str,
    canonical_uri: &str,
    canonical_query: &str,
    headers: &[(String, String)],
    payload_sha256: &str,
    amz_date: &str,
) -> String {
    let date = &amz_date[..8];
    let scope = format!("{date}/{region}/s3/aws4_request");
    let canonical_headers: String = headers
        .iter()
        .map(|(name, value)| format!("{name}:{}\n", value.trim()))
        .collect();
    let signed_headers = headers
        .iter()
        .map(|(name, _)| name.as_str())
        .collect::<Vec<_>>()
        .join(";");
    let canonical_request = format!(
        "{method}\n{canonical_uri}\n{canonical_query}\n{canonical_headers}\n{signed_headers}\n\
         {payload_sha256}"
    );
    let string_to_sign = format!(
        "AWS4-HMAC-SHA256\n{amz_date}\n{scope}\n{}",
        hex(&Sha256::digest(canonical_request.as_bytes()))
    );
    let key = format!("AWS4{}", credentials.secret_access_key);
    let key = hmac_sha256(key.as_bytes(), date.as_bytes());
    let key = hmac_sha256(&key, region.as_bytes());
    let key = hmac_sha256(&key, b"s3");
    let key = hmac_sha256(&key, b"aws4_request");
    let signature = hex(&hmac_sha256(&key, string_to_sign.as_bytes()));
    format!(
        "AWS4-HMAC-SHA256 Credential={}/{scope}, SignedHeaders={signed_headers}, \
         Signature={signature}",
        credentials.access_key_id
    )
}

fn hmac_sha256(key: &[u8], data: &[u8]) -> Vec<u8> {
    let mut mac = Hmac::<Sha256>::new_from_slice(key).expect("HMAC accepts any key length");
    mac.update(data);
    mac.finalize().into_bytes().to_vec()
}

/// Lowercase hexadecimal representation of bytes.
pub fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// Standard base64 encoding, with padding.
fn base64(bytes: &[u8]) -> String {
    const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let n = chunk.iter().enumerate().fold(0u32, |n, (i, &b)| {
            n | u32::from(b) << (16 - 8 * i)
        });
        for i in 0..4 {
            if i <= chunk.len() {
                out.push(ALPHABET[(n >> (18 - 6 * i) & 0x3f) as usize] as char);
            } else {
                out.push('=');
            }
        }
    }
    out
}

/// URI-encodes a string as required by Signature Version 4: everything but unreserved
/// characters, and `/` only if `encode_slash`.
fn uri_encode(value: &str, encode_slash: bool) -> String {
    let mut out = String::with_capacity(value.len());
    for b in value.bytes() {
        if b.is_ascii_alphanumeric() || b"-_.~".contains(&b) || (b == b'/' && !encode_slash) {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

/// The query string of a request, encoded and sorted as required by Signature Version 4.
fn canonical_query(query: &[(&str, &str)]) -> String {
    let mut pairs: Vec<_> = query
        .iter()
        .map(|(name, value)| (uri_encode(name, true), uri_encode(value, true)))
        .collect();
    pairs.sort();
    pairs
        .iter()
        .map(|(name, value)| format!("{name}={value}"))
        .collect::<Vec<_>>()
        .join("&")
}

/// The contents of the first `<name>` element in `xml`, not unescaped.
fn xml_element<'a>(xml: &'a str, name: &str) -> Option<&'a str> {
    let start = xml.find(&format!("<{name}>"))? + name.len() + 2;
    let end = start + xml[start..].find(&format!("</{name}>"))?;
    Some(&xml[start..end])
}

/// Replaces the XML entities and character references in `text`. Invalid ones are kept.
fn xml_unescape(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(start) = rest.find('&') {
        out.push_str(&rest[..start]);
        rest = &rest[start..];
        let replacement = rest.find(';').and_then(|end| {
            let entity = &rest[1..end];
            let c = match entity {
                "amp" => '&',
                "lt" => '<',
                "gt" => '>',
                "quot" => '"',
                "apos" => '\'',
                _ => {
                    let code = if let Some(hex) = entity.strip_prefix("#x") {
                        u32::from_str_radix(hex, 16).ok()?
                    } else {
                        entity.strip_prefix('#')?.parse().ok()?
                    };
                    char::from_u32(code)?
                }
            };
            Some((c, end + 1))
        });
        match replacement {
            Some((c, len)) => {
                out.push(c);
                rest = &rest[len..];
            }
            None => {
                out.push('&');
                rest = &rest[1..];
            }
        }
    }
    out.push_str(rest);
    out
}

/// The code and message of an S3 XML error response, or the start of the body.
fn error_message(body: &str) -> String {
    let element = |name: &str| xml_element(body, name);
    match (element("Code"), element("Message")) {
        (Some(code), Some(message)) => format!("{code}: {message}"),
        (Some(code), None) => code.to_owned(),
        _ => body.chars().take(200).collect(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn example_credentials() -> Credentials {
        Credentials {
            access_key_id: "AKIAIOSFODNN7EXAMPLE".to_owned(),
            secret_access_key: "wJalrXUtnFEMI/K7MDENG/bPxRfiCYEXAMPLEKEY".to_owned(),
            session_token: None,
        }
    }

    /// The `GET` object example of the AWS Signature Version 4 documentation.
    #[test]
    fn signature_get_example() {
        let headers = [
            ("host", "examplebucket.s3.amazonaws.com"),
            ("range", "bytes=0-9"),
            ("x-amz-content-sha256", EMPTY_SHA256),
            ("x-amz-date", "20130524T000000Z"),
        ]
        .map(|(name, value)| (name.to_owned(), value.to_owned()));
        let authorization = authorization(
            &example_credentials(),
            "us-east-1",
            "GET",
            "/test.txt",
            "",
            &headers,
            EMPTY_SHA256,
            "20130524T000000Z",
        );
        assert_eq!(
            authorization,
            "AWS4-HMAC-SHA256 Credential=AKIAIOSFODNN7EXAMPLE/20130524/us-east-1/s3/aws4_request, \
             SignedHeaders=host;range;x-amz-content-sha256;x-amz-date, \
             Signature=f0e8bdb87c964420e857bd35b5d6ed310bd44f0170aba48dd91039c6036bdb41"
        );
    }

    /// The `GET` bucket (list objects) example of the AWS Signature Version 4
    /// documentation.
    #[test]
    fn signature_list_example() {
        let headers = [
            ("host", "examplebucket.s3.amazonaws.com"),
            ("x-amz-content-sha256", EMPTY_SHA256),
            ("x-amz-date", "20130524T000000Z"),
        ]
        .map(|(name, value)| (name.to_owned(), value.to_owned()));
        let query = canonical_query(&[("prefix", "J"), ("max-keys", "2")]);
        assert_eq!(query, "max-keys=2&prefix=J");
        let authorization = authorization(
            &example_credentials(),
            "us-east-1",
            "GET",
            "/",
            &query,
            &headers,
            EMPTY_SHA256,
            "20130524T000000Z",
        );
        assert_eq!(
            authorization,
            "AWS4-HMAC-SHA256 Credential=AKIAIOSFODNN7EXAMPLE/20130524/us-east-1/s3/aws4_request, \
             SignedHeaders=host;x-amz-content-sha256;x-amz-date, \
             Signature=34b48302e7b5fa45bde8084f4b7868a86f0a534bc59db6670ed5711ef69dc6f7"
        );
        assert_eq!(
            canonical_query(&[("prefix", "a b/c"), ("continuation-token", "x=")]),
            "continuation-token=x%3D&prefix=a%20b%2Fc"
        );
    }

    #[test]
    fn credentials() {
        let env = |name: &str| match name {
            "AWS_ACCESS_KEY_ID" => Some("aws-key".to_owned()),
            "AWS_SECRET_ACCESS_KEY" => Some("aws-secret".to_owned()),
            _ => None,
        };
        let given = Credentials::resolve(
            Some("key".to_owned()),
            Some("secret".to_owned()),
            env,
        )
        .unwrap();
        assert_eq!(given.access_key_id, "key");
        assert_eq!(given.secret_access_key, "secret");
        assert_eq!(given.session_token, None);
        let fallback = Credentials::resolve(None, Some(String::new()), env).unwrap();
        assert_eq!(fallback.access_key_id, "aws-key");
        assert_eq!(fallback.secret_access_key, "aws-secret");
        assert!(Credentials::resolve(Some("key".to_owned()), None, |_| None).is_err());
    }

    #[test]
    fn bucket_url() {
        let url: BucketUrl = "s3://sdss-bucket/some/prefix/".parse().unwrap();
        assert_eq!(url.bucket, "sdss-bucket");
        assert_eq!(url.prefix, "some/prefix");
        assert_eq!(url.key("a/b.parquet"), "some/prefix/a/b.parquet");
        assert_eq!(url.to_string(), "s3://sdss-bucket/some/prefix");

        let url: BucketUrl = "s3://sdss-bucket".parse().unwrap();
        assert_eq!(url.prefix, "");
        assert_eq!(url.key("a/b.parquet"), "a/b.parquet");
        assert_eq!(url.to_string(), "s3://sdss-bucket");

        assert!("https://sdss-bucket".parse::<BucketUrl>().is_err());
        assert!("s3://".parse::<BucketUrl>().is_err());
        assert!("s3://Bucket".parse::<BucketUrl>().is_err());
    }

    #[test]
    fn endpoint() {
        let endpoint: Endpoint = "https://S3.example.org:443/".parse().unwrap();
        assert_eq!(endpoint.scheme, "https");
        assert_eq!(endpoint.authority, "s3.example.org");
        let endpoint: Endpoint = "http://127.0.0.1:9000".parse().unwrap();
        assert_eq!(endpoint.scheme, "http");
        assert_eq!(endpoint.authority, "127.0.0.1:9000");
        assert!("s3.example.org".parse::<Endpoint>().is_err());
        assert!("https://s3.example.org/path".parse::<Endpoint>().is_err());
        assert_eq!(
            Endpoint::aws("us-west-2").authority,
            "s3.us-west-2.amazonaws.com"
        );
    }

    #[test]
    fn locate() {
        let client = |path_style| {
            Client::new(
                "s3://bucket/prefix".parse().unwrap(),
                "https://s3.example.org".parse().unwrap(),
                path_style,
                "us-east-1".to_owned(),
                example_credentials(),
                Duration::from_secs(1),
            )
        };
        assert_eq!(
            client(true).locate(Some("a b/c.parquet")),
            (
                "s3.example.org".to_owned(),
                "/bucket/a%20b/c.parquet".to_owned()
            )
        );
        assert_eq!(
            client(false).locate(Some("a/c.parquet")),
            (
                "bucket.s3.example.org".to_owned(),
                "/a/c.parquet".to_owned()
            )
        );
        assert_eq!(
            client(true).locate(None),
            ("s3.example.org".to_owned(), "/bucket".to_owned())
        );
        assert_eq!(
            client(false).locate(None),
            ("bucket.s3.example.org".to_owned(), "/".to_owned())
        );
    }

    #[test]
    fn encodings() {
        assert_eq!(base64(b""), "");
        assert_eq!(base64(b"f"), "Zg==");
        assert_eq!(base64(b"fo"), "Zm8=");
        assert_eq!(base64(b"foo"), "Zm9v");
        assert_eq!(base64(b"foobar"), "Zm9vYmFy");
        assert_eq!(base64(&[0xff, 0xfe, 0xfd, 0xfc]), "//79/A==");
        assert_eq!(hex(&[0x00, 0xab, 0x10]), "00ab10");
        assert_eq!(
            uri_encode("a/b c~$.txt", false),
            "a/b%20c~%24.txt"
        );
        assert_eq!(uri_encode("a/b", true), "a%2Fb");
    }

    #[test]
    fn list_response() {
        let body = r#"<?xml version="1.0" encoding="UTF-8"?>
<ListBucketResult xmlns="http://s3.amazonaws.com/doc/2006-03-01/">
  <Name>bucket</Name><Prefix>p/</Prefix><KeyCount>2</KeyCount><MaxKeys>1000</MaxKeys>
  <IsTruncated>true</IsTruncated>
  <NextContinuationToken>1ueGcxLPRx1Tr/XYExHnhbYLgveDs2J/wm36Hy4vbOwM=&amp;</NextContinuationToken>
  <Contents>
    <Key>p/a &amp; b&#233;.parquet</Key>
    <LastModified>2026-12-20T17:50:30.000Z</LastModified>
    <ETag>&quot;599bab3ed2c697f1d26842727561fd94&quot;</ETag>
    <Size>434234</Size>
    <StorageClass>STANDARD</StorageClass>
  </Contents>
  <Contents>
    <Key>p/big.bin</Key>
    <LastModified>2026-12-19T01:02:03Z</LastModified>
    <ETag>"3858f62230ac3c915f300c664312c11f-9"</ETag>
    <Size>0</Size>
  </Contents>
</ListBucketResult>"#;
        let page = parse_list(body).unwrap();
        assert_eq!(
            page.next_token.as_deref(),
            Some("1ueGcxLPRx1Tr/XYExHnhbYLgveDs2J/wm36Hy4vbOwM=&")
        );
        assert_eq!(
            page.objects,
            [
                Object {
                    key: "p/a & b\u{e9}.parquet".to_owned(),
                    size: 434234,
                    etag: Some("599bab3ed2c697f1d26842727561fd94".to_owned()),
                    last_modified: "2026-12-20T17:50:30Z".parse().unwrap(),
                },
                Object {
                    key: "p/big.bin".to_owned(),
                    size: 0,
                    etag: Some("3858f62230ac3c915f300c664312c11f-9".to_owned()),
                    last_modified: "2026-12-19T01:02:03Z".parse().unwrap(),
                },
            ]
        );
        assert!(is_md5_etag(
            page.objects[0].etag.as_ref().unwrap()
        ));
        assert!(!is_md5_etag(
            page.objects[1].etag.as_ref().unwrap()
        ));

        let page =
            parse_list("<ListBucketResult><IsTruncated>false</IsTruncated></ListBucketResult>")
                .unwrap();
        assert!(page.objects.is_empty() && page.next_token.is_none());
        assert!(parse_list("<IsTruncated>true</IsTruncated>").is_err());
        assert!(parse_list("<Contents><Key>a</Key></Contents>").is_err());
    }

    #[test]
    fn unescape() {
        assert_eq!(
            xml_unescape("a&amp;b&lt;&gt;&quot;&apos;"),
            "a&b<>\"'"
        );
        assert_eq!(xml_unescape("&#65;&#x42;"), "AB");
        assert_eq!(
            xml_unescape("a & b &bogus; &#xZZ;"),
            "a & b &bogus; &#xZZ;"
        );
    }

    #[test]
    fn error_messages() {
        let body = "<?xml version=\"1.0\"?><Error><Code>AccessDenied</Code>\
                    <Message>Access Denied</Message></Error>";
        assert_eq!(error_message(body), "AccessDenied: Access Denied");
        assert_eq!(error_message("oops"), "oops");
    }
}
