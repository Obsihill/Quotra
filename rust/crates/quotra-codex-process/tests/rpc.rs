use quotra_codex_process::rpc::{deadline_after, Error, Exchange, MAX_CHUNK, MAX_FRAME};
use serde_json::{json, Value};
use std::{
    sync::atomic::{AtomicBool, Ordering},
    time::{Duration, Instant},
};

fn new(id: i64, cap: usize) -> Exchange {
    Exchange::new(
        &json!({"id":id,"method":"test"}),
        deadline_after(Duration::from_secs(10)).unwrap(),
        cap,
    )
    .unwrap()
}
fn sent(e: &mut Exchange, c: &AtomicBool) -> Vec<u8> {
    let mut collected = Vec::new();
    loop {
        let pending = e.pending_write(c).unwrap();
        if pending.is_empty() {
            break;
        }
        let n = pending.len().min(3);
        collected.extend_from_slice(&pending[..n]);
        e.wrote(n, c).unwrap();
    }
    collected
}

#[test]
fn fragmented_write_and_read_ignore_notifications_preserve_suffix() {
    let c = AtomicBool::new(false);
    let mut e = new(7, 256);
    let out = sent(&mut e, &c);
    assert_eq!(out.last(), Some(&b'\n'));
    assert_eq!(
        serde_json::from_slice::<Value>(&out).unwrap(),
        json!({"id":7,"method":"test"})
    );
    let input = "{\"method\":\"notice\"}\n{\"id\":99,\"result\":0}\n{\"id\":7,\"result\":\"한글\"}\n{\"id\":8,\"result\":1}\n".as_bytes();
    let mut position = 0;
    while e.result(&c).unwrap().is_none() {
        let end = (position + 2).min(input.len());
        position += e.receive(&input[position..end], &c).unwrap();
    }
    assert_eq!(e.result(&c).unwrap(), Some(&json!("한글")));
    assert_eq!(&input[position..], b"{\"id\":8,\"result\":1}\n");
}

#[test]
fn exact_limit_and_oversized_input_are_checked_before_accumulation() {
    let c = AtomicBool::new(false);
    let line = b"{\"id\":1,\"result\":null}          ";
    let mut e = new(1, line.len());
    sent(&mut e, &c);
    for byte in line {
        assert_eq!(e.receive(&[*byte], &c), Ok(1));
    }
    assert_eq!(e.receive(b"\n", &c), Ok(1));
    assert_eq!(e.result(&c).unwrap(), Some(&Value::Null));
    let mut e = new(1, line.len());
    sent(&mut e, &c);
    assert_eq!(e.receive(&vec![b'x'; line.len()], &c), Ok(line.len()));
    assert_eq!(e.receive(b"x", &c), Err(Error::FrameTooLarge));
    assert_eq!(e.result(&c), Err(Error::FrameTooLarge));
    let mut e = new(1, 100);
    sent(&mut e, &c);
    assert_eq!(
        e.receive(&vec![b'x'; MAX_CHUNK + 1], &c),
        Err(Error::InvalidProgress)
    );
}

#[test]
fn malformed_error_missing_result_and_eof_fail_closed() {
    let c = AtomicBool::new(false);
    for (line, expected) in [
        (b"not json\n".as_slice(), Error::InvalidJson),
        (
            b"{\"id\":1,\"error\":null}\n".as_slice(),
            Error::RemoteError,
        ),
        (b"{\"id\":1}\n".as_slice(), Error::MissingResult),
        (b"\xff\n".as_slice(), Error::InvalidJson),
    ] {
        let mut e = new(1, 100);
        sent(&mut e, &c);
        assert_eq!(e.receive(line, &c), Err(expected));
        assert_eq!(e.eof(&c), Err(expected));
    }
    let mut e = new(1, 100);
    sent(&mut e, &c);
    e.receive(b"{\"id\":1", &c).unwrap();
    assert_eq!(e.eof(&c), Err(Error::UnexpectedEof));
}

#[test]
fn cancellation_and_shared_deadline_apply_to_write_and_read() {
    let c = AtomicBool::new(false);
    let mut e = new(1, 100);
    e.wrote(1, &c).unwrap();
    c.store(true, Ordering::Release);
    assert_eq!(e.pending_write(&c), Err(Error::Cancelled));
    c.store(false, Ordering::Release);
    assert_eq!(e.pending_write(&c), Err(Error::Cancelled));
    let mut e = new(1, 100);
    sent(&mut e, &c);
    c.store(true, Ordering::Release);
    assert_eq!(e.receive(b"{}\n", &c), Err(Error::Cancelled));
    c.store(false, Ordering::Release);
    let mut expired = Exchange::new(
        &json!({"id":1,"method":"test"}),
        Instant::now() - Duration::from_secs(1),
        100,
    )
    .unwrap();
    assert_eq!(expired.pending_write(&c), Err(Error::Timeout));
    let mut expired = Exchange::new(
        &json!({"id":1,"method":"test"}),
        Instant::now() - Duration::from_secs(1),
        100,
    )
    .unwrap();
    c.store(true, Ordering::Release);
    assert_eq!(expired.pending_write(&c), Err(Error::Cancelled));
    c.store(false, Ordering::Release);
    let mut e = Exchange::new(
        &json!({"id":1,"method":"x"}),
        deadline_after(Duration::from_millis(500)).unwrap(),
        100,
    )
    .unwrap();
    sent(&mut e, &c);
    assert_eq!(e.receive(b"{\"method\":\"noise\"}\n", &c), Ok(19));
    std::thread::sleep(Duration::from_millis(600));
    assert_eq!(e.result(&c), Err(Error::Timeout));
    let mut e = new(1, 100);
    sent(&mut e, &c);
    e.receive(b"{\"id\":1,\"result\":42}\n", &c).unwrap();
    c.store(true, Ordering::Release);
    assert_eq!(e.result(&c).unwrap(), Some(&json!(42)));
    assert_eq!(e.eof(&c), Ok(()));
}

#[test]
fn invalid_requests_and_progress_do_not_proceed() {
    let deadline = deadline_after(Duration::from_secs(10)).unwrap();
    for request in [
        json!({"method":"test"}),
        json!({"id":"1","method":"test"}),
        json!({"id":1}),
    ] {
        assert!(matches!(
            Exchange::new(&request, deadline, 100),
            Err(Error::InvalidRequest)
        ));
    }
    assert!(matches!(
        Exchange::new(&json!({"id":1,"method":"test"}), deadline, 0),
        Err(Error::InvalidRequest)
    ));
    assert!(matches!(
        Exchange::new(&json!({"id":1,"method":"test"}), deadline, MAX_FRAME + 1),
        Err(Error::InvalidRequest)
    ));
    assert!(matches!(
        Exchange::new(&json!({"id":1,"method":"x".repeat(1000)}), deadline, 30),
        Err(Error::FrameTooLarge)
    ));
    let c = AtomicBool::new(false);
    let mut e = new(1, 100);
    assert_eq!(e.wrote(0, &c), Err(Error::InvalidProgress));
    let mut e = new(1, 100);
    assert_eq!(e.receive(b"{}\n", &c), Err(Error::InvalidProgress));
    let mut e = new(1, 100);
    assert_eq!(e.wrote(1000, &c), Err(Error::InvalidProgress));
}

#[test]
fn provider_request_shapes_and_matching_responses() {
    let c = AtomicBool::new(false);
    let deadline = deadline_after(Duration::from_secs(10)).unwrap();
    let notification = json!({"method":"initialized","params":{}});
    let request = json!({"id":2,"method":"account/read","params":{"refreshToken":false}});
    let mut e = Exchange::new_with_prefix(Some(&notification), &request, deadline, 1024).unwrap();
    let bytes = sent(&mut e, &c);
    let frames: Vec<Value> = bytes
        .split(|b| *b == b'\n')
        .filter(|s| !s.is_empty())
        .map(|s| serde_json::from_slice(s).unwrap())
        .collect();
    assert_eq!(frames, vec![notification, request]);
    assert!(matches!(
        Exchange::new_with_prefix(
            Some(&json!({"id":5,"method":"bad"})),
            &json!({"id":2,"method":"x"}),
            deadline,
            100
        ),
        Err(Error::InvalidRequest)
    ));
    assert!(matches!(
        Exchange::new_with_prefix(
            Some(&json!({"method":"x".repeat(200)})),
            &json!({"id":2,"method":"x"}),
            deadline,
            100
        ),
        Err(Error::FrameTooLarge)
    ));
    for (request, response, expected) in [
        (
            json!({"id":1,"method":"initialize","params":{"clientInfo":{"name":"quotra","title":"Quotra","version":"fixture"}}}),
            json!({"id":1,"result":{}}),
            json!({}),
        ),
        (
            json!({"id":2,"method":"account/read","params":{"refreshToken":false}}),
            json!({"id":2,"result":{"account":{"type":"chatgpt","planType":"fixture"}}}),
            json!({"account":{"type":"chatgpt","planType":"fixture"}}),
        ),
        (
            json!({"id":3,"method":"account/rateLimits/read"}),
            json!({"id":3,"result":{"rateLimits":{"limitId":"codex"}}}),
            json!({"rateLimits":{"limitId":"codex"}}),
        ),
    ] {
        let mut e = Exchange::new(&request, deadline, 1024).unwrap();
        let bytes = sent(&mut e, &c);
        assert_eq!(serde_json::from_slice::<Value>(&bytes).unwrap(), request);
        let mut bytes = serde_json::to_vec(&response).unwrap();
        bytes.push(b'\n');
        assert_eq!(e.receive(&bytes, &c).unwrap(), bytes.len());
        assert_eq!(e.result(&c).unwrap(), Some(&expected));
    }
}
