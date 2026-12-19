//! Minimal HTTP/1.1 server for tests, built on `tokio::net` only.

use std::sync::{Arc, Mutex};

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

pub struct Request {
    headers: Vec<(String, String)>,
}

impl Request {
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.as_str())
    }
}

pub type Response = (u16, Vec<(String, String)>, Vec<u8>);

/// Binds a listener on an ephemeral port and serves `handler`; returns `host:port`.
pub async fn spawn<F>(handler: F) -> String
where
    F: FnMut(Request) -> Response + Send + 'static,
{
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(serve(listener, Arc::new(Mutex::new(handler))));
    addr.to_string()
}

async fn serve<F>(listener: TcpListener, handler: Arc<Mutex<F>>)
where
    F: FnMut(Request) -> Response + Send + 'static,
{
    loop {
        let (mut sock, _) = match listener.accept().await {
            Ok(conn) => conn,
            Err(_) => return,
        };
        let handler = handler.clone();
        tokio::spawn(async move {
            let mut buf = Vec::new();
            let mut tmp = [0u8; 1024];
            loop {
                match sock.read(&mut tmp).await {
                    Ok(0) => break,
                    Ok(n) => {
                        buf.extend_from_slice(&tmp[..n]);
                        if buf.windows(4).any(|w| w == b"\r\n\r\n") {
                            break;
                        }
                    }
                    Err(_) => break,
                }
            }

            let req = parse_request(&buf);
            let (status, headers, body) = {
                let mut guard = handler.lock().unwrap();
                guard(req)
            };

            let reason = match status {
                200 => "OK",
                206 => "Partial Content",
                404 => "Not Found",
                500 => "Internal Server Error",
                _ => "Status",
            };
            let mut out = format!("HTTP/1.1 {status} {reason}\r\n");
            for (k, v) in &headers {
                out.push_str(&format!("{k}: {v}\r\n"));
            }
            out.push_str(&format!("Content-Length: {}\r\n", body.len()));
            out.push_str("Connection: close\r\n\r\n");

            let _ = sock.write_all(out.as_bytes()).await;
            let _ = sock.write_all(&body).await;
        });
    }
}

fn parse_request(buf: &[u8]) -> Request {
    let text = String::from_utf8_lossy(buf);
    let mut lines = text.split("\r\n");
    // Skip the request line; only headers matter to the test handlers.
    lines.next();

    let mut headers = Vec::new();
    for line in lines {
        if line.is_empty() {
            break;
        }
        if let Some((k, v)) = line.split_once(':') {
            headers.push((k.trim().to_string(), v.trim().to_string()));
        }
    }

    Request { headers }
}
