use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use bytes::{Bytes, BytesMut};
use md5::{Digest, Md5};

use crate::{Error, build_client, patch::CdnEntry};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Config,
    Data,
    Patch,
}

impl Kind {
    fn segment(self) -> &'static str {
        match self {
            Kind::Config => "config",
            Kind::Data => "data",
            Kind::Patch => "patch",
        }
    }
}

/// Fetches objects from a product's CDN, trying hosts in order.
#[derive(Debug, Clone)]
pub struct CdnClient {
    hosts: Vec<String>,
    path: String,
    client: reqwest::Client,
    received: Arc<AtomicU64>,
}

impl CdnClient {
    pub fn new(hosts: Vec<String>, path: String) -> Self {
        Self {
            hosts,
            path: path.trim_end_matches('/').to_string(),
            client: build_client(),
            received: Arc::default(),
        }
    }

    pub fn from_entry(entry: &CdnEntry) -> Self {
        Self::new(entry.hosts.clone(), entry.path.clone())
    }

    pub fn url(&self, host_idx: usize, kind: Kind, hash: &str, index: bool) -> String {
        let host = &self.hosts[host_idx];
        // CDN keys are fixed-length hex, so byte slicing is safe.
        let mut url = format!(
            "http://{}/{}/{}/{}/{}/{}",
            host,
            self.path,
            kind.segment(),
            &hash[0..2],
            &hash[2..4],
            hash
        );
        if index {
            url.push_str(".index");
        }
        url
    }

    pub async fn fetch(&self, kind: Kind, hash: &str, index: bool) -> Result<Bytes, Error> {
        let mut last = None;
        for host_idx in 0..self.hosts.len() {
            let url = self.url(host_idx, kind, hash, index);
            for attempt in 1u32..=3 {
                match self.get(&url).await {
                    Ok(bytes) => return Ok(bytes),
                    Err(err) if retryable(&err) => {
                        last = Some(err);
                        tokio::time::sleep(backoff(attempt)).await;
                    }
                    // A definite refusal from one host (403/404) may still be served by the next.
                    Err(err) => {
                        last = Some(err);
                        break;
                    }
                }
            }
        }
        Err(last.unwrap_or(Error::NoHosts))
    }

    pub async fn fetch_range(
        &self,
        kind: Kind,
        hash: &str,
        offset: u64,
        len: u64,
    ) -> Result<Bytes, Error> {
        if len == 0 {
            return Ok(Bytes::new());
        }
        let mut last = None;
        for host_idx in 0..self.hosts.len() {
            let url = self.url(host_idx, kind, hash, false);
            for attempt in 1u32..=3 {
                match self.get_range(&url, offset, len).await {
                    Ok(bytes) => return Ok(bytes),
                    Err(err) if retryable(&err) => {
                        last = Some(err);
                        tokio::time::sleep(backoff(attempt)).await;
                    }
                    // A definite refusal from one host (403/404) may still be served by the next.
                    Err(err) => {
                        last = Some(err);
                        break;
                    }
                }
            }
        }
        Err(last.unwrap_or(Error::NoHosts))
    }

    /// A product's own configuration (install packages, executables, tags), stored under the CDN's config path.
    pub async fn fetch_product_config(&self, config_path: &str, hash: &str) -> Result<Bytes, Error> {
        let mut last = None;
        for host in &self.hosts {
            let url = format!("http://{host}/{}/{}/{}/{hash}", config_path.trim_matches('/'), &hash[0..2], &hash[2..4]);
            for attempt in 1u32..=3 {
                match self.get(&url).await {
                    Ok(bytes) => {
                        let actual = hex::encode(Md5::digest(&bytes[..]));
                        if actual != hash.to_ascii_lowercase() {
                            return Err(Error::Md5Mismatch { expected: hash.to_string(), actual });
                        }
                        return Ok(bytes);
                    }
                    Err(err) if retryable(&err) => {
                        last = Some(err);
                        tokio::time::sleep(backoff(attempt)).await;
                    }
                    // A definite refusal from one host (403/404) may still be served by the next.
                    Err(err) => {
                        last = Some(err);
                        break;
                    }
                }
            }
        }
        Err(last.unwrap_or(Error::NoHosts))
    }

    pub async fn fetch_config(&self, hash: &str) -> Result<String, Error> {
        let data = self.fetch(Kind::Config, hash, false).await?;
        let actual = hex::encode(Md5::digest(&data[..]));
        if actual != hash.to_ascii_lowercase() {
            return Err(Error::Md5Mismatch {
                expected: hash.to_string(),
                actual,
            });
        }
        Ok(String::from_utf8(data.to_vec())?)
    }

    /// Bytes that arrived so far over all requests, unfinished ones included.
    pub fn received(&self) -> u64 {
        self.received.load(Ordering::Relaxed)
    }

    async fn body(&self, mut resp: reqwest::Response) -> Result<Bytes, Error> {
        // The size is the server's word, so it only reserves up to a sane amount.
        let mut body = BytesMut::with_capacity(resp.content_length().unwrap_or(0).min(16 << 20) as usize);
        while let Some(chunk) = resp.chunk().await? {
            self.received.fetch_add(chunk.len() as u64, Ordering::Relaxed);
            body.extend_from_slice(&chunk);
        }
        Ok(body.freeze())
    }

    async fn get(&self, url: &str) -> Result<Bytes, Error> {
        let resp = self.client.get(url).send().await?;
        let status = resp.status();
        let body = self.body(resp).await?;
        if status.is_success() {
            Ok(body)
        } else {
            Err(Error::HttpStatus {
                status: status.as_u16(),
                url: url.to_string(),
            })
        }
    }

    async fn get_range(&self, url: &str, offset: u64, len: u64) -> Result<Bytes, Error> {
        let range = format!("bytes={}-{}", offset, offset + len - 1);
        let resp = self
            .client
            .get(url)
            .header(reqwest::header::RANGE, range)
            .send()
            .await?;
        let status = resp.status();
        let body = self.body(resp).await?;
        if status == reqwest::StatusCode::PARTIAL_CONTENT {
            return Ok(body);
        }
        if status == reqwest::StatusCode::OK {
            // A 200 means the server ignored Range and sent the whole object.
            if body.len() as u64 != len {
                return Err(Error::RangeNotHonored(body.len()));
            }
            return Ok(body);
        }
        Err(Error::HttpStatus {
            status: status.as_u16(),
            url: url.to_string(),
        })
    }
}

fn retryable(err: &Error) -> bool {
    match err {
        Error::Network(_) => true,
        Error::HttpStatus { status, .. } => *status == 404 || *status >= 500,
        _ => false,
    }
}

fn backoff(attempt: u32) -> Duration {
    Duration::from_millis(200 * attempt as u64)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    fn hash() -> String {
        "808c9bfbd04069f2e6d933cd01d21dfd".to_string()
    }

    #[test]
    fn url_is_exact() {
        let c = CdnClient::new(
            vec!["level3.blizzard.com".to_string()],
            "tpr/bnt001".to_string(),
        );
        assert_eq!(
            c.url(0, Kind::Config, &hash(), false),
            "http://level3.blizzard.com/tpr/bnt001/config/80/8c/808c9bfbd04069f2e6d933cd01d21dfd"
        );
        assert_eq!(
            c.url(0, Kind::Data, &hash(), true),
            "http://level3.blizzard.com/tpr/bnt001/data/80/8c/808c9bfbd04069f2e6d933cd01d21dfd.index"
        );
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn fetch_rotates_hosts_on_404() {
        let content = b"hello fallback".to_vec();
        let served = content.clone();
        let bad = crate::test_http::spawn(move |_req| (404, vec![], vec![])).await;
        let good = crate::test_http::spawn(move |_req| (200, vec![], served.clone())).await;

        let client = CdnClient::new(vec![bad, good], "path".to_string());
        let data = client.fetch(Kind::Data, &hash(), false).await.unwrap();
        assert_eq!(&data[..], content.as_slice());
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn fetch_returns_404_when_all_hosts_miss() {
        let a = crate::test_http::spawn(move |_req| (404, vec![], vec![])).await;
        let b = crate::test_http::spawn(move |_req| (404, vec![], vec![])).await;

        let client = CdnClient::new(vec![a, b], "path".to_string());
        let err = client.fetch(Kind::Data, &hash(), false).await.unwrap_err();
        match err {
            Error::HttpStatus { status, .. } => assert_eq!(status, 404),
            other => panic!("unexpected error: {other:?}"),
        }
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn fetch_retries_transient_5xx() {
        let calls = std::sync::Arc::new(AtomicUsize::new(0));
        let counter = calls.clone();
        let content = b"after retry".to_vec();
        let served = content.clone();

        let addr = crate::test_http::spawn(move |_req| {
            let n = counter.fetch_add(1, Ordering::SeqCst);
            if n == 0 {
                (500, vec![], vec![])
            } else {
                (200, vec![], served.clone())
            }
        })
        .await;

        let client = CdnClient::new(vec![addr], "path".to_string());
        let data = client.fetch(Kind::Data, &hash(), false).await.unwrap();
        assert_eq!(&data[..], content.as_slice());
        assert_eq!(calls.load(Ordering::SeqCst), 2);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn fetch_range_honors_206() {
        let content = b"0123456789abcdefghij".to_vec();
        let served = content.clone();

        let addr = crate::test_http::spawn(move |req| {
            let range = req.header("range").unwrap();
            let nums: Vec<usize> = range
                .trim_start_matches("bytes=")
                .split('-')
                .map(|s| s.parse().unwrap())
                .collect();
            let (start, end) = (nums[0], nums[1]);
            let body = &served[start..=end];
            (206, vec![], body.to_vec())
        })
        .await;

        let client = CdnClient::new(vec![addr], "path".to_string());
        let data = client
            .fetch_range(Kind::Data, &hash(), 5, 10)
            .await
            .unwrap();
        assert_eq!(&data[..], &content[5..15]);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn fetch_range_rejects_200_full_body() {
        let content = b"0123456789abcdefghij".to_vec();
        let served = content.clone();

        let addr = crate::test_http::spawn(move |_req| (200, vec![], served.clone())).await;

        let client = CdnClient::new(vec![addr], "path".to_string());
        let err = client
            .fetch_range(Kind::Data, &hash(), 5, 10)
            .await
            .unwrap_err();
        match err {
            Error::RangeNotHonored(20) => {}
            other => panic!("unexpected error: {other:?}"),
        }
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn fetch_config_verifies_md5() {
        let content = b"hello config".to_vec();
        let good_hash = hex::encode(Md5::digest(&content[..]));
        let served = content.clone();

        let addr = crate::test_http::spawn(move |_req| (200, vec![], served.clone())).await;

        let client = CdnClient::new(vec![addr], "path".to_string());
        let text = client.fetch_config(&good_hash).await.unwrap();
        assert_eq!(text, "hello config");

        let bad = "0".repeat(32);
        let err = client.fetch_config(&bad).await.unwrap_err();
        assert!(matches!(err, Error::Md5Mismatch { .. }));
    }

    #[tokio::test]
    #[ignore = "live network"]
    async fn live_fetch_config() {
        let client = CdnClient::new(
            vec!["level3.blizzard.com".to_string()],
            "tpr/bnt001".to_string(),
        );
        let text = client
            .fetch_config("808c9bfbd04069f2e6d933cd01d21dfd")
            .await
            .unwrap();
        assert!(text.starts_with("# Build Configuration"));
    }
}
