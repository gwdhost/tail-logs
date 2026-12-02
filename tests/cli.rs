use std::io::Write;
use std::path::Path;
use std::process::{Command, Output, Stdio};

use serde_json::Value;

const BIN: &str = env!("CARGO_BIN_EXE_tail-logs");

fn project() -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(
        dir.path().join("app.log"),
        "[2026-01-01 10:00:00] local.INFO: boot ok\n\
         [2026-01-01 10:00:01] local.ERROR: db failed id=42\n\
         #0 /app/foo.php(12): bar()\n\
         [2026-01-01 10:00:02] local.WARNING: slow request\n",
    )
    .unwrap();
    std::fs::write(
        dir.path().join("worker.log"),
        "Error: queue down\nplain line\n",
    )
    .unwrap();
    std::fs::write(
        dir.path().join(".tail-log.json"),
        r#"[{"type":"file","path":"./app.log"},{"type":"file","path":"./worker.log","name":"worker"}]"#,
    )
    .unwrap();
    dir
}

fn run(cwd: &Path, args: &[&str]) -> Output {
    Command::new(BIN)
        .args(args)
        .arg("--cwd")
        .arg(cwd)
        .env("TAIL_LOGS_NO_UPDATE_CHECK", "1")
        .output()
        .unwrap()
}

fn stdout(out: &Output) -> String {
    String::from_utf8_lossy(&out.stdout).into_owned()
}

#[test]
fn prints_version_and_help() {
    let out = Command::new(BIN).arg("--version").output().unwrap();
    assert!(out.status.success());
    assert_eq!(stdout(&out).trim(), env!("CARGO_PKG_VERSION"));

    let out = Command::new(BIN).arg("-h").output().unwrap();
    assert!(out.status.success());
    let help = stdout(&out);
    assert!(help.contains("Headless / AI Agent Commands:"));
    assert!(help.contains("tail-logs mcp"));
}

#[test]
fn unknown_command_exits_with_error() {
    let dir = project();
    let out = run(dir.path(), &["frobnicate"]);
    assert_eq!(out.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&out.stderr).contains("Unknown command: frobnicate"));
}

#[test]
fn sources_json_lists_configured_sources() {
    let dir = project();
    let out = run(dir.path(), &["sources", "--json"]);
    assert!(out.status.success());
    let json: Value = serde_json::from_str(&stdout(&out)).unwrap();
    let names: Vec<&str> = json
        .as_array()
        .unwrap()
        .iter()
        .map(|s| s["name"].as_str().unwrap())
        .collect();
    assert_eq!(names, ["app.log", "worker"]);
    assert!(json[0]["healthy"].as_bool().unwrap());
}

#[test]
fn summary_counts_errors_and_warnings() {
    let dir = project();
    let out = run(dir.path(), &["summary", "--json"]);
    assert!(out.status.success());
    let json: Value = serde_json::from_str(&stdout(&out)).unwrap();
    assert_eq!(json["totalErrors"], 2);
    assert_eq!(json["totalWarnings"], 1);
}

#[test]
fn read_filters_by_level_source_and_search() {
    let dir = project();
    let out = run(
        dir.path(),
        &["read", "--jsonl", "--level", "error", "--source", "app.log"],
    );
    assert!(out.status.success());
    let lines: Vec<Value> = stdout(&out)
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    assert_eq!(lines.len(), 1);
    assert_eq!(lines[0]["level"], "error");
    assert_eq!(lines[0]["stackTrace"][0], "#0 /app/foo.php(12): bar()");

    let out = run(dir.path(), &["read", "--search=queue"]);
    assert_eq!(stdout(&out), "[worker] Error: queue down\n");

    let out = run(dir.path(), &["read", "--level", "loud"]);
    assert_eq!(out.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&out.stderr).starts_with("Error: Invalid --level \"loud\""));
}

#[test]
fn wait_until_times_out_with_exit_code_124() {
    let dir = project();
    let out = run(
        dir.path(),
        &[
            "wait",
            "--until",
            "never-matches",
            "--timeout",
            "300ms",
            "--json",
        ],
    );
    assert_eq!(out.status.code(), Some(124));
    let json: Value = serde_json::from_str(&stdout(&out)).unwrap();
    assert_eq!(json["timedOut"], true);
    assert_eq!(json["matched"], false);
}

#[test]
fn mcp_server_handles_handshake_and_tool_calls() {
    let dir = project();
    let mut child = Command::new(BIN)
        .arg("mcp")
        .arg("--cwd")
        .arg(dir.path())
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    {
        let stdin = child.stdin.as_mut().unwrap();
        for req in [
            r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{}}"#,
            r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#,
            r#"{"jsonrpc":"2.0","id":2,"method":"tools/list"}"#,
            r#"{"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"get_log_summary","arguments":{}}}"#,
        ] {
            writeln!(stdin, "{req}").unwrap();
        }
    }
    drop(child.stdin.take());
    let out = child.wait_with_output().unwrap();
    assert!(out.status.success());

    let mut responses: Vec<Value> = stdout(&out)
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    responses.sort_by_key(|r| r["id"].as_i64());
    assert_eq!(responses.len(), 3);
    assert_eq!(responses[0]["result"]["serverInfo"]["name"], "tail-logs");
    let tools: Vec<&str> = responses[1]["result"]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| t["name"].as_str().unwrap())
        .collect();
    assert_eq!(
        tools,
        [
            "get_sources",
            "get_log_summary",
            "read_logs",
            "wait_for_logs"
        ]
    );
    let text = responses[2]["result"]["content"][0]["text"]
        .as_str()
        .unwrap();
    let summary: Value = serde_json::from_str(text).unwrap();
    assert_eq!(summary["totalErrors"], 2);
}
