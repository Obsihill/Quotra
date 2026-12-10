use super::*;
use crate::{
    oauth,
    usage::{fetch_read_only, UsageBackoff},
};
use rustls::{
    pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer},
    ServerConfig, ServerConnection, StreamOwned,
};
use std::{
    io::{Read, Write},
    net::{SocketAddr, TcpListener},
    sync::{mpsc, Arc},
    thread,
    time::{Duration, Instant},
};

const NOW: i64 = 1_800_000_000;
const TOKEN: &str = "synthetic-access-test-only";
const CA: &[u8] = include_bytes!("../../tests/fixtures/local-test-ca.pem");
const CERT: &[u8] = include_bytes!("../../tests/fixtures/local-test-server-cert.der");
const KEY: &[u8] = include_bytes!("../../tests/fixtures/local-test-server-key.der");

fn server_config() -> Arc<ServerConfig> {
    Arc::new(
        ServerConfig::builder()
            .with_no_client_auth()
            .with_single_cert(
                vec![CertificateDer::from(CERT.to_vec())],
                PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(KEY.to_vec())),
            )
            .unwrap(),
    )
}

fn credential() -> oauth::Credential {
    oauth::parse_credential(&format!(r#"{{"claudeAiOauth":{{"accessToken":"{TOKEN}","refreshToken":"synthetic-refresh-test-only","expiresAt":{},"subscriptionType":"max","scopes":["user:profile"]}}}}"#, (NOW + 3600) * 1000)).unwrap()
}

// Only loopback, a private test root and an explicit host mapping. No DNS, proxies,
// real credentials, or public connections are involved. The production policy
// is identical except for these test-only trust/resolution changes.
fn local_client(addr: SocketAddr, trust_test_ca: bool) -> HttpsUsageTransport {
    let mut builder = client_builder()
        .no_proxy()
        .resolve("api.anthropic.com", addr);
    if trust_test_ca {
        builder = builder.add_root_certificate(reqwest::Certificate::from_pem(CA).unwrap());
    }
    HttpsUsageTransport {
        client: builder.build().unwrap(),
    }
}

fn server(
    responses: Vec<Vec<u8>>,
) -> (
    SocketAddr,
    mpsc::Receiver<Vec<String>>,
    thread::JoinHandle<()>,
) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    listener.set_nonblocking(true).unwrap();
    let (tx, rx) = mpsc::channel();
    let join = thread::spawn(move || {
        let config = server_config();
        let mut requests = Vec::new();
        for response in responses {
            let deadline = Instant::now() + Duration::from_secs(15);
            let stream = loop {
                match listener.accept() {
                    Ok((stream, _)) => break Some(stream),
                    Err(e)
                        if e.kind() == std::io::ErrorKind::WouldBlock
                            && Instant::now() < deadline =>
                    {
                        thread::sleep(Duration::from_millis(10))
                    }
                    _ => break None,
                }
            };
            let Some(stream) = stream else { break };
            stream.set_nonblocking(false).unwrap();
            stream
                .set_read_timeout(Some(Duration::from_secs(12)))
                .unwrap();
            stream
                .set_write_timeout(Some(Duration::from_secs(12)))
                .unwrap();
            let mut tls = StreamOwned::new(ServerConnection::new(config.clone()).unwrap(), stream);
            let mut request = Vec::new();
            let mut buf = [0; 1024];
            while !request.ends_with(b"\r\n\r\n") && request.len() < 32 * 1024 {
                let Ok(n) = tls.read(&mut buf) else { break };
                if n == 0 {
                    break;
                }
                request.extend_from_slice(&buf[..n]);
            }
            if request.is_empty() {
                break;
            }
            requests.push(String::from_utf8(request).unwrap());
            let _ = tls.write_all(&response);
            let _ = tls.flush();
        }
        tx.send(requests).unwrap();
    });
    (address, rx, join)
}

fn response(status: &str, extra: &str, body: &[u8]) -> Vec<u8> {
    let mut out = format!(
        "HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n{extra}\r\n",
        body.len()
    )
    .into_bytes();
    out.extend_from_slice(body);
    out
}

#[test]
fn local_tls_real_adapter_usage_headers_cookies_and_backoff() {
    let (address, rx, join) = server(vec![
        response(
            "200 OK",
            "Set-Cookie: sessionKey=synthetic-server-cookie\r\n",
            br#"{"seven_day":{"utilization":42},"five_hour":{"utilization":12}}"#,
        ),
        response(
            "429 Too Many Requests",
            "Retry-After: 600\r\n",
            b"synthetic-private-error-body",
        ),
    ]);
    let mut transport = local_client(address, true);
    let mut backoff = UsageBackoff::default();
    let c = credential();
    let snapshot = fetch_read_only(&mut transport, &c, USAGE_ENDPOINT, NOW, &mut backoff).unwrap();
    assert_eq!(snapshot.primary.used, 0.42);
    assert_eq!(snapshot.secondary.unwrap().used, 0.12);
    assert_eq!(snapshot.plan.as_deref(), Some("Claude Max"));
    assert_eq!(
        fetch_read_only(&mut transport, &c, USAGE_ENDPOINT, NOW, &mut backoff),
        Err(Error::RateLimited {
            retry_at: NOW + 600
        })
    );
    assert_eq!(
        fetch_read_only(&mut transport, &c, USAGE_ENDPOINT, NOW + 1, &mut backoff),
        Err(Error::RateLimited {
            retry_at: NOW + 600
        })
    );
    let requests = rx.recv_timeout(Duration::from_secs(5)).unwrap();
    join.join().unwrap();
    assert_eq!(requests.len(), 2);
    for request in requests {
        let lower = request.to_ascii_lowercase();
        assert!(lower.starts_with("get /api/oauth/usage http/1.1\r\n"));
        assert!(lower.contains("host: api.anthropic.com\r\n"));
        assert!(lower.contains(&format!("authorization: bearer {TOKEN}\r\n")));
        assert!(lower.contains("accept: application/json\r\n"));
        assert!(lower.contains("anthropic-beta: oauth-2025-04-20\r\n"));
        assert!(!lower.contains("cookie:"));
        assert!(!lower.contains("user-agent:"));
    }
}

#[test]
fn fixed_endpoint_rejected_before_network_and_header_injection_rejected() {
    let mut transport = HttpsUsageTransport::new().unwrap(); // construction only; never sends
    for url in [
        "http://127.0.0.1:9/",
        "https://api.anthropic.com/api/oauth/usage?x=1",
        "https://evil.invalid/",
    ] {
        assert!(matches!(
            transport.get_usage(url, TOKEN),
            Err(Error::UnsafeDiagnostic)
        ));
    }
    for bad in ["", "fake\r\nCookie: bad", "bad token", "한글"] {
        assert!(matches!(
            transport.get_usage(USAGE_ENDPOINT, bad),
            Err(Error::InvalidCredential)
        ));
    }
}

#[test]
fn local_tls_redirect_is_not_followed_and_error_body_is_discarded() {
    let (address, rx, join) = server(vec![response(
        "302 Found",
        "Location: /api/oauth/usage?redirected=1\r\n",
        b"synthetic-secret-body",
    )]);
    let mut transport = local_client(address, true);
    let response = transport.get_usage(USAGE_ENDPOINT, TOKEN).unwrap();
    assert_eq!(response.status, 302);
    assert!(response.body.is_empty());
    let requests = rx.recv_timeout(Duration::from_secs(5)).unwrap();
    join.join().unwrap();
    assert_eq!(requests.len(), 1);
}

#[test]
fn tls_rejects_untrusted_local_certificate_and_error_is_sanitized() {
    let (address, rx, join) = server(vec![response("200 OK", "", b"{}")]);
    let error = local_client(address, false)
        .get_usage(USAGE_ENDPOINT, TOKEN)
        .err()
        .unwrap();
    assert_eq!(error, Error::Network);
    assert!(!error.to_string().contains(TOKEN));
    assert!(!format!("{error:?}").contains(TOKEN));
    let requests = rx.recv_timeout(Duration::from_secs(5)).unwrap();
    join.join().unwrap();
    assert!(requests.is_empty());
}

#[test]
fn successful_invalid_and_oversized_bodies_fail_closed() {
    for body in [vec![0xff], vec![b'x'; MAX_RESPONSE_BYTES as usize + 1]] {
        let (address, rx, join) = server(vec![response("200 OK", "", &body)]);
        let result = local_client(address, true).get_usage(USAGE_ENDPOINT, TOKEN);
        assert!(matches!(result, Err(Error::InvalidResponse)));
        assert_eq!(rx.recv_timeout(Duration::from_secs(5)).unwrap().len(), 1);
        join.join().unwrap();
    }
}

#[test]
fn checked_query_rejects_account_changes_and_failed_rereads() {
    use crate::usage::{fetch_read_only_checked, CredentialSource};
    struct Source {
        reads: usize,
        values: Vec<Result<oauth::Credential, Error>>,
    }
    impl CredentialSource for Source {
        fn read_credential(&mut self) -> Result<oauth::Credential, Error> {
            let result = self.values[self.reads].clone();
            self.reads += 1;
            result
        }
    }
    let body = br#"{"seven_day":{"utilization":42}}"#;
    let (address, rx, join) = server(vec![
        response("200 OK", "", body),
        response("200 OK", "", body),
        response("200 OK", "", body),
    ]);
    let mut transport = local_client(address, true);
    let original = credential();
    let changed = oauth::parse_credential(
        r#"{"claudeAiOauth":{"accessToken":"synthetic-other","scopes":["user:profile"]}}"#,
    )
    .unwrap();
    for (next, expected) in [
        (Ok(original.clone()), Ok(())),
        (Ok(changed), Err(Error::AccountChanged)),
        (Err(Error::NotConnected), Err(Error::AccountChanged)),
    ] {
        let mut source = Source {
            reads: 0,
            values: vec![Ok(original.clone()), next],
        };
        let result = fetch_read_only_checked(
            &mut source,
            &mut transport,
            USAGE_ENDPOINT,
            NOW,
            &mut UsageBackoff::default(),
        );
        assert_eq!(result.map(|_| ()), expected);
        assert_eq!(source.reads, 2);
    }
    let mut source = Source {
        reads: 0,
        values: vec![Ok(original)],
    };
    assert_eq!(
        fetch_read_only_checked(
            &mut source,
            &mut transport,
            "http://127.0.0.1/",
            NOW,
            &mut UsageBackoff::default()
        ),
        Err(Error::UnsafeDiagnostic)
    );
    assert_eq!(source.reads, 0);
    assert_eq!(rx.recv_timeout(Duration::from_secs(5)).unwrap().len(), 3);
    join.join().unwrap();
}

#[test]
fn production_timeout_covers_a_stalled_response_body() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    let join = thread::spawn(move || {
        let config = server_config();
        let (stream, _) = listener.accept().unwrap();
        stream
            .set_read_timeout(Some(Duration::from_secs(12)))
            .unwrap();
        let mut tls = StreamOwned::new(ServerConnection::new(config).unwrap(), stream);
        let mut request = Vec::new();
        let mut buf = [0; 1024];
        while !request.ends_with(b"\r\n\r\n") {
            let n = tls.read(&mut buf).unwrap();
            if n == 0 {
                return;
            }
            request.extend_from_slice(&buf[..n]);
        }
        tls.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\n")
            .unwrap();
        tls.flush().unwrap();
        thread::sleep(Duration::from_secs(11));
    });
    let start = Instant::now();
    let result = local_client(address, true).get_usage(USAGE_ENDPOINT, TOKEN);
    let elapsed = start.elapsed();
    assert!(matches!(result, Err(Error::Network)));
    assert!(elapsed >= Duration::from_secs(8) && elapsed < Duration::from_secs(15));
    join.join().unwrap();
}

#[test]
fn local_tls_unauthorized_and_malformed_responses_are_sanitized() {
    for (wire, expected) in [
        (
            response("401 Unauthorized", "", b"synthetic-private-error"),
            Error::NotConnected,
        ),
        (
            response("403 Forbidden", "", b"synthetic-private-error"),
            Error::Forbidden,
        ),
        (
            response("200 OK", "", b"synthetic-private-invalid-json"),
            Error::InvalidResponse,
        ),
    ] {
        let (address, rx, join) = server(vec![wire]);
        let result = fetch_read_only(
            &mut local_client(address, true),
            &credential(),
            USAGE_ENDPOINT,
            NOW,
            &mut UsageBackoff::default(),
        );
        let error = result.unwrap_err();
        assert_eq!(error, expected);
        assert!(!error.to_string().contains("synthetic"));
        assert_eq!(rx.recv_timeout(Duration::from_secs(5)).unwrap().len(), 1);
        join.join().unwrap();
    }
}
