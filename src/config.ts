import fs from "node:fs";
import os from "node:os";
import path from "node:path";
import type { LogSourceConfig } from "./types.js";

export const CONFIG_FILENAME = ".tail-log.json";

export interface UserPrefs {
  wrapLines?: boolean;
  notifyOnError?: boolean;
}

export function getPrefsPath(): string {
  const baseDir =
    process.env.XDG_CONFIG_HOME || path.join(os.homedir(), ".config");
  return path.join(baseDir, "tail-logs", "prefs.json");
}

export function loadUserPrefs(): UserPrefs {
  const prefsPath = getPrefsPath();
  try {
    if (!fs.existsSync(prefsPath)) return {};
    const parsed = JSON.parse(fs.readFileSync(prefsPath, "utf8"));
    if (!parsed || typeof parsed !== "object") return {};
    const rec = parsed as Record<string, unknown>;
    return {
      ...(typeof rec.wrapLines === "boolean"
        ? { wrapLines: rec.wrapLines }
        : {}),
      ...(typeof rec.notifyOnError === "boolean"
        ? { notifyOnError: rec.notifyOnError }
        : {}),
    };
  } catch {
    return {};
  }
}

export function saveUserPrefs(prefs: UserPrefs): void {
  const prefsPath = getPrefsPath();
  try {
    fs.mkdirSync(path.dirname(prefsPath), { recursive: true });
    fs.writeFileSync(
      prefsPath,
      JSON.stringify(prefs, null, 2) + "\n",
      "utf8",
    );
  } catch {
    // Ignore persistence errors so TUI never crashes
  }
}

export function getConfigPath(cwd: string): string {
  return path.join(cwd, CONFIG_FILENAME);
}

export function configExists(cwd: string): boolean {
  return fs.existsSync(getConfigPath(cwd));
}

export function loadConfig(cwd: string): LogSourceConfig[] {
  const configPath = getConfigPath(cwd);
  if (!fs.existsSync(configPath)) {
    throw new Error(`Config file not found: ${configPath}`);
  }

  let parsed: unknown;
  try {
    const raw = fs.readFileSync(configPath, "utf8");
    parsed = JSON.parse(raw);
  } catch (err) {
    throw new Error(
      `Failed to parse ${CONFIG_FILENAME}: ${err instanceof Error ? err.message : String(err)}`,
    );
  }

  if (!Array.isArray(parsed)) {
    throw new Error(
      `${CONFIG_FILENAME} must contain a JSON array of log sources.`,
    );
  }

  const sources: LogSourceConfig[] = [];
  for (let i = 0; i < parsed.length; i++) {
    const item = parsed[i];
    if (!item || typeof item !== "object") {
      throw new Error(
        `Entry #${i + 1} in ${CONFIG_FILENAME} must be an object.`,
      );
    }

    const rec = item as Record<string, unknown>;
    const type = rec.type;

    if (type === "file") {
      if (typeof rec.path !== "string" || !rec.path.trim()) {
        throw new Error(
          `Entry #${i + 1} ("file") is missing a valid "path".`,
        );
      }
      sources.push({
        type: "file",
        path: rec.path.trim(),
        ...(typeof rec.name === "string" && rec.name.trim()
          ? { name: rec.name.trim() }
          : {}),
        ...(typeof rec.tailLines === "number" && rec.tailLines > 0
          ? { tailLines: Math.floor(rec.tailLines) }
          : {}),
      });
    } else if (type === "docker") {
      if (
        typeof rec.container !== "string" ||
        !rec.container.trim()
      ) {
        throw new Error(
          `Entry #${i + 1} ("docker") is missing a valid "container".`,
        );
      }
      const filePath =
        typeof rec.path === "string" && rec.path.trim()
          ? rec.path.trim()
          : undefined;
      sources.push({
        type: "docker",
        container: rec.container.trim(),
        ...(filePath ? { path: filePath } : {}),
        ...(typeof rec.name === "string" && rec.name.trim()
          ? { name: rec.name.trim() }
          : {}),
        ...(typeof rec.tailLines === "number" && rec.tailLines > 0
          ? { tailLines: Math.floor(rec.tailLines) }
          : {}),
      });
    } else if (type === "docker-logs") {
      if (
        typeof rec.container !== "string" ||
        !rec.container.trim()
      ) {
        throw new Error(
          `Entry #${i + 1} ("docker-logs") is missing a valid "container".`,
        );
      }
      sources.push({
        type: "docker-logs",
        container: rec.container.trim(),
        ...(typeof rec.name === "string" && rec.name.trim()
          ? { name: rec.name.trim() }
          : {}),
        ...(typeof rec.tailLines === "number" && rec.tailLines > 0
          ? { tailLines: Math.floor(rec.tailLines) }
          : {}),
      });
    } else {
      throw new Error(
        `Entry #${i + 1} has unsupported type "${String(type)}". Expected "file", "docker", or "docker-logs".`,
      );
    }
  }

  return sources;
}

export function saveConfig(
  cwd: string,
  sources: LogSourceConfig[],
): string {
  const configPath = getConfigPath(cwd);
  const json = JSON.stringify(sources, null, 2) + "\n";
  fs.writeFileSync(configPath, json, "utf8");
  return configPath;
}

export function getSourceLabel(source: LogSourceConfig): string {
  if (source.name) return source.name;
  if (source.type === "file") {
    return path.basename(source.path) || source.path;
  }
  if (source.type === "docker-logs" || !source.path) {
    return `${source.container} (stdout)`;
  }
  return `${source.container}:${path.basename(source.path)}`;
}

export function getSourceSubtitle(source: LogSourceConfig): string {
  if (source.type === "file") {
    return source.path;
  }
  if (source.type === "docker-logs" || !source.path) {
    return `docker logs ${source.container}`;
  }
  return `docker:${source.container} ${source.path}`;
}

/**
 * Scan common log directories in the current workspace so setup can suggest them immediately.
 */
export function detectCommonLogFiles(cwd: string): string[] {
  const candidates = [
    "storage/logs",
    "logs",
    "log",
    "var/log",
    "tmp/logs",
    ".",
  ];

  const found = new Set<string>();

  for (const relDir of candidates) {
    const absDir = path.resolve(cwd, relDir);
    if (!fs.existsSync(absDir)) continue;
    let stat: fs.Stats;
    try {
      stat = fs.statSync(absDir);
    } catch {
      continue;
    }
    if (!stat.isDirectory()) continue;

    let entries: fs.Dirent[];
    try {
      entries = fs.readdirSync(absDir, { withFileTypes: true });
    } catch {
      continue;
    }

    for (const entry of entries) {
      if (!entry.isFile()) continue;
      if (
        entry.name.endsWith(".log") ||
        entry.name.endsWith(".log.txt")
      ) {
        const rel =
          relDir === "."
            ? `./${entry.name}`
            : `./${path.posix.join(relDir, entry.name)}`;
        found.add(rel);
      }
    }
  }

  return Array.from(found).sort((a, b) => a.localeCompare(b));
}
