import fs from "node:fs";
import path from "node:path";
import readline from "node:readline";
import {
  CONFIG_FILENAME,
  configExists,
  detectCommonLogFiles,
  getSourceLabel,
  getSourceSubtitle,
  loadConfig,
  saveConfig,
} from "./config.js";
import {
  getContainerWorkdir,
  isDockerAvailable,
  listContainerDirectory,
  listDockerContainers,
} from "./docker.js";
import { ANSI, truncatePlain } from "./tui/ansi.js";
import { parseInputChunk } from "./tui/input.js";
import type { DirEntry, LogSourceConfig } from "./types.js";

export interface SelectOption<T> {
  label: string;
  hint?: string;
  value: T;
}

class CancelledError extends Error {
  constructor() {
    super("Setup cancelled");
  }
}

function clearRenderedLines(lineCount: number): void {
  if (lineCount <= 0) return;
  // Move up `lineCount - 1` lines, go to col 1, clear to end of screen
  if (lineCount > 1) {
    process.stdout.write(`\x1b[${lineCount - 1}A`);
  }
  process.stdout.write("\r\x1b[0J");
}

function fuzzyMatch(text: string, query: string): boolean {
  if (!query) return true;
  const hay = text.toLowerCase();
  const needle = query.toLowerCase();
  if (hay.includes(needle)) return true;
  // Subsequence match
  let qi = 0;
  for (let i = 0; i < hay.length && qi < needle.length; i++) {
    if (hay[i] === needle[qi]) qi++;
  }
  return qi === needle.length;
}

/**
 * Interactive fuzzy-filterable select list with arrow navigation.
 */
async function promptSelect<T>(
  title: string,
  options: SelectOption<T>[],
  opts?: {
    searchable?: boolean;
    subtitle?: string;
    extraHint?: string;
    onLeftKey?: () => "back" | void;
    onSlashKey?: () => "jump" | void;
  },
): Promise<
  | { type: "selected"; value: T; label: string }
  | { type: "back" }
  | { type: "jump" }
> {
  const searchable = opts?.searchable ?? true;
  const maxVisible = Math.min(
    12,
    Math.max(5, (process.stdout.rows || 24) - 8),
  );

  return new Promise((resolve, reject) => {
    let query = "";
    let selectedIdx = 0;
    let scrollTop = 0;
    let lastRenderedLines = 0;

    const stdin = process.stdin;
    const wasRaw = stdin.isRaw;
    if (stdin.isTTY) stdin.setRawMode(true);
    stdin.resume();

    const getFiltered = () =>
      query
        ? options.filter(
            (o) =>
              fuzzyMatch(o.label, query) ||
              (o.hint ? fuzzyMatch(o.hint, query) : false),
          )
        : options;

    const render = () => {
      clearRenderedLines(lastRenderedLines);
      const cols = Math.max(40, process.stdout.columns || 80);
      const filtered = getFiltered();
      if (selectedIdx >= filtered.length) {
        selectedIdx = Math.max(0, filtered.length - 1);
      }
      if (selectedIdx < scrollTop) scrollTop = selectedIdx;
      if (selectedIdx >= scrollTop + maxVisible) {
        scrollTop = selectedIdx - maxVisible + 1;
      }

      const lines: string[] = [];
      lines.push(
        `${ANSI.brightCyan}?${ANSI.reset} ${ANSI.bold}${title}${ANSI.reset}`,
      );

      if (opts?.subtitle) {
        lines.push(
          `  ${ANSI.dim}${truncatePlain(opts.subtitle, cols - 3)}${ANSI.reset}`,
        );
      }

      if (searchable) {
        const filterDisplay = query
          ? `${ANSI.brightWhite}${query}${ANSI.reset}`
          : `${ANSI.gray}type to filter…${ANSI.reset}`;
        const countInfo = `${ANSI.gray}(${filtered.length}/${options.length})${ANSI.reset}`;
        lines.push(
          `  ${ANSI.cyan}Filter:${ANSI.reset} ${filterDisplay} ${countInfo}`,
        );
      }

      if (filtered.length === 0) {
        lines.push(`  ${ANSI.yellow}No matches found${ANSI.reset}`);
      } else {
        const slice = filtered.slice(
          scrollTop,
          scrollTop + maxVisible,
        );
        for (let i = 0; i < slice.length; i++) {
          const item = slice[i];
          const actualIdx = scrollTop + i;
          const isSel = actualIdx === selectedIdx;
          const pointer = isSel
            ? `${ANSI.brightCyan}❯${ANSI.reset}`
            : " ";
          const label = isSel
            ? `${ANSI.brightCyan}${ANSI.bold}${item.label}${ANSI.reset}`
            : item.label;
          const hint = item.hint
            ? ` ${ANSI.gray}${item.hint}${ANSI.reset}`
            : "";
          lines.push(`  ${pointer} ${label}${hint}`);
        }
        if (filtered.length > maxVisible) {
          lines.push(
            `  ${ANSI.gray}… showing ${scrollTop + 1}-${Math.min(filtered.length, scrollTop + maxVisible)} of ${filtered.length}${ANSI.reset}`,
          );
        }
      }

      const defaultHint = "↑↓ navigate  Enter select  Esc cancel";
      lines.push(
        `  ${ANSI.dim}${truncatePlain(opts?.extraHint ?? defaultHint, cols - 3)}${ANSI.reset}`,
      );

      process.stdout.write(lines.join("\n"));
      lastRenderedLines = lines.length;
    };

    const cleanup = (summary?: string) => {
      stdin.off("data", onData);
      if (stdin.isTTY) stdin.setRawMode(Boolean(wasRaw));
      stdin.pause();
      clearRenderedLines(lastRenderedLines);
      if (summary) {
        process.stdout.write(summary + "\n");
      }
    };

    const onData = (chunk: Buffer) => {
      const events = parseInputChunk(chunk);
      for (const ev of events) {
        if (ev.type !== "key") continue;

        if ((ev.ctrl && ev.name === "c") || ev.name === "escape") {
          cleanup();
          reject(new CancelledError());
          return;
        }

        if (ev.name === "up") {
          const filtered = getFiltered();
          if (filtered.length > 0) {
            selectedIdx =
              (selectedIdx - 1 + filtered.length) % filtered.length;
          }
          render();
          return;
        }

        if (ev.name === "down") {
          const filtered = getFiltered();
          if (filtered.length > 0) {
            selectedIdx = (selectedIdx + 1) % filtered.length;
          }
          render();
          return;
        }

        if (
          ev.name === "left" &&
          opts?.onLeftKey &&
          query.length === 0
        ) {
          if (opts.onLeftKey() === "back") {
            cleanup();
            resolve({ type: "back" });
            return;
          }
        }

        if (ev.name === "backspace") {
          if (query.length > 0) {
            query = query.slice(0, -1);
            selectedIdx = 0;
            scrollTop = 0;
            render();
            return;
          } else if (opts?.onLeftKey && opts.onLeftKey() === "back") {
            cleanup();
            resolve({ type: "back" });
            return;
          }
        }

        if (
          ev.name === "/" &&
          opts?.onSlashKey &&
          query.length === 0
        ) {
          if (opts.onSlashKey() === "jump") {
            cleanup();
            resolve({ type: "jump" });
            return;
          }
        }

        if (ev.name === "enter") {
          const filtered = getFiltered();
          const chosen = filtered[selectedIdx];
          if (!chosen) return;
          cleanup(
            `${ANSI.brightGreen}✔${ANSI.reset} ${ANSI.bold}${title}${ANSI.reset} ${ANSI.cyan}${chosen.label}${ANSI.reset}`,
          );
          resolve({
            type: "selected",
            value: chosen.value,
            label: chosen.label,
          });
          return;
        }

        if (searchable && ev.char && !ev.ctrl) {
          query += ev.char;
          selectedIdx = 0;
          scrollTop = 0;
          render();
          return;
        }
      }
    };

    stdin.on("data", onData);
    render();
  });
}

async function promptInput(
  question: string,
  defaultValue?: string,
): Promise<string> {
  const rl = readline.createInterface({
    input: process.stdin,
    output: process.stdout,
  });

  const hint = defaultValue
    ? ` ${ANSI.gray}(${defaultValue})${ANSI.reset}`
    : "";
  return new Promise((resolve, reject) => {
    rl.on("SIGINT", () => {
      rl.close();
      reject(new CancelledError());
    });
    rl.question(
      `${ANSI.brightCyan}?${ANSI.reset} ${ANSI.bold}${question}${ANSI.reset}${hint}: `,
      (answer) => {
        rl.close();
        const trimmed = answer.trim();
        resolve(trimmed || defaultValue || "");
      },
    );
  });
}

async function promptConfirm(
  question: string,
  defaultYes = true,
): Promise<boolean> {
  const suffix = defaultYes ? "[Y/n]" : "[y/N]";
  const res = await promptSelect<boolean>(
    `${question} ${ANSI.gray}${suffix}${ANSI.reset}`,
    defaultYes
      ? [
          { label: "Yes", value: true },
          { label: "No", value: false },
        ]
      : [
          { label: "No", value: false },
          { label: "Yes", value: true },
        ],
    { searchable: false },
  );
  return res.type === "selected" ? res.value : defaultYes;
}

/**
 * Fast interactive directory tree browser inside a running Docker container.
 */
async function browseContainerTree(
  container: string,
): Promise<string> {
  let currentDir = await getContainerWorkdir(container);

  while (true) {
    let entries: DirEntry[] = [];
    let loadError: string | null = null;
    try {
      entries = await listContainerDirectory(container, currentDir);
    } catch (err) {
      loadError = err instanceof Error ? err.message : String(err);
    }

    const options: SelectOption<{
      kind: "up" | "dir" | "file" | "manual";
      path: string;
    }>[] = [];

    if (currentDir !== "/") {
      const parent = path.posix.dirname(currentDir);
      options.push({
        label: "..",
        hint: `up to ${parent}`,
        value: { kind: "up", path: parent },
      });
    }

    for (const entry of entries) {
      if (entry.isDir) {
        options.push({
          label: `📁 ${entry.name}/`,
          value: { kind: "dir", path: entry.fullPath },
        });
      } else {
        const isLog =
          entry.name.endsWith(".log") || entry.name.endsWith(".txt");
        options.push({
          label: isLog
            ? `${ANSI.brightGreen}📄 ${entry.name}${ANSI.reset}`
            : `📄 ${entry.name}`,
          hint: isLog ? "log file" : undefined,
          value: { kind: "file", path: entry.fullPath },
        });
      }
    }

    options.push({
      label: "✎ Enter file path manually…",
      value: { kind: "manual", path: "" },
    });

    const subtitle = loadError
      ? `🐳 ${container}:${currentDir}  (Error: ${loadError})`
      : `🐳 ${container}:${currentDir}`;

    const res = await promptSelect(
      `Browse container "${container}"`,
      options,
      {
        searchable: true,
        subtitle,
        extraHint:
          "Type to filter  Enter: open dir / pick file  ←/Backspace: up  /: jump to path",
        onLeftKey: () => (currentDir !== "/" ? "back" : undefined),
        onSlashKey: () => "jump",
      },
    );

    if (res.type === "back") {
      currentDir = path.posix.dirname(currentDir);
      continue;
    }

    if (res.type === "jump") {
      const target = await promptInput(
        "Jump to container directory",
        currentDir,
      );
      if (target) {
        currentDir = path.posix.normalize(
          target.startsWith("/")
            ? target
            : path.posix.join(currentDir, target),
        );
      }
      continue;
    }

    if (res.value.kind === "up" || res.value.kind === "dir") {
      currentDir = res.value.path;
      continue;
    }

    if (res.value.kind === "manual") {
      const manual = await promptInput(
        "Path to log file inside container",
        path.posix.join(currentDir, "laravel.log"),
      );
      if (manual) return manual;
      continue;
    }

    return res.value.path;
  }
}

/**
 * Fast interactive local file browser starting from cwd.
 */
async function browseLocalTree(cwd: string): Promise<string> {
  let currentDir = cwd;

  while (true) {
    let dirents: fs.Dirent[] = [];
    try {
      dirents = fs.readdirSync(currentDir, { withFileTypes: true });
    } catch {
      dirents = [];
    }

    const entries: DirEntry[] = dirents
      .filter((d) => d.name !== "node_modules" && d.name !== ".git")
      .map((d) => ({
        name: d.name,
        isDir: d.isDirectory(),
        fullPath: path.join(currentDir, d.name),
      }))
      .sort((a, b) => {
        if (a.isDir !== b.isDir) return a.isDir ? -1 : 1;
        const aLog = !a.isDir && a.name.endsWith(".log");
        const bLog = !b.isDir && b.name.endsWith(".log");
        if (aLog !== bLog) return aLog ? -1 : 1;
        return a.name.localeCompare(b.name);
      });

    const options: SelectOption<{
      kind: "up" | "dir" | "file" | "manual";
      path: string;
    }>[] = [];
    const parent = path.dirname(currentDir);
    if (parent !== currentDir) {
      options.push({
        label: "..",
        hint: `up to ${parent}`,
        value: { kind: "up", path: parent },
      });
    }

    for (const entry of entries) {
      if (entry.isDir) {
        options.push({
          label: `📁 ${entry.name}/`,
          value: { kind: "dir", path: entry.fullPath },
        });
      } else {
        const isLog =
          entry.name.endsWith(".log") || entry.name.endsWith(".txt");
        options.push({
          label: isLog
            ? `${ANSI.brightGreen}📄 ${entry.name}${ANSI.reset}`
            : `📄 ${entry.name}`,
          hint: isLog ? "log file" : undefined,
          value: { kind: "file", path: entry.fullPath },
        });
      }
    }

    options.push({
      label: "✎ Enter file path manually…",
      value: { kind: "manual", path: "" },
    });

    const relDisplay = path.relative(cwd, currentDir) || ".";
    const res = await promptSelect(
      "Browse local directory",
      options,
      {
        searchable: true,
        subtitle: `📂 ${relDisplay}`,
        extraHint:
          "Type to filter  Enter: open dir / pick file  ←/Backspace: up",
        onLeftKey: () => (parent !== currentDir ? "back" : undefined),
      },
    );

    if (res.type === "back") {
      currentDir = parent;
      continue;
    }

    if (res.type === "selected") {
      if (res.value.kind === "up" || res.value.kind === "dir") {
        currentDir = res.value.path;
        continue;
      }
      if (res.value.kind === "manual") {
        const manual = await promptInput(
          "Local log file path",
          "./storage/logs/laravel.log",
        );
        if (manual) return manual;
        continue;
      }
      const rel = path.relative(cwd, res.value.path);
      return rel.startsWith("..")
        ? res.value.path
        : `./${rel.split(path.sep).join("/")}`;
    }
  }
}

async function promptSingleSource(
  cwd: string,
): Promise<LogSourceConfig> {
  const detectedLogs = detectCommonLogFiles(cwd);

  const sourceChoice = await promptSelect<string>(
    "Select log source type",
    [
      {
        label: "Local file",
        hint:
          detectedLogs.length > 0
            ? `${detectedLogs.length} log file(s) auto-detected`
            : "tail a file on this machine",
        value: "file",
      },
      {
        label: "Docker container file",
        hint: "pick a container & browse its folder tree",
        value: "docker",
      },
      {
        label: "Docker container stdout/stderr",
        hint: "stream `docker logs -f` directly",
        value: "docker-logs",
      },
    ],
    { searchable: false },
  );

  if (sourceChoice.type !== "selected") {
    throw new CancelledError();
  }

  if (sourceChoice.value === "file") {
    let chosenPath: string;
    if (detectedLogs.length > 0) {
      const fileOptions: SelectOption<string>[] = [
        ...detectedLogs.map((p) => ({
          label: `${ANSI.brightGreen}📄 ${p}${ANSI.reset}`,
          hint: "detected",
          value: p,
        })),
        { label: "📁 Browse folders…", value: "__browse__" },
        { label: "✎ Enter path manually…", value: "__manual__" },
      ];
      const pick = await promptSelect(
        "Select local log file",
        fileOptions,
      );
      if (pick.type !== "selected") throw new CancelledError();
      if (pick.value === "__browse__") {
        chosenPath = await browseLocalTree(cwd);
      } else if (pick.value === "__manual__") {
        chosenPath = await promptInput(
          "Path to log file",
          "./storage/logs/laravel.log",
        );
      } else {
        chosenPath = pick.value;
      }
    } else {
      const modePick = await promptSelect(
        "How would you like to choose the local log file?",
        [
          { label: "📁 Browse folders", value: "browse" },
          { label: "✎ Type path manually", value: "manual" },
        ],
        { searchable: false },
      );
      if (modePick.type !== "selected") throw new CancelledError();
      chosenPath =
        modePick.value === "browse"
          ? await browseLocalTree(cwd)
          : await promptInput(
              "Path to log file",
              "./storage/logs/laravel.log",
            );
    }

    return {
      type: "file",
      path: chosenPath,
    };
  }

  // Docker flows
  const dockerCheck = await isDockerAvailable();
  if (!dockerCheck.ok) {
    console.log(`${ANSI.yellow}⚠ ${dockerCheck.error}${ANSI.reset}`);
    const container = await promptInput("Container name");
    if (sourceChoice.value === "docker-logs") {
      return { type: "docker-logs", container };
    }
    const filePath = await promptInput(
      "Log file path inside container",
      "/var/www/html/storage/logs/laravel.log",
    );
    return { type: "docker", container, path: filePath };
  }

  const containers = await listDockerContainers();
  let containerName: string;

  if (containers.length === 0) {
    console.log(
      `${ANSI.yellow}No Docker containers found.${ANSI.reset}`,
    );
    containerName = await promptInput(
      "Enter container name manually",
    );
  } else {
    const containerOptions: SelectOption<string>[] = containers.map(
      (c) => ({
        label: c.running
          ? `${ANSI.brightGreen}●${ANSI.reset} ${c.name}`
          : `${ANSI.gray}○${ANSI.reset} ${c.name}`,
        hint: `${c.image} (${c.status})`,
        value: c.name,
      }),
    );
    containerOptions.push({
      label: "✎ Enter container name manually…",
      value: "__manual__",
    });

    const pick = await promptSelect(
      "Select Docker container",
      containerOptions,
    );
    if (pick.type !== "selected") throw new CancelledError();
    containerName =
      pick.value === "__manual__"
        ? await promptInput("Container name")
        : pick.value;
  }

  if (sourceChoice.value === "docker-logs") {
    return {
      type: "docker-logs",
      container: containerName,
    };
  }

  // Check if selected container is running before browsing
  const selectedInfo = containers.find(
    (c) => c.name === containerName,
  );
  let containerFilePath: string;
  if (selectedInfo && !selectedInfo.running) {
    console.log(
      `${ANSI.yellow}⚠ Container "${containerName}" is not running, so folder browsing is unavailable.${ANSI.reset}`,
    );
    containerFilePath = await promptInput(
      "Log file path inside container",
      "/var/www/html/storage/logs/laravel.log",
    );
  } else {
    containerFilePath = await browseContainerTree(containerName);
  }

  return {
    type: "docker",
    container: containerName,
    path: containerFilePath,
  };
}

export async function runInitFlow(
  cwd: string,
  forceOverwrite = false,
): Promise<LogSourceConfig[] | null> {
  try {
    console.log(
      `\n${ANSI.brightCyan}${ANSI.bold}tail-logs setup${ANSI.reset} ${ANSI.gray}(${cwd})${ANSI.reset}\n`,
    );

    if (configExists(cwd) && !forceOverwrite) {
      const overwrite = await promptConfirm(
        `${CONFIG_FILENAME} already exists. Overwrite it?`,
        false,
      );
      if (!overwrite) {
        console.log(
          `${ANSI.gray}Keeping existing ${CONFIG_FILENAME}.${ANSI.reset}`,
        );
        return null;
      }
    }

    const sources: LogSourceConfig[] = [];
    let addMore = true;

    while (addMore) {
      const source = await promptSingleSource(cwd);
      sources.push(source);
      console.log(
        `${ANSI.gray}  Added #${sources.length}: ${getSourceLabel(source)} (${getSourceSubtitle(source)})${ANSI.reset}\n`,
      );
      addMore = await promptConfirm("Add another log source?", false);
    }

    const savedPath = saveConfig(cwd, sources);
    console.log(
      `\n${ANSI.brightGreen}✔ Saved ${sources.length} log source(s) to ${savedPath}${ANSI.reset}\n`,
    );
    return sources;
  } catch (err) {
    if (err instanceof CancelledError) {
      console.log(`\n${ANSI.gray}Setup cancelled.${ANSI.reset}`);
      return null;
    }
    throw err;
  }
}

export async function runAddFlow(
  cwd: string,
): Promise<LogSourceConfig[] | null> {
  try {
    const existing = configExists(cwd) ? loadConfig(cwd) : [];
    console.log(
      `\n${ANSI.brightCyan}${ANSI.bold}tail-logs add${ANSI.reset} ${ANSI.gray}(${existing.length} existing source(s))${ANSI.reset}\n`,
    );

    let addMore = true;
    while (addMore) {
      const source = await promptSingleSource(cwd);
      existing.push(source);
      console.log(
        `${ANSI.gray}  Added #${existing.length}: ${getSourceLabel(source)} (${getSourceSubtitle(source)})${ANSI.reset}\n`,
      );
      addMore = await promptConfirm("Add another log source?", false);
    }

    const savedPath = saveConfig(cwd, existing);
    console.log(
      `\n${ANSI.brightGreen}✔ Updated ${savedPath} (${existing.length} total source(s))${ANSI.reset}\n`,
    );
    return existing;
  } catch (err) {
    if (err instanceof CancelledError) {
      console.log(`\n${ANSI.gray}Cancelled.${ANSI.reset}`);
      return null;
    }
    throw err;
  }
}

export async function runEditFlow(cwd: string): Promise<void> {
  try {
    if (!configExists(cwd)) {
      console.log(
        `${ANSI.yellow}No ${CONFIG_FILENAME} found. Starting setup…${ANSI.reset}`,
      );
      await runInitFlow(cwd, true);
      return;
    }

    let sources = loadConfig(cwd);

    while (true) {
      console.log("");
      const options: SelectOption<string>[] = [
        ...sources.map((s, idx) => ({
          label: `[${idx + 1}] ${getSourceLabel(s)}`,
          hint: getSourceSubtitle(s),
          value: `item:${idx}`,
        })),
        { label: "+ Add new log source", value: "add" },
        { label: "✔ Save & exit", value: "save" },
      ];

      const pick = await promptSelect(
        `Edit ${CONFIG_FILENAME} (${sources.length} source(s))`,
        options,
        { searchable: false },
      );
      if (pick.type !== "selected") throw new CancelledError();

      if (pick.value === "save") {
        saveConfig(cwd, sources);
        console.log(
          `${ANSI.brightGreen}✔ Saved ${CONFIG_FILENAME}${ANSI.reset}`,
        );
        return;
      }

      if (pick.value === "add") {
        const added = await promptSingleSource(cwd);
        sources.push(added);
        continue;
      }

      const idx = Number(pick.value.slice("item:".length));
      const item = sources[idx];
      if (!item) continue;

      const action = await promptSelect(
        `Action for "${getSourceLabel(item)}"`,
        [
          { label: "Rename display label", value: "rename" },
          ...(idx > 0 ? [{ label: "Move up", value: "up" }] : []),
          ...(idx < sources.length - 1
            ? [{ label: "Move down", value: "down" }]
            : []),
          {
            label: `${ANSI.brightRed}Remove source${ANSI.reset}`,
            value: "remove",
          },
          { label: "Back", value: "back" },
        ],
        { searchable: false },
      );

      if (action.type !== "selected") continue;

      if (action.value === "rename") {
        const name = await promptInput(
          "Custom display name (leave blank for default)",
          item.name || "",
        );
        if (name) {
          item.name = name;
        } else {
          delete item.name;
        }
      } else if (action.value === "up" && idx > 0) {
        [sources[idx - 1], sources[idx]] = [
          sources[idx],
          sources[idx - 1],
        ];
      } else if (
        action.value === "down" &&
        idx < sources.length - 1
      ) {
        [sources[idx + 1], sources[idx]] = [
          sources[idx],
          sources[idx + 1],
        ];
      } else if (action.value === "remove") {
        sources.splice(idx, 1);
      }
    }
  } catch (err) {
    if (err instanceof CancelledError) {
      console.log(
        `\n${ANSI.gray}Edit cancelled (no changes saved).${ANSI.reset}`,
      );
      return;
    }
    throw err;
  }
}
