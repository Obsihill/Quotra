//! Fixed-endpoint, read-only OAuth usage transport.
use super::{UsageResponse, UsageTransport, ANTHROPIC_BETA, USAGE_ENDPOINT};
use crate::Error;
use reqwest::{
    blocking::{Client, ClientBuilder},
    header::{HeaderValue, ACCEPT, AUTHORIZATION, RETRY_AFTER},
    redirect::Policy,
};
use std::{io::Read, time::Duration};

const MAX_RESPONSE_BYTES: u64 = 1024 * 1024;

#[cfg(test)]
#[path = "https_tests.rs"]
mod tests;

// Kept in one place so tests exercise exactly the production transport policy.
fn client_builder() -> ClientBuilder {
    Client::builder()
        .https_only(true)
        .connection_verbose(false) // Never emit wire-level request/response payloads.
        .redirect(Policy::none())
        .retry(reqwest::retry::never())
        .timeout(Duration::from_secs(10))
    // No cookie store is enabled; reqwest's default is not to retain cookies.
}

/// Blocking HTTPS adapter for OAuth usage only. Construction does not perform I/O.
/// It uses the platform TLS trust store and reqwest's default proxy discovery.
/// No redirects, cookies, token refresh, retries, credential files, or response
/// logging are used.
/// This synchronous client must not be dropped or run inside an async runtime; use
/// a blocking worker when integrating with async code.
pub struct HttpsUsageTransport {
    client: Client,
}

impl HttpsUsageTransport {
    pub fn new() -> Result<Self, Error> {
        Ok(Self {
            client: client_builder().build().map_err(|_| Error::Network)?,
        })
    }
}

impl UsageTransport for HttpsUsageTransport {
    fn get_usage(&mut self, endpoint: &str, bearer: &str) -> Result<UsageResponse, Error> {
        // Enforce the fixed endpoint here too, even when called outside fetch_read_only.
        if endpoint != USAGE_ENDPOINT {
            return Err(Error::UnsafeDiagnostic);
        }
        if bearer.is_empty()
            || bearer.len() > 16_384
            || !bearer.bytes().all(|b| (33..127).contains(&b))
        {
            return Err(Error::InvalidCredential);
        }
        let mut authorization = HeaderValue::from_str(&format!("Bearer {bearer}"))
            .map_err(|_| Error::InvalidCredential)?;
        // Ensure HTTP-layer diagnostics redact the secret header.
        authorization.set_sensitive(true);
        let mut response = self
            .client
            .get(USAGE_ENDPOINT)
            .header(AUTHORIZATION, authorization)
            .header(ACCEPT, "application/json")
            .header("anthropic-beta", ANTHROPIC_BETA)
            .send()
            .map_err(|_| Error::Network)?;
        let status = response.status().as_u16();
        let retry_after = response
            .headers()
            .get(RETRY_AFTER)
            .and_then(|v| v.to_str().ok())
            .map(str::to_owned);
        // Error bodies are never needed for usage classification and are discarded.
        let body = if (200..=299).contains(&status) {
            let mut bytes = Vec::new();
            response
                .by_ref()
                .take(MAX_RESPONSE_BYTES + 1)
                .read_to_end(&mut bytes)
                .map_err(|_| Error::Network)?;
            if bytes.len() as u64 > MAX_RESPONSE_BYTES {
                return Err(Error::InvalidResponse);
            }
            String::from_utf8(bytes).map_err(|_| Error::InvalidResponse)?
        } else {
            String::new()
        };
        Ok(UsageResponse {
            status,
            retry_after,
            body,
        })
    }
}
