// Synthetic Codex app-server: no network, credentials or actual user files.
use std::io::{self, BufRead, Write};
fn main() {
    let mode = std::env::var("CODEX_HOME").unwrap_or_default();
    let stdin = io::stdin();
    let mut out = io::stdout();
    if mode.ends_with("fake-oversize") {
        // No newline or EOF: the provider must reject without waiting for either.
        let mut request = String::new();
        stdin.lock().read_line(&mut request).unwrap();
        let _ = out.write_all(&vec![b'x'; 4 * 1024 * 1024 + 2]);
        let _ = out.flush();
        let _ = stdin.lock().read_line(&mut request);
        return;
    }
    if mode.ends_with("fake-flood") {
        // stderr is discarded, and a small burst of stdout notifications precedes the reply.
        let _ = io::stderr().write_all(&vec![b'e'; 1024 * 1024]);
    }
    for line in stdin.lock().lines() {
        let line = line.unwrap();
        let v: serde_json::Value = serde_json::from_str(&line).unwrap();
        let reply = match v["method"].as_str().unwrap() {
            "initialize" => Some(serde_json::json!({"id":1,"result":{}})),
            "initialized" => None,
            "account/read" => {
                assert_eq!(v["params"]["refreshToken"], false);
                let account_type = if mode.ends_with("fake-api") { "apiKey" } else { "chatgpt" };
                let account = if mode.ends_with("fake-bound") || mode.ends_with("fake-account-switch") {
                    let email = if mode.ends_with("fake-account-switch") && v["id"] == 4 {
                        "second@example.invalid"
                    } else { "first@example.invalid" };
                    serde_json::json!({"type":"chatgpt","email":email,"planType":"plus"})
                } else if mode.ends_with("fake-no-account") { serde_json::Value::Null }
                    else if mode.ends_with("fake-account-string") { serde_json::json!("not-an-account") }
                    else if mode.ends_with("fake-account-array") { serde_json::json!([]) }
                    else if mode.ends_with("fake-account-number") { serde_json::json!(42) }
                    else if mode.ends_with("fake-account-boolean") { serde_json::json!(true) }
                    else if mode.ends_with("fake-account-empty-object") { serde_json::json!({}) }
                    else if mode.ends_with("fake-type-number") { serde_json::json!({"type":42}) }
                    else if mode.ends_with("fake-type-boolean") { serde_json::json!({"type":true}) }
                    else if mode.ends_with("fake-type-object") { serde_json::json!({"type":{}}) }
                    else if mode.ends_with("fake-type-array") { serde_json::json!({"type":[]}) }
                    else if mode.ends_with("fake-type-null") { serde_json::json!({"type":null}) }
                    else if mode.ends_with("fake-type-unknown") { serde_json::json!({"type":"other"}) }
                    else { serde_json::json!({"type":account_type,"planType":"plus"}) };
                Some(serde_json::json!({"id":v["id"],"result":{"account":account}}))
            }
            "account/rateLimits/read" => {
                if mode.ends_with("fake-depth-safe") || mode.ends_with("fake-depth-outside") || mode.ends_with("fake-depth-inside") || mode.ends_with("fake-json-trailing") {
                    let depth = if mode.ends_with("fake-depth-safe") { 120 } else { 130 };
                    let nested = format!("{}0{}", "[".repeat(depth), "]".repeat(depth));
                    let frame = if mode.ends_with("fake-depth-inside") {
                        format!(r#"{{"id":3,"result":{{"rateLimits":{{"used_percent":20,"window_minutes":10080,"deep":{nested}}}}}}}"#)
                    } else if mode.ends_with("fake-json-trailing") {
                        r#"{"id":3,"result":{"rateLimits":{"used_percent":20,"window_minutes":10080}}} false"#.into()
                    } else {
                        format!(r#"{{"id":3,"noise":{nested},"result":{{"rateLimits":{{"used_percent":20,"window_minutes":10080}}}}}}"#)
                    };
                    writeln!(out, "{frame}").unwrap();
                    out.flush().unwrap();
                    continue;
                }
                if mode.ends_with("fake-duplicate-frame-limit") {
                    // A maximum-sized valid frame stresses retention of repeated
                    // fields outside the selected bucket without using a socket.
                    let prefix = r#"{"id":3,"noise":{"#;
                    let suffix = r#""x":0},"result":{"rateLimits":{"quota":{"used_percent":20,"window_minutes":10080},"quota":{"used_percent":80,"window_minutes":10080}}}}"#;
                    let max = 4 * 1024 * 1024;
                    let count = (max - prefix.len() - suffix.len()) / 6;
                    let mut frame = format!("{prefix}{}{suffix}", "\"x\":0,".repeat(count));
                    frame.push_str(&" ".repeat(max - frame.len()));
                    writeln!(out, "{frame}").unwrap();
                    out.flush().unwrap();
                    continue;
                }
                if mode.ends_with("fake-number-outside") || mode.ends_with("fake-overwritten-invalid") {
                    let frame = if mode.ends_with("fake-number-outside") {
                        r#"{"id":3,"noise":1e400,"result":{"rateLimits":{"used_percent":20,"window_minutes":10080}}}"#
                    } else {
                        r#"{"id":3,"noise":[1,],"noise":null,"result":{"rateLimits":{"used_percent":20,"window_minutes":10080}}}"#
                    };
                    writeln!(out, "{frame}").unwrap();
                    out.flush().unwrap();
                    continue;
                }
                if mode.ends_with("fake-sentinel") {
                    // Private-looking names must remain ordinary object fields, even
                    // as the first member of noise, wrappers, and selected buckets.
                    let frame = r#"{"id":3,"noise":{"$serde_json::private::Number":{"x":1}},"result":{"rateLimits":{"$serde_json::private::RawValue":{"quota":{"used_percent":20,"window_minutes":10080},"quota":{"used_percent":80,"window_minutes":10080}},"\u0024serde_json::private::Number":0.5}}}"#;
                    writeln!(out, "{frame}").unwrap();
                    out.flush().unwrap();
                    continue;
                }
                // JSON literals deliberately retain duplicate properties; json! would collapse them.
                if mode.ends_with("fake-duplicate-map") || mode.ends_with("fake-duplicate-legacy") {
                    let frame = if mode.ends_with("fake-duplicate-map") {
                        r#"{"id":3,"result":{"rateLimitsByLimitId":{"codex":{"used_percent":99,"window_minutes":10080}}},"result":{"rateLimitsByLimitId":{"codex":{"used_percent":90,"window_minutes":10080},"\u0063odex":{"quota":{"used_percent":10,"used_percent":20,"window_minutes":10080,"limit_reached":true},"quota":{"used_percent":80,"window_minutes":10080,"limit_reached":false}}}}}"#
                    } else {
                        r#"{"id":3,"result":{"rateLimits":{"used_percent":90,"window_minutes":10080},"rateLimits":{"limitId":"other","limitId":"codex","quota":{"used_percent":10,"used_percent":20,"window_minutes":10080,"limit_reached":true},"quota":{"used_percent":80,"window_minutes":10080,"limit_reached":false}}}}"#
                    };
                    writeln!(out, "{frame}").unwrap();
                    out.flush().unwrap();
                    continue;
                }
                if mode.contains("fake-account-") || mode.contains("fake-type-") {
                    // The test supplies an isolated directory, not a real Codex home.
                    std::fs::write(std::path::Path::new(&mode).join("quota-requested"), b"fixture").unwrap();
                }
                let bucket = if mode.ends_with("fake-schema") { serde_json::json!({"changed":true}) }
                    else if mode.ends_with("fake-inf-alias") { serde_json::json!({"primary":{"usedPercent":"inf","used":0.42,"windowDurationMins":10080}}) }
                    else { serde_json::json!({"primary":{"usedPercent":1,"windowDurationMins":300},"secondary":{"usedPercent":20,"windowDurationMins":10080}}) };
                Some(serde_json::json!({"id":3,"result":{"rateLimitsByLimitId":{"codex":bucket}}}))
            }
            _ => panic!("unexpected method"),
        };
        if let Some(r) = reply {
            if mode.ends_with("fake-flood") && v["id"] == 1 {
                for _ in 0..4 { writeln!(out, "{{\"method\":\"notification\"}}").unwrap(); }
            }
            writeln!(out, "{{\"method\":\"notification\"}}").unwrap();
            writeln!(out, "{r}").unwrap();
            out.flush().unwrap();
        }
    }
}
