import { execFile } from "node:child_process";
import fs from "node:fs";
import path from "node:path";
import { promisify } from "node:util";
import {
  getSourceLabel,
  getSourceSubtitle,
  loadConfig,
} from "./config.js";
import { isDockerAvailable, listDockerContainers } from "./docker.js";
import {
  detectLogLevel,
  extractTimestamp,
  isContinuationLine,
  matchesFilter,
} from "./parser.js";
import { LogSourceStream } from "./tailer.js";
import type { LogEntry, LogLevel, LogSourceConfig } from "./types.js";

const execFileAsync = promisify(execFile);

export interface StructuredLogEntry {
  source: string;
  sourceType: LogSourceConfig["type"];
  timestamp: string | null;
  level: LogLevel;
  message: string;
  stackTrace?: string[];
}

export interface SourceStatusInfo {
  name: string;
  type: LogSourceConfig["type"];
  subtitle: string;
  path?: string;
  container?: string;
  healthy: boolean;
  status: string;
}

export interface ReadLogsOptions {
  cwd: string;
  lines?: number;
  level?: LogLevel | "all";
  search?: string;
  regex?: boolean;
  sources?: string[];
  since?: string;
  merged?: boolean;
}

export interface ReadLogsResult {
  cwd: string;
  matchedSources: string[];
  totalEntries: number;
  entries: StructuredLogEntry[];
  errors: Array<{ source: string; error: string }>;
}

export interface ErrorGroup {
  signature: string;
  count: number;
  sources: string[];
  latestTimestamp: string | null;
  sample: string;
}

export interface SummaryResult {
  cwd: string;
  sources: Array<{
    name: string;
    type: LogSourceConfig["type"];
    healthy: boolean;
    status: string;
    scannedEntries: number;
    errorCount: number;
    warnCount: number;
    latestTimestamp: string | null;
  }>;
  totalErrors: number;
  totalWarnings: number;
  topErrors: ErrorGroup[];
}

export interface WaitLogsOptions {
  cwd: string;
  duration?: string;
  timeout?: string;
  until?: string;
  level?: LogLevel | "all";
  search?: string;
  regex?: boolean;
  sources?: string[];
  maxEntries?: number;
}

export interface WaitLogsResult {
  cwd: string;
  matched: boolean;
  timedOut: boolean;
  durationMs: number;
  entries: StructuredLogEntry[];
}

/**
 * Parse a human duration like "500ms", "10s", "5m", "2h", or plain seconds "10" into milliseconds.
 */
export function parseDurationMs(input: string): number | null {
  const trimmed = input.trim().toLowerCase();
  const m = /^(\d+(?:\.\d+)?)\s*(ms|s|m|h|d)?$/.exec(trimmed);
  if (!m) return null;
  const value = Number(m[1]);
  if (!Number.isFinite(value) || value < 0) return null;
  const unit = m[2] || "s";
  switch (unit) {
    case "ms":
      return Math.round(value);
    case "s":
      return Math.round(value * 1000);
    case "m":
      return Math.round(value * 60_000);
    case "h":
      return Math.round(value * 3_600_000);
    case "d":
      return Math.round(value * 86_400_000);
    default:
      return null;
  }
}

/**
 * Parse a `--since` argument (relative duration like "5m" or timestamp like "2026-11-30 07:35:00")
 * into an epoch millisecond cutoff.
 */
export function parseSinceTimestamp(
  input: string,
  nowMs = Date.now(),
): number | null {
  const relMs = parseDurationMs(input);
  if (relMs !== null) {
    return nowMs - relMs;
  }
  const normalized = input.trim().replace(" ", "T");
  const parsed = Date.parse(normalized);
  return Number.isNaN(parsed) ? null : parsed;
}

export function parseEntryTimestampMs(ts?: string): number | null {
  if (!ts) return null;
  const normalized = ts.replace(" ", "T");
  const parsed = Date.parse(normalized);
  return Number.isNaN(parsed) ? null : parsed;
}

/**
 * Normalize dynamic IDs (UUIDs, hex hashes, long numbers) so duplicate errors group cleanly.
 */
export function normalizeErrorSignature(message: string): string {
  return message
    .replace(
      /^\[?\d{4}-\d{2}-\d{2}[T ]\d{2}:\d{2}:\d{2}(?:\.\d+)?(?:Z|[+-]\d{2}:?\d{2})?\]?\s*/,
      "",
    )
    .replace(
      /[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}/gi,
      "<uuid>",
    )
    .replace(/\b\d{4,}\b/g, "<num>")
    .replace(/\s+/g, " ")
    .trim()
    .slice(0, 160);
}

export function filterConfiguredSources(
  allSources: LogSourceConfig[],
  requested?: string[],
): LogSourceConfig[] {
  if (!requested || requested.length === 0) return allSources;
  const needles = requested
    .flatMap((s) => s.split(","))
    .map((s) => s.trim().toLowerCase())
    .filter(Boolean);
  if (needles.length === 0) return allSources;

  return allSources.filter((src) => {
    const label = getSourceLabel(src).toLowerCase();
    const container =
      src.type !== "file" ? src.container.toLowerCase() : "";
    const filePath =
      src.type === "file" || (src.type === "docker" && src.path)
        ? (src.path || "").toLowerCase()
        : "";
    return needles.some(
      (n) =>
        label === n ||
        label.includes(n) ||
        (container && container === n) ||
        (filePath && filePath.includes(n)),
    );
  });
}

export function parseLinesIntoEntries(rawText: string): LogEntry[] {
  const entries: LogEntry[] = [];
  let nextId = 1;
  let lastEntry: LogEntry | null = null;
  const baseTime = Date.now();

  for (const rawLine of rawText.split("\n")) {
    const line = rawLine.replace(/\r$/, "");
    if (!line) continue;

    if (lastEntry && isContinuationLine(line)) {
      lastEntry.continuation.push(line);
      continue;
    }

    const timestamp = extractTimestamp(line);
    const parsedTs = parseEntryTimestampMs(timestamp);
    const entry: LogEntry = {
      id: nextId++,
      raw: line,
      continuation: [],
      level: detectLogLevel(line),
      timestamp,
      receivedAt: parsedTs ?? baseTime + nextId,
    };
    entries.push(entry);
    lastEntry = entry;
  }

  return entries;
}

export async function getSourcesStatus(
  cwd: string,
): Promise<SourceStatusInfo[]> {
  const sources = loadConfig(cwd);
  const needsDocker = sources.some((s) => s.type !== "file");

  let dockerOk = false;
  let containerMap = new Map<
    string,
    { running: boolean; status: string }
  >();

  if (needsDocker) {
    const check = await isDockerAvailable();
    dockerOk = check.ok;
    if (dockerOk) {
      try {
        const containers = await listDockerContainers();
        for (const c of containers) {
          containerMap.set(c.name, {
            running: c.running,
            status: c.status,
          });
        }
      } catch {
        dockerOk = false;
      }
    }
  }

  return sources.map((src) => {
    const name = getSourceLabel(src);
    const subtitle = getSourceSubtitle(src);

    if (src.type === "file") {
      const absPath = path.resolve(cwd, src.path);
      const exists = fs.existsSync(absPath);
      return {
        name,
        type: src.type,
        subtitle,
        path: src.path,
        healthy: exists,
        status: exists ? "file exists" : "file not found",
      };
    }

    if (!dockerOk) {
      return {
        name,
        type: src.type,
        subtitle,
        container: src.container,
        ...(src.type === "docker" && src.path
          ? { path: src.path }
          : {}),
        healthy: false,
        status: "docker unavailable",
      };
    }

    const info = containerMap.get(src.container);
    if (!info) {
      return {
        name,
        type: src.type,
        subtitle,
        container: src.container,
        ...(src.type === "docker" && src.path
          ? { path: src.path }
          : {}),
        healthy: false,
        status: "container not found",
      };
    }

    return {
      name,
      type: src.type,
      subtitle,
      container: src.container,
      ...(src.type === "docker" && src.path
        ? { path: src.path }
        : {}),
      healthy: info.running,
      status: info.status,
    };
  });
}

async function readSingleSourceRaw(
  cwd: string,
  source: LogSourceConfig,
  lines: number,
): Promise<string> {
  const maxBuffer = 16 * 1024 * 1024;

  if (source.type === "file") {
    const absPath = path.resolve(cwd, source.path);
    if (!fs.existsSync(absPath)) {
      throw new Error(`File not found: ${source.path}`);
    }
    const { stdout } = await execFileAsync(
      "tail",
      ["-n", String(lines), absPath],
      {
        timeout: 8000,
        maxBuffer,
      },
    );
    return stdout;
  }

  if (source.type === "docker-logs" || !source.path) {
    const { stdout, stderr } = await execFileAsync(
      "docker",
      ["logs", "--tail", String(lines), source.container],
      { timeout: 10000, maxBuffer },
    );
    return stdout + (stderr ? "\n" + stderr : "");
  }

  const escaped = source.path.replace(/'/g, "'\\''");
  const script = `if [ ! -e '${escaped}' ]; then echo "File not found: ${escaped}" >&2; exit 2; fi; tail -n ${lines} '${escaped}'`;
  const { stdout } = await execFileAsync(
    "docker",
    ["exec", source.container, "sh", "-c", script],
    { timeout: 10000, maxBuffer },
  );
  return stdout;
}

function toStructuredEntry(
  source: LogSourceConfig,
  entry: LogEntry,
): StructuredLogEntry {
  return {
    source: getSourceLabel(source),
    sourceType: source.type,
    timestamp: entry.timestamp ?? null,
    level: entry.level,
    message: entry.raw,
    ...(entry.continuation.length > 0
      ? { stackTrace: entry.continuation }
      : {}),
  };
}

export async function readLogs(
  options: ReadLogsOptions,
): Promise<ReadLogsResult> {
  const allSources = loadConfig(options.cwd);
  const selectedSources = filterConfiguredSources(
    allSources,
    options.sources,
  );
  const linesPerSource = Math.max(1, options.lines ?? 100);
  const minLevel: LogLevel | "all" = options.level ?? "all";
  const search = options.search ?? "";
  const useRegex = Boolean(options.regex);
  const sinceCutoff = options.since
    ? parseSinceTimestamp(options.since)
    : null;

  const collected: Array<{
    sortTs: number;
    order: number;
    item: StructuredLogEntry;
  }> = [];
  const errors: Array<{ source: string; error: string }> = [];
  let orderCounter = 0;

  await Promise.all(
    selectedSources.map(async (src) => {
      const label = getSourceLabel(src);
      try {
        const raw = await readSingleSourceRaw(
          options.cwd,
          src,
          linesPerSource,
        );
        const entries = parseLinesIntoEntries(raw);
        for (const entry of entries) {
          if (sinceCutoff !== null) {
            const entryMs = parseEntryTimestampMs(entry.timestamp);
            if (entryMs !== null && entryMs < sinceCutoff) continue;
          }
          if (!matchesFilter(entry, search, useRegex, minLevel))
            continue;
          collected.push({
            sortTs: entry.receivedAt,
            order: orderCounter++,
            item: toStructuredEntry(src, entry),
          });
        }
      } catch (err) {
        errors.push({
          source: label,
          error:
            err instanceof Error ? err.message.trim() : String(err),
        });
      }
    }),
  );

  if (options.merged) {
    collected.sort((a, b) =>
      a.sortTs !== b.sortTs ? a.sortTs - b.sortTs : a.order - b.order,
    );
  }

  return {
    cwd: options.cwd,
    matchedSources: selectedSources.map((s) => getSourceLabel(s)),
    totalEntries: collected.length,
    entries: collected.map((c) => c.item),
    errors,
  };
}

export async function summarizeLogs(options: {
  cwd: string;
  lines?: number;
  since?: string;
  sources?: string[];
}): Promise<SummaryResult> {
  const allSources = loadConfig(options.cwd);
  const selectedSources = filterConfiguredSources(
    allSources,
    options.sources,
  );
  const statuses = await getSourcesStatus(options.cwd);
  const statusByName = new Map(statuses.map((s) => [s.name, s]));
  const linesPerSource = Math.max(1, options.lines ?? 200);
  const sinceCutoff = options.since
    ? parseSinceTimestamp(options.since)
    : null;

  const errorGroups = new Map<
    string,
    {
      count: number;
      sources: Set<string>;
      latestTimestamp: string | null;
      sample: string;
    }
  >();

  let totalErrors = 0;
  let totalWarnings = 0;

  const sourceSummaries = await Promise.all(
    selectedSources.map(async (src) => {
      const name = getSourceLabel(src);
      const st = statusByName.get(name);
      let scannedEntries = 0;
      let errorCount = 0;
      let warnCount = 0;
      let latestTimestamp: string | null = null;
      let healthy = st?.healthy ?? true;
      let status = st?.status ?? "unknown";

      try {
        const raw = await readSingleSourceRaw(
          options.cwd,
          src,
          linesPerSource,
        );
        const entries = parseLinesIntoEntries(raw);
        for (const entry of entries) {
          if (sinceCutoff !== null) {
            const entryMs = parseEntryTimestampMs(entry.timestamp);
            if (entryMs !== null && entryMs < sinceCutoff) continue;
          }
          scannedEntries++;
          if (entry.timestamp) latestTimestamp = entry.timestamp;

          if (entry.level === "error") {
            errorCount++;
            totalErrors++;
            const sig = normalizeErrorSignature(entry.raw);
            const existing = errorGroups.get(sig);
            if (existing) {
              existing.count++;
              existing.sources.add(name);
              if (entry.timestamp)
                existing.latestTimestamp = entry.timestamp;
            } else {
              errorGroups.set(sig, {
                count: 1,
                sources: new Set([name]),
                latestTimestamp: entry.timestamp ?? null,
                sample: entry.raw.slice(0, 240),
              });
            }
          } else if (entry.level === "warn") {
            warnCount++;
            totalWarnings++;
          }
        }
      } catch (err) {
        healthy = false;
        status =
          err instanceof Error
            ? err.message.split("\n")[0]
            : String(err);
      }

      return {
        name,
        type: src.type,
        healthy,
        status,
        scannedEntries,
        errorCount,
        warnCount,
        latestTimestamp,
      };
    }),
  );

  const topErrors: ErrorGroup[] = Array.from(errorGroups.entries())
    .map(([signature, data]) => ({
      signature,
      count: data.count,
      sources: Array.from(data.sources),
      latestTimestamp: data.latestTimestamp,
      sample: data.sample,
    }))
    .sort((a, b) => b.count - a.count)
    .slice(0, 15);

  return {
    cwd: options.cwd,
    sources: sourceSummaries,
    totalErrors,
    totalWarnings,
    topErrors,
  };
}

/**
 * Bounded live capture: tails all matching sources for `duration` or until `until` pattern matches
 * (capped by `timeout`), then stops all child processes and returns structured entries.
 */
export async function waitForLogs(
  options: WaitLogsOptions,
): Promise<WaitLogsResult> {
  const allSources = loadConfig(options.cwd);
  const selectedSources = filterConfiguredSources(
    allSources,
    options.sources,
  );
  const minLevel: LogLevel | "all" = options.level ?? "all";
  const search = options.search ?? "";
  const useRegex = Boolean(options.regex);
  const maxEntries = Math.max(1, options.maxEntries ?? 500);

  const untilRe = options.until
    ? new RegExp(options.until, "i")
    : null;
  const durationMs =
    parseDurationMs(options.timeout || options.duration || "5s") ??
    5000;

  const startedAt = Date.now();
  const entries: StructuredLogEntry[] = [];
  const streams: LogSourceStream[] = [];

  return new Promise((resolve) => {
    let settled = false;
    let timer: ReturnType<typeof setTimeout> | null = null;

    const finish = (matched: boolean, timedOut: boolean) => {
      if (settled) return;
      settled = true;
      if (timer) clearTimeout(timer);
      for (const s of streams) {
        s.stop();
      }
      resolve({
        cwd: options.cwd,
        matched,
        timedOut,
        durationMs: Date.now() - startedAt,
        entries,
      });
    };

    for (const src of selectedSources) {
      // tailLines: 0 so we only capture NEW lines arriving during the wait window
      const liveConfig: LogSourceConfig = { ...src, tailLines: 0 };
      const stream = new LogSourceStream(liveConfig, options.cwd, {
        onEntry: (entry, isUpdate) => {
          if (settled || isUpdate) return;
          if (!matchesFilter(entry, search, useRegex, minLevel))
            return;

          const structured = toStructuredEntry(src, entry);
          entries.push(structured);

          if (untilRe && untilRe.test(entry.raw)) {
            finish(true, false);
            return;
          }
          if (entries.length >= maxEntries) {
            finish(Boolean(untilRe), false);
          }
        },
        onStatus: () => {
          // ignore status updates in headless wait
        },
      });
      streams.push(stream);
      stream.start();
    }

    timer = setTimeout(() => {
      finish(false, Boolean(untilRe));
    }, durationMs);
  });
}
