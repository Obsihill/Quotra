//! Adapted from the user's quotra-widget/src/openai_credit.rs. The costs API
//! provides an estimate from a user-supplied starting balance, not a balance API.
use chrono::{DateTime, Utc};
use quotra_providers::{auth::CredentialStore, http::{HttpTransport, Request, Transport}};
use serde_json::Value;
use std::{collections::HashSet, sync::{atomic::{AtomicBool, Ordering}, mpsc::{self, SyncSender}, Arc, Mutex}, time::Duration};
use zeroize::Zeroizing;

pub(crate) const KEY: &str = "QUOTRA_OPENAI_ADMIN_API_KEY";
const BASE: &str = "QUOTRA_OPENAI_CREDIT_USD";
const SINCE: &str = "QUOTRA_OPENAI_CREDIT_AS_OF";
const INTERVAL: Duration = Duration::from_secs(300);

#[derive(Clone, Copy, Debug)]
enum ConfigError { Unavailable, Invalid }

struct Account { key: Zeroizing<String>, balance: f64, start: i64 }
impl Account {
    fn parse(key: String, balance: &str, since: &str) -> Option<Self> {
        let key = Zeroizing::new(key);
        let balance: f64 = balance.trim().parse().ok()?;
        let start = DateTime::parse_from_rfc3339(since.trim()).ok()?.timestamp();
        if key.trim().is_empty() || !(0.0..1_000_000.0).contains(&balance) || start <= 0 { return None; }
        Some(Self { key, balance, start })
    }
    fn configured() -> Result<Option<Self>, ConfigError> {
        if [KEY, BASE, SINCE].iter().any(|k| std::env::var_os(k).is_some()) {
            let key = Zeroizing::new(std::env::var(KEY).map_err(|_| ConfigError::Invalid)?);
            let base = std::env::var(BASE).map_err(|_| ConfigError::Invalid)?;
            let since = std::env::var(SINCE).map_err(|_| ConfigError::Invalid)?;
            return Self::parse(key.to_string(), &base, &since).map(Some).ok_or(ConfigError::Invalid);
        }
        Self::from_store(&crate::secret::SecretService)
    }
    fn from_store(store: &dyn CredentialStore) -> Result<Option<Self>, ConfigError> {
        let Some(saved) = store.load("Quotra.OpenAI.Usage.v1").map_err(|_| ConfigError::Unavailable)? else { return Ok(None); };
        let saved = Zeroizing::new(saved);
        let mut parts = saved.splitn(3, '|');
        let (balance, since, key) = (parts.next().ok_or(ConfigError::Invalid)?, parts.next().ok_or(ConfigError::Invalid)?, parts.next().ok_or(ConfigError::Invalid)?);
        Self::parse(key.to_owned(), balance, since).map(Some).ok_or(ConfigError::Invalid)
    }
    fn same_settings(&self, other: &Self) -> bool {
        self.key.as_str() == other.key.as_str() && self.balance == other.balance && self.start == other.start
    }
    fn estimate(&self, http: &(impl Transport + ?Sized), end: i64, stopped: &AtomicBool) -> Result<f64, &'static str> {
        if end <= self.start { return Err("기준 시각 확인"); }
        let base = format!("https://api.openai.com/v1/organization/costs?start_time={}&end_time={end}&limit=180", self.start);
        let mut url = base.clone();
        let mut spent = 0.0;
        let mut seen = HashSet::new();
        for _ in 0..24 {
            if stopped.load(Ordering::Acquire) { return Err("취소됨"); }
            let response = http.get(Request { url: &url, bearer: self.key.trim(), user_agent: Some("Quotra"), originator: None, account_id: None, timeout: Duration::from_secs(12) }).map_err(|_| "네트워크 오류")?;
            match response.status {
                200 => (), 400 | 422 => return Err("요청 형식 오류"), 401 => return Err("401 키 확인"),
                403 => return Err("403 접근 거부"), 429 => return Err("429 요청 제한"),
                500..=599 => return Err("서버 오류"), _ => return Err("HTTP 오류"),
            }
            let page: Value = serde_json::from_str(&response.body).map_err(|_| "JSON 오류")?;
            for bucket in page["data"].as_array().ok_or("데이터 오류")? {
                for row in bucket["results"].as_array().ok_or("결과 형식 오류")? {
                    let amount = &row["amount"];
                    if !amount["currency"].as_str().ok_or("통화 누락")?.eq_ignore_ascii_case("usd") { return Err("통화 확인"); }
                    spent += amount["value"].as_f64().or_else(|| amount["value"].as_str()?.parse().ok()).ok_or("금액 형식 오류")?;
                }
            }
            if !page["has_more"].as_bool().ok_or("페이지 오류")? {
                return spent.is_finite().then(|| (self.balance - spent.max(0.0)).max(0.0)).ok_or("금액 오류");
            }
            let cursor = page["next_page"].as_str().ok_or("페이지 누락")?;
            if cursor.is_empty() || !seen.insert(cursor.to_owned()) { return Err("페이지 오류"); }
            let encoded: String = cursor.bytes().map(|b| format!("%{b:02X}")).collect();
            url = format!("{base}&page={encoded}");
        }
        Err("기간 초과")
    }
}

struct Output { label: Option<String>, revision: u64, stopped: bool }
type Config = Arc<dyn Fn() -> Result<Option<Account>, ConfigError> + Send + Sync>;
type Estimate = Arc<dyn Fn(&Account, &AtomicBool) -> Result<f64, &'static str> + Send + Sync>;

pub(crate) struct Credit {
    output: Arc<Mutex<Output>>,
    wake: Option<SyncSender<()>>,
    stopped: Arc<AtomicBool>,
}
impl Credit {
    pub(crate) fn demo() -> Self { Self { output: Arc::new(Mutex::new(Output { label: Some("약 $24.80".into()), revision: 0, stopped: false })), wake: None, stopped: Arc::new(AtomicBool::new(false)) } }
    pub(crate) fn live() -> Result<Self, String> {
        Self::with_adapters(Arc::new(Account::configured), Arc::new(|account, stop| {
            let http = HttpTransport::new().map_err(|_| "HTTPS 오류")?;
            // The Windows reader waits when the baseline is the current second.
            // Poll instead of an unconditional sleep so shutdown is prompt.
            let started = std::time::Instant::now();
            while Utc::now().timestamp() == account.start && started.elapsed() < Duration::from_secs(1) {
                if stop.load(Ordering::Acquire) { return Err("취소됨"); }
                std::thread::sleep(Duration::from_millis(25));
            }
            account.estimate(&http, Utc::now().timestamp(), stop)
        }))
    }
    fn with_adapters(config: Config, estimate: Estimate) -> Result<Self, String> {
        let output = Arc::new(Mutex::new(Output { label: None, revision: 0, stopped: false }));
        let worker_output = output.clone();
        let (tx, rx) = mpsc::sync_channel(1);
        let stopped = Arc::new(AtomicBool::new(false));
        let stop_worker = stopped.clone();
        std::thread::Builder::new().name("quotra-credit".into()).spawn(move || {
            loop {
                if stop_worker.load(Ordering::Acquire) { break; }
                let revision = {
                    let mut state = worker_output.lock().unwrap();
                    if state.stopped { break; }
                    state.label = None;
                    state.revision
                };
                let account = config();
                if stop_worker.load(Ordering::Acquire) { break; }
                let result = match account {
                    Ok(Some(account)) => {
                        let value = estimate(&account, &stop_worker);
                        if stop_worker.load(Ordering::Acquire) { break; }
                        match config() {
                            Ok(Some(next)) if account.same_settings(&next) => Some(match value {
                                Ok(amount) => format!("약 ${amount:.2}"),
                                Err(reason) => format!("$ {reason}"),
                            }),
                            Err(ConfigError::Unavailable) => Some("$ 자격 증명 조회 오류".into()),
                            Err(ConfigError::Invalid) => Some("$ 설정 확인".into()),
                            _ => None, // Never publish a completion under changed settings.
                        }
                    }
                    Ok(None) => None,
                    Err(ConfigError::Unavailable) => Some("$ 자격 증명 조회 오류".into()),
                    Err(ConfigError::Invalid) => Some("$ 설정 확인".into()),
                };
                if stop_worker.load(Ordering::Acquire) { break; }
                {
                    let mut state = worker_output.lock().unwrap();
                    if state.stopped { break; }
                    if state.revision == revision { state.label = result; }
                }
                match rx.recv_timeout(INTERVAL) {
                    Ok(()) | Err(mpsc::RecvTimeoutError::Timeout) => (),
                    Err(mpsc::RecvTimeoutError::Disconnected) => break,
                }
            }
        }).map_err(|_| "credit worker could not start".to_owned())?;
        Ok(Self { output, wake: Some(tx), stopped })
    }
    pub(crate) fn get(&self) -> Option<String> { self.output.lock().unwrap().label.clone() }
    pub(crate) fn refresh(&self) {
        if let Some(tx) = &self.wake {
            let mut state = self.output.lock().unwrap();
            if state.stopped { return; }
            if let Some(revision) = state.revision.checked_add(1) { state.revision = revision; }
            else { state.stopped = true; self.stopped.store(true, Ordering::Release); }
            state.label = None;
            let _ = tx.try_send(());
        }
    }
    pub(crate) fn shutdown(&mut self) {
        let mut state = self.output.lock().unwrap();
        state.stopped = true;
        state.label = None;
        self.stopped.store(true, Ordering::Release);
        self.wake = None;
    }
}
impl Drop for Credit { fn drop(&mut self) { self.shutdown(); } }

#[cfg(test)]
mod tests {
    use super::*;
    use quotra_providers::{http::Response, ProviderError};
    use std::sync::Mutex;
    struct Fake(Mutex<Vec<&'static str>>);
    impl Transport for Fake {
        fn get(&self, req: Request<'_>) -> Result<Response, ProviderError> {
            assert!(req.url.starts_with("https://api.openai.com/v1/organization/costs?start_time=100&end_time=200"));
            assert!(!req.url.contains("fake-secret"));
            if req.url.contains("&page=") { assert!(req.url.ends_with("&page=%61%26%62")); }
            Ok(Response { status: 200, body: self.0.lock().unwrap().remove(0).into() })
        }
    }
    fn a() -> Account { Account { key: Zeroizing::new("fake-secret".into()), balance: 10.0, start: 100 } }
    #[test]
    fn estimated_credit_pages_and_cursor_are_safe() {
        let http = Fake(Mutex::new(vec![r#"{"data":[{"results":[{"amount":{"currency":"USD","value":2}}]}],"has_more":true,"next_page":"a&b"}"#, r#"{"data":[{"results":[{"amount":{"currency":"usd","value":"1.25"}}]}],"has_more":false}"#]));
        assert_eq!(a().estimate(&http, 200, &AtomicBool::new(false)), Ok(6.75));
    }
    #[test]
    fn malformed_or_partial_never_return_credit() {
        for data in ["{}", r#"{"data":[],"has_more":true}"#, r#"{"data":[{"results":[{"amount":{"currency":"EUR","value":2}}]}],"has_more":false}"#] {
            assert!(a().estimate(&Fake(Mutex::new(vec![data])), 200, &AtomicBool::new(false)).is_err());
        }
        assert!(a().estimate(&Fake(Mutex::new(vec![])), 100, &AtomicBool::new(false)).is_err());
        assert!(a().estimate(&Fake(Mutex::new(vec![])), 200, &AtomicBool::new(true)).is_err());
        assert!(Account::parse("key".into(), "NaN", "2026-01-01T00:00:00Z").is_none());
    }
    #[test]
    fn configured_credit_can_be_read_from_injected_store() {
        struct Store;
        impl CredentialStore for Store {
            fn load(&self, resource: &str) -> Result<Option<String>, ProviderError> {
                assert_eq!(resource, "Quotra.OpenAI.Usage.v1");
                Ok(Some("10|2026-01-01T00:00:00Z|synthetic".into()))
            }
            fn save(&self, _: &str, _: &str) -> Result<(), ProviderError> { panic!("read only"); }
            fn delete(&self, _: &str) -> Result<(), ProviderError> { panic!("read only"); }
        }
        let account = Account::from_store(&Store).unwrap().unwrap();
        assert_eq!(account.balance, 10.0);
        assert_eq!(account.key.as_str(), "synthetic");
        assert!(account.same_settings(&Account::from_store(&Store).unwrap().unwrap()));
        assert!(!account.same_settings(&a()));
    }

    #[test]
    fn credit_configuration_errors_are_distinct_and_do_not_leak_store_errors() {
        struct Store(u8);
        impl CredentialStore for Store {
            fn load(&self, _: &str) -> Result<Option<String>, ProviderError> {
                match self.0 {
                    0 => Ok(None),
                    1 => Err(ProviderError("synthetic private diagnostic".into())),
                    _ => Ok(Some("malformed synthetic entry".into())),
                }
            }
            fn save(&self, _: &str, _: &str) -> Result<(), ProviderError> { panic!("read only") }
            fn delete(&self, _: &str) -> Result<(), ProviderError> { panic!("read only") }
        }
        assert!(matches!(Account::from_store(&Store(0)), Ok(None)));
        assert!(matches!(Account::from_store(&Store(1)), Err(ConfigError::Unavailable)));
        assert!(matches!(Account::from_store(&Store(2)), Err(ConfigError::Invalid)));
        for (kind, expected) in [(1, "$ 자격 증명 조회 오류"), (2, "$ 설정 확인")] {
            let config: Config = Arc::new(move || Account::from_store(&Store(kind)));
            let estimate: Estimate = Arc::new(|_, _| panic!("must not query without valid settings"));
            let mut credit = Credit::with_adapters(config, estimate).unwrap();
            let end = std::time::Instant::now() + Duration::from_secs(3);
            while credit.get().is_none() { assert!(std::time::Instant::now() < end); std::thread::sleep(Duration::from_millis(2)); }
            assert_eq!(credit.get().as_deref(), Some(expected));
            credit.shutdown();
        }
    }

    #[test]
    fn worker_refresh_and_shutdown_discard_inflight_completions() {
        use std::sync::atomic::AtomicUsize;
        let key = Arc::new(Mutex::new("account-a"));
        let config_key = key.clone();
        let config: Config = Arc::new(move || Ok(Some(Account { key: Zeroizing::new(config_key.lock().unwrap().to_string()), balance: 10.0, start: 100 })));
        let (entered_tx, entered_rx) = mpsc::channel();
        let (release_tx, release_rx) = mpsc::channel();
        let release_rx = Arc::new(Mutex::new(release_rx));
        let calls = Arc::new(AtomicUsize::new(0));
        let worker_calls = calls.clone();
        let estimate: Estimate = Arc::new(move |account, _| {
            let n = worker_calls.fetch_add(1, Ordering::SeqCst);
            entered_tx.send((n, account.key.to_string())).unwrap();
            release_rx.lock().unwrap().recv_timeout(Duration::from_secs(3)).unwrap();
            Ok(if n == 0 { 9.0 } else { 7.0 })
        });
        let mut credit = Credit::with_adapters(config, estimate).unwrap();
        assert_eq!(entered_rx.recv_timeout(Duration::from_secs(3)).unwrap(), (0, "account-a".into()));
        *key.lock().unwrap() = "account-b";
        credit.refresh();
        release_tx.send(()).unwrap();
        assert_eq!(entered_rx.recv_timeout(Duration::from_secs(3)).unwrap(), (1, "account-b".into()));
        assert_eq!(credit.get(), None);
        release_tx.send(()).unwrap();
        let end = std::time::Instant::now() + Duration::from_secs(3);
        while credit.get().is_none() { assert!(std::time::Instant::now() < end); std::thread::sleep(Duration::from_millis(2)); }
        assert_eq!(credit.get().as_deref(), Some("약 $7.00"));
        credit.refresh();
        assert_eq!(entered_rx.recv_timeout(Duration::from_secs(3)).unwrap().0, 2);
        credit.shutdown();
        release_tx.send(()).unwrap();
        std::thread::sleep(Duration::from_millis(30));
        assert_eq!(credit.get(), None);
        credit.shutdown();
        assert_eq!(INTERVAL, Duration::from_secs(300));
    }

    #[test]
    fn pagination_stops_before_next_request_and_http_errors_are_safe() {
        struct Stops(AtomicBool);
        impl Transport for Stops {
            fn get(&self, _: Request<'_>) -> Result<Response, ProviderError> {
                self.0.store(true, Ordering::Release);
                Ok(Response { status: 200, body: r#"{"data":[],"has_more":true,"next_page":"x"}"#.into() })
            }
        }
        let stop = Stops(AtomicBool::new(false));
        assert_eq!(a().estimate(&stop, 200, &stop.0), Err("취소됨"));
        struct Status(u16);
        impl Transport for Status {
            fn get(&self, _: Request<'_>) -> Result<Response, ProviderError> {
                Ok(Response { status: self.0, body: "private synthetic data".into() })
            }
        }
        for (status, error) in [(401, "401 키 확인"), (403, "403 접근 거부"), (429, "429 요청 제한")] {
            assert_eq!(a().estimate(&Status(status), 200, &AtomicBool::new(false)), Err(error));
        }
    }
}
