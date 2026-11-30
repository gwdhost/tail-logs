import assert from "node:assert/strict";
import fs from "node:fs";
import os from "node:os";
import path from "node:path";
import { describe, it } from "node:test";
import {
  compareSemver,
  detectInstallMethod,
  getCachedUpdateNotice,
  getCurrentVersion,
  isCacheStale,
  isNewerVersion,
  isUpdateCheckDisabled,
  loadUpdateCache,
  saveUpdateCache,
  UPDATE_CHECK_INTERVAL_MS,
} from "../update.js";

describe("update", () => {
  it("reads the current version dynamically from package.json", () => {
    const pkg = JSON.parse(
      fs.readFileSync(
        path.resolve(process.cwd(), "package.json"),
        "utf8",
      ),
    ) as { version: string };
    assert.equal(getCurrentVersion(), pkg.version);
  });

  it("compares semver versions accurately", () => {
    assert.equal(compareSemver("1.0.0", "1.0.0"), 0);
    assert.equal(compareSemver("v1.0.0", "1.0.0"), 0);
    assert.equal(compareSemver("1.0.0", "1.0.1"), -1);
    assert.equal(compareSemver("1.0.1", "1.0.0"), 1);
    assert.equal(compareSemver("1.0.9", "1.0.10"), -1);
    assert.equal(compareSemver("1.9.0", "2.0.0"), -1);
    assert.equal(compareSemver("1.0.0-beta.1", "1.0.0"), -1);
    assert.equal(compareSemver("1.0.0", "1.0.0-beta.1"), 1);
    assert.equal(compareSemver("1.0.0-alpha.1", "1.0.0-alpha.2"), -1);

    assert.equal(isNewerVersion("1.0.0", "1.0.1"), true);
    assert.equal(isNewerVersion("1.0.0", "1.0.0"), false);
    assert.equal(isNewerVersion("1.2.0", "1.1.9"), false);
  });

  it("detects install method from package root path", () => {
    const tmpDir = fs.mkdtempSync(
      path.join(os.tmpdir(), "tail-logs-install-"),
    );
    try {
      // Git checkout
      const gitDir = path.join(tmpDir, "repo");
      fs.mkdirSync(path.join(gitDir, ".git"), { recursive: true });
      assert.equal(detectInstallMethod(gitDir).method, "git");

      // Package managers (virtual paths without .git)
      assert.equal(
        detectInstallMethod(
          "/Users/me/.bun/install/global/node_modules/tail-logs",
        ).method,
        "bun",
      );
      assert.equal(
        detectInstallMethod(
          "/Users/me/Library/pnpm/global/5/node_modules/tail-logs",
        ).method,
        "pnpm",
      );
      assert.equal(
        detectInstallMethod(
          "/Users/me/.config/yarn/global/node_modules/tail-logs",
        ).method,
        "yarn",
      );
      assert.equal(
        detectInstallMethod(
          "/Users/me/.npm/_npx/12345/node_modules/tail-logs",
        ).method,
        "npx",
      );
      assert.equal(
        detectInstallMethod("/usr/local/lib/node_modules/tail-logs")
          .method,
        "npm",
      );
    } finally {
      fs.rmSync(tmpDir, { recursive: true, force: true });
    }
  });

  it("persists update cache, checks staleness, and formats cached notice", () => {
    const tmpXdg = fs.mkdtempSync(
      path.join(os.tmpdir(), "tail-logs-update-cache-"),
    );
    const prevXdg = process.env.XDG_CONFIG_HOME;
    const prevCi = process.env.CI;
    const prevNoCheck = process.env.TAIL_LOGS_NO_UPDATE_CHECK;
    const prevNoNotifier = process.env.NO_UPDATE_NOTIFIER;

    process.env.XDG_CONFIG_HOME = tmpXdg;
    delete process.env.CI;
    delete process.env.TAIL_LOGS_NO_UPDATE_CHECK;
    delete process.env.NO_UPDATE_NOTIFIER;

    try {
      assert.equal(loadUpdateCache(), null);
      assert.equal(isCacheStale(null), true);
      assert.equal(getCachedUpdateNotice("1.0.0"), null);

      const now = 1_700_000_000_000;
      saveUpdateCache({
        lastCheckedAt: now,
        latestVersion: "1.2.0",
      });

      const loaded = loadUpdateCache();
      assert.deepEqual(loaded, {
        lastCheckedAt: now,
        latestVersion: "1.2.0",
      });

      assert.equal(isCacheStale(loaded, now + 1000), false);
      assert.equal(
        isCacheStale(loaded, now + UPDATE_CHECK_INTERVAL_MS),
        true,
      );

      const notice = getCachedUpdateNotice("1.0.0");
      assert.ok(notice);
      assert.match(notice, /1\.0\.0/);
      assert.match(notice, /1\.2\.0/);
      assert.match(notice, /tail-logs update/);

      // Already on latest version -> no notice
      assert.equal(getCachedUpdateNotice("1.2.0"), null);
      assert.equal(getCachedUpdateNotice("2.0.0"), null);
    } finally {
      if (prevXdg === undefined) delete process.env.XDG_CONFIG_HOME;
      else process.env.XDG_CONFIG_HOME = prevXdg;
      if (prevCi === undefined) delete process.env.CI;
      else process.env.CI = prevCi;
      if (prevNoCheck === undefined) {
        delete process.env.TAIL_LOGS_NO_UPDATE_CHECK;
      } else {
        process.env.TAIL_LOGS_NO_UPDATE_CHECK = prevNoCheck;
      }
      if (prevNoNotifier === undefined) {
        delete process.env.NO_UPDATE_NOTIFIER;
      } else {
        process.env.NO_UPDATE_NOTIFIER = prevNoNotifier;
      }
      fs.rmSync(tmpXdg, { recursive: true, force: true });
    }
  });

  it("respects opt-out environment variables", () => {
    assert.equal(isUpdateCheckDisabled({}), false);
    assert.equal(
      isUpdateCheckDisabled({ TAIL_LOGS_NO_UPDATE_CHECK: "1" }),
      true,
    );
    assert.equal(
      isUpdateCheckDisabled({ NO_UPDATE_NOTIFIER: "true" }),
      true,
    );
    assert.equal(isUpdateCheckDisabled({ CI: "true" }), true);
    assert.equal(isUpdateCheckDisabled({ CI: "1" }), true);
  });
});
