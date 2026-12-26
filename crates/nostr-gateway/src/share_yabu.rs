//! Target-specific, original-preserving upload. No redirects, retries, or deletion.
use std::time::Duration;

use base64::{engine::general_purpose::STANDARD, Engine as _};
use nostr::{EventBuilder, JsonUtil, Keys, Kind, Tag, Timestamp};
use reqwest::{header, Client};
use serde::Deserialize;
use sha2::{Digest, Sha256};

use crate::attachments::VerifiedFile;
use crate::post::log_text;

// Explicit no_transform is a multipart field, not a Blossom PUT option.
const ENDPOINT: &str = "https://share.yabu.me/api/v2/media";
const RESPONSE_LIMIT: usize = 64 * 1024;
const ERROR_BODY_LIMIT: usize = 4 * 1024;
const ERROR_BODY_WAIT: Duration = Duration::from_secs(2);

pub(crate) struct UploadPolicy {
    endpoint: String,
    request_timeout: Duration,
    pub phase_timeout: Duration,
    /// Tests talk to a 127.0.0.1 server. Looking up the system proxy (macOS can block for
    /// ~25 s on the first lookup in a process) would eat the tests' short deadlines.
    skip_system_proxy: bool,
}

impl Default for UploadPolicy {
    fn default() -> Self {
        Self {
            endpoint: ENDPOINT.into(),
            request_timeout: Duration::from_secs(60),
            phase_timeout: Duration::from_secs(180),
            skip_system_proxy: false,
        }
    }
}

impl UploadPolicy {
    pub fn client(&self) -> Result<Client, reqwest::Error> {
        let mut builder = Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .retry(reqwest::retry::never())
            .timeout(self.request_timeout);
        if self.skip_system_proxy {
            builder = builder.no_proxy();
        }
        builder.build()
    }

    #[cfg(test)]
    pub fn local(endpoint: String, request_timeout: Duration, phase_timeout: Duration) -> Self {
        assert!(endpoint.starts_with("http://127.0.0.1:"));
        Self {
            endpoint,
            request_timeout,
            phase_timeout,
            skip_system_proxy: true,
        }
    }

    fn accepts_scheme(&self, url: &url::Url) -> bool {
        #[cfg(test)]
        if url.scheme() == "http"
            && url.origin() == url::Url::parse(&self.endpoint).unwrap().origin()
        {
            return true;
        }
        url.scheme() == "https"
    }
}

/// Why an upload stopped. `Display` carries the cause for the gateway log: the HTTP status
/// and response text, the transport error chain, or the descriptor/download mismatch. It never
/// contains the Authorization header, the signed NIP-98 event or a key.
#[derive(Debug)]
pub(crate) enum UploadError {
    /// The service definitively refused the file.
    Refused(String),
    /// Whether the file was stored is unknown.
    Uncertain(String),
}

impl std::fmt::Display for UploadError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Refused(cause) => write!(f, "Refused: {cause}"),
            Self::Uncertain(cause) => write!(f, "Uncertain: {cause}"),
        }
    }
}

fn uncertain(cause: impl Into<String>) -> UploadError {
    UploadError::Uncertain(cause.into())
}

/// reqwest's `Display` omits the underlying cause, so add the kind and the source chain.
fn transport(stage: &str, error: &reqwest::Error) -> UploadError {
    let kind = if error.is_timeout() {
        "timeout"
    } else if error.is_connect() {
        "connect"
    } else if error.is_body() {
        "body"
    } else if error.is_request() {
        "request"
    } else {
        "other"
    };
    let mut message = error.to_string();
    let mut source = std::error::Error::source(error);
    while let Some(cause) = source {
        message.push_str(": ");
        message.push_str(&cause.to_string());
        source = cause.source();
    }
    uncertain(format!("{stage} {kind} error: {}", log_text(&message)))
}

/// Bounded, log-only read of an error response. The outcome is already decided by the status.
async fn response_text(mut response: reqwest::Response, authorization: &str) -> String {
    let mut body = Vec::new();
    let read = async {
        while body.len() < ERROR_BODY_LIMIT {
            match response.chunk().await {
                Ok(Some(chunk)) => body.extend_from_slice(&chunk),
                _ => break,
            }
        }
    };
    let _ = tokio::time::timeout(ERROR_BODY_WAIT, read).await;
    let text = String::from_utf8_lossy(&body);
    // Never log our own NIP-98 token, even if a server echoes the request.
    let token = authorization.trim_start_matches("Nostr ");
    let text = log_text(&text.replace(token, "<redacted>"));
    if text.is_empty() {
        "(empty body)".into()
    } else {
        text
    }
}

pub(crate) struct PreparedUpload {
    body: Vec<u8>,
    content_type: String,
    /// NIP-98 token whose `payload` is the SHA-256 of the file (what the server checks now).
    authorization: String,
    /// The same token with `payload` = SHA-256 of the whole multipart body (what the server
    /// checked before). Sent once only if the first is refused as a payload hash mismatch.
    body_hash_authorization: String,
    sha256: String,
    size: u64,
}

/// The server's 401 text when the signed `payload` is not the hash it expects.
const PAYLOAD_HASH_MISMATCH: &str = "payload hash mismatch";

fn nip98_token(keys: &Keys, endpoint: &str, payload_hash: &str) -> Result<String, String> {
    let tags = vec![
        Tag::parse(["u", endpoint]).map_err(|e| format!("NIP-98 u tag: {e}"))?,
        Tag::parse(["method", "POST"]).map_err(|e| format!("NIP-98 method tag: {e}"))?,
        Tag::parse(["payload", payload_hash]).map_err(|e| format!("NIP-98 payload tag: {e}"))?,
    ];
    let event = EventBuilder::new(Kind::Custom(27235), "")
        .custom_created_at(Timestamp::now())
        .tags(tags)
        .sign_with_keys(keys)
        .map_err(|e| format!("NIP-98 signing: {e}"))?;
    Ok(format!(
        "Nostr {}",
        STANDARD.encode(event.as_json().as_bytes())
    ))
}

// Encode once and sign the exact wire body before marking transmission possible.
pub(crate) fn prepare(
    policy: &UploadPolicy,
    keys: &Keys,
    file: VerifiedFile,
) -> Result<PreparedUpload, String> {
    let size = file.bytes.len() as u64;
    let boundary = format!("oc-{}", file.sha256);
    let mut body = format!(
        "--{boundary}\r\nContent-Disposition: form-data; name=\"no_transform\"\r\n\r\ntrue\r\n--{boundary}\r\nContent-Disposition: form-data; name=\"file\"; filename=\"attachment\"\r\nContent-Type: {}\r\n\r\n",
        file.media_type
    ).into_bytes();
    body.extend_from_slice(&file.bytes);
    body.extend_from_slice(format!("\r\n--{boundary}--\r\n").as_bytes());
    let body_hash = format!("{:x}", Sha256::digest(&body));
    Ok(PreparedUpload {
        authorization: nip98_token(keys, &policy.endpoint, &file.sha256)?,
        body_hash_authorization: nip98_token(keys, &policy.endpoint, &body_hash)?,
        body,
        content_type: format!("multipart/form-data; boundary={boundary}"),
        sha256: file.sha256,
        size,
    })
}

pub(crate) async fn upload(
    policy: &UploadPolicy,
    client: &Client,
    prepared: PreparedUpload,
) -> Result<String, UploadError> {
    let send = |authorization: &str| {
        client
            .post(&policy.endpoint)
            .header(header::AUTHORIZATION, authorization)
            .header(header::CONTENT_TYPE, prepared.content_type.as_str())
            .header(header::CONTENT_LENGTH, prepared.body.len())
            .body(prepared.body.clone())
            .send()
    };
    let mut authorization = prepared.authorization.as_str();
    let mut response = send(authorization)
        .await
        .map_err(|e| transport("upload", &e))?;
    let mut status = response.status().as_u16();
    if status == 401 {
        let text = response_text(response, authorization).await;
        if !text.contains(PAYLOAD_HASH_MISMATCH) {
            return Err(UploadError::Refused(format!("upload HTTP 401: {text}")));
        }
        // The server checks the other payload hash. A refused upload stored nothing, so
        // sending the same file once more cannot duplicate it.
        tracing::info!(
            first = %format!("upload HTTP 401: {text}"),
            "upload retried with the multipart body hash"
        );
        authorization = prepared.body_hash_authorization.as_str();
        response = send(authorization)
            .await
            .map_err(|e| transport("upload", &e))?;
        status = response.status().as_u16();
    }
    if !(200..=202).contains(&status) {
        let cause = format!(
            "upload HTTP {status}: {}",
            response_text(response, authorization).await
        );
        return Err(match status {
            401 | 402 | 403 | 413 | 415 | 429 => UploadError::Refused(cause),
            _ => uncertain(cause),
        });
    }
    let mut body = Vec::new();
    while let Some(chunk) = response
        .chunk()
        .await
        .map_err(|e| transport("upload response", &e))?
    {
        if chunk.len() > RESPONSE_LIMIT - body.len() {
            return Err(uncertain(format!(
                "upload HTTP {status}: response exceeds {RESPONSE_LIMIT} bytes"
            )));
        }
        body.extend_from_slice(&chunk);
    }
    #[derive(Deserialize)]
    struct Nip94 {
        tags: Vec<Vec<String>>,
    }
    #[derive(Deserialize)]
    struct Descriptor {
        status: String,
        processing_url: String,
        nip94_event: Nip94,
    }
    let descriptor: Descriptor = serde_json::from_slice(&body).map_err(|e| {
        uncertain(format!(
            "upload HTTP {status}: not a descriptor ({e}): {}",
            log_text(&String::from_utf8_lossy(&body))
        ))
    })?;
    if descriptor.status != "success" || !descriptor.processing_url.is_empty() {
        return Err(uncertain(format!(
            "descriptor status={} processing_url={}",
            log_text(&descriptor.status),
            log_text(&descriptor.processing_url)
        )));
    }
    let tag = |name: &str| -> Result<&str, UploadError> {
        let mut matching = descriptor
            .nip94_event
            .tags
            .iter()
            .filter(|t| t.first().is_some_and(|v| v == name));
        let value = matching
            .next()
            .and_then(|t| t.get(1))
            .ok_or_else(|| uncertain(format!("descriptor tag {name} missing")))?;
        if matching.next().is_some() {
            return Err(uncertain(format!("descriptor tag {name} duplicated")));
        }
        Ok(value)
    };
    let mismatch = |name: &str, got: &str, want: &str| {
        uncertain(format!(
            "descriptor tag {name}={} expected {want}",
            log_text(got)
        ))
    };
    for (name, want) in [
        ("x", prepared.sha256.as_str()),
        ("ox", prepared.sha256.as_str()),
    ] {
        let got = tag(name)?;
        if got != want {
            return Err(mismatch(name, got, want));
        }
    }
    let size = tag("size")?;
    if size.parse::<u64>().ok() != Some(prepared.size) {
        return Err(mismatch("size", size, &prepared.size.to_string()));
    }
    let no_transform = tag("no_transform")?;
    if no_transform != "true" {
        return Err(mismatch("no_transform", no_transform, "true"));
    }
    let returned_url = tag("url")?;
    let rejected_url = || {
        uncertain(format!(
            "descriptor url rejected: {}",
            log_text(returned_url)
        ))
    };
    let url = url::Url::parse(returned_url).map_err(|_| rejected_url())?;
    if !policy.accepts_scheme(&url)
        || url.host_str().is_none()
        || !url.username().is_empty()
        || url.password().is_some()
        || returned_url
            .chars()
            .any(|c| c.is_control() || c.is_whitespace())
        || returned_url.split_once("://").is_none_or(|(_, rest)| {
            rest.split(['/', '?', '#'])
                .next()
                .is_none_or(|authority| authority.contains('@'))
        })
    {
        return Err(rejected_url());
    }
    // A queued descriptor can describe original bytes while the URL serves a
    // conversion. Publish only after one bounded, unauthenticated GET verifies it.
    let mut download = client
        .get(url)
        .send()
        .await
        .map_err(|e| transport("download", &e))?;
    let download_status = download.status().as_u16();
    if download_status != 200 {
        return Err(uncertain(format!("download HTTP {download_status}")));
    }
    if let Some(length) = download.content_length().filter(|n| *n > prepared.size) {
        return Err(uncertain(format!(
            "download content-length {length} exceeds {} bytes",
            prepared.size
        )));
    }
    let mut received = 0u64;
    let mut digest = Sha256::new();
    while let Some(chunk) = download
        .chunk()
        .await
        .map_err(|e| transport("download body", &e))?
    {
        if chunk.len() as u64 > prepared.size - received {
            return Err(uncertain(format!(
                "download exceeds {} bytes",
                prepared.size
            )));
        }
        received += chunk.len() as u64;
        digest.update(&chunk);
    }
    let digest = format!("{:x}", digest.finalize());
    if received != prepared.size || digest != prepared.sha256 {
        return Err(uncertain(format!(
            "download got {received} bytes sha256 {digest}, expected {} bytes sha256 {}",
            prepared.size, prepared.sha256
        )));
    }
    Ok(returned_url.to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Arc, Mutex};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    #[test]
    fn each_variant_formats_with_its_cause() {
        assert_eq!(
            UploadError::Refused("upload HTTP 413: file too large".into()).to_string(),
            "Refused: upload HTTP 413: file too large"
        );
        assert_eq!(
            UploadError::Uncertain("upload HTTP 502: bad gateway".into()).to_string(),
            "Uncertain: upload HTTP 502: bad gateway"
        );
    }

    /// Answers one request with `status` and `body`, after reading the request head and body.
    async fn reply_once(status: u16, body: String) -> UploadPolicy {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let endpoint = format!("http://{}/upload", listener.local_addr().unwrap());
        tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut head = Vec::new();
            while !head.ends_with(b"\r\n\r\n") {
                head.push(socket.read_u8().await.unwrap());
            }
            let head = String::from_utf8(head).unwrap().to_ascii_lowercase();
            let length: usize = head
                .lines()
                .find_map(|l| l.strip_prefix("content-length:"))
                .unwrap()
                .trim()
                .parse()
                .unwrap();
            let mut request = vec![0; length];
            socket.read_exact(&mut request).await.unwrap();
            let reply = format!(
                "HTTP/1.1 {status} Test\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            socket.write_all(reply.as_bytes()).await.unwrap();
        });
        UploadPolicy::local(endpoint, Duration::from_secs(5), Duration::from_secs(5))
    }

    fn prepared(policy: &UploadPolicy) -> PreparedUpload {
        let bytes = b"hello".to_vec();
        let file = VerifiedFile {
            sha256: format!("{:x}", Sha256::digest(&bytes)),
            bytes,
            media_type: "text/plain".into(),
        };
        prepare(policy, &Keys::generate(), file).unwrap()
    }

    #[tokio::test]
    async fn refused_and_uncertain_carry_status_and_server_text() {
        for (status, refused) in [(413, true), (503, false)] {
            let policy = reply_once(status, format!("server says {}", "x".repeat(400))).await;
            let prepared = prepared(&policy);
            let token = prepared.authorization.clone();
            let error = upload(&policy, &policy.client().unwrap(), prepared)
                .await
                .unwrap_err();
            assert_eq!(matches!(error, UploadError::Refused(_)), refused);
            let text = error.to_string();
            assert!(
                text.contains(&format!("upload HTTP {status}: server says xxx")),
                "{text}"
            );
            assert!(
                text.chars().count() < 360,
                "server text is truncated: {text}"
            );
            assert!(!text.contains(token.trim_start_matches("Nostr ")));
        }
    }

    #[tokio::test]
    async fn server_echoing_the_nip98_token_is_redacted() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let endpoint = format!("http://{}/upload", listener.local_addr().unwrap());
        let policy = UploadPolicy::local(endpoint, Duration::from_secs(5), Duration::from_secs(5));
        tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut head = Vec::new();
            while !head.ends_with(b"\r\n\r\n") {
                head.push(socket.read_u8().await.unwrap());
            }
            let head = String::from_utf8(head).unwrap();
            let token = head
                .lines()
                .find_map(|l| l.strip_prefix("authorization: Nostr "))
                .unwrap()
                .to_owned();
            let body = format!("bad auth {token}");
            let reply = format!(
                "HTTP/1.1 401 Test\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            socket.write_all(reply.as_bytes()).await.unwrap();
        });
        let prepared = prepared(&policy);
        let error = upload(&policy, &policy.client().unwrap(), prepared)
            .await
            .unwrap_err();
        assert_eq!(
            error.to_string(),
            "Refused: upload HTTP 401: bad auth <redacted>"
        );
    }

    /// Answers each request in turn with the next `(status, body)` and records the signed
    /// `payload` tag of each request.
    async fn reply_each(
        replies: Vec<(u16, &'static str)>,
    ) -> (UploadPolicy, Arc<Mutex<Vec<String>>>) {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let endpoint = format!("http://{}/upload", listener.local_addr().unwrap());
        let seen = Arc::new(Mutex::new(Vec::new()));
        let record = Arc::clone(&seen);
        tokio::spawn(async move {
            for (status, body) in replies {
                let (mut socket, _) = listener.accept().await.unwrap();
                let mut head = Vec::new();
                while !head.ends_with(b"\r\n\r\n") {
                    head.push(socket.read_u8().await.unwrap());
                }
                let head = String::from_utf8(head).unwrap();
                let length: usize = head
                    .to_ascii_lowercase()
                    .lines()
                    .find_map(|l| {
                        l.strip_prefix("content-length:")
                            .map(|v| v.trim().to_owned())
                    })
                    .unwrap()
                    .parse()
                    .unwrap();
                let mut request = vec![0; length];
                socket.read_exact(&mut request).await.unwrap();
                let token = head
                    .lines()
                    .find_map(|l| l.strip_prefix("authorization: Nostr "))
                    .unwrap();
                let event =
                    nostr::Event::from_json(STANDARD.decode(token.trim()).unwrap()).unwrap();
                let payload = serde_json::to_value(&event).unwrap()["tags"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .find(|t| t[0] == "payload")
                    .unwrap()[1]
                    .as_str()
                    .unwrap()
                    .to_owned();
                record.lock().unwrap().push(payload);
                let reply = format!(
                    "HTTP/1.1 {status} Test\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                socket.write_all(reply.as_bytes()).await.unwrap();
            }
        });
        (
            UploadPolicy::local(endpoint, Duration::from_secs(5), Duration::from_secs(5)),
            seen,
        )
    }

    const MISMATCH: &str =
        r#"{"status":"error","message":"Auth header payload hash mismatch on upload"}"#;

    fn file_hash() -> String {
        format!("{:x}", Sha256::digest(b"hello"))
    }

    #[tokio::test]
    async fn signs_the_file_hash_first() {
        let (policy, seen) = reply_each(vec![(503, "down")]).await;
        let error = upload(&policy, &policy.client().unwrap(), prepared(&policy))
            .await
            .unwrap_err();
        assert!(matches!(error, UploadError::Uncertain(_)), "{error}");
        assert_eq!(*seen.lock().unwrap(), vec![file_hash()]);
    }

    #[tokio::test]
    async fn payload_hash_mismatch_is_retried_once_with_the_body_hash() {
        let (policy, seen) = reply_each(vec![(401, MISMATCH), (503, "down")]).await;
        let prepared = prepared(&policy);
        let body_hash = format!("{:x}", Sha256::digest(&prepared.body));
        let error = upload(&policy, &policy.client().unwrap(), prepared)
            .await
            .unwrap_err();
        assert_eq!(error.to_string(), "Uncertain: upload HTTP 503: down");
        assert_eq!(*seen.lock().unwrap(), vec![file_hash(), body_hash]);
    }

    #[tokio::test]
    async fn a_second_mismatch_is_refused_without_a_third_request() {
        let (policy, seen) = reply_each(vec![(401, MISMATCH), (401, MISMATCH)]).await;
        let error = upload(&policy, &policy.client().unwrap(), prepared(&policy))
            .await
            .unwrap_err();
        assert!(matches!(error, UploadError::Refused(_)), "{error}");
        assert!(
            error.to_string().contains("payload hash mismatch"),
            "{error}"
        );
        assert_eq!(seen.lock().unwrap().len(), 2);
    }

    #[tokio::test]
    async fn other_401_is_refused_without_retry() {
        let (policy, seen) = reply_each(vec![(401, "expired")]).await;
        let error = upload(&policy, &policy.client().unwrap(), prepared(&policy))
            .await
            .unwrap_err();
        assert_eq!(error.to_string(), "Refused: upload HTTP 401: expired");
        assert_eq!(seen.lock().unwrap().len(), 1);
    }

    #[tokio::test]
    async fn transport_failure_carries_kind_and_message() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let endpoint = format!("http://{}/upload", listener.local_addr().unwrap());
        drop(listener);
        let policy = UploadPolicy::local(endpoint, Duration::from_secs(5), Duration::from_secs(5));
        let prepared = prepared(&policy);
        let error = upload(&policy, &policy.client().unwrap(), prepared)
            .await
            .unwrap_err();
        let text = error.to_string();
        assert!(
            text.starts_with("Uncertain: upload connect error: "),
            "{text}"
        );
        assert!(text.to_ascii_lowercase().contains("refused"), "{text}");
    }

    #[test]
    fn default_policy_uses_versioned_media_endpoint() {
        assert_eq!(
            super::UploadPolicy::default().endpoint,
            "https://share.yabu.me/api/v2/media"
        );
    }
}
