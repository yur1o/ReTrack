//! Numbers and times as the user reads them.
use std::time::Duration;

/// 1234567 as "1,234,567"
pub fn number(n: u64) -> String {
    let s = n.to_string();
    let mut out = String::new();
    for (i, c) in s.chars().enumerate() {
        if i > 0 && (s.len() - i) % 3 == 0 {
            out.push(',');
        }
        out.push(c);
    }
    out
}

/// "1 step", "2,665 steps"
pub fn count(n: u64, word: &str) -> String {
    format!("{} {word}{}", number(n), if n == 1 { "" } else { "s" })
}

/// "00:02:10"
pub fn clock(d: Duration) -> String {
    let s = d.as_secs();
    format!("{:02}:{:02}:{:02}", s / 3600, s / 60 % 60, s % 60)
}

/// "0.8 s", "2:10", "1:02:10"
pub fn length(micros: u64) -> String {
    let s = micros / 1_000_000;
    match s {
        0..60 => format!("{:.1} s", (micros / 100_000) as f64 / 10.0),
        60..3600 => format!("{}:{:02}", s / 60, s % 60),
        _ => format!("{}:{:02}:{:02}", s / 3600, s / 60 % 60, s % 60),
    }
}

/// "120 ms", "1.64 s"
pub fn wait(micros: u64) -> String {
    match micros / 1000 {
        ms @ 0..1000 => format!("{ms} ms"),
        ms @ 1000..60_000 => format!("{:.2} s", ms as f64 / 1000.0),
        _ => length(micros),
    }
}

#[test]
fn reads_well() {
    assert_eq!(number(0), "0");
    assert_eq!(number(1_234_567), "1,234,567");
    assert_eq!(count(1, "step"), "1 step");
    assert_eq!(count(2665, "step"), "2,665 steps");
    assert_eq!(clock(Duration::from_secs(3730)), "01:02:10");
    assert_eq!(length(59_990_000), "59.9 s");
    assert_eq!(length(130_118_000), "2:10");
    assert_eq!(wait(1_640_000), "1.64 s");
    assert_eq!(wait(74_917_000), "1:14");
}
