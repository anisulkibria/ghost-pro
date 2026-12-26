//! A bucket at another company, for copies of the backups.
//!
//! Anything that speaks the S3 protocol: Cloudflare R2, Backblaze B2, AWS S3,
//! Hetzner. Requests are signed here (AWS Signature Version 4) instead of
//! through an SDK, which would be larger than the rest of this crate.
use crate::vault;
use pro_core::{ProError, Result};
use reqwest::{Client, Method, Response};
use sha2::{Digest, Sha256};
use std::path::{Path, PathBuf};
use std::time::Duration;

/// A copy larger than this is sent in parts. The protocol's limit on one
/// request is 5 GB, and a part that fails is sent again on its own.
const PART: usize = 32 * 1024 * 1024;

#[derive(Clone, PartialEq)]
pub struct Bucket {
    /// `https://<account>.r2.cloudflarestorage.com`, with no bucket in it.
    pub endpoint: String,
    pub bucket: String,
    /// `auto` for R2.
    pub region: String,
    pub access_key: String,
    pub secret_key: String,
}

impl std::fmt::Debug for Bucket {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Bucket").field("endpoint", &self.endpoint).field("bucket", &self.bucket).finish_non_exhaustive()
    }
}

fn mac(key: &[u8], text: &str) -> Vec<u8> {
    ring::hmac::sign(&ring::hmac::Key::new(ring::hmac::HMAC_SHA256, key), text.as_bytes()).as_ref().to_vec()
}

fn encode(text: &str, slash: bool) -> String {
    text.bytes()
        .map(|b| match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'.' | b'_' | b'~' => (b as char).to_string(),
            b'/' if !slash => "/".into(),
            _ => format!("%{b:02X}"),
        })
        .collect()
}

/// The `Authorization` header for one request. `headers` are every header that
/// is signed, lower case and in order.
fn authorize(b: &Bucket, method: &str, path: &str, query: &str, headers: &[(String, String)], body_hash: &str, at: &str) -> String {
    let names = headers.iter().map(|(k, _)| k.as_str()).collect::<Vec<_>>().join(";");
    let lines: String = headers.iter().map(|(k, v)| format!("{k}:{}\n", v.trim())).collect();
    let request = format!("{method}\n{path}\n{query}\n{lines}\n{names}\n{body_hash}");
    let day = &at[..8];
    let scope = format!("{day}/{}/s3/aws4_request", b.region);
    let to_sign = format!("AWS4-HMAC-SHA256\n{at}\n{scope}\n{}", hex::encode(Sha256::digest(request)));
    let key = mac(&mac(&mac(&mac(format!("AWS4{}", b.secret_key).as_bytes(), day), &b.region), "s3"), "aws4_request");
    format!(
        "AWS4-HMAC-SHA256 Credential={}/{scope},SignedHeaders={names},Signature={}",
        b.access_key,
        hex::encode(mac(&key, &to_sign))
    )
}

/// What a store says went wrong, out of its XML.
fn between<'a>(text: &'a str, tag: &str) -> Option<&'a str> {
    let (_, rest) = text.split_once(&format!("<{tag}>"))?;
    rest.split_once(&format!("</{tag}>")).map(|(v, _)| v)
}

impl Bucket {
    fn client() -> Result<Client> {
        Client::builder()
            .connect_timeout(Duration::from_secs(15))
            // For a whole part on a slow line, not for a connection that hangs.
            .timeout(Duration::from_secs(600))
            .build()
            .map_err(ProError::internal)
    }

    async fn send(&self, method: Method, key: &str, query: &[(&str, &str)], body: Vec<u8>) -> Result<Response> {
        let url = reqwest::Url::parse(self.endpoint.trim_end_matches('/'))
            .map_err(|_| ProError::BadRequest("The storage address is not a valid URL.".into()))?;
        let host = match (url.host_str(), url.port()) {
            (Some(h), Some(p)) => format!("{h}:{p}"),
            (Some(h), None) => h.to_string(),
            _ => return Err(ProError::BadRequest("The storage address is not a valid URL.".into())),
        };
        let mut path = format!("/{}", encode(&self.bucket, true));
        if !key.is_empty() {
            path.push('/');
            path.push_str(&encode(key, false));
        }
        let mut pairs: Vec<String> = query.iter().map(|(k, v)| format!("{}={}", encode(k, true), encode(v, true))).collect();
        pairs.sort();
        let query = pairs.join("&");
        let hash = hex::encode(Sha256::digest(&body));

        // A few tries: over a line good enough to serve sites from, what
        // fails is almost always a single dropped connection.
        let client = Self::client()?;
        let mut last = String::new();
        for attempt in 0..4u32 {
            if attempt > 0 {
                tokio::time::sleep(Duration::from_secs(2u64.pow(attempt))).await;
            }
            let at = chrono::Utc::now().format("%Y%m%dT%H%M%SZ").to_string();
            let headers = [
                ("host".to_string(), host.clone()),
                ("x-amz-content-sha256".to_string(), hash.clone()),
                ("x-amz-date".to_string(), at.clone()),
            ];
            let auth = authorize(self, method.as_str(), &path, &query, &headers, &hash, &at);
            let full = format!("{}://{host}{path}{}{query}", url.scheme(), if query.is_empty() { "" } else { "?" });
            let sent = client
                .request(method.clone(), full)
                .header("x-amz-content-sha256", &hash)
                .header("x-amz-date", at)
                .header("authorization", auth)
                .body(body.clone())
                .send()
                .await;
            match sent {
                Ok(r) if r.status().is_success() => return Ok(r),
                Ok(r) if r.status().is_server_error() || r.status().as_u16() == 429 => {
                    last = format!("it answered {}", r.status());
                }
                Ok(r) => {
                    let status = r.status().as_u16();
                    let text = r.text().await.unwrap_or_default();
                    return Err(match (status, between(&text, "Code").unwrap_or("")) {
                        (404, "NoSuchBucket") => ProError::BadRequest(format!("There is no bucket called {}.", self.bucket)),
                        (404, _) => ProError::NotFound("That copy is not in the bucket.".into()),
                        (401 | 403, _) => ProError::BadRequest(
                            "The storage refused the keys. Check the access key and secret, and that they may read and write this bucket.".into(),
                        ),
                        (_, code) => ProError::Unavailable(format!(
                            "The storage refused the request ({status} {code}): {}",
                            between(&text, "Message").unwrap_or("no reason given")
                        )),
                    });
                }
                Err(e) => last = e.without_url().to_string(),
            }
        }
        Err(ProError::Unavailable(format!("Could not reach the storage: {last}")))
    }

    /// Encrypt a file and store it. Returns the size of what was stored.
    pub async fn put_file(&self, key: &str, file: &Path, password: &str) -> Result<u64> {
        let (path, password) = (file.to_path_buf(), password.to_string());
        let mut source = tokio::task::spawn_blocking(move || {
            vault::Sealer::new(std::io::BufReader::new(std::fs::File::open(path)?), &password)
        })
        .await
        .map_err(ProError::internal)??;

        let read = |mut source: vault::Sealer<std::io::BufReader<std::fs::File>>| async move {
            tokio::task::spawn_blocking(move || {
                use std::io::Read;
                let mut part = Vec::new();
                (&mut source).take(PART as u64).read_to_end(&mut part)?;
                Ok::<_, std::io::Error>((source, part))
            })
            .await
            .map_err(ProError::internal)?
            .map_err(ProError::from)
        };

        let (rest, first) = read(source).await?;
        source = rest;
        if first.len() < PART {
            let size = first.len() as u64;
            self.send(Method::PUT, key, &[], first).await?;
            return Ok(size);
        }

        let started = self.send(Method::POST, key, &[("uploads", "")], Vec::new()).await?;
        let text = started.text().await.unwrap_or_default();
        let upload = between(&text, "UploadId")
            .ok_or_else(|| ProError::Unavailable("The storage did not start the upload.".into()))?
            .to_string();
        let sent: Result<u64> = async {
            let mut part = first;
            let mut size = 0u64;
            let mut done = String::new();
            for number in 1.. {
                size += part.len() as u64;
                let last = part.len() < PART;
                let n = number.to_string();
                let r = self.send(Method::PUT, key, &[("partNumber", &n), ("uploadId", &upload)], part).await?;
                let tag = r.headers().get("etag").and_then(|v| v.to_str().ok()).unwrap_or("").to_string();
                done.push_str(&format!("<Part><PartNumber>{n}</PartNumber><ETag>{tag}</ETag></Part>"));
                if last {
                    break;
                }
                let (rest, next) = read(source).await?;
                source = rest;
                if next.is_empty() {
                    break;
                }
                part = next;
            }
            let body = format!("<CompleteMultipartUpload>{done}</CompleteMultipartUpload>");
            let r = self.send(Method::POST, key, &[("uploadId", &upload)], body.into_bytes()).await?;
            // This one request can fail with a 200.
            let text = r.text().await.unwrap_or_default();
            if text.contains("<Error>") {
                return Err(ProError::Unavailable("The storage could not put the parts together.".into()));
            }
            Ok(size)
        }
        .await;
        if sent.is_err() {
            // Unfinished parts are invisible and are still paid for.
            let _ = self.send(Method::DELETE, key, &[("uploadId", &upload)], Vec::new()).await;
        }
        sent
    }

    /// Fetch a stored file and decrypt it to `dest`.
    pub async fn get_file(&self, key: &str, dest: &Path, password: &str) -> Result<u64> {
        if let Some(dir) = dest.parent() {
            tokio::fs::create_dir_all(dir).await?;
        }
        let sealed = PathBuf::from(format!("{}.sealed", dest.display()));
        let fetched: Result<()> = async {
            let mut r = self.send(Method::GET, key, &[], Vec::new()).await?;
            let mut file = tokio::fs::File::create(&sealed).await?;
            while let Some(chunk) =
                r.chunk().await.map_err(|e| ProError::Unavailable(format!("The download broke off: {}", e.without_url())))?
            {
                tokio::io::AsyncWriteExt::write_all(&mut file, &chunk).await?;
            }
            tokio::io::AsyncWriteExt::flush(&mut file).await?;
            Ok(())
        }
        .await;
        let opened = match fetched {
            Ok(()) => {
                let (from, to, password) = (sealed.clone(), dest.to_path_buf(), password.to_string());
                tokio::task::spawn_blocking(move || {
                    let mut from = std::io::BufReader::new(std::fs::File::open(from)?);
                    let mut out = std::fs::OpenOptions::new();
                    out.write(true).create(true).truncate(true);
                    #[cfg(unix)]
                    std::os::unix::fs::OpenOptionsExt::mode(&mut out, 0o600);
                    vault::unseal(&mut from, &mut out.open(to)?, &password)
                })
                .await
                .map_err(ProError::internal)?
            }
            Err(e) => Err(e),
        };
        let _ = tokio::fs::remove_file(&sealed).await;
        if opened.is_err() {
            let _ = tokio::fs::remove_file(dest).await;
        }
        opened
    }

    pub async fn delete(&self, key: &str) -> Result<()> {
        match self.send(Method::DELETE, key, &[], Vec::new()).await {
            Ok(_) | Err(ProError::NotFound(_)) => Ok(()),
            Err(e) => Err(e),
        }
    }

    /// Stored names starting with `prefix`, in order.
    pub async fn list(&self, prefix: &str) -> Result<Vec<String>> {
        let mut names = Vec::new();
        let mut token = String::new();
        loop {
            let mut query = vec![("list-type", "2"), ("prefix", prefix)];
            if !token.is_empty() {
                query.push(("continuation-token", &token));
            }
            let text = self.send(Method::GET, "", &query, Vec::new()).await?.text().await.unwrap_or_default();
            names.extend(text.split("<Contents>").skip(1).filter_map(|c| between(c, "Key")).map(str::to_string));
            match between(&text, "NextContinuationToken") {
                Some(next) if between(&text, "IsTruncated") == Some("true") => token = next.to_string(),
                _ => break,
            }
        }
        names.sort();
        Ok(names)
    }

    /// Make the bucket. Keys for one bucket only may not, so this often cannot
    /// be done from here.
    pub async fn create(&self) -> Result<()> {
        self.send(Method::PUT, "", &[], Vec::new()).await.map(|_| ())
    }

    /// Prove that copies can be written, read back, opened and deleted.
    pub async fn check(&self, password: &str, scratch: &Path) -> Result<()> {
        tokio::fs::create_dir_all(scratch).await?;
        let id = pro_core::ids::object_id();
        let (sent, back) = (scratch.join(format!("check-{id}")), scratch.join(format!("check-{id}-back")));
        let key = format!("check/{id}.vbk");
        tokio::fs::write(&sent, &id).await?;
        let result: Result<()> = async {
            self.put_file(&key, &sent, password).await?;
            self.get_file(&key, &back, password).await?;
            if tokio::fs::read_to_string(&back).await? != id {
                return Err(ProError::Unavailable("The storage returned something else than was stored.".into()));
            }
            self.delete(&key).await
        }
        .await;
        let _ = tokio::fs::remove_file(&sent).await;
        let _ = tokio::fs::remove_file(&back).await;
        result
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The worked example in Amazon's own documentation of the scheme.
    #[test]
    fn signs_as_amazon_documents() {
        let b = Bucket {
            endpoint: String::new(),
            bucket: String::new(),
            region: "us-east-1".into(),
            access_key: "AKIAIOSFODNN7EXAMPLE".into(),
            secret_key: "wJalrXUtnFEMI/K7MDENG/bPxRfiCYEXAMPLEKEY".into(),
        };
        let empty = hex::encode(Sha256::digest(b""));
        let h = |k: &str, v: &str| (k.to_string(), v.to_string());
        let headers = [
            h("host", "examplebucket.s3.amazonaws.com"),
            h("range", "bytes=0-9"),
            h("x-amz-content-sha256", &empty),
            h("x-amz-date", "20130524T000000Z"),
        ];
        let auth = authorize(&b, "GET", "/test.txt", "", &headers, &empty, "20130524T000000Z");
        assert!(auth.ends_with("Signature=f0e8bdb87c964420e857bd35b5d6ed310bd44f0170aba48dd91039c6036bdb41"), "{auth}");
    }
}
