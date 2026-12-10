//! Bounded HTTP implementation. The public production entry point is fail-closed.
//! A completed remote exchange can irreversibly rotate a token before any
//! durable local journal exists; do not enable it without the storage work.
use crate::{PendingRefresh, PreparedRefresh, MAX_JSON_BYTES, TOKEN_ENDPOINT};
use std::{fmt, io::Read, time::Duration};

pub const MAX_REQUEST_BYTES: usize = 64 * 1024;
pub const REQUEST_TIMEOUT: Duration = Duration::from_secs(15);
const PRODUCTION_ENABLED: bool = false;

/// All post-send failures are ambiguous, including HTTP errors: never retry blindly.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExchangeError {
    ProductionDisabled,
    RequestTooLarge,
    ClientUnavailable,
    RotationOutcomeUnknown,
}
impl fmt::Display for ExchangeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::ProductionDisabled => {
                "production exchange disabled: secure persistence unavailable"
            }
            Self::RequestTooLarge => "request exceeds size limit; not sent",
            Self::ClientUnavailable => "transport unavailable; not sent",
            Self::RotationOutcomeUnknown => {
                "rotation outcome unknown; do not retry, reconcile or reauthenticate"
            }
        })
    }
}
impl std::error::Error for ExchangeError {}

/// Explicit entry point, currently guaranteed to return `ProductionDisabled`
/// before opening a connection. There is no URL, proxy, or diagnostic override.
pub fn exchange_once(
    prepared: PreparedRefresh,
    now_ms: i64,
) -> Result<PendingRefresh, ExchangeError> {
    if !PRODUCTION_ENABLED {
        return Err(ExchangeError::ProductionDisabled);
    }
    exchange_at(prepared, now_ms, TOKEN_ENDPOINT, REQUEST_TIMEOUT)
}

// Only exchange_once can reach this in production, with the fixed URL above.
// The configurable URL is private and called with loopback exclusively in unit tests.
fn exchange_at(
    prepared: PreparedRefresh,
    now_ms: i64,
    endpoint: &str,
    timeout: Duration,
) -> Result<PendingRefresh, ExchangeError> {
    #[cfg(test)]
    {
        let url = reqwest::Url::parse(endpoint).expect("test endpoint must be a URL");
        assert_eq!(url.scheme(), "http");
        assert_eq!(url.host_str(), Some("127.0.0.1"));
        assert!(url.port().is_some());
        assert!(url.username().is_empty() && url.password().is_none());
    }
    let body = prepared.request_body();
    if body.expose().len() > MAX_REQUEST_BYTES {
        return Err(ExchangeError::RequestTooLarge);
    }
    let client = reqwest::blocking::Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .retry(reqwest::retry::never())
        .timeout(timeout)
        .build()
        .map_err(|_| ExchangeError::ClientUnavailable)?;
    let mut response = client
        .post(endpoint)
        .header(reqwest::header::ACCEPT, "application/json")
        .header(
            reqwest::header::CONTENT_TYPE,
            "application/json; charset=utf-8",
        )
        .body(body.expose().to_owned())
        .send()
        .map_err(|_| ExchangeError::RotationOutcomeUnknown)?;
    if !response.status().is_success() {
        return Err(ExchangeError::RotationOutcomeUnknown);
    }
    if response
        .content_length()
        .is_some_and(|len| len > MAX_JSON_BYTES as u64)
    {
        return Err(ExchangeError::RotationOutcomeUnknown);
    }
    let mut bytes = Vec::new();
    (&mut response)
        .take(MAX_JSON_BYTES as u64 + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| ExchangeError::RotationOutcomeUnknown)?;
    if bytes.len() > MAX_JSON_BYTES {
        return Err(ExchangeError::RotationOutcomeUnknown);
    }
    let text = std::str::from_utf8(&bytes).map_err(|_| ExchangeError::RotationOutcomeUnknown)?;
    prepared
        .stage(text, now_ms)
        .map_err(|_| ExchangeError::RotationOutcomeUnknown)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        io::{Read, Write},
        net::TcpListener,
        thread,
    };
    const CREDENTIAL: &str = r#"{"claudeAiOauth":{"accessToken":"synthetic-access","refreshToken":"synthetic-refresh","expiresAt":1000}}"#;
    fn prepared() -> PreparedRefresh {
        PreparedRefresh::prepare(CREDENTIAL).unwrap()
    }
    fn server(
        reply: &[u8],
        delay: Duration,
        timeout: Duration,
    ) -> (Result<PendingRefresh, ExchangeError>, String) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        assert!(addr.ip().is_loopback());
        let reply = reply.to_vec();
        let worker = thread::spawn(move || {
            let (mut stream, peer) = listener.accept().unwrap();
            assert!(peer.ip().is_loopback());
            stream
                .set_read_timeout(Some(Duration::from_secs(2)))
                .unwrap();
            let mut data = Vec::new();
            loop {
                let mut buf = [0; 2048];
                let n = stream.read(&mut buf).unwrap();
                assert_ne!(n, 0);
                data.extend_from_slice(&buf[..n]);
                if let Some(pos) = data.windows(4).position(|w| w == b"\r\n\r\n") {
                    let headers = String::from_utf8_lossy(&data[..pos]);
                    let len: usize = headers
                        .lines()
                        .find_map(|line| {
                            line.to_ascii_lowercase()
                                .strip_prefix("content-length:")
                                .map(|n| n.trim().parse().unwrap())
                        })
                        .unwrap();
                    if data.len() >= pos + 4 + len {
                        break;
                    }
                }
            }
            thread::sleep(delay);
            let _ = stream.write_all(&reply);
            String::from_utf8(data).unwrap()
        });
        let result = exchange_at(
            prepared(),
            2_000,
            &format!("http://{addr}/v1/oauth/token"),
            timeout,
        );
        (result, worker.join().unwrap())
    }
    #[test]
    fn production_is_disabled_before_any_network() {
        assert!(!std::hint::black_box(PRODUCTION_ENABLED));
        assert_eq!(
            exchange_once(prepared(), 2_000).unwrap_err(),
            ExchangeError::ProductionDisabled
        );
        assert_eq!(TOKEN_ENDPOINT, "https://platform.claude.com/v1/oauth/token");
    }
    #[test]
    fn loopback_sends_exact_contract_and_stages_success() {
        let body = r#"{"access_token":"synthetic-new","expires_in":3600,"scope":"a"}"#;
        let response = format!(
            "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
            body.len(),
            body
        );
        let (result, request) = server(response.as_bytes(), Duration::ZERO, Duration::from_secs(2));
        assert!(result.is_ok());
        let (head, body) = request.split_once("\r\n\r\n").unwrap();
        assert!(head.starts_with("POST /v1/oauth/token HTTP/1.1\r\n"));
        let head = head.to_ascii_lowercase();
        assert!(head.contains("accept: application/json\r\n"));
        assert!(head.contains("content-type: application/json; charset=utf-8\r\n"));
        assert!(!head.contains("authorization:"));
        assert!(!head.contains("cookie:"));
        assert_eq!(
            serde_json::from_str::<serde_json::Value>(body).unwrap(),
            serde_json::json!({"grant_type":"refresh_token","refresh_token":"synthetic-refresh","client_id":crate::CLIENT_ID})
        );
    }
    #[test]
    fn redirect_and_status_never_trigger_a_second_request() {
        for redirect in [true, false] {
            let listener = TcpListener::bind("127.0.0.1:0").unwrap();
            let destination = TcpListener::bind("127.0.0.1:0").unwrap();
            let addr = listener.local_addr().unwrap();
            let dest_addr = destination.local_addr().unwrap();
            assert!(addr.ip().is_loopback() && dest_addr.ip().is_loopback());
            let worker = thread::spawn(move || {
                let (mut stream, peer) = listener.accept().unwrap();
                assert!(peer.ip().is_loopback());
                let mut buf = [0; 4096];
                let _ = stream.read(&mut buf).unwrap();
                let response = if redirect {
                    format!("HTTP/1.1 302 Found\r\nLocation: http://{dest_addr}/trap\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")
                } else {
                    "HTTP/1.1 503 Unavailable\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                        .to_string()
                };
                stream.write_all(response.as_bytes()).unwrap();
                listener.set_nonblocking(true).unwrap();
                thread::sleep(Duration::from_millis(200));
                assert_eq!(
                    listener.accept().unwrap_err().kind(),
                    std::io::ErrorKind::WouldBlock
                );
            });
            destination.set_nonblocking(true).unwrap();
            let result = exchange_at(
                prepared(),
                2_000,
                &format!("http://{addr}/v1/oauth/token"),
                Duration::from_secs(2),
            );
            assert_eq!(result.unwrap_err(), ExchangeError::RotationOutcomeUnknown);
            worker.join().unwrap();
            assert_eq!(
                destination.accept().unwrap_err().kind(),
                std::io::ErrorKind::WouldBlock
            );
        }
    }
    #[test]
    fn streaming_body_limits_and_deadline_are_enforced() {
        for oversize in [false, true] {
            let listener = TcpListener::bind("127.0.0.1:0").unwrap();
            let addr = listener.local_addr().unwrap();
            assert!(addr.ip().is_loopback());
            let worker = thread::spawn(move || {
                let (mut stream, peer) = listener.accept().unwrap();
                assert!(peer.ip().is_loopback());
                stream
                    .set_read_timeout(Some(Duration::from_secs(2)))
                    .unwrap();
                let mut buf = [0; 4096];
                let _ = stream.read(&mut buf).unwrap();
                if oversize {
                    stream.write_all(b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n").unwrap();
                    let chunk = vec![b'x'; MAX_JSON_BYTES + 1];
                    let _ = write!(stream, "{:x}\r\n", chunk.len());
                    let _ = stream.write_all(&chunk);
                    let _ = stream.write_all(b"\r\n0\r\n\r\n");
                } else {
                    stream
                        .write_all(
                            b"HTTP/1.1 200 OK\r\nContent-Length: 100\r\nConnection: close\r\n\r\n{",
                        )
                        .unwrap();
                    thread::sleep(Duration::from_millis(300));
                }
            });
            let timeout = if oversize {
                Duration::from_secs(3)
            } else {
                Duration::from_millis(100)
            };
            let result = exchange_at(
                prepared(),
                2_000,
                &format!("http://{addr}/v1/oauth/token"),
                timeout,
            );
            assert_eq!(result.unwrap_err(), ExchangeError::RotationOutcomeUnknown);
            worker.join().unwrap();
        }
    }
    #[test]
    fn failures_and_timeouts_are_ambiguous_and_redacted() {
        for response in [
            b"HTTP/1.1 401 Unauthorized\r\nContent-Length: 17\r\nConnection: close\r\n\r\nsynthetic-refresh".as_slice(),
            b"HTTP/1.1 302 Found\r\nLocation: http://127.0.0.1:1/\r\nContent-Length: 0\r\nConnection: close\r\n\r\n".as_slice(),
            b"HTTP/1.1 200 OK\r\nContent-Length: 1048577\r\nConnection: close\r\n\r\n".as_slice(),
            b"HTTP/1.1 200 OK\r\nContent-Length: 17\r\nConnection: close\r\n\r\nsynthetic-refresh".as_slice(),
        ] {
            let (result, _) = server(response, Duration::ZERO, Duration::from_secs(2));
            let err = result.unwrap_err();
            assert_eq!(err, ExchangeError::RotationOutcomeUnknown);
            assert!(!format!("{err} {err:?}").contains("synthetic"));
        }
        let (result, _) = server(b"", Duration::from_millis(300), Duration::from_millis(80));
        assert_eq!(result.unwrap_err(), ExchangeError::RotationOutcomeUnknown);
    }
}
