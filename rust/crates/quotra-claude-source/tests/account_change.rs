use quotra_app_core::CatalogEntry;
use quotra_claude::{
    oauth::{parse_credential, Credential},
    usage::{CredentialSource, UsageResponse, UsageTransport},
    Error,
};
use quotra_claude_source::ClaudeSource;
use quotra_core::UsageHistory;
use quotra_runtime::{Coordinator, Event, SystemClock, UsageSource};
use std::{
    sync::{
        atomic::{AtomicBool, AtomicUsize, Ordering},
        mpsc, Arc,
    },
    time::{Duration, Instant},
};

struct SwitchingCredentials(Arc<AtomicBool>);
impl CredentialSource for SwitchingCredentials {
    fn read_credential(&mut self) -> Result<Credential, Error> {
        let token = if self.0.load(Ordering::SeqCst) {
            "synthetic-new"
        } else {
            "synthetic-old"
        };
        parse_credential(&format!(
            r#"{{"claudeAiOauth":{{"accessToken":"{token}"}}}}"#
        ))
    }
}
struct SwitchingTransport {
    started: mpsc::Sender<()>,
    release: mpsc::Receiver<()>,
    calls: Arc<AtomicUsize>,
}
impl UsageTransport for SwitchingTransport {
    fn get_usage(&mut self, _: &str, _: &str) -> Result<UsageResponse, Error> {
        let first = self.calls.fetch_add(1, Ordering::SeqCst) == 0;
        if first {
            self.started.send(()).unwrap();
            self.release.recv().unwrap();
        }
        Ok(UsageResponse {
            status: 200,
            retry_after: None,
            body: if first {
                r#"{"seven_day":{"utilization":90}}"#
            } else {
                r#"{"seven_day":{"utilization":10}}"#
            }
            .into(),
        })
    }
}
#[test]
fn coordinator_revision_and_checked_credentials_reject_old_account() {
    let changed = Arc::new(AtomicBool::new(false));
    let calls = Arc::new(AtomicUsize::new(0));
    let (started_tx, started_rx) = mpsc::channel();
    let (release_tx, release_rx) = mpsc::channel();
    let source: Arc<dyn UsageSource> = Arc::new(ClaudeSource::with_adapters(
        SwitchingCredentials(changed.clone()),
        SwitchingTransport {
            started: started_tx,
            release: release_rx,
            calls: calls.clone(),
        },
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
    started_rx.recv_timeout(Duration::from_secs(3)).unwrap();
    changed.store(true, Ordering::SeqCst);
    coordinator.clear_values("claude").unwrap();
    release_tx.send(()).unwrap();
    let end = Instant::now() + Duration::from_secs(3);
    loop {
        if let Event::StateChanged(state) = rx
            .recv_timeout(end.saturating_duration_since(Instant::now()))
            .unwrap()
        {
            let provider = &state.providers[0];
            assert_ne!(provider.primary.as_ref().map(|v| v.used), Some(0.9));
            if let Some(value) = &provider.primary {
                assert_eq!(value.used, 0.1);
                break;
            }
        }
    }
    assert_eq!(calls.load(Ordering::SeqCst), 2);
    coordinator.shutdown();
}
