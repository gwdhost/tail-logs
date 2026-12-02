use std::path::{Path, PathBuf};
use std::sync::LazyLock;

use regex::Regex;
use serde_json::{Value, json};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::sync::mpsc;
use tokio::task::JoinSet;

use crate::headless::{
    ReadLogsOptions, SummaryOptions, WaitLogsOptions, get_sources_status, read_logs,
    summarize_logs, wait_for_logs,
};
use crate::types::MinLevel;
use crate::util::normalize_path;

const SERVER_NAME: &str = "tail-logs";
const SERVER_VERSION: &str = env!("CARGO_PKG_VERSION");
const PROTOCOL_VERSION: &str = "2024-11-05";

static CONTENT_LENGTH_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)Content-Length:\s*(\d+)").unwrap());

pub fn tools() -> Value {
    json!([
        {
            "name": "get_sources",
            "description": "List all log sources configured in .tail-log.json along with their live reachability (whether local files exist or Docker containers are running).",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "cwd": {
                        "type": "string",
                        "description": "Project directory containing .tail-log.json (defaults to server working directory)."
                    }
                }
            }
        },
        {
            "name": "get_log_summary",
            "description": "Low-token triage overview across all configured log sources: health status, scanned line counts, error/warning totals, and deduplicated top errors. Call this first before reading full logs.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "cwd": { "type": "string", "description": "Project directory containing .tail-log.json." },
                    "lines": { "type": "number", "description": "Recent lines to scan per source (default 200)." },
                    "since": {
                        "type": "string",
                        "description": "Only include entries since relative duration (e.g. \"5m\", \"1h\") or timestamp."
                    },
                    "sources": {
                        "type": "array",
                        "items": { "type": "string" },
                        "description": "Optional list of source/container names to filter."
                    }
                }
            }
        },
        {
            "name": "read_logs",
            "description": "Read recent log entries from configured local files and Docker containers with filtering by level, search query (supports !exclude terms and regex), source, time window, and optional chronological merge across services.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "cwd": { "type": "string", "description": "Project directory containing .tail-log.json." },
                    "lines": { "type": "number", "description": "Recent lines to read per source (default 100)." },
                    "level": {
                        "type": "string",
                        "enum": ["all", "error", "warn", "info", "debug"],
                        "description": "Minimum log level filter (default 'all')."
                    },
                    "search": {
                        "type": "string",
                        "description": "Filter query (e.g. a correlation UUID, or \"order !healthcheck\" to exclude terms)."
                    },
                    "regex": { "type": "boolean", "description": "Treat `search` as a regular expression." },
                    "sources": {
                        "type": "array",
                        "items": { "type": "string" },
                        "description": "Optional list of source/container names to include."
                    },
                    "since": {
                        "type": "string",
                        "description": "Only include entries since relative duration (e.g. \"5m\") or timestamp."
                    },
                    "merged": {
                        "type": "boolean",
                        "description": "Sort entries chronologically across all matched sources."
                    }
                }
            }
        },
        {
            "name": "wait_for_logs",
            "description": "Capture new live log entries for a bounded duration or until a regex pattern matches (capped by timeout). Useful right before/after triggering an HTTP request or test.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "cwd": { "type": "string", "description": "Project directory containing .tail-log.json." },
                    "duration": {
                        "type": "string",
                        "description": "How long to capture new logs (e.g. \"5s\", \"10s\"). Default \"5s\"."
                    },
                    "until": {
                        "type": "string",
                        "description": "Optional regex pattern to stop early as soon as a matching log line arrives."
                    },
                    "timeout": {
                        "type": "string",
                        "description": "Maximum wait time when using `until` (e.g. \"15s\")."
                    },
                    "level": { "type": "string", "enum": ["all", "error", "warn", "info", "debug"] },
                    "search": { "type": "string" },
                    "regex": { "type": "boolean" },
                    "sources": { "type": "array", "items": { "type": "string" } }
                }
            }
        }
    ])
}

fn arg_str(args: &Value, key: &str) -> Option<String> {
    args.get(key).and_then(Value::as_str).map(str::to_string)
}

fn arg_bool(args: &Value, key: &str) -> bool {
    args.get(key).and_then(Value::as_bool).unwrap_or(false)
}

fn arg_lines(args: &Value) -> Option<u64> {
    args.get("lines").and_then(Value::as_f64).map(|n| {
        if n.is_finite() && n >= 1.0 {
            n.floor() as u64
        } else {
            1
        }
    })
}

fn arg_level(args: &Value) -> Option<MinLevel> {
    arg_str(args, "level").map(|l| MinLevel::parse(&l).unwrap_or(MinLevel::All))
}

fn arg_sources(args: &Value) -> Option<Vec<String>> {
    args.get("sources").and_then(Value::as_array).map(|arr| {
        arr.iter()
            .map(|v| match v {
                Value::String(s) => s.clone(),
                other => other.to_string(),
            })
            .collect()
    })
}

fn resolve_cwd(default_cwd: &Path, args: &Value) -> PathBuf {
    match arg_str(args, "cwd")
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
    {
        Some(dir) => {
            let base = std::env::current_dir().unwrap_or_else(|_| default_cwd.to_path_buf());
            normalize_path(&base.join(dir))
        }
        None => default_cwd.to_path_buf(),
    }
}

fn to_json<T: serde::Serialize>(value: T) -> Result<Value, String> {
    serde_json::to_value(value).map_err(|e| e.to_string())
}

pub async fn handle_tool_call(
    default_cwd: &Path,
    name: &str,
    args: &Value,
) -> Result<Value, String> {
    let cwd = resolve_cwd(default_cwd, args);
    match name {
        "get_sources" => to_json(get_sources_status(&cwd).await?),
        "get_log_summary" => to_json(
            summarize_logs(&SummaryOptions {
                cwd,
                lines: arg_lines(args),
                since: arg_str(args, "since"),
                sources: arg_sources(args),
            })
            .await?,
        ),
        "read_logs" => to_json(
            read_logs(&ReadLogsOptions {
                cwd,
                lines: arg_lines(args),
                level: arg_level(args),
                search: arg_str(args, "search"),
                regex: arg_bool(args, "regex"),
                sources: arg_sources(args),
                since: arg_str(args, "since"),
                merged: arg_bool(args, "merged"),
            })
            .await?,
        ),
        "wait_for_logs" => to_json(
            wait_for_logs(&WaitLogsOptions {
                cwd,
                duration: arg_str(args, "duration"),
                timeout: arg_str(args, "timeout"),
                until: arg_str(args, "until"),
                level: arg_level(args),
                search: arg_str(args, "search"),
                regex: arg_bool(args, "regex"),
                sources: arg_sources(args),
                max_entries: None,
            })
            .await?,
        ),
        other => Err(format!("Unknown tool: {other}")),
    }
}

fn result_msg(id: Value, result: Value) -> Value {
    json!({ "jsonrpc": "2.0", "id": id, "result": result })
}

fn error_msg(id: Value, code: i64, message: &str) -> Value {
    json!({ "jsonrpc": "2.0", "id": id, "error": { "code": code, "message": message } })
}

/// Handle a single JSON-RPC request, returning the response message (if any).
pub async fn handle_request(default_cwd: &Path, req: &Value) -> Option<Value> {
    let id = req.get("id").cloned().unwrap_or(Value::Null);
    let method = req.get("method").and_then(Value::as_str).unwrap_or("");

    match method {
        "initialize" => Some(result_msg(
            id,
            json!({
                "protocolVersion": PROTOCOL_VERSION,
                "capabilities": { "tools": {} },
                "serverInfo": { "name": SERVER_NAME, "version": SERVER_VERSION }
            }),
        )),
        "notifications/initialized" => None,
        "ping" => Some(result_msg(id, json!({}))),
        "tools/list" => Some(result_msg(id, json!({ "tools": tools() }))),
        "tools/call" => {
            let params = req.get("params").cloned().unwrap_or(Value::Null);
            let tool_name = match params.get("name") {
                Some(Value::String(s)) => s.clone(),
                Some(Value::Null) | None => String::new(),
                Some(other) => other.to_string(),
            };
            let tool_args = params
                .get("arguments")
                .filter(|a| a.is_object())
                .cloned()
                .unwrap_or_else(|| json!({}));
            let result = match handle_tool_call(default_cwd, &tool_name, &tool_args).await {
                Ok(data) => json!({
                    "content": [{ "type": "text", "text": serde_json::to_string_pretty(&data).unwrap_or_default() }]
                }),
                Err(message) => json!({
                    "isError": true,
                    "content": [{ "type": "text", "text": message }]
                }),
            };
            Some(result_msg(id, result))
        }
        other => {
            if req.get("id").is_some() {
                Some(error_msg(id, -32601, &format!("Method not found: {other}")))
            } else {
                None
            }
        }
    }
}

/// Extracts complete JSON-RPC messages from the stdin buffer. Supports newline-delimited JSON
/// (MCP stdio default) and LSP-style `Content-Length` framing.
pub enum Frame {
    Message(Value),
    ParseError,
}

pub fn drain_frames(buffer: &mut Vec<u8>) -> Vec<Frame> {
    let mut frames = Vec::new();
    loop {
        if buffer.starts_with(b"Content-Length:") {
            let Some(header_end) = buffer.windows(4).position(|w| w == b"\r\n\r\n") else {
                break;
            };
            let header = String::from_utf8_lossy(&buffer[..header_end]).into_owned();
            let body_start = header_end + 4;
            let Some(len) = CONTENT_LENGTH_RE
                .captures(&header)
                .and_then(|c| c.get(1))
                .and_then(|m| m.as_str().parse::<usize>().ok())
            else {
                buffer.drain(..body_start);
                continue;
            };
            if buffer.len() - body_start < len {
                break;
            }
            let body: Vec<u8> = buffer[body_start..body_start + len].to_vec();
            buffer.drain(..body_start + len);
            // Ignore malformed frames
            if let Ok(v) = serde_json::from_slice::<Value>(&body) {
                frames.push(Frame::Message(v));
            }
            continue;
        }

        let Some(nl) = buffer.iter().position(|b| *b == b'\n') else {
            break;
        };
        let line: Vec<u8> = buffer.drain(..=nl).collect();
        let text = String::from_utf8_lossy(&line);
        let text = text.trim();
        if text.is_empty() {
            continue;
        }
        frames.push(match serde_json::from_str::<Value>(text) {
            Ok(v) => Frame::Message(v),
            Err(_) => Frame::ParseError,
        });
    }
    frames
}

/// Start a stdio MCP server exposing tail-logs tools.
pub async fn start_mcp_server(default_cwd: PathBuf) {
    let (out_tx, mut out_rx) = mpsc::unbounded_channel::<Value>();
    let writer = tokio::spawn(async move {
        let mut stdout = tokio::io::stdout();
        while let Some(msg) = out_rx.recv().await {
            let mut line = msg.to_string();
            line.push('\n');
            if stdout.write_all(line.as_bytes()).await.is_err() {
                break;
            }
            let _ = stdout.flush().await;
        }
    });

    let mut stdin = tokio::io::stdin();
    let mut buffer: Vec<u8> = Vec::new();
    let mut chunk = vec![0u8; 64 * 1024];
    let mut inflight = JoinSet::new();

    loop {
        let n = match stdin.read(&mut chunk).await {
            Ok(0) | Err(_) => break,
            Ok(n) => n,
        };
        buffer.extend_from_slice(&chunk[..n]);
        for frame in drain_frames(&mut buffer) {
            match frame {
                Frame::Message(req) => {
                    let tx = out_tx.clone();
                    let cwd = default_cwd.clone();
                    inflight.spawn(async move {
                        if let Some(resp) = handle_request(&cwd, &req).await {
                            let _ = tx.send(resp);
                        }
                    });
                }
                Frame::ParseError => {
                    let _ = out_tx.send(error_msg(Value::Null, -32700, "Parse error"));
                }
            }
        }
        while inflight.try_join_next().is_some() {}
    }

    while inflight.join_next().await.is_some() {}
    drop(out_tx);
    let _ = writer.await;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn drains_newline_and_content_length_frames() {
        let mut buf = b"{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"ping\"}\n\nnot json\nContent-Length: 40\r\n\r\n{\"jsonrpc\":\"2.0\",\"id\":2,\"method\":\"ping\"}{\"partial".to_vec();
        let frames = drain_frames(&mut buf);
        assert_eq!(frames.len(), 3);
        assert!(matches!(&frames[0], Frame::Message(v) if v["id"] == 1));
        assert!(matches!(frames[1], Frame::ParseError));
        assert!(matches!(&frames[2], Frame::Message(v) if v["id"] == 2));
        assert_eq!(buf, b"{\"partial".to_vec());
    }

    #[tokio::test]
    async fn answers_initialize_list_and_unknown_methods() {
        let cwd = std::env::temp_dir();
        let init = handle_request(&cwd, &json!({"jsonrpc":"2.0","id":1,"method":"initialize"}))
            .await
            .unwrap();
        assert_eq!(init["result"]["protocolVersion"], PROTOCOL_VERSION);
        assert_eq!(init["result"]["serverInfo"]["name"], "tail-logs");

        let list = handle_request(&cwd, &json!({"jsonrpc":"2.0","id":2,"method":"tools/list"}))
            .await
            .unwrap();
        let names: Vec<&str> = list["result"]["tools"]
            .as_array()
            .unwrap()
            .iter()
            .map(|t| t["name"].as_str().unwrap())
            .collect();
        assert_eq!(
            names,
            vec![
                "get_sources",
                "get_log_summary",
                "read_logs",
                "wait_for_logs"
            ]
        );

        assert!(
            handle_request(
                &cwd,
                &json!({"jsonrpc":"2.0","method":"notifications/initialized"})
            )
            .await
            .is_none()
        );
        let missing = handle_request(&cwd, &json!({"jsonrpc":"2.0","id":3,"method":"nope"}))
            .await
            .unwrap();
        assert_eq!(missing["error"]["code"], -32601);

        let bad_tool = handle_request(
            &cwd,
            &json!({"jsonrpc":"2.0","id":4,"method":"tools/call","params":{"name":"bogus"}}),
        )
        .await
        .unwrap();
        assert_eq!(bad_tool["result"]["isError"], true);
        assert_eq!(
            bad_tool["result"]["content"][0]["text"],
            "Unknown tool: bogus"
        );
    }
}
