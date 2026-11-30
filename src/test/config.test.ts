import assert from "node:assert/strict";
import fs from "node:fs";
import os from "node:os";
import path from "node:path";
import { describe, it } from "node:test";
import {
  detectCommonLogFiles,
  getSourceLabel,
  loadConfig,
  loadUserPrefs,
  saveConfig,
  saveUserPrefs,
} from "../config.js";
import type { LogSourceConfig } from "../types.js";

describe("config", () => {
  it("saves, loads, and validates .tail-log.json entries", () => {
    const tmpDir = fs.mkdtempSync(
      path.join(os.tmpdir(), "tail-logs-test-"),
    );
    try {
      const sample: LogSourceConfig[] = [
        { type: "file", path: "./storage/logs/laravel.log" },
        {
          type: "docker",
          container: "api",
          path: "/var/www/html/storage/logs/laravel.log",
        },
        { type: "docker-logs", container: "redis" },
      ];

      saveConfig(tmpDir, sample);
      const loaded = loadConfig(tmpDir);
      assert.deepEqual(loaded, sample);
      assert.equal(getSourceLabel(loaded[0]), "laravel.log");
      assert.equal(getSourceLabel(loaded[1]), "api:laravel.log");
      assert.equal(getSourceLabel(loaded[2]), "redis (stdout)");
    } finally {
      fs.rmSync(tmpDir, { recursive: true, force: true });
    }
  });

  it("auto-detects common log files in workspace", () => {
    const tmpDir = fs.mkdtempSync(
      path.join(os.tmpdir(), "tail-logs-detect-"),
    );
    try {
      fs.mkdirSync(path.join(tmpDir, "storage", "logs"), {
        recursive: true,
      });
      fs.writeFileSync(
        path.join(tmpDir, "storage", "logs", "laravel.log"),
        "",
      );
      fs.writeFileSync(path.join(tmpDir, "app.log"), "");

      const detected = detectCommonLogFiles(tmpDir);
      assert.deepEqual(detected, [
        "./app.log",
        "./storage/logs/laravel.log",
      ]);
    } finally {
      fs.rmSync(tmpDir, { recursive: true, force: true });
    }
  });

  it("persists and loads user preferences (wrapLines, notifyOnError)", () => {
    const tmpXdg = fs.mkdtempSync(
      path.join(os.tmpdir(), "tail-logs-prefs-"),
    );
    const prevXdg = process.env.XDG_CONFIG_HOME;
    process.env.XDG_CONFIG_HOME = tmpXdg;
    try {
      assert.deepEqual(loadUserPrefs(), {});
      saveUserPrefs({ wrapLines: true, notifyOnError: false });
      assert.deepEqual(loadUserPrefs(), {
        wrapLines: true,
        notifyOnError: false,
      });
    } finally {
      if (prevXdg === undefined) {
        delete process.env.XDG_CONFIG_HOME;
      } else {
        process.env.XDG_CONFIG_HOME = prevXdg;
      }
      fs.rmSync(tmpXdg, { recursive: true, force: true });
    }
  });
});
