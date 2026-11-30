import path from "node:path";
import { fileURLToPath } from "node:url";
import {
  CONFIG_FILENAME,
  configExists,
  loadConfig,
} from "./config.js";
import {
  getSourcesStatus,
  readLogs,
  summarizeLogs,
  waitForLogs,
} from "./headless.js";
import { startMcpServer } from "./mcp.js";
import { runAddFlow, runEditFlow, runInitFlow } from "./setup.js";
import { openInNewTerminalTab } from "./terminal.js";
import { ANSI } from "./tui/ansi.js";
import { TailLogsApp } from "./tui/app.js";
import type { LogLevel } from "./types.js";
import {
  getCurrentVersion,
  printCachedUpdateNotice,
  refreshUpdateCacheIfStale,
  runUpdateCommand,
} from "./update.js";

const VERSION = getCurrentVersion();

const VALUE_FLAGS = new Set([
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
]);

function getFlagValue(
  args: string[],
  names: string[],
): string | undefined {
  for (let i = 0; i < args.length; i++) {
    const arg = args[i];
    for (const name of names) {
      if (arg === name && i + 1 < args.length) {
        return args[i + 1];
      }
      if (arg.startsWith(name + "=")) {
        return arg.slice(name.length + 1);
      }
    }
  }
  return undefined;
}

function getFlagValues(args: string[], names: string[]): string[] {
  const values: string[] = [];
  for (let i = 0; i < args.length; i++) {
    const arg = args[i];
    for (const name of names) {
      if (arg === name && i + 1 < args.length) {
        values.push(args[i + 1]);
      } else if (arg.startsWith(name + "=")) {
        values.push(arg.slice(name.length + 1));
      }
    }
  }
  return values;
}

function findSubcommand(args: string[]): string | undefined {
  for (let i = 0; i < args.length; i++) {
    const arg = args[i];
    if (VALUE_FLAGS.has(arg)) {
      i += 1; // skip value
      continue;
    }
    if (arg.startsWith("-")) continue;
    return arg;
  }
  return undefined;
}

function parseLevelFlag(val?: string): LogLevel | "all" | undefined {
  if (!val) return undefined;
  const lower = val.toLowerCase();
  if (
    lower === "all" ||
    lower === "error" ||
    lower === "warn" ||
    lower === "info" ||
    lower === "debug"
  ) {
    return lower;
  }
  throw new Error(
    `Invalid --level "${val}". Expected one of: all, error, warn, info, debug.`,
  );
}

function printHelp(): void {
  const useColor = Boolean(process.stdout.isTTY);
  const c = (code: string) => (useColor ? code : "");
  console.log(`
${c(ANSI.brightCyan)}${c(ANSI.bold)}tail-logs${c(ANSI.reset)} v${VERSION} — Split-pane CLI log tailer & agent-ready log toolkit

${c(ANSI.bold)}Interactive TUI:${c(ANSI.reset)}
  tail-logs              Open split-pane viewer in a new terminal tab (runs setup if ${CONFIG_FILENAME} is missing)
  tail-logs --here       Open split-pane viewer in the current terminal tab
  tail-logs init         Create a new ${CONFIG_FILENAME} interactively
  tail-logs add          Add one or more log sources to ${CONFIG_FILENAME}
  tail-logs edit         Rename, reorder, or remove sources in ${CONFIG_FILENAME}
  tail-logs update       Upgrade to the latest version (alias: upgrade; supports --check, --force, --json)

${c(ANSI.bold)}Headless / AI Agent Commands:${c(ANSI.reset)}
  tail-logs sources      List configured sources & live reachability (--json)
  tail-logs summary      Low-token triage: error/warn counts & deduplicated top errors (--json, --lines, --since, --source)
  tail-logs read         Bounded log query (--json, --jsonl, --lines N, --level, --search, --regex, --source, --since, --merged)
  tail-logs wait         Bounded live capture (--duration 5s, --until PATTERN, --timeout 15s, --level, --search, --source, --json)
  tail-logs mcp          Start stdio MCP server exposing get_sources, get_log_summary, read_logs, wait_for_logs

${c(ANSI.bold)}Config file (${CONFIG_FILENAME}):${c(ANSI.reset)}
  [
    { "type": "file", "path": "./storage/logs/laravel.log" },
    { "type": "docker", "container": "api", "path": "/var/www/html/storage/logs/laravel.log" },
    { "type": "docker-logs", "container": "nginx" }
  ]

${c(ANSI.bold)}Inside the viewer:${c(ANSI.reset)}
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
`);
}

async function launchViewer(
  cwd: string,
  runInline: boolean,
): Promise<void> {
  const sources = loadConfig(cwd);
  if (sources.length === 0) {
    console.log(
      `${ANSI.yellow}${CONFIG_FILENAME} has no log sources. Run "tail-logs add" to add one.${ANSI.reset}`,
    );
    return;
  }

  if (runInline) {
    const app = new TailLogsApp(sources, cwd);
    await app.start();
    return;
  }

  const currentFile = fileURLToPath(import.meta.url);
  const res = await openInNewTerminalTab(
    cwd,
    process.execPath,
    currentFile,
  );
  if (res.opened) {
    console.log(
      `${ANSI.brightGreen}✔ Opened tail-logs in a new ${res.terminal} tab (${sources.length} source${sources.length === 1 ? "" : "s"}).${ANSI.reset}`,
    );
    return;
  }

  if (res.reason) {
    console.log(`${ANSI.gray}${res.reason}${ANSI.reset}`);
  }
  const app = new TailLogsApp(sources, cwd);
  await app.start();
}

async function main(): Promise<void> {
  const args = process.argv.slice(2);

  if (args.includes("--help") || args.includes("-h")) {
    printHelp();
    return;
  }

  if (args.includes("--version") || args.includes("-v")) {
    console.log(VERSION);
    return;
  }

  const cwdArg = getFlagValue(args, ["--cwd"]);
  const cwd = cwdArg ? path.resolve(cwdArg) : process.cwd();
  const isJson = args.includes("--json");
  const isJsonl = args.includes("--jsonl");
  const isTuiDirect =
    args.includes("--tui") ||
    args.includes("--here") ||
    args.includes("--inline");
  const subcommand = findSubcommand(args);

  if (subcommand === "mcp") {
    await startMcpServer(cwd);
    return;
  }

  if (subcommand === "update" || subcommand === "upgrade") {
    await runUpdateCommand({
      checkOnly: args.includes("--check"),
      force: args.includes("--force"),
      json: isJson || isJsonl,
    });
    return;
  }

  const interactiveHuman =
    !isJson && !isJsonl && Boolean(process.stdout.isTTY);
  if (interactiveHuman) {
    refreshUpdateCacheIfStale();
  }

  if (subcommand === "sources") {
    const statuses = await getSourcesStatus(cwd);
    if (isJson || isJsonl) {
      console.log(JSON.stringify(statuses, null, 2));
      return;
    }
    for (const s of statuses) {
      const icon = s.healthy ? "●" : "✕";
      console.log(
        `${icon} ${s.name} [${s.type}] — ${s.status} (${s.subtitle})`,
      );
    }
    return;
  }

  if (subcommand === "summary") {
    const linesStr = getFlagValue(args, ["--lines", "-n"]);
    const since = getFlagValue(args, ["--since"]);
    const sources = getFlagValues(args, ["--source"]);
    const result = await summarizeLogs({
      cwd,
      lines: linesStr ? Number(linesStr) : undefined,
      since,
      sources: sources.length > 0 ? sources : undefined,
    });
    if (isJson || isJsonl) {
      console.log(JSON.stringify(result, null, 2));
      return;
    }
    console.log(
      `Summary (${result.cwd}) — ${result.totalErrors} error(s), ${result.totalWarnings} warning(s)`,
    );
    for (const s of result.sources) {
      const icon = s.healthy ? "●" : "✕";
      console.log(
        `  ${icon} ${s.name}: ${s.scannedEntries} entries, ${s.errorCount} errors, ${s.warnCount} warns (${s.status})`,
      );
    }
    if (result.topErrors.length > 0) {
      console.log("\nTop Errors:");
      for (const err of result.topErrors) {
        console.log(
          `  [${err.count}x] (${err.sources.join(", ")}) ${err.sample}`,
        );
      }
    }
    return;
  }

  if (subcommand === "read") {
    const linesStr = getFlagValue(args, ["--lines", "-n"]);
    const level = parseLevelFlag(getFlagValue(args, ["--level"]));
    const search = getFlagValue(args, ["--search", "-s"]);
    const regex = args.includes("--regex");
    const sources = getFlagValues(args, ["--source"]);
    const since = getFlagValue(args, ["--since"]);
    const merged = args.includes("--merged");

    const result = await readLogs({
      cwd,
      lines: linesStr ? Number(linesStr) : undefined,
      level,
      search,
      regex,
      sources: sources.length > 0 ? sources : undefined,
      since,
      merged,
    });

    if (isJson) {
      console.log(JSON.stringify(result, null, 2));
      return;
    }
    if (isJsonl) {
      for (const entry of result.entries) {
        console.log(JSON.stringify(entry));
      }
      return;
    }

    for (const entry of result.entries) {
      console.log(`[${entry.source}] ${entry.message}`);
      if (entry.stackTrace) {
        for (const line of entry.stackTrace) {
          console.log(`  ${line}`);
        }
      }
    }
    for (const err of result.errors) {
      console.error(`[${err.source}] ERROR: ${err.error}`);
    }
    return;
  }

  if (subcommand === "wait") {
    const duration = getFlagValue(args, ["--duration"]);
    const timeout = getFlagValue(args, ["--timeout"]);
    const until = getFlagValue(args, ["--until"]);
    const level = parseLevelFlag(getFlagValue(args, ["--level"]));
    const search = getFlagValue(args, ["--search", "-s"]);
    const regex = args.includes("--regex");
    const sources = getFlagValues(args, ["--source"]);
    const maxEntriesStr = getFlagValue(args, ["--max-entries"]);

    const result = await waitForLogs({
      cwd,
      duration,
      timeout,
      until,
      level,
      search,
      regex,
      sources: sources.length > 0 ? sources : undefined,
      maxEntries: maxEntriesStr ? Number(maxEntriesStr) : undefined,
    });

    if (isJson) {
      console.log(JSON.stringify(result, null, 2));
    } else if (isJsonl) {
      for (const entry of result.entries) {
        console.log(JSON.stringify(entry));
      }
    } else {
      for (const entry of result.entries) {
        console.log(`[${entry.source}] ${entry.message}`);
        if (entry.stackTrace) {
          for (const line of entry.stackTrace) {
            console.log(`  ${line}`);
          }
        }
      }
    }

    if (until && result.timedOut) {
      process.exitCode = 124;
    }
    return;
  }

  if (subcommand === "init") {
    const created = await runInitFlow(cwd, false);
    if (created && created.length > 0) {
      await launchViewer(cwd, isTuiDirect);
    }
    if (interactiveHuman) printCachedUpdateNotice();
    return;
  }

  if (subcommand === "add") {
    await runAddFlow(cwd);
    if (interactiveHuman) printCachedUpdateNotice();
    return;
  }

  if (subcommand === "edit") {
    await runEditFlow(cwd);
    if (interactiveHuman) printCachedUpdateNotice();
    return;
  }

  if (subcommand) {
    console.error(`Unknown command: ${subcommand}`);
    printHelp();
    process.exitCode = 1;
    return;
  }

  // Default command: if .tail-log.json doesn't exist, start setup flow automatically
  if (!configExists(cwd)) {
    const created = await runInitFlow(cwd, true);
    if (!created || created.length === 0) {
      if (interactiveHuman) printCachedUpdateNotice();
      return;
    }
  }

  await launchViewer(cwd, isTuiDirect);
  if (interactiveHuman) printCachedUpdateNotice();
}

main().catch((err) => {
  console.error(
    `Error: ${err instanceof Error ? err.message : String(err)}`,
  );
  process.exitCode = 1;
});
