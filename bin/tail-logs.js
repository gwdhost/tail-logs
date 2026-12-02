#!/usr/bin/env node
// Thin launcher: resolves the prebuilt native binary for this platform
// (installed as an optionalDependency) and forwards argv, stdio, and exit code.
import { spawn } from "node:child_process";
import { existsSync, readFileSync } from "node:fs";
import { createRequire } from "node:module";
import path from "node:path";
import { fileURLToPath } from "node:url";

const require = createRequire(import.meta.url);
const binDir = path.dirname(fileURLToPath(import.meta.url));
const packageRoot = path.resolve(binDir, "..");
const exeName = process.platform === "win32" ? "tail-logs.exe" : "tail-logs";

function resolveBinary() {
  const override = process.env.TAIL_LOGS_BINARY;
  if (override) return override;

  const platforms = JSON.parse(
    readFileSync(path.join(binDir, "platforms.json"), "utf8"),
  );
  const match = platforms.find(
    (p) => p.os === process.platform && p.cpu === process.arch,
  );
  if (match) {
    try {
      const pkgJson = require.resolve(`${match.package}/package.json`);
      const candidate = path.join(path.dirname(pkgJson), "bin", exeName);
      if (existsSync(candidate)) return candidate;
    } catch {
      // Not installed (e.g. --omit=optional); fall through to local builds.
    }
  }

  // Running from a git checkout: prefer a locally built binary.
  for (const profile of ["release", "debug"]) {
    const candidate = path.join(packageRoot, "target", profile, exeName);
    if (existsSync(candidate)) return candidate;
  }

  const supported = platforms.map((p) => `${p.os}-${p.cpu}`).join(", ");
  console.error(
    match
      ? `tail-logs: the native binary package ${match.package} is not installed.\n` +
          "Reinstall without --omit=optional / --no-optional, e.g. `npm install -g tail-logs`."
      : `tail-logs: no prebuilt binary for ${process.platform}-${process.arch} (supported: ${supported}).\n` +
          "Install from source instead: `cargo install tail-logs`.",
  );
  process.exit(1);
}

const child = spawn(resolveBinary(), process.argv.slice(2), {
  stdio: "inherit",
  env: { ...process.env, TAIL_LOGS_PACKAGE_ROOT: packageRoot },
});

// The child shares the terminal's process group, so it already receives
// keyboard-generated signals (SIGINT); keep the launcher alive until it exits
// and forward signals that are sent to the launcher alone.
process.on("SIGINT", () => {});
if (process.platform !== "win32") {
  for (const signal of ["SIGTERM", "SIGHUP"]) {
    process.on(signal, () => child.kill(signal));
  }
}

child.on("error", (err) => {
  console.error(`tail-logs: failed to start native binary: ${err.message}`);
  process.exit(1);
});

child.on("exit", (code, signal) => {
  if (signal) {
    process.removeAllListeners(signal);
    process.kill(process.pid, signal);
    return;
  }
  process.exit(code ?? 1);
});
