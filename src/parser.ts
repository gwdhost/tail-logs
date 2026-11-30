import type { LogEntry, LogLevel } from "./types.js";

const ERROR_RE =
  /\b(EMERGENCY|ALERT|CRITICAL|CRIT|ERROR|ERR|FATAL|SEVERE)\b|"(?:level|severity)"\s*:\s*"(?:error|fatal|critical|emergency|alert)"|"(?:level)"\s*:\s*(?:50|60)\b|(?:^|\s)[A-Za-z0-9_\\]+Exception:/i;

const WARN_RE =
  /\b(WARNING|WARN)\b|"(?:level|severity)"\s*:\s*"(?:warn|warning)"|"(?:level)"\s*:\s*40\b/i;

const INFO_RE =
  /\b(INFO|NOTICE)\b|"(?:level|severity)"\s*:\s*"(?:info|notice)"|"(?:level)"\s*:\s*30\b/i;

const DEBUG_RE =
  /\b(DEBUG|TRACE)\b|"(?:level|severity)"\s*:\s*"(?:debug|trace)"|"(?:level)"\s*:\s*(?:10|20)\b/i;

const TIMESTAMP_RE =
  /^\[?(\d{4}-\d{2}-\d{2}[T ]\d{2}:\d{2}:\d{2}(?:\.\d+)?(?:Z|[+-]\d{2}:?\d{2})?)\]?/;

// Matches lines that are clearly stack-trace or multi-line continuations
const CONTINUATION_RE =
  /^(?:#\d+\s|\[stacktrace\]|Stack trace:|Caused by:|\s+at\s|\s+in\s|\s+thrown in\s|\s*\.\.\.\s*\d+\s+more|\s{2,}\S|\t\S|"\}\s*$|\}\s*$)/;

// Matches lines that definitely start a new log record
const NEW_RECORD_RE =
  /^(?:\[\d{4}-\d{2}-\d{2}[T ]\d{2}:\d{2}:\d{2}|\d{4}-\d{2}-\d{2}[T ]\d{2}:\d{2}:\d{2}|\{.*"(?:level|msg|message|time|timestamp)")/;

export function detectLogLevel(line: string): LogLevel {
  if (ERROR_RE.test(line)) return "error";
  if (WARN_RE.test(line)) return "warn";
  if (INFO_RE.test(line)) return "info";
  if (DEBUG_RE.test(line)) return "debug";
  return "unknown";
}

export function extractTimestamp(line: string): string | undefined {
  const m = TIMESTAMP_RE.exec(line);
  return m ? m[1] : undefined;
}

export function isContinuationLine(line: string): boolean {
  if (NEW_RECORD_RE.test(line)) return false;
  return CONTINUATION_RE.test(line);
}

export interface ParsedSearchQuery {
  include: string[];
  exclude: string[];
}

/**
 * Split a plain-text search query into include terms and `!exclude` terms.
 */
export function parseSearchQuery(query: string): ParsedSearchQuery {
  const include: string[] = [];
  const exclude: string[] = [];
  for (const token of query.trim().split(/\s+/)) {
    if (!token) continue;
    if (token.startsWith("!") && token.length > 1) {
      exclude.push(token.slice(1).toLowerCase());
    } else {
      include.push(token.toLowerCase());
    }
  }
  return { include, exclude };
}

/**
 * Check if a LogEntry matches the active search query and level filter.
 */
export function matchesFilter(
  entry: LogEntry,
  searchQuery: string,
  useRegex: boolean,
  minLevel: LogLevel | "all",
): boolean {
  // Always keep user-inserted request markers visible
  if (entry.isMarker) return true;

  if (minLevel !== "all") {
    const rank: Record<LogLevel, number> = {
      error: 4,
      warn: 3,
      info: 2,
      debug: 1,
      unknown: 0,
    };
    const required = rank[minLevel];
    if (rank[entry.level] < required) {
      return false;
    }
  }

  if (!searchQuery.trim()) return true;

  const fullText =
    entry.continuation.length > 0
      ? entry.raw + "\n" + entry.continuation.join("\n")
      : entry.raw;

  if (useRegex) {
    try {
      const re = new RegExp(searchQuery, "i");
      return re.test(fullText);
    } catch {
      // Fallback to literal search while user is mid-typing an invalid regex
      return fullText
        .toLowerCase()
        .includes(searchQuery.toLowerCase());
    }
  }

  const lower = fullText.toLowerCase();
  const { include, exclude } = parseSearchQuery(searchQuery);

  for (const term of exclude) {
    if (lower.includes(term)) return false;
  }
  for (const term of include) {
    if (!lower.includes(term)) return false;
  }
  return true;
}

/**
 * Format a LogEntry for the Inspector Modal (expands multi-line stack traces and pretty-prints JSON).
 */
export function formatEntryForInspector(entry: LogEntry): string[] {
  const rawFull =
    entry.continuation.length > 0
      ? [entry.raw, ...entry.continuation].join("\n")
      : entry.raw;

  // Try parsing the entire line as JSON first
  const trimmed = rawFull.trim();
  if (
    (trimmed.startsWith("{") && trimmed.endsWith("}")) ||
    (trimmed.startsWith("[") && trimmed.endsWith("]"))
  ) {
    try {
      const parsed = JSON.parse(trimmed);
      return JSON.stringify(parsed, null, 2).split("\n");
    } catch {
      // not pure JSON
    }
  }

  // Otherwise check if the first line has an embedded JSON payload (common in Laravel logs)
  const out: string[] = [];
  const firstLine = entry.raw;
  const jsonStart = firstLine.indexOf(" {");
  if (jsonStart !== -1 && firstLine.trimEnd().endsWith("}")) {
    const prefix = firstLine.slice(0, jsonStart);
    const maybeJson = firstLine.slice(jsonStart + 1).trim();
    try {
      const parsed = JSON.parse(maybeJson);
      out.push(prefix);
      out.push(...JSON.stringify(parsed, null, 2).split("\n"));
    } catch {
      out.push(firstLine);
    }
  } else {
    out.push(firstLine);
  }

  for (const cont of entry.continuation) {
    out.push(cont);
  }

  return out;
}
