// Reads one synthetic operation per line; no OS or UI calls.
#[path = "../../../crates/quotra-platform/src/edge.rs"]
mod edge;

use std::io::{self, BufRead, BufWriter, Write};

fn main() -> io::Result<()> {
    let mut watcher = edge::EdgeWatcher::default();
    let mut out = BufWriter::new(io::stdout().lock());
    for line in io::stdin().lock().lines() {
        let line = line?;
        if line == "R" {
            watcher.rearm();
            writeln!(out, "R")?;
        } else {
            let values: Vec<i64> = line.split_whitespace().map(|v| v.parse().expect("integer")).collect();
            assert_eq!(values.len(), 4);
            let [x, y, top, millis] = values[..] else { unreachable!() };
            let fired = watcher.consider(i32::try_from(x).unwrap(), i32::try_from(y).unwrap(), i32::try_from(top).unwrap(), millis);
            writeln!(out, "{}", u8::from(fired))?;
        }
    }
    Ok(())
}
