// Isolated, synthetic line protocol: no actual credentials, files, or network.
use std::io::{self, BufRead, Write};
fn main() {
    let mut stdout = io::stdout();
    for line in io::stdin().lock().lines() {
        let line = line.unwrap();
        let reply = if line.contains("\"method\":\"initialize\"") {
            Some(r#"{"id":1,"result":{}}"#)
        } else if line.contains("\"method\":\"initialized\"") {
            None
        } else if line.contains("\"method\":\"account/read\"") {
            assert!(line.contains("\"refreshToken\":false"));
            Some(r#"{"id":2,"result":{"account":{"type":"chatgpt","planType":"plus"}}}"#)
        } else if line.contains("\"method\":\"account/rateLimits/read\"") {
            Some(
                r#"{"id":3,"result":{"rateLimitsByLimitId":{"codex":{"primary":{"usedPercent":1,"windowDurationMins":300},"secondary":{"usedPercent":20,"windowDurationMins":10080}}}}}"#,
            )
        } else {
            panic!("unexpected synthetic RPC method");
        };
        if let Some(reply) = reply {
            writeln!(stdout, "{reply}").unwrap();
            stdout.flush().unwrap();
        }
    }
}
