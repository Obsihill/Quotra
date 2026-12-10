use quotra_app_core::CatalogEntry;
use quotra_claude::{
    oauth::{parse_credential, Credential},
    usage::{CredentialSource, UsageResponse, UsageTransport},
    Error,
};
use quotra_claude_source::ClaudeSource;
use quotra_core::UsageHistory;
use quotra_runtime::{Coordinator, Event, StateView, SystemClock, UsageSource};
use std::{
    collections::VecDeque,
    sync::{mpsc, Arc},
    time::{Duration, Instant},
};

struct Credentials;
impl CredentialSource for Credentials {
    fn read_credential(&mut self) -> Result<Credential, Error> {
        parse_credential(
            r#"{"claudeAiOauth":{"accessToken":"test-only-token","subscriptionType":"pro","scopes":["user:profile"]}}"#,
        )
    }
}
struct Transport(VecDeque<UsageResponse>);
impl UsageTransport for Transport {
    fn get_usage(&mut self, _: &str, _: &str) -> Result<UsageResponse, Error> {
        Ok(self.0.pop_front().unwrap())
    }
}
fn response(status: u16, body: &str) -> UsageResponse {
    UsageResponse {
        status,
        body: body.into(),
        retry_after: None,
    }
}
fn changed(rx: &mpsc::Receiver<Event>, predicate: impl Fn(&StateView) -> bool) -> StateView {
    let end = Instant::now() + Duration::from_secs(3);
    loop {
        if let Event::StateChanged(state) = rx
            .recv_timeout(end.saturating_duration_since(Instant::now()))
            .unwrap()
        {
            if predicate(&state) {
                return state;
            }
        }
    }
}
#[test]
fn coordinator_applies_success_preserves_on_forbidden_and_clears_on_401() {
    let source: Arc<dyn UsageSource> = Arc::new(ClaudeSource::with_adapters(
        Credentials,
        Transport(
            vec![
                response(200, r#"{"seven_day":{"utilization":42}}"#),
                response(403, "secret body"),
                response(401, "secret body"),
            ]
            .into(),
        ),
    ));
    let mut coordinator = Coordinator::new(
        vec![CatalogEntry {
            id: "claude".into(),
            ..Default::default()
        }],
        vec![("claude".into(), source)],
        Arc::new(UsageHistory::new()),
        Arc::new(SystemClock::default()),
    )
    .unwrap();
    let rx = coordinator.subscribe();
    coordinator.start().unwrap();
    let state = changed(&rx, |s| s.providers[0].primary.is_some());
    assert_eq!(state.providers[0].primary.as_ref().unwrap().used, 0.42);
    assert_eq!(state.providers[0].plan, "Claude Pro");
    coordinator.request_refresh().unwrap();
    let state = changed(&rx, |s| s.providers[0].error.is_some());
    assert!(state.providers[0].linked);
    assert_eq!(state.providers[0].primary.as_ref().unwrap().used, 0.42);
    assert!(state.providers[0].error.as_ref().unwrap().contains("403"));
    coordinator.request_refresh().unwrap();
    let state = changed(&rx, |s| !s.providers[0].linked);
    assert!(state.providers[0].primary.is_none());
    assert!(state.providers[0].history_key.is_none());
    assert!(state.providers[0].error.is_none());
    assert!(!format!("{state:?}").contains("secret body"));
    coordinator.shutdown();
}

struct BlockedCredentials {
    started: mpsc::Sender<()>,
    release: mpsc::Receiver<()>,
    dropped: mpsc::Sender<()>,
}
impl Drop for BlockedCredentials {
    fn drop(&mut self) {
        let _ = self.dropped.send(());
    }
}
impl CredentialSource for BlockedCredentials {
    fn read_credential(&mut self) -> Result<Credential, Error> {
        self.started.send(()).unwrap();
        self.release.recv().unwrap();
        Credentials.read_credential()
    }
}
struct NeverTransport(Arc<std::sync::atomic::AtomicUsize>);
impl UsageTransport for NeverTransport {
    fn get_usage(&mut self, _: &str, _: &str) -> Result<UsageResponse, Error> {
        self.0.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        Err(Error::Network)
    }
}
#[test]
fn coordinator_shutdown_does_not_wait_for_stuck_read_or_send_after_cancel() {
    let (started_tx, started_rx) = mpsc::channel();
    let (release_tx, release_rx) = mpsc::channel();
    let (dropped_tx, dropped_rx) = mpsc::channel();
    let calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let source: Arc<dyn UsageSource> = Arc::new(ClaudeSource::with_adapters(
        BlockedCredentials {
            started: started_tx,
            release: release_rx,
            dropped: dropped_tx,
        },
        NeverTransport(calls.clone()),
    ));
    let mut coordinator = Coordinator::new(
        vec![CatalogEntry {
            id: "claude".into(),
            ..Default::default()
        }],
        vec![("claude".into(), source)],
        Arc::new(UsageHistory::new()),
        Arc::new(SystemClock::default()),
    )
    .unwrap();
    coordinator.start().unwrap();
    started_rx.recv_timeout(Duration::from_secs(3)).unwrap();
    let start = Instant::now();
    coordinator.shutdown();
    assert!(start.elapsed() < Duration::from_secs(1));
    release_tx.send(()).unwrap();
    drop(coordinator);
    dropped_rx.recv_timeout(Duration::from_secs(2)).unwrap();
    assert_eq!(calls.load(std::sync::atomic::Ordering::SeqCst), 0);
}
