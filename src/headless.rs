use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, LazyLock};
use std::time::{Duration, Instant};

use chrono::{DateTime, Local, NaiveDate, NaiveDateTime, TimeZone, Utc};
use regex::Regex;
use serde::Serialize;
use tokio::sync::mpsc;

use crate::config::{LogSourceConfig, get_source_label, get_source_subtitle, load_config};
use crate::docker::{is_docker_available, list_docker_containers, pick_matching_container};
use crate::parser::{
    CompiledFilter, build_case_insensitive_regex, detect_log_level, extract_timestamp,
    is_continuation_line,
};
use crate::tailer::{LogSourceStream, StreamEvent, tail_file_text};
use crate::types::{DockerContainerInfo, LogEntry, LogLevel, MinLevel};
use crate::util::{now_ms, resolve_path, run_command, shell_quote};

#[derive(Debug, Clone, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct StructuredLogEntry {
    pub source: String,
    pub source_type: &'static str,
    pub timestamp: Option<String>,
    pub level: LogLevel,
    pub message: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub stack_trace: Option<Vec<String>>,
}

#[derive(Debug, Clone, Serialize)]
pub struct SourceStatusInfo {
    pub name: String,
    #[serde(rename = "type")]
    pub type_: &'static str,
    pub subtitle: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub container: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub containers: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    pub healthy: bool,
    pub status: String,
}

#[derive(Debug, Clone, Default)]
pub struct ReadLogsOptions {
    pub cwd: PathBuf,
    pub lines: Option<u64>,
    pub level: Option<MinLevel>,
    pub search: Option<String>,
    pub regex: bool,
    pub sources: Option<Vec<String>>,
    pub since: Option<String>,
    pub merged: bool,
}

#[derive(Debug, Clone, Serialize)]
pub struct SourceError {
    pub source: String,
    pub error: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ReadLogsResult {
    pub cwd: String,
    pub matched_sources: Vec<String>,
    pub total_entries: usize,
    pub entries: Vec<StructuredLogEntry>,
    pub errors: Vec<SourceError>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ErrorGroup {
    pub signature: String,
    pub count: u64,
    pub sources: Vec<String>,
    pub latest_timestamp: Option<String>,
    pub sample: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SourceSummary {
    pub name: String,
    #[serde(rename = "type")]
    pub type_: &'static str,
    pub healthy: bool,
    pub status: String,
    pub scanned_entries: u64,
    pub error_count: u64,
    pub warn_count: u64,
    pub latest_timestamp: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SummaryResult {
    pub cwd: String,
    pub sources: Vec<SourceSummary>,
    pub total_errors: u64,
    pub total_warnings: u64,
    pub top_errors: Vec<ErrorGroup>,
}

#[derive(Debug, Clone, Default)]
pub struct SummaryOptions {
    pub cwd: PathBuf,
    pub lines: Option<u64>,
    pub since: Option<String>,
    pub sources: Option<Vec<String>>,
}

#[derive(Debug, Clone, Default)]
pub struct WaitLogsOptions {
    pub cwd: PathBuf,
    pub duration: Option<String>,
    pub timeout: Option<String>,
    pub until: Option<String>,
    pub level: Option<MinLevel>,
    pub search: Option<String>,
    pub regex: bool,
    pub sources: Option<Vec<String>>,
    pub max_entries: Option<usize>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct WaitLogsResult {
    pub cwd: String,
    pub matched: bool,
    pub timed_out: bool,
    pub duration_ms: u64,
    pub entries: Vec<StructuredLogEntry>,
}

static DURATION_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^(\d+(?:\.\d+)?)\s*(ms|s|m|h|d)?$").unwrap());

/// Parse a human duration like "500ms", "10s", "5m", "2h", or plain seconds "10" into milliseconds.
pub fn parse_duration_ms(input: &str) -> Option<i64> {
    let trimmed = input.trim().to_lowercase();
    let caps = DURATION_RE.captures(&trimmed)?;
    let value: f64 = caps.get(1)?.as_str().parse().ok()?;
    if !value.is_finite() || value < 0.0 {
        return None;
    }
    let factor = match caps.get(2).map(|m| m.as_str()).unwrap_or("s") {
        "ms" => 1.0,
        "s" => 1000.0,
        "m" => 60_000.0,
        "h" => 3_600_000.0,
        "d" => 86_400_000.0,
        _ => return None,
    };
    Some((value * factor).round() as i64)
}

/// Parse a date/time string like JavaScript's `Date.parse` does for ISO-like inputs.
/// Date-times without an offset are interpreted in local time; date-only values in UTC.
pub fn parse_date_ms(input: &str) -> Option<i64> {
    let s = input.trim();
    if s.is_empty() {
        return None;
    }
    if let Ok(dt) = DateTime::parse_from_rfc3339(s) {
        return Some(dt.timestamp_millis());
    }
    for fmt in ["%Y-%m-%dT%H:%M:%S%.f%z", "%Y-%m-%dT%H:%M%z"] {
        if let Ok(dt) = DateTime::parse_from_str(s, fmt) {
            return Some(dt.timestamp_millis());
        }
    }
    if let Some(stripped) = s.strip_suffix('Z') {
        for fmt in ["%Y-%m-%dT%H:%M:%S%.f", "%Y-%m-%dT%H:%M"] {
            if let Ok(naive) = NaiveDateTime::parse_from_str(stripped, fmt) {
                return Some(Utc.from_utc_datetime(&naive).timestamp_millis());
            }
        }
    }
    for fmt in ["%Y-%m-%dT%H:%M:%S%.f", "%Y-%m-%dT%H:%M"] {
        if let Ok(naive) = NaiveDateTime::parse_from_str(s, fmt) {
            return Local
                .from_local_datetime(&naive)
                .earliest()
                .map(|dt| dt.timestamp_millis());
        }
    }
    if let Ok(date) = NaiveDate::parse_from_str(s, "%Y-%m-%d") {
        return date
            .and_hms_opt(0, 0, 0)
            .map(|naive| Utc.from_utc_datetime(&naive).timestamp_millis());
    }
    None
}

/// Parse a `--since` argument (relative duration like "5m" or timestamp like "2026-11-30 07:35:00")
/// into an epoch millisecond cutoff.
pub fn parse_since_timestamp(input: &str, now_ms: i64) -> Option<i64> {
    if let Some(rel) = parse_duration_ms(input) {
        return Some(now_ms - rel);
    }
    parse_date_ms(&input.trim().replacen(' ', "T", 1))
}

pub fn parse_entry_timestamp_ms(ts: Option<&str>) -> Option<i64> {
    parse_date_ms(&ts?.replacen(' ', "T", 1))
}

static SIG_TS_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^\[?\d{4}-\d{2}-\d{2}[T ]\d{2}:\d{2}:\d{2}(?:\.\d+)?(?:Z|[+-]\d{2}:?\d{2})?\]?\s*")
        .unwrap()
});
static SIG_UUID_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}").unwrap()
});
static SIG_NUM_RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\b\d{4,}\b").unwrap());
static SIG_WS_RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\s+").unwrap());

/// Normalize dynamic IDs (UUIDs, hex hashes, long numbers) so duplicate errors group cleanly.
pub fn normalize_error_signature(message: &str) -> String {
    let s = SIG_TS_RE.replace(message, "");
    let s = SIG_UUID_RE.replace_all(&s, "<uuid>");
    let s = SIG_NUM_RE.replace_all(&s, "<num>");
    let s = SIG_WS_RE.replace_all(&s, " ");
    s.trim().chars().take(160).collect()
}

pub fn filter_configured_sources(
    all: &[LogSourceConfig],
    requested: Option<&[String]>,
) -> Vec<LogSourceConfig> {
    let Some(requested) = requested.filter(|r| !r.is_empty()) else {
        return all.to_vec();
    };
    let needles: Vec<String> = requested
        .iter()
        .flat_map(|s| s.split(','))
        .map(|s| s.trim().to_lowercase())
        .filter(|s| !s.is_empty())
        .collect();
    if needles.is_empty() {
        return all.to_vec();
    }

    all.iter()
        .filter(|src| {
            let label = get_source_label(src).to_lowercase();
            let containers: Vec<String> = src
                .containers()
                .into_iter()
                .map(str::to_lowercase)
                .collect();
            let file_path = src.path().map(str::to_lowercase).unwrap_or_default();
            needles.iter().any(|n| {
                label == *n
                    || label.contains(n.as_str())
                    || containers.iter().any(|c| c == n)
                    || (!file_path.is_empty() && file_path.contains(n.as_str()))
            })
        })
        .cloned()
        .collect()
}

pub fn parse_lines_into_entries(raw_text: &str) -> Vec<LogEntry> {
    let mut entries: Vec<LogEntry> = Vec::new();
    let mut next_id: i64 = 1;
    let base_time = now_ms();

    for raw_line in raw_text.split('\n') {
        let line = raw_line.strip_suffix('\r').unwrap_or(raw_line);
        if line.is_empty() {
            continue;
        }
        if let Some(last) = entries.last_mut()
            && is_continuation_line(line)
        {
            last.continuation.push(line.to_string());
            continue;
        }
        let timestamp = extract_timestamp(line);
        let parsed_ts = parse_entry_timestamp_ms(timestamp.as_deref());
        next_id += 1;
        entries.push(LogEntry {
            id: next_id - 1,
            raw: line.to_string(),
            continuation: Vec::new(),
            level: detect_log_level(line),
            timestamp,
            received_at: parsed_ts.unwrap_or(base_time + next_id),
            is_marker: false,
        });
    }
    entries
}

fn display_cwd(cwd: &Path) -> String {
    cwd.display().to_string()
}

pub async fn get_sources_status(cwd: &Path) -> Result<Vec<SourceStatusInfo>, String> {
    let sources = load_config(cwd)?;
    let needs_docker = sources
        .iter()
        .any(|s| !matches!(s, LogSourceConfig::File { .. }));

    let mut docker_ok = false;
    let mut docker_containers: Vec<DockerContainerInfo> = Vec::new();
    if needs_docker && is_docker_available().await.is_ok() {
        docker_ok = true;
        match list_docker_containers().await {
            Ok(containers) => docker_containers = containers,
            Err(_) => docker_ok = false,
        }
    }

    Ok(sources
        .iter()
        .map(|src| {
            let name = get_source_label(src);
            let subtitle = get_source_subtitle(src);
            let type_ = src.type_str();

            if let LogSourceConfig::File { path, .. } = src {
                let exists = resolve_path(cwd, path).exists();
                return SourceStatusInfo {
                    name,
                    type_,
                    subtitle,
                    container: None,
                    containers: None,
                    path: Some(path.clone()),
                    healthy: exists,
                    status: if exists {
                        "file exists"
                    } else {
                        "file not found"
                    }
                    .to_string(),
                };
            }

            let candidates = src.containers();
            let containers_list = (candidates.len() > 1)
                .then(|| candidates.iter().map(|s| (*s).to_string()).collect());
            let path = match src {
                LogSourceConfig::Docker { path, .. } => path.clone(),
                _ => None,
            };
            let (container, healthy, status) = if !docker_ok {
                (
                    src.container().map(str::to_string),
                    false,
                    "docker unavailable".to_string(),
                )
            } else {
                match pick_matching_container(&candidates, &docker_containers) {
                    None => (
                        src.container().map(str::to_string),
                        false,
                        if candidates.len() > 1 {
                            format!("no matching container found ({})", candidates.join(", "))
                        } else {
                            "container not found".to_string()
                        },
                    ),
                    Some(info) => (Some(info.name.clone()), info.running, info.status.clone()),
                }
            };
            SourceStatusInfo {
                name,
                type_,
                subtitle,
                container,
                containers: containers_list,
                path,
                healthy,
                status,
            }
        })
        .collect())
}

fn resolve_source_container(
    source: &LogSourceConfig,
    docker_containers: Option<&Result<Vec<DockerContainerInfo>, String>>,
) -> Result<String, String> {
    let candidates = source.containers();
    if candidates.is_empty() {
        return Err("No Docker container configured.".to_string());
    }
    if candidates.len() == 1 {
        return Ok(candidates[0].to_string());
    }
    let containers = match docker_containers {
        Some(Ok(list)) => list,
        Some(Err(err)) => return Err(err.clone()),
        None => return Ok(candidates[0].to_string()),
    };
    pick_matching_container(&candidates, containers)
        .map(|c| c.name.clone())
        .ok_or_else(|| {
            format!(
                "No matching Docker container found (tried: {})",
                candidates.join(", ")
            )
        })
}

async fn read_single_source_raw(
    cwd: &Path,
    source: &LogSourceConfig,
    lines: u64,
    docker_containers: Option<&Result<Vec<DockerContainerInfo>, String>>,
) -> Result<String, String> {
    match source {
        LogSourceConfig::File { path, .. } => {
            let abs = resolve_path(cwd, path);
            if !abs.exists() {
                return Err(format!("File not found: {path}"));
            }
            let abs_clone = abs.clone();
            tokio::task::spawn_blocking(move || tail_file_text(&abs_clone, lines))
                .await
                .map_err(|e| e.to_string())?
                .map_err(|e| format!("{path}: {e}"))
        }
        LogSourceConfig::DockerLogs { .. } | LogSourceConfig::Docker { path: None, .. } => {
            let container = resolve_source_container(source, docker_containers)?;
            let args = vec![
                "logs".to_string(),
                "--tail".to_string(),
                lines.to_string(),
                container,
            ];
            let out = run_command("docker", &args, Duration::from_secs(10)).await?;
            let stdout = String::from_utf8_lossy(&out.stdout).into_owned();
            let stderr = String::from_utf8_lossy(&out.stderr);
            Ok(if stderr.is_empty() {
                stdout
            } else {
                format!("{stdout}\n{stderr}")
            })
        }
        LogSourceConfig::Docker {
            path: Some(path), ..
        } => {
            let container = resolve_source_container(source, docker_containers)?;
            let quoted = shell_quote(path);
            let escaped = path.replace('\'', "'\\''");
            let script = format!(
                "if [ ! -e {quoted} ]; then echo \"File not found: {escaped}\" >&2; exit 2; fi; tail -n {lines} {quoted}"
            );
            let args = vec![
                "exec".to_string(),
                container,
                "sh".to_string(),
                "-c".to_string(),
                script,
            ];
            let out = run_command("docker", &args, Duration::from_secs(10)).await?;
            Ok(String::from_utf8_lossy(&out.stdout).into_owned())
        }
    }
}

/// Read all selected sources concurrently, returning results in config order.
async fn read_sources_concurrently(
    cwd: &Path,
    sources: &[LogSourceConfig],
    lines: u64,
) -> Vec<(LogSourceConfig, Result<String, String>)> {
    let docker_containers = if sources.iter().any(|s| s.containers().len() > 1) {
        Some(Arc::new(list_docker_containers().await))
    } else {
        None
    };

    let handles: Vec<_> = sources
        .iter()
        .cloned()
        .map(|src| {
            let cwd = cwd.to_path_buf();
            let docker_containers = docker_containers.clone();
            tokio::spawn(async move {
                let res =
                    read_single_source_raw(&cwd, &src, lines, docker_containers.as_deref()).await;
                (src, res)
            })
        })
        .collect();
    let mut out = Vec::with_capacity(handles.len());
    for (handle, src) in handles.into_iter().zip(sources.iter()) {
        out.push(match handle.await {
            Ok(v) => v,
            Err(e) => (src.clone(), Err(e.to_string())),
        });
    }
    out
}

fn to_structured_entry(source: &LogSourceConfig, entry: &LogEntry) -> StructuredLogEntry {
    StructuredLogEntry {
        source: get_source_label(source),
        source_type: source.type_str(),
        timestamp: entry.timestamp.clone(),
        level: entry.level,
        message: entry.raw.clone(),
        stack_trace: if entry.continuation.is_empty() {
            None
        } else {
            Some(entry.continuation.clone())
        },
    }
}

fn before_cutoff(entry: &LogEntry, cutoff: Option<i64>) -> bool {
    match (cutoff, parse_entry_timestamp_ms(entry.timestamp.as_deref())) {
        (Some(cut), Some(ms)) => ms < cut,
        _ => false,
    }
}

pub async fn read_logs(options: &ReadLogsOptions) -> Result<ReadLogsResult, String> {
    let all_sources = load_config(&options.cwd)?;
    let selected = filter_configured_sources(&all_sources, options.sources.as_deref());
    let lines_per_source = options.lines.unwrap_or(100).max(1);
    let filter = CompiledFilter::new(
        options.search.as_deref().unwrap_or(""),
        options.regex,
        options.level.unwrap_or_default(),
    );
    let since_cutoff = options
        .since
        .as_deref()
        .and_then(|s| parse_since_timestamp(s, now_ms()));

    let mut collected: Vec<(i64, usize, StructuredLogEntry)> = Vec::new();
    let mut errors: Vec<SourceError> = Vec::new();
    for (src, res) in read_sources_concurrently(&options.cwd, &selected, lines_per_source).await {
        match res {
            Ok(raw) => {
                for entry in parse_lines_into_entries(&raw) {
                    if before_cutoff(&entry, since_cutoff) || !filter.matches(&entry) {
                        continue;
                    }
                    let order = collected.len();
                    collected.push((entry.received_at, order, to_structured_entry(&src, &entry)));
                }
            }
            Err(error) => errors.push(SourceError {
                source: get_source_label(&src),
                error: error.trim().to_string(),
            }),
        }
    }

    if options.merged {
        collected.sort_by(|a, b| a.0.cmp(&b.0).then(a.1.cmp(&b.1)));
    }

    Ok(ReadLogsResult {
        cwd: display_cwd(&options.cwd),
        matched_sources: selected.iter().map(get_source_label).collect(),
        total_entries: collected.len(),
        entries: collected.into_iter().map(|c| c.2).collect(),
        errors,
    })
}

pub async fn summarize_logs(options: &SummaryOptions) -> Result<SummaryResult, String> {
    let all_sources = load_config(&options.cwd)?;
    let selected = filter_configured_sources(&all_sources, options.sources.as_deref());
    let statuses = get_sources_status(&options.cwd).await?;
    let status_by_name: HashMap<String, SourceStatusInfo> =
        statuses.into_iter().map(|s| (s.name.clone(), s)).collect();
    let lines_per_source = options.lines.unwrap_or(200).max(1);
    let since_cutoff = options
        .since
        .as_deref()
        .and_then(|s| parse_since_timestamp(s, now_ms()));

    let mut groups: Vec<ErrorGroup> = Vec::new();
    let mut group_idx: HashMap<String, usize> = HashMap::new();
    let mut total_errors = 0u64;
    let mut total_warnings = 0u64;
    let mut summaries = Vec::new();

    for (src, res) in read_sources_concurrently(&options.cwd, &selected, lines_per_source).await {
        let name = get_source_label(&src);
        let st = status_by_name.get(&name);
        let mut summary = SourceSummary {
            name: name.clone(),
            type_: src.type_str(),
            healthy: st.map(|s| s.healthy).unwrap_or(true),
            status: st
                .map(|s| s.status.clone())
                .unwrap_or_else(|| "unknown".into()),
            scanned_entries: 0,
            error_count: 0,
            warn_count: 0,
            latest_timestamp: None,
        };

        match res {
            Ok(raw) => {
                for entry in parse_lines_into_entries(&raw) {
                    if before_cutoff(&entry, since_cutoff) {
                        continue;
                    }
                    summary.scanned_entries += 1;
                    if entry.timestamp.is_some() {
                        summary.latest_timestamp = entry.timestamp.clone();
                    }
                    match entry.level {
                        LogLevel::Error => {
                            summary.error_count += 1;
                            total_errors += 1;
                            let sig = normalize_error_signature(&entry.raw);
                            if let Some(&idx) = group_idx.get(&sig) {
                                let g = &mut groups[idx];
                                g.count += 1;
                                if !g.sources.contains(&name) {
                                    g.sources.push(name.clone());
                                }
                                if entry.timestamp.is_some() {
                                    g.latest_timestamp = entry.timestamp.clone();
                                }
                            } else {
                                group_idx.insert(sig.clone(), groups.len());
                                groups.push(ErrorGroup {
                                    signature: sig,
                                    count: 1,
                                    sources: vec![name.clone()],
                                    latest_timestamp: entry.timestamp.clone(),
                                    sample: entry.raw.chars().take(240).collect(),
                                });
                            }
                        }
                        LogLevel::Warn => {
                            summary.warn_count += 1;
                            total_warnings += 1;
                        }
                        _ => {}
                    }
                }
            }
            Err(err) => {
                summary.healthy = false;
                summary.status = err.lines().next().unwrap_or_default().to_string();
            }
        }
        summaries.push(summary);
    }

    groups.sort_by_key(|g| std::cmp::Reverse(g.count));
    groups.truncate(15);

    Ok(SummaryResult {
        cwd: display_cwd(&options.cwd),
        sources: summaries,
        total_errors,
        total_warnings,
        top_errors: groups,
    })
}

/// Bounded live capture: tails all matching sources for `duration` or until `until` pattern matches
/// (capped by `timeout`), then stops all streams and returns structured entries.
pub async fn wait_for_logs(options: &WaitLogsOptions) -> Result<WaitLogsResult, String> {
    let all_sources = load_config(&options.cwd)?;
    let selected = filter_configured_sources(&all_sources, options.sources.as_deref());
    let filter = CompiledFilter::new(
        options.search.as_deref().unwrap_or(""),
        options.regex,
        options.level.unwrap_or_default(),
    );
    let max_entries = options.max_entries.unwrap_or(500).max(1);
    let until_re = match options.until.as_deref() {
        Some(pattern) => Some(
            build_case_insensitive_regex(pattern)
                .ok_or_else(|| format!("Invalid regular expression: /{pattern}/"))?,
        ),
        None => None,
    };
    let duration_spec = options
        .timeout
        .as_deref()
        .filter(|s| !s.is_empty())
        .or(options.duration.as_deref().filter(|s| !s.is_empty()))
        .unwrap_or("5s");
    let duration_ms = parse_duration_ms(duration_spec).unwrap_or(5000).max(0) as u64;

    let started = Instant::now();
    let mut entries: Vec<StructuredLogEntry> = Vec::new();
    // Index of the last captured entry per source, so stack trace lines attach to it
    let mut last_captured: Vec<Option<usize>> = vec![None; selected.len()];

    let (tx, mut rx) = mpsc::unbounded_channel();
    // tailLines: 0 so we only capture NEW lines arriving during the wait window
    let mut streams: Vec<LogSourceStream> = selected
        .iter()
        .enumerate()
        .map(|(i, src)| {
            LogSourceStream::start(
                i as u64,
                src.with_tail_lines(0),
                options.cwd.clone(),
                tx.clone(),
            )
        })
        .collect();
    drop(tx);

    let deadline = tokio::time::sleep(Duration::from_millis(duration_ms));
    tokio::pin!(deadline);

    let (matched, timed_out) = loop {
        tokio::select! {
            ev = rx.recv() => {
                let Some((id, ev)) = ev else { break (false, until_re.is_some()); };
                let idx = id as usize;
                match ev {
                    StreamEvent::Entry(entry) => {
                        if !filter.matches(&entry) {
                            last_captured[idx] = None;
                            continue;
                        }
                        entries.push(to_structured_entry(&selected[idx], &entry));
                        last_captured[idx] = Some(entries.len() - 1);
                        if until_re.as_ref().is_some_and(|re| re.is_match(&entry.raw)) {
                            break (true, false);
                        }
                        if entries.len() >= max_entries {
                            break (until_re.is_some(), false);
                        }
                    }
                    StreamEvent::Continuation(line) => {
                        if let Some(pos) = last_captured[idx] {
                            entries[pos].stack_trace.get_or_insert_with(Vec::new).push(line);
                        }
                    }
                    StreamEvent::Status(..) => {}
                }
            }
            _ = &mut deadline => break (false, until_re.is_some()),
        }
    };

    for s in &mut streams {
        s.stop();
    }

    Ok(WaitLogsResult {
        cwd: display_cwd(&options.cwd),
        matched,
        timed_out,
        duration_ms: started.elapsed().as_millis() as u64,
        entries,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::save_config;
    use std::fs;

    #[test]
    fn parses_durations_and_since_timestamps() {
        assert_eq!(parse_duration_ms("500ms"), Some(500));
        assert_eq!(parse_duration_ms("10s"), Some(10_000));
        assert_eq!(parse_duration_ms("5m"), Some(300_000));
        assert_eq!(parse_duration_ms("2h"), Some(7_200_000));
        assert_eq!(parse_duration_ms("10"), Some(10_000));
        assert_eq!(parse_duration_ms("abc"), None);

        let now = parse_date_ms("2026-11-30T08:00:00Z").unwrap();
        assert_eq!(parse_since_timestamp("5m", now), Some(now - 300_000));
        assert_eq!(
            parse_since_timestamp("2026-11-30T07:55:00Z", now),
            parse_date_ms("2026-11-30T07:55:00Z")
        );
        assert_eq!(
            parse_date_ms("2026-11-30T07:55:00+01:00"),
            Some(now - 300_000 - 3_600_000)
        );
        let local = parse_since_timestamp("2026-11-30 07:35:00", now).unwrap();
        let expected = Local
            .from_local_datetime(
                &NaiveDateTime::parse_from_str("2026-11-30 07:35:00", "%Y-%m-%d %H:%M:%S").unwrap(),
            )
            .earliest()
            .unwrap()
            .timestamp_millis();
        assert_eq!(local, expected);
        assert!(parse_date_ms("2026-11-30 07:35:00.123").is_none());
        assert!(parse_entry_timestamp_ms(Some("2026-11-30 07:35:00.123")).is_some());
    }

    #[test]
    fn normalizes_uuids_and_numbers_in_error_signatures() {
        let a = normalize_error_signature(
            "[2026-11-30 07:36:02] local.ERROR: Failed for correlation 2a3aa080-ddff-4fe5-8cc8-a52f3d89ba53 order 987654",
        );
        let b = normalize_error_signature(
            "[2026-11-30 07:39:10] local.ERROR: Failed for correlation bfe1b694-8cf4-4f33-96fb-7c16f700c8b1 order 123456",
        );
        assert_eq!(a, b);
        assert!(a.contains("<uuid>"));
        assert!(a.contains("<num>"));
        assert!(!a.starts_with('['));
    }

    fn write_fixture(dir: &Path) {
        fs::write(
            dir.join("app.log"),
            [
                r#"[2026-11-30 07:36:01] local.INFO: Request started {"correlation":"2a3aa080-ddff-4fe5-8cc8-a52f3d89ba53"}"#,
                r#"[2026-11-30 07:36:03] local.ERROR: Upstream timeout {"correlation":"2a3aa080-ddff-4fe5-8cc8-a52f3d89ba53"}"#,
                "#0 /var/www/html/app/Http/Client.php(42)",
                "[2026-11-30 07:36:05] local.INFO: GET /healthcheck 200",
            ]
            .join("\n")
                + "\n",
        )
        .unwrap();
        fs::write(
            dir.join("auth.log"),
            [
                r#"[2026-11-30 07:36:02] local.INFO: Token verified {"correlation":"2a3aa080-ddff-4fe5-8cc8-a52f3d89ba53"}"#,
                r#"[2026-11-30 07:36:04] local.ERROR: Upstream timeout {"correlation":"bfe1b694-8cf4-4f33-96fb-7c16f700c8b1"}"#,
            ]
            .join("\n")
                + "\n",
        )
        .unwrap();
        save_config(
            dir,
            &[
                LogSourceConfig::File {
                    path: "./app.log".into(),
                    name: Some("app".into()),
                    tail_lines: None,
                },
                LogSourceConfig::File {
                    path: "./auth.log".into(),
                    name: Some("auth".into()),
                    tail_lines: None,
                },
            ],
        )
        .unwrap();
    }

    #[tokio::test]
    async fn reads_filters_merges_and_summarizes_local_log_files() {
        let tmp = tempfile::tempdir().unwrap();
        write_fixture(tmp.path());

        // Trace a correlation ID chronologically across both files
        let traced = read_logs(&ReadLogsOptions {
            cwd: tmp.path().to_path_buf(),
            search: Some("2a3aa080-ddff-4fe5-8cc8-a52f3d89ba53 !healthcheck".into()),
            merged: true,
            ..Default::default()
        })
        .await
        .unwrap();
        assert_eq!(traced.total_entries, 3);
        let sources: Vec<&str> = traced.entries.iter().map(|e| e.source.as_str()).collect();
        assert_eq!(sources, vec!["app", "auth", "app"]);
        assert_eq!(
            traced.entries[2].stack_trace,
            Some(vec!["#0 /var/www/html/app/Http/Client.php(42)".to_string()])
        );

        // Low-token summary deduplicates the two identical Upstream timeout errors across app & auth
        let summary = summarize_logs(&SummaryOptions {
            cwd: tmp.path().to_path_buf(),
            ..Default::default()
        })
        .await
        .unwrap();
        assert_eq!(summary.total_errors, 2);
        assert_eq!(summary.top_errors.len(), 1);
        assert_eq!(summary.top_errors[0].count, 2);
        let mut srcs = summary.top_errors[0].sources.clone();
        srcs.sort();
        assert_eq!(srcs, vec!["app".to_string(), "auth".to_string()]);

        // Level + source filters
        let errors_only = read_logs(&ReadLogsOptions {
            cwd: tmp.path().to_path_buf(),
            level: Some(MinLevel::Error),
            sources: Some(vec!["auth".into()]),
            ..Default::default()
        })
        .await
        .unwrap();
        assert_eq!(errors_only.matched_sources, vec!["auth".to_string()]);
        assert_eq!(errors_only.total_entries, 1);

        let json = serde_json::to_value(&traced.entries[0]).unwrap();
        assert_eq!(json["sourceType"], "file");
        assert_eq!(json["level"], "info");
        assert!(json.get("stackTrace").is_none());
    }

    #[tokio::test]
    async fn reports_missing_files_as_source_errors() {
        let tmp = tempfile::tempdir().unwrap();
        save_config(tmp.path(), &[LogSourceConfig::file("./nope.log")]).unwrap();
        let res = read_logs(&ReadLogsOptions {
            cwd: tmp.path().to_path_buf(),
            ..Default::default()
        })
        .await
        .unwrap();
        assert_eq!(res.errors.len(), 1);
        assert_eq!(res.errors[0].error, "File not found: ./nope.log");
        let status = get_sources_status(tmp.path()).await.unwrap();
        assert!(!status[0].healthy);
        assert_eq!(status[0].status, "file not found");
    }

    #[tokio::test]
    async fn waits_for_new_lines_until_pattern_matches() {
        let tmp = tempfile::tempdir().unwrap();
        write_fixture(tmp.path());
        let app_log = tmp.path().join("app.log");

        let writer = tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(400)).await;
            use std::io::Write;
            let mut f = fs::OpenOptions::new().append(true).open(&app_log).unwrap();
            f.write_all(
                b"[2026-11-30 07:40:00] local.INFO: noise\n[2026-11-30 07:40:01] local.ERROR: OrderCreated failed\n#0 trace line\n",
            )
            .unwrap();
        });

        let res = wait_for_logs(&WaitLogsOptions {
            cwd: tmp.path().to_path_buf(),
            until: Some("ordercreated".into()),
            timeout: Some("5s".into()),
            ..Default::default()
        })
        .await
        .unwrap();
        writer.await.unwrap();
        assert!(res.matched);
        assert!(!res.timed_out);
        assert_eq!(res.entries.len(), 2);
        assert!(res.entries[1].message.contains("OrderCreated"));

        let timed = wait_for_logs(&WaitLogsOptions {
            cwd: tmp.path().to_path_buf(),
            until: Some("never-going-to-happen".into()),
            timeout: Some("300ms".into()),
            ..Default::default()
        })
        .await
        .unwrap();
        assert!(!timed.matched);
        assert!(timed.timed_out);
        assert!(timed.entries.is_empty());
    }

    #[test]
    fn filters_and_resolves_multi_container_docker_sources() {
        let src = LogSourceConfig::Docker {
            container: None,
            containers: Some(vec!["api-dev".into(), "api-prod".into()]),
            path: Some("/var/log/app.log".into()),
            name: None,
            tail_lines: None,
        };
        let all = vec![src.clone()];

        assert_eq!(
            filter_configured_sources(&all, Some(&["api-prod".into()])).len(),
            1
        );
        assert_eq!(
            filter_configured_sources(&all, Some(&["api-dev".into()])).len(),
            1
        );
        assert!(filter_configured_sources(&all, Some(&["other".into()])).is_empty());

        let running = Ok(vec![DockerContainerInfo {
            name: "api-prod".into(),
            image: "php:8".into(),
            status: "Up 10m".into(),
            state: "running".into(),
            running: true,
        }]);
        assert_eq!(
            resolve_source_container(&src, Some(&running)).unwrap(),
            "api-prod"
        );

        let none: Result<Vec<DockerContainerInfo>, String> = Ok(vec![]);
        assert!(
            resolve_source_container(&src, Some(&none))
                .unwrap_err()
                .contains("api-dev, api-prod")
        );
    }
}
