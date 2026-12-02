use std::io::{IsTerminal, Write};
use std::path::{Path, PathBuf};

use crate::config::{CONFIG_FILENAME, config_exists, load_config};
use crate::headless::{
    ReadLogsOptions, StructuredLogEntry, SummaryOptions, WaitLogsOptions, get_sources_status,
    read_logs, summarize_logs, wait_for_logs,
};
use crate::mcp::start_mcp_server;
use crate::setup::{run_add_flow, run_edit_flow, run_init_flow};
use crate::terminal::open_in_new_terminal_tab;
use crate::tui::ansi;
use crate::tui::app::TailLogsApp;
use crate::types::MinLevel;
use crate::update::{
    UpdateCommandOptions, get_current_version, print_cached_update_notice,
    refresh_update_cache_if_stale, run_update_command, wait_for_background_refresh,
};
use crate::util::resolve_path;

const VALUE_FLAGS: &[&str] = &[
    "--cwd",
    "--lines",
    "-n",
    "--level",
    "--search",
    "-s",
    "--source",
    "--since",
    "--duration",
    "--timeout",
    "--until",
    "--max-entries",
];

/// Writes a line to stdout, ignoring broken pipes (e.g. `tail-logs read | head`).
fn out(line: &str) {
    let mut stdout = std::io::stdout().lock();
    let _ = writeln!(stdout, "{line}");
}

fn err(line: &str) {
    let mut stderr = std::io::stderr().lock();
    let _ = writeln!(stderr, "{line}");
}

fn to_json_pretty<T: serde::Serialize>(value: &T) -> String {
    serde_json::to_string_pretty(value).unwrap_or_default()
}

pub fn get_flag_value(args: &[String], names: &[&str]) -> Option<String> {
    for (i, arg) in args.iter().enumerate() {
        for name in names {
            if arg == name && i + 1 < args.len() {
                return Some(args[i + 1].clone());
            }
            if let Some(value) = arg.strip_prefix(&format!("{name}=")) {
                return Some(value.to_string());
            }
        }
    }
    None
}

pub fn get_flag_values(args: &[String], names: &[&str]) -> Vec<String> {
    let mut values = Vec::new();
    for (i, arg) in args.iter().enumerate() {
        for name in names {
            if arg == name && i + 1 < args.len() {
                values.push(args[i + 1].clone());
            } else if let Some(value) = arg.strip_prefix(&format!("{name}=")) {
                values.push(value.to_string());
            }
        }
    }
    values
}

pub fn find_subcommand(args: &[String]) -> Option<String> {
    let mut i = 0;
    while i < args.len() {
        let arg = &args[i];
        if VALUE_FLAGS.contains(&arg.as_str()) {
            i += 2; // skip value
            continue;
        }
        if !arg.starts_with('-') {
            return Some(arg.clone());
        }
        i += 1;
    }
    None
}

pub fn parse_level_flag(value: Option<&str>) -> Result<Option<MinLevel>, String> {
    match value {
        None | Some("") => Ok(None),
        Some(v) => MinLevel::parse(v).map(Some).ok_or_else(|| {
            format!("Invalid --level \"{v}\". Expected one of: all, error, warn, info, debug.")
        }),
    }
}

fn parse_number<T: std::str::FromStr>(value: Option<String>) -> Option<T> {
    value.and_then(|v| v.trim().parse().ok())
}

pub fn help_text(use_color: bool) -> String {
    let c = |code: &'static str| if use_color { code } else { "" };
    let (cyan, bold, reset) = (c(ansi::BRIGHT_CYAN), c(ansi::BOLD), c(ansi::RESET));
    let version = get_current_version();
    format!(
        r#"
{cyan}{bold}tail-logs{reset} v{version} — Split-pane CLI log tailer & agent-ready log toolkit

{bold}Interactive TUI:{reset}
  tail-logs              Open split-pane viewer in a new terminal tab (runs setup if {CONFIG_FILENAME} is missing)
  tail-logs --here       Open split-pane viewer in the current terminal tab
  tail-logs init         Create a new {CONFIG_FILENAME} interactively
  tail-logs add          Add one or more log sources to {CONFIG_FILENAME}
  tail-logs edit         Rename, reorder, or remove sources in {CONFIG_FILENAME}
  tail-logs update       Upgrade to the latest version (alias: upgrade; supports --check, --force, --json)

{bold}Headless / AI Agent Commands:{reset}
  tail-logs sources      List configured sources & live reachability (--json)
  tail-logs summary      Low-token triage: error/warn counts & deduplicated top errors (--json, --lines, --since, --source)
  tail-logs read         Bounded log query (--json, --jsonl, --lines N, --level, --search, --regex, --source, --since, --merged)
  tail-logs wait         Bounded live capture (--duration 5s, --until PATTERN, --timeout 15s, --level, --search, --source, --json)
  tail-logs mcp          Start stdio MCP server exposing get_sources, get_log_summary, read_logs, wait_for_logs

{bold}Config file ({CONFIG_FILENAME}):{reset}
  [
    {{ "type": "file", "path": "./storage/logs/laravel.log" }},
    {{ "type": "docker", "container": "api", "path": "/var/www/html/storage/logs/laravel.log" }},
    {{ "type": "docker-logs", "container": "nginx" }}
  ]

{bold}Inside the viewer:{reset}
  /           Search & filter all panes live (!term excludes, Ctrl+R regex)
  Tab / 1-9   Switch active pane (or click with mouse)
  ↑↓ / Wheel  Scroll vertically inside any pane (auto-pauses follow)
  ←→ / 0      Scroll sideways (Shift+←→ faster, 0 resets)
  W           Toggle multi-line text wrap ON / OFF (remembered across runs)
  b / B       Scroll active pane / all panes to bottom (resumes live tail)
  Space / p   Pause / resume active pane  (Shift+P pauses all)
  m / c / C   Insert request marker / clear active pane / clear all buffers
  M           Toggle merged chronological timeline across all sources
  s / S       Export filtered active pane / all panes to a .log file
  o           Toggle macOS desktop notifications on new ERRORs (remembered)
  e / w / i   Filter by log level (Errors / Warn+ / Info+, 'a' for All)
  n / N       Jump to next / previous ERROR line
  Enter / y   Inspect full entry / copy selected text or line (drag or double-click UUID to copy)
  f / z       Full-tab active session (Esc returns to split view)
  l           Cycle layout (vertical / horizontal / grid)
  ? / q       Help overlay / quit (auto-closes created tab)
"#
    )
}

fn print_help() {
    out(&help_text(std::io::stdout().is_terminal()));
}

fn print_entries(entries: &[StructuredLogEntry]) {
    for entry in entries {
        out(&format!("[{}] {}", entry.source, entry.message));
        if let Some(stack) = &entry.stack_trace {
            for line in stack {
                out(&format!("  {line}"));
            }
        }
    }
}

fn print_jsonl(entries: &[StructuredLogEntry]) {
    for entry in entries {
        out(&serde_json::to_string(entry).unwrap_or_default());
    }
}

async fn launch_viewer(cwd: &Path, run_inline: bool) -> Result<(), String> {
    let sources = load_config(cwd)?;
    if sources.is_empty() {
        out(&format!(
            "{}{CONFIG_FILENAME} has no log sources. Run \"tail-logs add\" to add one.{}",
            ansi::YELLOW,
            ansi::RESET
        ));
        return Ok(());
    }

    if !run_inline {
        let exe = std::env::current_exe()
            .map(|p| p.to_string_lossy().into_owned())
            .unwrap_or_else(|_| "tail-logs".to_string());
        let cwd_str = cwd.to_string_lossy().into_owned();
        let res = tokio::task::spawn_blocking(move || open_in_new_terminal_tab(&cwd_str, &exe))
            .await
            .map_err(|e| e.to_string())?;
        if res.opened {
            let n = sources.len();
            out(&format!(
                "{}✔ Opened tail-logs in a new {} tab ({n} source{}).{}",
                ansi::BRIGHT_GREEN,
                res.terminal.as_deref().unwrap_or("terminal"),
                if n == 1 { "" } else { "s" },
                ansi::RESET
            ));
            return Ok(());
        }
        if let Some(reason) = &res.reason {
            out(&format!("{}{reason}{}", ansi::GRAY, ansi::RESET));
        }
    }

    TailLogsApp::new(sources, cwd.to_path_buf()).start().await;
    Ok(())
}

/// Runs the CLI with the given arguments (excluding the program name). Returns the process exit code.
pub async fn run(args: Vec<String>) -> i32 {
    let code = match run_inner(&args).await {
        Ok(code) => code,
        Err(e) => {
            err(&format!("Error: {e}"));
            1
        }
    };
    wait_for_background_refresh();
    code
}

async fn run_inner(args: &[String]) -> Result<i32, String> {
    let has = |flag: &str| args.iter().any(|a| a == flag);

    if has("--help") || has("-h") {
        print_help();
        return Ok(0);
    }
    if has("--version") || has("-v") {
        out(get_current_version());
        return Ok(0);
    }

    let current_dir = std::env::current_dir().map_err(|e| e.to_string())?;
    let cwd: PathBuf = match get_flag_value(args, &["--cwd"]) {
        Some(dir) if !dir.is_empty() => resolve_path(&current_dir, &dir),
        _ => current_dir,
    };
    let is_json = has("--json");
    let is_jsonl = has("--jsonl");
    let is_tui_direct = has("--tui") || has("--here") || has("--inline");
    let subcommand = find_subcommand(args);
    let sources_flag = || {
        let s = get_flag_values(args, &["--source"]);
        (!s.is_empty()).then_some(s)
    };

    match subcommand.as_deref() {
        Some("mcp") => {
            start_mcp_server(cwd).await;
            return Ok(0);
        }
        Some("update" | "upgrade") => {
            let (_, failed) = run_update_command(UpdateCommandOptions {
                check_only: has("--check"),
                force: has("--force"),
                json: is_json || is_jsonl,
            })
            .await;
            return Ok(i32::from(failed));
        }
        _ => {}
    }

    let interactive_human = !is_json && !is_jsonl && std::io::stdout().is_terminal();
    if interactive_human {
        refresh_update_cache_if_stale();
    }

    match subcommand.as_deref() {
        Some("sources") => {
            let statuses = get_sources_status(&cwd).await?;
            if is_json || is_jsonl {
                out(&to_json_pretty(&statuses));
                return Ok(0);
            }
            for s in statuses {
                let icon = if s.healthy { "●" } else { "✕" };
                out(&format!(
                    "{icon} {} [{}] — {} ({})",
                    s.name, s.type_, s.status, s.subtitle
                ));
            }
            Ok(0)
        }
        Some("summary") => {
            let result = summarize_logs(&SummaryOptions {
                cwd,
                lines: parse_number(get_flag_value(args, &["--lines", "-n"])),
                since: get_flag_value(args, &["--since"]),
                sources: sources_flag(),
            })
            .await?;
            if is_json || is_jsonl {
                out(&to_json_pretty(&result));
                return Ok(0);
            }
            out(&format!(
                "Summary ({}) — {} error(s), {} warning(s)",
                result.cwd, result.total_errors, result.total_warnings
            ));
            for s in &result.sources {
                let icon = if s.healthy { "●" } else { "✕" };
                out(&format!(
                    "  {icon} {}: {} entries, {} errors, {} warns ({})",
                    s.name, s.scanned_entries, s.error_count, s.warn_count, s.status
                ));
            }
            if !result.top_errors.is_empty() {
                out("\nTop Errors:");
                for e in &result.top_errors {
                    out(&format!(
                        "  [{}x] ({}) {}",
                        e.count,
                        e.sources.join(", "),
                        e.sample
                    ));
                }
            }
            Ok(0)
        }
        Some("read") => {
            let level = parse_level_flag(get_flag_value(args, &["--level"]).as_deref())?;
            let result = read_logs(&ReadLogsOptions {
                cwd,
                lines: parse_number(get_flag_value(args, &["--lines", "-n"])),
                level,
                search: get_flag_value(args, &["--search", "-s"]),
                regex: has("--regex"),
                sources: sources_flag(),
                since: get_flag_value(args, &["--since"]),
                merged: has("--merged"),
            })
            .await?;

            if is_json {
                out(&to_json_pretty(&result));
                return Ok(0);
            }
            if is_jsonl {
                print_jsonl(&result.entries);
                return Ok(0);
            }
            print_entries(&result.entries);
            for e in &result.errors {
                err(&format!("[{}] ERROR: {}", e.source, e.error));
            }
            Ok(0)
        }
        Some("wait") => {
            let until = get_flag_value(args, &["--until"]);
            let level = parse_level_flag(get_flag_value(args, &["--level"]).as_deref())?;
            let result = wait_for_logs(&WaitLogsOptions {
                cwd,
                duration: get_flag_value(args, &["--duration"]),
                timeout: get_flag_value(args, &["--timeout"]),
                until: until.clone(),
                level,
                search: get_flag_value(args, &["--search", "-s"]),
                regex: has("--regex"),
                sources: sources_flag(),
                max_entries: parse_number(get_flag_value(args, &["--max-entries"])),
            })
            .await?;

            if is_json {
                out(&to_json_pretty(&result));
            } else if is_jsonl {
                print_jsonl(&result.entries);
            } else {
                print_entries(&result.entries);
            }
            Ok(
                if until.is_some_and(|u| !u.is_empty()) && result.timed_out {
                    124
                } else {
                    0
                },
            )
        }
        Some("init") => {
            let created = run_init_flow(&cwd, false).await?;
            if created.is_some_and(|c| !c.is_empty()) {
                launch_viewer(&cwd, is_tui_direct).await?;
            }
            if interactive_human {
                print_cached_update_notice();
            }
            Ok(0)
        }
        Some("add") => {
            run_add_flow(&cwd).await?;
            if interactive_human {
                print_cached_update_notice();
            }
            Ok(0)
        }
        Some("edit") => {
            run_edit_flow(&cwd).await?;
            if interactive_human {
                print_cached_update_notice();
            }
            Ok(0)
        }
        Some(other) => {
            err(&format!("Unknown command: {other}"));
            print_help();
            Ok(1)
        }
        None => {
            // Default command: if .tail-log.json doesn't exist, start setup flow automatically
            if !config_exists(&cwd) {
                let created = run_init_flow(&cwd, true).await?;
                if !created.is_some_and(|c| !c.is_empty()) {
                    if interactive_human {
                        print_cached_update_notice();
                    }
                    return Ok(0);
                }
            }
            launch_viewer(&cwd, is_tui_direct).await?;
            if interactive_human {
                print_cached_update_notice();
            }
            Ok(0)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(items: &[&str]) -> Vec<String> {
        items.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn finds_subcommand_skipping_value_flags() {
        assert_eq!(
            find_subcommand(&args(&["--cwd", "/tmp/app", "read"])),
            Some("read".into())
        );
        assert_eq!(
            find_subcommand(&args(&["--json", "-n", "50", "summary"])),
            Some("summary".into())
        );
        assert_eq!(find_subcommand(&args(&["--cwd=/x", "--here"])), None);
        assert_eq!(
            find_subcommand(&args(&["wait", "--until", "ready"])),
            Some("wait".into())
        );
    }

    #[test]
    fn reads_flag_values_in_both_forms() {
        let a = args(&[
            "read",
            "--lines",
            "20",
            "--source=api",
            "--source",
            "web",
            "-s",
            "boom",
        ]);
        assert_eq!(get_flag_value(&a, &["--lines", "-n"]), Some("20".into()));
        assert_eq!(get_flag_value(&a, &["--search", "-s"]), Some("boom".into()));
        assert_eq!(get_flag_values(&a, &["--source"]), vec!["api", "web"]);
        assert_eq!(get_flag_value(&a, &["--since"]), None);
    }

    #[test]
    fn validates_level_flag() {
        assert_eq!(parse_level_flag(Some("ERROR")), Ok(Some(MinLevel::Error)));
        assert_eq!(parse_level_flag(None), Ok(None));
        assert_eq!(
            parse_level_flag(Some("fatal")),
            Err(
                "Invalid --level \"fatal\". Expected one of: all, error, warn, info, debug.".into()
            )
        );
    }

    #[test]
    fn help_lists_all_commands() {
        let text = help_text(false);
        for cmd in [
            "init", "add", "edit", "update", "sources", "summary", "read", "wait", "mcp", "--here",
        ] {
            assert!(text.contains(&format!("tail-logs {cmd}")), "missing {cmd}");
        }
        assert!(!text.contains('\x1b'));
        assert!(text.starts_with('\n'));
    }
}
