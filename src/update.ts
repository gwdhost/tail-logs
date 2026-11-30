import { spawn, spawnSync } from "node:child_process";
import fs from "node:fs";
import os from "node:os";
import path from "node:path";
import { fileURLToPath } from "node:url";
import { ANSI } from "./tui/ansi.js";

export const PACKAGE_NAME = "tail-logs";
export const REGISTRY_LATEST_URL = `https://registry.npmjs.org/${PACKAGE_NAME}/latest`;
export const UPDATE_CHECK_INTERVAL_MS = 24 * 60 * 60 * 1000; // 24 hours

export type InstallMethod =
  | "npm"
  | "bun"
  | "pnpm"
  | "yarn"
  | "npx"
  | "git";

export interface InstallMethodInfo {
  method: InstallMethod;
  command: string;
  args: string[];
  displayCommand: string;
  cwd?: string;
}

export interface UpdateCache {
  lastCheckedAt: number;
  latestVersion: string;
}

export interface UpdateCommandOptions {
  checkOnly?: boolean;
  force?: boolean;
  json?: boolean;
}

export interface UpdateCommandResult {
  currentVersion: string;
  latestVersion: string | null;
  updateAvailable: boolean;
  installMethod: InstallMethod;
  command: string;
  updated: boolean;
  message?: string;
}

let cachedVersion: string | null = null;

export function getPackageRoot(): string {
  const thisFile = fileURLToPath(import.meta.url);
  return path.resolve(path.dirname(thisFile), "..");
}

export function getCurrentVersion(): string {
  if (cachedVersion) return cachedVersion;
  try {
    const pkgPath = path.join(getPackageRoot(), "package.json");
    const raw = fs.readFileSync(pkgPath, "utf8");
    const parsed = JSON.parse(raw) as { version?: unknown };
    if (typeof parsed.version === "string" && parsed.version.trim()) {
      cachedVersion = parsed.version.trim();
      return cachedVersion;
    }
  } catch {
    // fallback below
  }
  return "0.0.0";
}

interface ParsedSemver {
  major: number;
  minor: number;
  patch: number;
  prerelease: string[];
}

function parseSemver(version: string): ParsedSemver | null {
  const cleaned = version.trim().replace(/^v/i, "");
  const [coreAndPre] = cleaned.split("+");
  const dashIdx = coreAndPre.indexOf("-");
  const core =
    dashIdx === -1 ? coreAndPre : coreAndPre.slice(0, dashIdx);
  const pre = dashIdx === -1 ? "" : coreAndPre.slice(dashIdx + 1);

  const parts = core.split(".");
  if (parts.length !== 3) return null;
  const nums = parts.map((p) => Number(p));
  if (nums.some((n) => !Number.isInteger(n) || n < 0)) return null;

  return {
    major: nums[0],
    minor: nums[1],
    patch: nums[2],
    prerelease: pre ? pre.split(".") : [],
  };
}

/**
 * Compare two semver strings. Returns -1 if a < b, 0 if equal, 1 if a > b.
 */
export function compareSemver(a: string, b: string): number {
  const pa = parseSemver(a);
  const pb = parseSemver(b);
  if (!pa || !pb) {
    return a.localeCompare(b);
  }

  if (pa.major !== pb.major) return pa.major < pb.major ? -1 : 1;
  if (pa.minor !== pb.minor) return pa.minor < pb.minor ? -1 : 1;
  if (pa.patch !== pb.patch) return pa.patch < pb.patch ? -1 : 1;

  // No prerelease > has prerelease (e.g. 1.0.0 > 1.0.0-beta.1)
  if (pa.prerelease.length === 0 && pb.prerelease.length === 0) {
    return 0;
  }
  if (pa.prerelease.length === 0) return 1;
  if (pb.prerelease.length === 0) return -1;

  const len = Math.max(pa.prerelease.length, pb.prerelease.length);
  for (let i = 0; i < len; i++) {
    const ia = pa.prerelease[i];
    const ib = pb.prerelease[i];
    if (ia === undefined) return -1;
    if (ib === undefined) return 1;
    if (ia === ib) continue;

    const na = /^\d+$/.test(ia) ? Number(ia) : null;
    const nb = /^\d+$/.test(ib) ? Number(ib) : null;
    if (na !== null && nb !== null) {
      return na < nb ? -1 : 1;
    }
    if (na !== null) return -1;
    if (nb !== null) return 1;
    return ia < ib ? -1 : 1;
  }

  return 0;
}

export function isNewerVersion(
  current: string,
  latest: string,
): boolean {
  return compareSemver(current, latest) < 0;
}

export function getUpdateCachePath(): string {
  const baseDir =
    process.env.XDG_CONFIG_HOME || path.join(os.homedir(), ".config");
  return path.join(baseDir, "tail-logs", "update-check.json");
}

export function loadUpdateCache(): UpdateCache | null {
  const cachePath = getUpdateCachePath();
  try {
    if (!fs.existsSync(cachePath)) return null;
    const parsed = JSON.parse(fs.readFileSync(cachePath, "utf8"));
    if (!parsed || typeof parsed !== "object") return null;
    const rec = parsed as Record<string, unknown>;
    if (
      typeof rec.lastCheckedAt === "number" &&
      typeof rec.latestVersion === "string" &&
      rec.latestVersion.trim()
    ) {
      return {
        lastCheckedAt: rec.lastCheckedAt,
        latestVersion: rec.latestVersion.trim(),
      };
    }
  } catch {
    // ignore corrupt cache
  }
  return null;
}

export function saveUpdateCache(cache: UpdateCache): void {
  const cachePath = getUpdateCachePath();
  try {
    fs.mkdirSync(path.dirname(cachePath), { recursive: true });
    fs.writeFileSync(
      cachePath,
      JSON.stringify(cache, null, 2) + "\n",
      "utf8",
    );
  } catch {
    // ignore cache write errors
  }
}

export function isCacheStale(
  cache: UpdateCache | null,
  now = Date.now(),
): boolean {
  if (!cache) return true;
  return now - cache.lastCheckedAt >= UPDATE_CHECK_INTERVAL_MS;
}

export function isUpdateCheckDisabled(
  env: NodeJS.ProcessEnv = process.env,
): boolean {
  const truthy = (v?: string) =>
    v === "1" || v?.toLowerCase() === "true";
  return (
    truthy(env.TAIL_LOGS_NO_UPDATE_CHECK) ||
    truthy(env.NO_UPDATE_NOTIFIER) ||
    truthy(env.CI)
  );
}

export async function fetchLatestVersion(
  timeoutMs = 5000,
): Promise<string | null> {
  try {
    const res = await fetch(REGISTRY_LATEST_URL, {
      headers: { Accept: "application/json" },
      signal: AbortSignal.timeout(timeoutMs),
    });
    if (!res.ok) return null;
    const data = (await res.json()) as { version?: unknown };
    if (typeof data.version === "string" && data.version.trim()) {
      return data.version.trim();
    }
    return null;
  } catch {
    return null;
  }
}

export function detectInstallMethod(
  packageRoot = getPackageRoot(),
): InstallMethodInfo {
  let resolvedRoot = packageRoot;
  try {
    resolvedRoot = fs.realpathSync(packageRoot);
  } catch {
    // keep packageRoot as-is
  }

  const normalized = resolvedRoot.replace(/\\/g, "/").toLowerCase();

  // Installed from a local git clone (e.g. `npm run link:global`)
  if (fs.existsSync(path.join(resolvedRoot, ".git"))) {
    return {
      method: "git",
      command: "git",
      args: ["pull", "--ff-only"],
      displayCommand: `git pull --ff-only && npm run build (in ${resolvedRoot})`,
      cwd: resolvedRoot,
    };
  }

  if (normalized.includes("/_npx/")) {
    return {
      method: "npx",
      command: "npm",
      args: ["install", "-g", `${PACKAGE_NAME}@latest`],
      displayCommand: `npx ${PACKAGE_NAME}@latest`,
    };
  }

  if (normalized.includes("/.bun/")) {
    return {
      method: "bun",
      command: "bun",
      args: ["install", "-g", `${PACKAGE_NAME}@latest`],
      displayCommand: `bun install -g ${PACKAGE_NAME}@latest`,
    };
  }

  if (normalized.includes("/pnpm/")) {
    return {
      method: "pnpm",
      command: "pnpm",
      args: ["add", "-g", `${PACKAGE_NAME}@latest`],
      displayCommand: `pnpm add -g ${PACKAGE_NAME}@latest`,
    };
  }

  if (normalized.includes("/yarn/")) {
    return {
      method: "yarn",
      command: "yarn",
      args: ["global", "add", `${PACKAGE_NAME}@latest`],
      displayCommand: `yarn global add ${PACKAGE_NAME}@latest`,
    };
  }

  return {
    method: "npm",
    command: "npm",
    args: ["install", "-g", `${PACKAGE_NAME}@latest`],
    displayCommand: `npm install -g ${PACKAGE_NAME}@latest`,
  };
}

function runCommand(
  command: string,
  args: string[],
  cwd?: string,
  quiet = false,
): Promise<number> {
  return new Promise((resolve) => {
    const child = spawn(command, args, {
      cwd,
      stdio: quiet ? "ignore" : "inherit",
      shell: process.platform === "win32",
    });
    child.on("error", () => resolve(1));
    child.on("close", (code) => resolve(code ?? 1));
  });
}

function runGitSourceUpdate(
  repoDir: string,
  quiet = false,
): {
  ok: boolean;
  error?: string;
} {
  const status = spawnSync("git", ["status", "--porcelain"], {
    cwd: repoDir,
    encoding: "utf8",
  });
  if (status.status === 0 && status.stdout.trim().length > 0) {
    return {
      ok: false,
      error: `Local git checkout at ${repoDir} has uncommitted changes. Commit or stash them, then run "git pull && npm run build".`,
    };
  }

  const pull = spawnSync("git", ["pull", "--ff-only"], {
    cwd: repoDir,
    stdio: quiet ? "ignore" : "inherit",
  });
  if (pull.status !== 0) {
    return {
      ok: false,
      error: `git pull --ff-only failed in ${repoDir}.`,
    };
  }

  const build = spawnSync("npm", ["run", "build"], {
    cwd: repoDir,
    stdio: quiet ? "ignore" : "inherit",
    shell: process.platform === "win32",
  });
  if (build.status !== 0) {
    return {
      ok: false,
      error: `npm run build failed in ${repoDir}.`,
    };
  }

  return { ok: true };
}

export async function runUpdateCommand(
  options: UpdateCommandOptions = {},
): Promise<UpdateCommandResult> {
  const currentVersion = getCurrentVersion();
  const install = detectInstallMethod();
  const useColor = Boolean(process.stdout.isTTY) && !options.json;
  const c = (code: string) => (useColor ? code : "");

  if (!options.json) {
    console.log(
      `${c(ANSI.gray)}Checking npm registry for ${PACKAGE_NAME}...${c(ANSI.reset)}`,
    );
  }

  const latestVersion = await fetchLatestVersion(8000);
  if (!latestVersion) {
    const result: UpdateCommandResult = {
      currentVersion,
      latestVersion: null,
      updateAvailable: false,
      installMethod: install.method,
      command: install.displayCommand,
      updated: false,
      message:
        "Could not reach the npm registry. Check your internet connection and try again.",
    };
    if (options.json) {
      console.log(JSON.stringify(result, null, 2));
    } else {
      console.error(
        `${c(ANSI.red)}✕ ${result.message}${c(ANSI.reset)}`,
      );
    }
    process.exitCode = 1;
    return result;
  }

  saveUpdateCache({
    lastCheckedAt: Date.now(),
    latestVersion,
  });

  const updateAvailable = isNewerVersion(
    currentVersion,
    latestVersion,
  );

  if (!updateAvailable && !options.force) {
    const result: UpdateCommandResult = {
      currentVersion,
      latestVersion,
      updateAvailable: false,
      installMethod: install.method,
      command: install.displayCommand,
      updated: false,
      message: `${PACKAGE_NAME} v${currentVersion} is already up to date.`,
    };
    if (options.json) {
      console.log(JSON.stringify(result, null, 2));
    } else {
      console.log(
        `${c(ANSI.brightGreen)}✔ ${result.message}${c(ANSI.reset)}`,
      );
    }
    return result;
  }

  if (options.checkOnly) {
    const result: UpdateCommandResult = {
      currentVersion,
      latestVersion,
      updateAvailable,
      installMethod: install.method,
      command: install.displayCommand,
      updated: false,
      message: `Update available: v${currentVersion} → v${latestVersion}`,
    };
    if (options.json) {
      console.log(JSON.stringify(result, null, 2));
    } else {
      console.log(
        `${c(ANSI.brightYellow)}↑ Update available:${c(ANSI.reset)} v${currentVersion} → ${c(ANSI.brightGreen)}v${latestVersion}${c(ANSI.reset)}`,
      );
      console.log(
        `  Run ${c(ANSI.brightCyan)}tail-logs update${c(ANSI.reset)} to upgrade.`,
      );
    }
    return result;
  }

  if (install.method === "npx") {
    const msg = `You are running via npx. Run "npx ${PACKAGE_NAME}@latest" or install globally with "npm install -g ${PACKAGE_NAME}@latest".`;
    const result: UpdateCommandResult = {
      currentVersion,
      latestVersion,
      updateAvailable,
      installMethod: install.method,
      command: install.displayCommand,
      updated: false,
      message: msg,
    };
    if (options.json) {
      console.log(JSON.stringify(result, null, 2));
    } else {
      console.log(`${c(ANSI.brightYellow)}ℹ ${msg}${c(ANSI.reset)}`);
    }
    return result;
  }

  if (!options.json) {
    console.log(
      `${c(ANSI.brightCyan)}Updating ${PACKAGE_NAME}${c(ANSI.reset)} v${currentVersion} → ${c(ANSI.brightGreen)}v${latestVersion}${c(ANSI.reset)} (${install.displayCommand})`,
    );
  }

  let ok = false;
  let errorMsg: string | undefined;

  if (install.method === "git" && install.cwd) {
    const gitRes = runGitSourceUpdate(
      install.cwd,
      Boolean(options.json),
    );
    ok = gitRes.ok;
    errorMsg = gitRes.error;
  } else {
    const code = await runCommand(
      install.command,
      install.args,
      install.cwd,
      Boolean(options.json),
    );
    ok = code === 0;
    if (!ok) {
      errorMsg = `Upgrade command failed (exit code ${code}). Try running manually: ${install.displayCommand}`;
    }
  }

  const result: UpdateCommandResult = {
    currentVersion,
    latestVersion,
    updateAvailable,
    installMethod: install.method,
    command: install.displayCommand,
    updated: ok,
    message: ok
      ? `Updated ${PACKAGE_NAME} to v${latestVersion}.`
      : errorMsg,
  };

  if (options.json) {
    console.log(JSON.stringify(result, null, 2));
  } else if (ok) {
    console.log(
      `${c(ANSI.brightGreen)}✔ Updated ${PACKAGE_NAME} to v${latestVersion}!${c(ANSI.reset)}`,
    );
  } else {
    console.error(`${c(ANSI.red)}✕ ${errorMsg}${c(ANSI.reset)}`);
  }

  if (!ok) {
    process.exitCode = 1;
  }

  return result;
}

/**
 * Returns a cached one-line update notice if a newer version was seen
 * within the last check, without doing any network I/O.
 */
export function getCachedUpdateNotice(
  currentVersion = getCurrentVersion(),
): string | null {
  if (isUpdateCheckDisabled()) return null;
  const cache = loadUpdateCache();
  if (!cache) return null;
  if (!isNewerVersion(currentVersion, cache.latestVersion)) {
    return null;
  }
  const useColor = Boolean(process.stdout.isTTY);
  const c = (code: string) => (useColor ? code : "");
  return `${c(ANSI.brightYellow)}↑ Update available:${c(ANSI.reset)} v${currentVersion} → ${c(ANSI.brightGreen)}v${cache.latestVersion}${c(ANSI.reset)} ${c(ANSI.gray)}— run "${PACKAGE_NAME} update" to upgrade${c(ANSI.reset)}`;
}

/**
 * Refreshes the cached latest version in the background at most once per 24h.
 * Never throws and uses a short timeout so it won't noticeably delay CLI exit.
 */
export function refreshUpdateCacheIfStale(): void {
  if (isUpdateCheckDisabled()) return;
  const cache = loadUpdateCache();
  if (!isCacheStale(cache)) return;

  // Mark as checked right away so concurrent runs don't stampede npm
  saveUpdateCache({
    lastCheckedAt: Date.now(),
    latestVersion: cache?.latestVersion ?? getCurrentVersion(),
  });

  void fetchLatestVersion(1500).then((latest) => {
    if (latest) {
      saveUpdateCache({
        lastCheckedAt: Date.now(),
        latestVersion: latest,
      });
    }
  });
}

export function printCachedUpdateNotice(): void {
  if (!process.stdout.isTTY) return;
  const notice = getCachedUpdateNotice();
  if (notice) {
    console.log(notice);
  }
}
