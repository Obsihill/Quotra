//! Actual transport smoke test against a synthetic local server, never production.
use quotra_providers::http::{HttpTransport,Request,Transport};
use std::{io::{Read,Write},net::TcpListener,time::Duration};
#[test]
fn loopback_transport_sends_headers_without_following_redirects() {
    let listener=TcpListener::bind("127.0.0.1:0").unwrap();
    let addr=listener.local_addr().unwrap();
    let server=std::thread::spawn(move || {
        let (mut socket,_)=listener.accept().unwrap();
        socket.set_read_timeout(Some(Duration::from_secs(3))).unwrap();
        let mut data=Vec::new();let mut buf=[0;1024];
        while !data.ends_with(b"\r\n\r\n") {let n=socket.read(&mut buf).unwrap();assert!(n>0);data.extend_from_slice(&buf[..n]);}
        socket.write_all(b"HTTP/1.1 302 Found\r\nLocation: http://example.invalid/never\r\nContent-Length: 0\r\nConnection: close\r\n\r\n").unwrap();
        String::from_utf8(data).unwrap()
    });
    let client=HttpTransport::new().unwrap();
    let url=format!("http://{addr}/fixture");
    let response=client.get(Request{url:&url,bearer:"fake-key",user_agent:Some("cli"),originator:Some("test-origin"),account_id:Some("test-account"),timeout:Duration::from_secs(3)}).unwrap();
    assert_eq!(response.status,302);
    let request=server.join().unwrap().to_lowercase();
    for expected in ["get /fixture http/1.1","authorization: bearer fake-key","accept: application/json","user-agent: cli","originator: test-origin","chatgpt-account-id: test-account"] {assert!(request.contains(expected),"missing {expected}");}
}
