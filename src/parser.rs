use std::sync::LazyLock;

use regex::{Regex, RegexBuilder};

use crate::types::{LogEntry, LogLevel, MinLevel};

static ERROR_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r#"(?i)\b(EMERGENCY|ALERT|CRITICAL|CRIT|ERROR|ERR|FATAL|SEVERE)\b|"(?:level|severity)"\s*:\s*"(?:error|fatal|critical|emergency|alert)"|"(?:level)"\s*:\s*(?:50|60)\b|(?:^|\s)[A-Za-z0-9_\\]+Exception:"#,
    )
    .unwrap()
});

static WARN_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"(?i)\b(WARNING|WARN)\b|"(?:level|severity)"\s*:\s*"(?:warn|warning)"|"(?:level)"\s*:\s*40\b"#)
        .unwrap()
});

static INFO_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"(?i)\b(INFO|NOTICE)\b|"(?:level|severity)"\s*:\s*"(?:info|notice)"|"(?:level)"\s*:\s*30\b"#)
        .unwrap()
});

static DEBUG_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"(?i)\b(DEBUG|TRACE)\b|"(?:level|severity)"\s*:\s*"(?:debug|trace)"|"(?:level)"\s*:\s*(?:10|20)\b"#)
        .unwrap()
});

static TIMESTAMP_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^\[?(\d{4}-\d{2}-\d{2}[T ]\d{2}:\d{2}:\d{2}(?:\.\d+)?(?:Z|[+-]\d{2}:?\d{2})?)\]?")
        .unwrap()
});

// Matches lines that are clearly stack-trace or multi-line continuations
static CONTINUATION_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r#"^(?:#\d+\s|\[stacktrace\]|Stack trace:|Caused by:|\s+at\s|\s+in\s|\s+thrown in\s|\s*\.\.\.\s*\d+\s+more|\s{2,}\S|\t\S|"\}\s*$|\}\s*$)"#,
    )
    .unwrap()
});

// Matches lines that definitely start a new log record
static NEW_RECORD_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r#"^(?:\[\d{4}-\d{2}-\d{2}[T ]\d{2}:\d{2}:\d{2}|\d{4}-\d{2}-\d{2}[T ]\d{2}:\d{2}:\d{2}|\{.*"(?:level|msg|message|time|timestamp)")"#,
    )
    .unwrap()
});

pub fn detect_log_level(line: &str) -> LogLevel {
    if ERROR_RE.is_match(line) {
        LogLevel::Error
    } else if WARN_RE.is_match(line) {
        LogLevel::Warn
    } else if INFO_RE.is_match(line) {
        LogLevel::Info
    } else if DEBUG_RE.is_match(line) {
        LogLevel::Debug
    } else {
        LogLevel::Unknown
    }
}

pub fn extract_timestamp(line: &str) -> Option<String> {
    TIMESTAMP_RE
        .captures(line)
        .and_then(|c| c.get(1))
        .map(|m| m.as_str().to_string())
}

pub fn is_continuation_line(line: &str) -> bool {
    if NEW_RECORD_RE.is_match(line) {
        return false;
    }
    CONTINUATION_RE.is_match(line)
}

#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct ParsedSearchQuery {
    pub include: Vec<String>,
    pub exclude: Vec<String>,
}

/// Split a plain-text search query into include terms and `!exclude` terms.
pub fn parse_search_query(query: &str) -> ParsedSearchQuery {
    let mut parsed = ParsedSearchQuery::default();
    for token in query.split_whitespace() {
        if token.starts_with('!') && token.chars().count() > 1 {
            parsed.exclude.push(token[1..].to_lowercase());
        } else {
            parsed.include.push(token.to_lowercase());
        }
    }
    parsed
}

pub fn build_case_insensitive_regex(pattern: &str) -> Option<Regex> {
    RegexBuilder::new(pattern)
        .case_insensitive(true)
        .build()
        .ok()
}

/// A search + level filter compiled once and reused for many entries.
#[derive(Debug, Clone)]
pub struct CompiledFilter {
    min_level: MinLevel,
    empty_query: bool,
    mode: SearchMode,
}

#[derive(Debug, Clone)]
enum SearchMode {
    Regex(Regex),
    /// Invalid regex while user is mid-typing: fall back to literal search
    Literal(String),
    Terms(ParsedSearchQuery),
}

impl CompiledFilter {
    pub fn new(search_query: &str, use_regex: bool, min_level: MinLevel) -> Self {
        let empty_query = search_query.trim().is_empty();
        let mode = if use_regex {
            match build_case_insensitive_regex(search_query) {
                Some(re) => SearchMode::Regex(re),
                None => SearchMode::Literal(search_query.to_lowercase()),
            }
        } else {
            SearchMode::Terms(parse_search_query(search_query))
        };
        CompiledFilter {
            min_level,
            empty_query,
            mode,
        }
    }

    pub fn matches(&self, entry: &LogEntry) -> bool {
        // Always keep user-inserted request markers visible
        if entry.is_marker {
            return true;
        }
        if self.min_level != MinLevel::All && entry.level.rank() < self.min_level.rank() {
            return false;
        }
        if self.empty_query {
            return true;
        }
        let full_text = entry.full_text();
        match &self.mode {
            SearchMode::Regex(re) => re.is_match(&full_text),
            SearchMode::Literal(needle) => full_text.to_lowercase().contains(needle.as_str()),
            SearchMode::Terms(terms) => {
                let lower = full_text.to_lowercase();
                terms.exclude.iter().all(|t| !lower.contains(t.as_str()))
                    && terms.include.iter().all(|t| lower.contains(t.as_str()))
            }
        }
    }
}

/// Check if a LogEntry matches the active search query and level filter.
pub fn matches_filter(
    entry: &LogEntry,
    search_query: &str,
    use_regex: bool,
    min_level: MinLevel,
) -> bool {
    CompiledFilter::new(search_query, use_regex, min_level).matches(entry)
}

fn pretty_json_lines(value: &serde_json::Value) -> Vec<String> {
    serde_json::to_string_pretty(value)
        .unwrap_or_default()
        .split('\n')
        .map(str::to_string)
        .collect()
}

/// Format a LogEntry for the Inspector Modal (expands multi-line stack traces and pretty-prints JSON).
pub fn format_entry_for_inspector(entry: &LogEntry) -> Vec<String> {
    let raw_full = entry.full_text();

    // Try parsing the entire line as JSON first
    let trimmed = raw_full.trim();
    if ((trimmed.starts_with('{') && trimmed.ends_with('}'))
        || (trimmed.starts_with('[') && trimmed.ends_with(']')))
        && let Ok(parsed) = serde_json::from_str::<serde_json::Value>(trimmed)
    {
        return pretty_json_lines(&parsed);
    }

    // Otherwise check if the first line has an embedded JSON payload (common in Laravel logs)
    let mut out: Vec<String> = Vec::new();
    let first_line = &entry.raw;
    match first_line.find(" {") {
        Some(json_start) if first_line.trim_end().ends_with('}') => {
            let prefix = &first_line[..json_start];
            let maybe_json = first_line[json_start + 1..].trim();
            match serde_json::from_str::<serde_json::Value>(maybe_json) {
                Ok(parsed) => {
                    out.push(prefix.to_string());
                    out.extend(pretty_json_lines(&parsed));
                }
                Err(_) => out.push(first_line.clone()),
            }
        }
        _ => out.push(first_line.clone()),
    }

    out.extend(entry.continuation.iter().cloned());
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(raw: &str, continuation: &[&str], level: LogLevel) -> LogEntry {
        LogEntry {
            id: 1,
            raw: raw.to_string(),
            continuation: continuation.iter().map(|s| s.to_string()).collect(),
            level,
            timestamp: None,
            received_at: 0,
            is_marker: false,
        }
    }

    #[test]
    fn detects_laravel_and_json_log_levels() {
        assert_eq!(
            detect_log_level("[2026-11-30 07:55:00] local.ERROR: SQLSTATE[HY000]"),
            LogLevel::Error
        );
        assert_eq!(
            detect_log_level("[2026-11-30 07:55:01] production.WARNING: Slow query"),
            LogLevel::Warn
        );
        assert_eq!(
            detect_log_level("[2026-11-30 07:55:02] local.INFO: User logged in"),
            LogLevel::Info
        );
        assert_eq!(
            detect_log_level(r#"{"level":"debug","msg":"cache hit"}"#),
            LogLevel::Debug
        );
        assert_eq!(
            detect_log_level("plain output without level"),
            LogLevel::Unknown
        );
        assert_eq!(
            detect_log_level(r#"{"level":50,"msg":"pino error"}"#),
            LogLevel::Error
        );
        assert_eq!(
            detect_log_level("PHP Fatal: Illuminate\\Database\\QueryException: boom"),
            LogLevel::Error
        );
    }

    #[test]
    fn extracts_timestamps_and_identifies_stack_trace_continuations() {
        assert_eq!(
            extract_timestamp("[2026-11-30 07:55:00] local.ERROR: boom").as_deref(),
            Some("2026-11-30 07:55:00")
        );
        assert!(is_continuation_line(
            "#0 /var/www/html/vendor/laravel/framework/src/Pipeline.php(183): App\\Http\\Kernel->handle()"
        ));
        assert!(is_continuation_line(
            "    at processTicksAndRejections (node:internal/process/task_queues:95:5)"
        ));
        assert!(!is_continuation_line(
            "[2026-11-30 07:55:05] local.INFO: next entry"
        ));
    }

    #[test]
    fn filters_by_search_query_regex_and_min_level() {
        let e = entry(
            "[2026-11-30 07:55:00] local.ERROR: Payment failed for order #42",
            &["#0 /var/www/html/app/Services/StripeService.php(88)"],
            LogLevel::Error,
        );
        assert!(matches_filter(&e, "payment", false, MinLevel::All));
        assert!(matches_filter(&e, "StripeService", false, MinLevel::Error));
        assert!(matches_filter(&e, r"order #\d+", true, MinLevel::Warn));
        assert!(!matches_filter(&e, "nonexistent", false, MinLevel::All));

        let info = LogEntry {
            level: LogLevel::Info,
            ..e.clone()
        };
        assert!(!matches_filter(&info, "", false, MinLevel::Error));
        assert!(matches_filter(&info, "", false, MinLevel::Info));
        // Invalid regex falls back to literal search
        assert!(
            matches_filter(&e, "order #4(", true, MinLevel::All) == e.raw.contains("order #4(")
        );
    }

    #[test]
    fn supports_exclude_terms_and_preserves_markers() {
        let e = entry(
            "[2026-11-30 08:20:00] local.INFO: GET /healthcheck 200 OK",
            &[],
            LogLevel::Info,
        );
        assert!(!matches_filter(&e, "!healthcheck", false, MinLevel::All));
        assert!(!matches_filter(
            &e,
            "GET !healthcheck",
            false,
            MinLevel::All
        ));
        assert!(matches_filter(&e, "GET !deprecated", false, MinLevel::All));

        let marker = LogEntry {
            id: -1,
            raw: "────────── MARK 08:21:00 ──────────".into(),
            is_marker: true,
            ..e.clone()
        };
        assert!(matches_filter(
            &marker,
            "onlyerrors !mark",
            false,
            MinLevel::Error
        ));
    }

    #[test]
    fn pretty_prints_json_payloads_for_inspector() {
        let e = entry(
            r#"{"level":"error","message":"boom","code":500}"#,
            &[],
            LogLevel::Error,
        );
        let lines = format_entry_for_inspector(&e);
        assert!(lines.len() > 3);
        assert!(lines.iter().any(|l| l.contains(r#""message": "boom""#)));
        // Key order is preserved like JSON.stringify
        assert_eq!(lines[1], r#"  "level": "error","#);

        let laravel = entry(
            r#"[2026-11-30 07:36:01] local.INFO: Request started {"correlation":"abc"}"#,
            &["#0 trace"],
            LogLevel::Info,
        );
        let lines = format_entry_for_inspector(&laravel);
        assert_eq!(
            lines[0],
            "[2026-11-30 07:36:01] local.INFO: Request started"
        );
        assert_eq!(lines[1], "{");
        assert_eq!(lines.last().unwrap(), "#0 trace");
    }
}
