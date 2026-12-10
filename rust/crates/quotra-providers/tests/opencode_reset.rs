//! Synthetic corpus shared with the pinned C# in-memory ParseWindow oracle.
use quotra_providers::{http::{Request, Response, Transport}, opencode, ProviderError};
use std::cell::Cell;

struct Mock<'a> { body: &'a str, calls: Cell<usize> }
impl Transport for Mock<'_> {
    fn get(&self, request: Request<'_>) -> Result<Response, ProviderError> {
        assert_eq!(request.url, opencode::USAGE_URL);
        assert_eq!(request.bearer, "synthetic-key");
        self.calls.set(self.calls.get() + 1);
        Ok(Response { status: 200, body: self.body.into() })
    }
}

#[test]
fn opencode_reset_oracle_corpus_through_injected_fetch() {
    let mut count = 0;
    for line in include_str!("opencode-reset-cases.tsv").lines() {
        let fields: Vec<_> = line.split('\t').collect();
        assert_eq!(fields.len(), 3);
        let mock = Mock { body: fields[1], calls: Cell::new(0) };
        let actual = match opencode::fetch_with_key(&mock, " synthetic-key ") {
            Ok(snapshot) => {
                let window = snapshot.primary.expect("monthly window");
                assert_eq!(window.used, 0.3, "{}", fields[0]);
                assert!(snapshot.secondary.is_none());
                assert_eq!(snapshot.plan.as_deref(), Some("OpenCode Go"));
                assert_eq!(snapshot.history_key.as_deref(), Some("opencode-go-monthly"));
                format!("ok:{}", window.resets_at.map(|t| t.timestamp_millis().to_string()).unwrap_or_else(|| "null".into()))
            }
            Err(e) if e.to_string() == "월간 사용량을 확인할 수 없습니다." => "missing".into(),
            Err(e) if e.to_string() == "OpenCode Go 사용량 응답 형식을 확인할 수 없습니다." => "schema".into(),
            Err(e) => panic!("{}: unexpected error {e}", fields[0]),
        };
        assert_eq!(actual, fields[2], "{}", fields[0]);
        assert_eq!(mock.calls.get(), 1);
        count += 1;
    }
    assert_eq!(count, 25);
}
