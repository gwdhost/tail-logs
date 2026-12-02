#!/usr/bin/env node
// Generates the per-platform npm packages (@tail-logs/<os>-<cpu>) from release
// binaries and syncs the root package.json version + optionalDependencies.
//
// Usage:
//   node scripts/npm-packages.mjs [--version X.Y.Z] [--artifacts DIR] [--out DIR] [--sync-only]
//
// DIR passed to --artifacts must contain one sub-directory per Rust target triple,
// each holding the built `tail-logs` (or `tail-logs.exe`) binary.
import {
  chmodSync,
  copyFileSync,
  existsSync,
  mkdirSync,
  readFileSync,
  rmSync,
  writeFileSync,
} from "node:fs";
import path from "node:path";
import { fileURLToPath } from "node:url";

const root = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "..");

function arg(name, fallback) {
  const i = process.argv.indexOf(name);
  return i >= 0 && i + 1 < process.argv.length ? process.argv[i + 1] : fallback;
}

function cargoVersion() {
  const toml = readFileSync(path.join(root, "Cargo.toml"), "utf8");
  const m = toml.match(/^version\s*=\s*"([^"]+)"/m);
  if (!m) throw new Error("Could not read version from Cargo.toml");
  return m[1];
}

const version = arg("--version", cargoVersion()).replace(/^v/, "");
const artifactsDir = path.resolve(arg("--artifacts", path.join(root, "artifacts")));
const outDir = path.resolve(arg("--out", path.join(root, "npm")));
const syncOnly = process.argv.includes("--sync-only");

const platforms = JSON.parse(readFileSync(path.join(root, "bin", "platforms.json"), "utf8"));
const rootPkgPath = path.join(root, "package.json");
const rootPkg = JSON.parse(readFileSync(rootPkgPath, "utf8"));

rootPkg.version = version;
rootPkg.optionalDependencies = Object.fromEntries(platforms.map((p) => [p.package, version]));
writeFileSync(rootPkgPath, JSON.stringify(rootPkg, null, 2) + "\n");
console.log(`Synced package.json to ${version}`);

if (syncOnly) process.exit(0);

for (const p of platforms) {
  const exeName = p.os === "win32" ? "tail-logs.exe" : "tail-logs";
  const source = path.join(artifactsDir, p.target, exeName);
  if (!existsSync(source)) {
    throw new Error(`Missing binary for ${p.target}: ${source}`);
  }

  const pkgDir = path.join(outDir, p.package.split("/")[1]);
  rmSync(pkgDir, { recursive: true, force: true });
  mkdirSync(path.join(pkgDir, "bin"), { recursive: true });

  const dest = path.join(pkgDir, "bin", exeName);
  copyFileSync(source, dest);
  chmodSync(dest, 0o755);
  copyFileSync(path.join(root, "LICENSE"), path.join(pkgDir, "LICENSE"));

  const pkg = {
    name: p.package,
    version,
    description: `${p.os}-${p.cpu} binary for tail-logs (${p.target})`,
    repository: rootPkg.repository,
    homepage: rootPkg.homepage,
    license: rootPkg.license,
    os: [p.os],
    cpu: [p.cpu],
    files: ["bin", "LICENSE"],
    preferUnplugged: true,
  };
  writeFileSync(path.join(pkgDir, "package.json"), JSON.stringify(pkg, null, 2) + "\n");
  writeFileSync(
    path.join(pkgDir, "README.md"),
    `# ${p.package}\n\nPrebuilt \`${p.target}\` binary for [tail-logs](${rootPkg.homepage}). ` +
      "Install `tail-logs` instead of this package directly.\n",
  );
  console.log(`Generated ${p.package}@${version} in ${path.relative(root, pkgDir)}`);
}
