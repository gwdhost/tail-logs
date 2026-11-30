import { spawn, type ChildProcess } from "node:child_process";
import fs from "node:fs";
import path from "node:path";
import {
  detectLogLevel,
  extractTimestamp,
  isContinuationLine,
} from "./parser.js";
import type {
  LogEntry,
  LogSourceConfig,
  StreamStatus,
} from "./types.js";

export interface TailerEvents {
  onEntry: (entry: LogEntry, isUpdateToPrevious: boolean) => void;
  onStatus: (status: StreamStatus, message?: string) => void;
}

const DEFAULT_TAIL_LINES = 200;
const MAX_RECONNECT_DELAY_MS = 10_000;

/**
 * Tails a single log source (local file, file inside a Docker container, or Docker stdout/stderr)
 * with automatic reconnect on container restarts / missing files and log rotation support.
 */
export class LogSourceStream {
  private child: ChildProcess | null = null;
  private stopped = false;
  private reconnectTimer: ReturnType<typeof setTimeout> | null = null;
  private reconnectAttempt = 0;
  private lineBuffer = "";
  private nextId = 1;
  private lastEntry: LogEntry | null = null;

  constructor(
    public readonly config: LogSourceConfig,
    private readonly cwd: string,
    private readonly events: TailerEvents,
  ) {}

  start(): void {
    this.stopped = false;
    this.reconnectAttempt = 0;
    this.spawnProcess();
  }

  stop(): void {
    this.stopped = true;
    if (this.reconnectTimer) {
      clearTimeout(this.reconnectTimer);
      this.reconnectTimer = null;
    }
    if (this.child) {
      try {
        this.child.kill("SIGTERM");
      } catch {
        // ignore
      }
      this.child = null;
    }
    this.events.onStatus("stopped");
  }

  private spawnProcess(): void {
    if (this.stopped) return;

    const tailLines = this.config.tailLines ?? DEFAULT_TAIL_LINES;
    this.events.onStatus(
      this.reconnectAttempt > 0 ? "reconnecting" : "connecting",
    );

    let cmd: string;
    let args: string[];

    if (this.config.type === "file") {
      const absPath = path.resolve(this.cwd, this.config.path);
      if (!fs.existsSync(absPath)) {
        this.scheduleReconnect(
          `Waiting for file: ${this.config.path}`,
        );
        return;
      }
      cmd = "tail";
      // -F handles log rotation and truncation on both macOS (BSD) and Linux (GNU)
      args = ["-n", String(tailLines), "-F", absPath];
    } else if (
      this.config.type === "docker-logs" ||
      !this.config.path
    ) {
      cmd = "docker";
      args = [
        "logs",
        "--tail",
        String(tailLines),
        "-f",
        this.config.container,
      ];
    } else {
      const escapedPath = this.config.path.replace(/'/g, "'\\''");
      // Try `tail -F` first, fall back to `tail -f` (some minimal BusyBox builds lack -F)
      const script = `if [ ! -e '${escapedPath}' ]; then echo "File not found: ${escapedPath}" >&2; exit 2; fi; tail -n ${tailLines} -F '${escapedPath}' 2>/dev/null || tail -n ${tailLines} -f '${escapedPath}'`;
      cmd = "docker";
      args = ["exec", this.config.container, "sh", "-c", script];
    }

    const child = spawn(cmd, args, {
      stdio: ["ignore", "pipe", "pipe"],
    });
    this.child = child;

    let gotData = false;
    let stderrText = "";

    const markLive = () => {
      if (!gotData) {
        gotData = true;
        this.reconnectAttempt = 0;
        this.events.onStatus("live");
      }
    };

    // If the process stays alive for 500ms without exiting, mark it live even if file is quiet
    const liveTimer = setTimeout(() => {
      if (
        this.child === child &&
        !this.stopped &&
        child.exitCode === null
      ) {
        markLive();
      }
    }, 500);

    child.stdout?.on("data", (chunk: Buffer) => {
      markLive();
      this.handleChunk(chunk.toString("utf8"));
    });

    child.stderr?.on("data", (chunk: Buffer) => {
      const text = chunk.toString("utf8");
      // For docker-logs, stderr is normal application log output!
      if (
        this.config.type === "docker-logs" ||
        (this.config.type === "docker" && !this.config.path)
      ) {
        markLive();
        this.handleChunk(text);
      } else {
        stderrText += text;
      }
    });

    child.on("error", (err) => {
      clearTimeout(liveTimer);
      if (this.stopped) return;
      this.child = null;
      this.scheduleReconnect(err.message);
    });

    child.on("close", (code) => {
      clearTimeout(liveTimer);
      if (this.stopped) return;
      this.child = null;
      const reason =
        stderrText.trim().split("\n").pop() ||
        `Stream exited (code ${code ?? "unknown"})`;
      this.scheduleReconnect(reason);
    });
  }

  private scheduleReconnect(reason: string): void {
    if (this.stopped) return;
    this.reconnectAttempt += 1;
    const delay = Math.min(
      1000 * Math.pow(1.5, this.reconnectAttempt - 1),
      MAX_RECONNECT_DELAY_MS,
    );
    this.events.onStatus("reconnecting", reason);
    this.reconnectTimer = setTimeout(() => {
      this.reconnectTimer = null;
      this.spawnProcess();
    }, delay);
  }

  private handleChunk(text: string): void {
    this.lineBuffer += text;
    let newlineIdx = this.lineBuffer.indexOf("\n");
    while (newlineIdx !== -1) {
      const rawLine = this.lineBuffer
        .slice(0, newlineIdx)
        .replace(/\r$/, "");
      this.lineBuffer = this.lineBuffer.slice(newlineIdx + 1);
      this.processLine(rawLine);
      newlineIdx = this.lineBuffer.indexOf("\n");
    }
  }

  private processLine(line: string): void {
    if (line.length === 0) return;

    // Attach stack trace / indented continuation lines to the previous log entry
    if (this.lastEntry && isContinuationLine(line)) {
      this.lastEntry.continuation.push(line);
      this.events.onEntry(this.lastEntry, true);
      return;
    }

    const entry: LogEntry = {
      id: this.nextId++,
      raw: line,
      continuation: [],
      level: detectLogLevel(line),
      timestamp: extractTimestamp(line),
      receivedAt: Date.now(),
    };
    this.lastEntry = entry;
    this.events.onEntry(entry, false);
  }
}
