use std::io::Write;
use std::process::{Command, Stdio};

use serde_json::Value;

fn fake_pi_bin() -> &'static str {
    env!("CARGO_BIN_EXE_fake_pi")
}

fn run_fake_pi(scenario: &str, lines: &[&str]) -> (i32, Vec<u8>) {
    let mut child = Command::new(fake_pi_bin())
        .env("FAKE_PI_SCENARIO", scenario)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn fake_pi");

    {
        let stdin = child.stdin.as_mut().expect("stdin");
        for line in lines {
            stdin.write_all(line.as_bytes()).unwrap();
            stdin.write_all(b"\n").unwrap();
        }
    }

    let out = child.wait_with_output().expect("wait fake_pi");
    (out.status.code().unwrap_or(-1), out.stdout)
}

#[test]
fn fake_pi_normal_and_retry_scenarios_emit_agent_settled() {
    let (code, stdout) = run_fake_pi(
        "normal",
        &[
            r#"{"id":"req-1","type":"get_state"}"#,
            r#"{"id":"req-2","type":"prompt","message":"Build task endpoint"}"#,
        ],
    );
    assert_eq!(code, 0);
    let text = String::from_utf8(stdout).unwrap();
    let records: Vec<Value> = text
        .split('\n')
        .filter(|l| !l.is_empty())
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    assert!(
        records
            .iter()
            .any(|v| v["id"] == "req-1" && v["success"] == true)
    );
    assert!(records.iter().any(|v| v["type"] == "agent_settled"));

    let (code_retry, stdout_retry) = run_fake_pi(
        "retry_then_settle",
        &[r#"{"id":"req-3","type":"prompt","message":"Retry test"}"#],
    );
    assert_eq!(code_retry, 0);
    let retry_text = String::from_utf8(stdout_retry).unwrap();
    assert!(retry_text.contains(r#""willRetry":true"#));
    assert!(retry_text.contains(r#""type":"auto_retry_start""#));
    assert!(retry_text.contains(r#""type":"agent_settled""#));
}

#[test]
fn fake_pi_out_of_order_unicode_malformed_and_crash_scenarios() {
    // Out-of-order: req-2 returns before req-1.
    let (code, stdout) = run_fake_pi(
        "out_of_order",
        &[
            r#"{"id":"req-1","type":"get_state"}"#,
            r#"{"id":"req-2","type":"get_commands"}"#,
        ],
    );
    assert_eq!(code, 0);
    let text = String::from_utf8(stdout).unwrap();
    let ids: Vec<String> = text
        .split('\n')
        .filter(|l| !l.is_empty())
        .map(|l| {
            serde_json::from_str::<Value>(l).unwrap()["id"]
                .as_str()
                .unwrap()
                .to_string()
        })
        .collect();
    assert_eq!(ids, vec!["req-2", "req-1"]);

    // Unicode U+2028/U+2029 stay within single LF-delimited JSON record.
    let (code_u, stdout_u) = run_fake_pi(
        "unicode_separators",
        &[r#"{"id":"req-u","type":"prompt","message":"ok"}"#],
    );
    assert_eq!(code_u, 0);
    let text_u = String::from_utf8(stdout_u).unwrap();
    for line in text_u.split('\n').filter(|l| !l.is_empty()) {
        let _: Value = serde_json::from_str(line).expect("each LF record must be valid JSON");
    }

    // Malformed lines and invalid UTF-8 bytes emitted alongside valid JSONL.
    let (code_m, stdout_m) = run_fake_pi(
        "malformed_line",
        &[r#"{"id":"req-m","type":"prompt","message":"recover"}"#],
    );
    assert_eq!(code_m, 0);
    assert!(stdout_m.windows(2).any(|w| w == [0xff, 0xfe]));

    // Crash scenario exits with 42 after agent_start.
    let (code_c, stdout_c) = run_fake_pi(
        "crash",
        &[r#"{"id":"req-c","type":"prompt","message":"boom"}"#],
    );
    assert_eq!(code_c, 42);
    assert!(String::from_utf8(stdout_c).unwrap().contains("agent_start"));
}
