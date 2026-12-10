//! Reset timestamp boundaries through the OpenCode Go usage fetch path.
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
fn normalizes_reset_epoch_to_milliseconds() {
    let cases = [
        ("1800000000", Some(1_800_000_000_000)),
        ("1800000000000", Some(1_800_000_000_000)),
        ("1.2349", Some(1_234)),
        ("253402300799999.5", Some(253_402_300_799_999)),
        ("0", None),
        ("null", None),
        (r#""1800000000""#, None),
    ];
    for (epoch, expected) in cases {
        let body = format!(
            r#"{{"usage":{{"monthly":{{"percent":30,"resetsAt":{epoch}}}}}}}"#
        );
        let mock = Mock { body: &body, calls: Cell::new(0) };
        let snapshot = opencode::fetch_with_key(&mock, " synthetic-key ").unwrap();
        let window = snapshot.primary.expect("monthly window");
        assert_eq!(window.used, 0.3);
        assert_eq!(window.resets_at.map(|t| t.timestamp_millis()), expected, "{epoch}");
        assert_eq!(mock.calls.get(), 1);
    }
}

#[test]
fn rejects_reset_epochs_after_the_supported_date_range() {
    for epoch in ["253402300800000", "1e100"] {
        let body = format!(
            r#"{{"usage":{{"monthly":{{"percent":30,"resetsAt":{epoch}}}}}}}"#
        );
        let mock = Mock { body: &body, calls: Cell::new(0) };
        let error = opencode::fetch_with_key(&mock, " synthetic-key ").unwrap_err();
        assert_eq!(error.to_string(), "OpenCode Go 사용량 응답 형식을 확인할 수 없습니다.");
        assert_eq!(mock.calls.get(), 1);
    }
}
