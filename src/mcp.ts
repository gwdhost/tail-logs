import path from "node:path";
import {
  getSourcesStatus,
  readLogs,
  summarizeLogs,
  waitForLogs,
} from "./headless.js";
import type { LogLevel } from "./types.js";
import { getCurrentVersion } from "./update.js";

const SERVER_NAME = "tail-logs";
const SERVER_VERSION = getCurrentVersion();
const PROTOCOL_VERSION = "2024-11-05";

interface JsonRpcRequest {
  jsonrpc: "2.0";
  id?: string | number | null;
  method: string;
  params?: Record<string, unknown>;
}

const TOOLS = [
  {
    name: "get_sources",
    description:
      "List all log sources configured in .tail-log.json along with their live reachability (whether local files exist or Docker containers are running).",
    inputSchema: {
      type: "object",
      properties: {
        cwd: {
          type: "string",
          description:
            "Project directory containing .tail-log.json (defaults to server working directory).",
        },
      },
    },
  },
  {
    name: "get_log_summary",
    description:
      "Low-token triage overview across all configured log sources: health status, scanned line counts, error/warning totals, and deduplicated top errors. Call this first before reading full logs.",
    inputSchema: {
      type: "object",
      properties: {
        cwd: {
          type: "string",
          description: "Project directory containing .tail-log.json.",
        },
        lines: {
          type: "number",
          description:
            "Recent lines to scan per source (default 200).",
        },
        since: {
          type: "string",
          description:
            'Only include entries since relative duration (e.g. "5m", "1h") or timestamp.',
        },
        sources: {
          type: "array",
          items: { type: "string" },
          description:
            "Optional list of source/container names to filter.",
        },
      },
    },
  },
  {
    name: "read_logs",
    description:
      "Read recent log entries from configured local files and Docker containers with filtering by level, search query (supports !exclude terms and regex), source, time window, and optional chronological merge across services.",
    inputSchema: {
      type: "object",
      properties: {
        cwd: {
          type: "string",
          description: "Project directory containing .tail-log.json.",
        },
        lines: {
          type: "number",
          description:
            "Recent lines to read per source (default 100).",
        },
        level: {
          type: "string",
          enum: ["all", "error", "warn", "info", "debug"],
          description: "Minimum log level filter (default 'all').",
        },
        search: {
          type: "string",
          description:
            'Filter query (e.g. a correlation UUID, or "order !healthcheck" to exclude terms).',
        },
        regex: {
          type: "boolean",
          description: "Treat `search` as a regular expression.",
        },
        sources: {
          type: "array",
          items: { type: "string" },
          description:
            "Optional list of source/container names to include.",
        },
        since: {
          type: "string",
          description:
            'Only include entries since relative duration (e.g. "5m") or timestamp.',
        },
        merged: {
          type: "boolean",
          description:
            "Sort entries chronologically across all matched sources.",
        },
      },
    },
  },
  {
    name: "wait_for_logs",
    description:
      "Capture new live log entries for a bounded duration or until a regex pattern matches (capped by timeout). Useful right before/after triggering an HTTP request or test.",
    inputSchema: {
      type: "object",
      properties: {
        cwd: {
          type: "string",
          description: "Project directory containing .tail-log.json.",
        },
        duration: {
          type: "string",
          description:
            'How long to capture new logs (e.g. "5s", "10s"). Default "5s".',
        },
        until: {
          type: "string",
          description:
            "Optional regex pattern to stop early as soon as a matching log line arrives.",
        },
        timeout: {
          type: "string",
          description:
            'Maximum wait time when using `until` (e.g. "15s").',
        },
        level: {
          type: "string",
          enum: ["all", "error", "warn", "info", "debug"],
        },
        search: { type: "string" },
        regex: { type: "boolean" },
        sources: {
          type: "array",
          items: { type: "string" },
        },
      },
    },
  },
];

function sendMessage(msg: Record<string, unknown>): void {
  process.stdout.write(JSON.stringify(msg) + "\n");
}

function sendResult(
  id: string | number | null,
  result: unknown,
): void {
  sendMessage({ jsonrpc: "2.0", id, result });
}

function sendError(
  id: string | number | null,
  code: number,
  message: string,
): void {
  sendMessage({ jsonrpc: "2.0", id, error: { code, message } });
}

async function handleToolCall(
  defaultCwd: string,
  name: string,
  args: Record<string, unknown>,
): Promise<unknown> {
  const cwd =
    typeof args.cwd === "string" && args.cwd.trim()
      ? path.resolve(args.cwd.trim())
      : defaultCwd;

  switch (name) {
    case "get_sources":
      return await getSourcesStatus(cwd);

    case "get_log_summary":
      return await summarizeLogs({
        cwd,
        lines:
          typeof args.lines === "number" ? args.lines : undefined,
        since:
          typeof args.since === "string" ? args.since : undefined,
        sources: Array.isArray(args.sources)
          ? args.sources.map(String)
          : undefined,
      });

    case "read_logs":
      return await readLogs({
        cwd,
        lines:
          typeof args.lines === "number" ? args.lines : undefined,
        level:
          typeof args.level === "string"
            ? (args.level as LogLevel | "all")
            : undefined,
        search:
          typeof args.search === "string" ? args.search : undefined,
        regex:
          typeof args.regex === "boolean" ? args.regex : undefined,
        sources: Array.isArray(args.sources)
          ? args.sources.map(String)
          : undefined,
        since:
          typeof args.since === "string" ? args.since : undefined,
        merged:
          typeof args.merged === "boolean" ? args.merged : undefined,
      });

    case "wait_for_logs":
      return await waitForLogs({
        cwd,
        duration:
          typeof args.duration === "string"
            ? args.duration
            : undefined,
        until:
          typeof args.until === "string" ? args.until : undefined,
        timeout:
          typeof args.timeout === "string" ? args.timeout : undefined,
        level:
          typeof args.level === "string"
            ? (args.level as LogLevel | "all")
            : undefined,
        search:
          typeof args.search === "string" ? args.search : undefined,
        regex:
          typeof args.regex === "boolean" ? args.regex : undefined,
        sources: Array.isArray(args.sources)
          ? args.sources.map(String)
          : undefined,
      });

    default:
      throw new Error(`Unknown tool: ${name}`);
  }
}

async function handleRequest(
  defaultCwd: string,
  req: JsonRpcRequest,
): Promise<void> {
  const id = req.id ?? null;

  if (req.method === "initialize") {
    sendResult(id, {
      protocolVersion: PROTOCOL_VERSION,
      capabilities: { tools: {} },
      serverInfo: { name: SERVER_NAME, version: SERVER_VERSION },
    });
    return;
  }

  if (req.method === "notifications/initialized") {
    return;
  }

  if (req.method === "ping") {
    sendResult(id, {});
    return;
  }

  if (req.method === "tools/list") {
    sendResult(id, { tools: TOOLS });
    return;
  }

  if (req.method === "tools/call") {
    const params = req.params || {};
    const toolName = String(params.name || "");
    const toolArgs =
      params.arguments && typeof params.arguments === "object"
        ? (params.arguments as Record<string, unknown>)
        : {};

    try {
      const data = await handleToolCall(
        defaultCwd,
        toolName,
        toolArgs,
      );
      sendResult(id, {
        content: [
          { type: "text", text: JSON.stringify(data, null, 2) },
        ],
      });
    } catch (err) {
      sendResult(id, {
        isError: true,
        content: [
          {
            type: "text",
            text: err instanceof Error ? err.message : String(err),
          },
        ],
      });
    }
    return;
  }

  if (req.id !== undefined) {
    sendError(id, -32601, `Method not found: ${req.method}`);
  }
}

/**
 * Start a zero-dependency stdio MCP server exposing tail-logs tools.
 */
export function startMcpServer(defaultCwd: string): Promise<void> {
  return new Promise((resolve) => {
    let buffer = "";

    process.stdin.setEncoding("utf8");
    process.stdin.on("data", (chunk: string) => {
      buffer += chunk;

      while (true) {
        // Support Content-Length framed messages if a client sends LSP-style framing
        if (buffer.startsWith("Content-Length:")) {
          const headerEnd = buffer.indexOf("\r\n\r\n");
          if (headerEnd === -1) break;
          const header = buffer.slice(0, headerEnd);
          const m = /Content-Length:\s*(\d+)/i.exec(header);
          if (!m) {
            buffer = buffer.slice(headerEnd + 4);
            continue;
          }
          const len = Number(m[1]);
          const bodyStart = headerEnd + 4;
          if (
            Buffer.byteLength(buffer.slice(bodyStart), "utf8") < len
          )
            break;
          const body = buffer.slice(bodyStart, bodyStart + len);
          buffer = buffer.slice(bodyStart + len);
          try {
            const req = JSON.parse(body) as JsonRpcRequest;
            void handleRequest(defaultCwd, req);
          } catch {
            // ignore malformed frame
          }
          continue;
        }

        // Standard newline-delimited JSON-RPC (MCP stdio default)
        const nl = buffer.indexOf("\n");
        if (nl === -1) break;
        const line = buffer.slice(0, nl).trim();
        buffer = buffer.slice(nl + 1);
        if (!line) continue;
        try {
          const req = JSON.parse(line) as JsonRpcRequest;
          void handleRequest(defaultCwd, req);
        } catch {
          sendError(null, -32700, "Parse error");
        }
      }
    });

    process.stdin.on("end", () => resolve());
    process.stdin.resume();
  });
}
