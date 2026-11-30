import { execFile } from "node:child_process";
import { promisify } from "node:util";
import path from "node:path";
import type { DirEntry, DockerContainerInfo } from "./types.js";

const execFileAsync = promisify(execFile);

export async function isDockerAvailable(): Promise<{
  ok: boolean;
  error?: string;
}> {
  try {
    await execFileAsync(
      "docker",
      ["info", "--format", "{{.ServerVersion}}"],
      {
        timeout: 5000,
      },
    );
    return { ok: true };
  } catch (err) {
    const message = err instanceof Error ? err.message : String(err);
    return {
      ok: false,
      error: message.includes("ENOENT")
        ? "Docker CLI not found in PATH."
        : "Docker daemon is not running or not accessible.",
    };
  }
}

export async function listDockerContainers(): Promise<
  DockerContainerInfo[]
> {
  const { stdout } = await execFileAsync(
    "docker",
    [
      "ps",
      "-a",
      "--format",
      "{{.Names}}\t{{.Image}}\t{{.Status}}\t{{.State}}",
    ],
    { timeout: 8000 },
  );

  const containers: DockerContainerInfo[] = [];
  for (const line of stdout.split("\n")) {
    const trimmed = line.trim();
    if (!trimmed) continue;
    const [name = "", image = "", status = "", state = ""] =
      trimmed.split("\t");
    if (!name) continue;
    containers.push({
      name,
      image,
      status,
      state,
      running: state.toLowerCase() === "running",
    });
  }

  // Running containers first, then alphabetical
  containers.sort((a, b) => {
    if (a.running !== b.running) return a.running ? -1 : 1;
    return a.name.localeCompare(b.name);
  });

  return containers;
}

export async function getContainerWorkdir(
  container: string,
): Promise<string> {
  try {
    const { stdout } = await execFileAsync(
      "docker",
      ["inspect", "--format", "{{.Config.WorkingDir}}", container],
      { timeout: 5000 },
    );
    const dir = stdout.trim();
    if (dir && dir.startsWith("/")) {
      return dir;
    }
  } catch {
    // ignore
  }
  return "/";
}

/**
 * List entries inside a directory of a running Docker container.
 * Uses POSIX-compatible `ls -1pA` so it works on both Alpine/BusyBox and Debian/Ubuntu.
 */
export async function listContainerDirectory(
  container: string,
  dirPath: string,
): Promise<DirEntry[]> {
  const normalized = path.posix.normalize(dirPath || "/");
  const escaped = normalized.replace(/'/g, "'\\''");
  const script = `ls -1pA '${escaped}' 2>/dev/null || ls -1p '${escaped}' 2>/dev/null`;

  const { stdout } = await execFileAsync(
    "docker",
    ["exec", container, "sh", "-c", script],
    {
      timeout: 8000,
      maxBuffer: 4 * 1024 * 1024,
    },
  );

  const entries: DirEntry[] = [];
  for (const rawLine of stdout.split("\n")) {
    const line = rawLine.replace(/\r$/, "");
    if (
      !line ||
      line === "." ||
      line === ".." ||
      line === "./" ||
      line === "../"
    ) {
      continue;
    }
    const isDir = line.endsWith("/");
    const name = isDir ? line.slice(0, -1) : line;
    const fullPath =
      normalized === "/"
        ? `/${name}`
        : path.posix.join(normalized, name);
    entries.push({ name, isDir, fullPath });
  }

  // Directories first, then .log files, then everything else alphabetically
  entries.sort((a, b) => {
    if (a.isDir !== b.isDir) return a.isDir ? -1 : 1;
    const aLog = !a.isDir && a.name.endsWith(".log");
    const bLog = !b.isDir && b.name.endsWith(".log");
    if (aLog !== bLog) return aLog ? -1 : 1;
    return a.name.localeCompare(b.name);
  });

  return entries;
}
