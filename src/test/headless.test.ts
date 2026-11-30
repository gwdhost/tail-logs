import assert from "node:assert/strict";
import fs from "node:fs";
import os from "node:os";
import path from "node:path";
import { describe, it } from "node:test";
import { saveConfig } from "../config.js";
import {
  normalizeErrorSignature,
  parseDurationMs,
  parseSinceTimestamp,
  readLogs,
  summarizeLogs,
} from "../headless.js";

describe("headless agent commands", () => {
  it("parses durations and --since timestamps", () => {
    assert.equal(parseDurationMs("500ms"), 500);
    assert.equal(parseDurationMs("10s"), 10_000);
    assert.equal(parseDurationMs("5m"), 300_000);
    assert.equal(parseDurationMs("2h"), 7_200_000);

    const now = Date.parse("2026-11-30T08:00:00Z");
    assert.equal(parseSinceTimestamp("5m", now), now - 300_000);
    assert.equal(
      parseSinceTimestamp("2026-11-30T07:55:00Z", now),
      Date.parse("2026-11-30T07:55:00Z"),
    );
  });

  it("normalizes UUIDs and numbers in error signatures for deduplication", () => {
    const a = normalizeErrorSignature(
      "[2026-11-30 07:36:02] local.ERROR: Failed for correlation 2a3aa080-ddff-4fe5-8cc8-a52f3d89ba53 order 987654",
    );
    const b = normalizeErrorSignature(
      "[2026-11-30 07:39:10] local.ERROR: Failed for correlation bfe1b694-8cf4-4f33-96fb-7c16f700c8b1 order 123456",
    );
    assert.equal(a, b);
    assert.ok(a.includes("<uuid>"));
    assert.ok(a.includes("<num>"));
  });

  it("reads, filters, merges, and summarizes local log files", async () => {
    const tmpDir = fs.mkdtempSync(
      path.join(os.tmpdir(), "tail-logs-agent-"),
    );
    try {
      const logA = path.join(tmpDir, "app.log");
      const logB = path.join(tmpDir, "auth.log");

      fs.writeFileSync(
        logA,
        [
          '[2026-11-30 07:36:01] local.INFO: Request started {"correlation":"2a3aa080-ddff-4fe5-8cc8-a52f3d89ba53"}',
          '[2026-11-30 07:36:03] local.ERROR: Upstream timeout {"correlation":"2a3aa080-ddff-4fe5-8cc8-a52f3d89ba53"}',
          "#0 /var/www/html/app/Http/Client.php(42)",
          "[2026-11-30 07:36:05] local.INFO: GET /healthcheck 200",
        ].join("\n") + "\n",
      );

      fs.writeFileSync(
        logB,
        [
          '[2026-11-30 07:36:02] local.INFO: Token verified {"correlation":"2a3aa080-ddff-4fe5-8cc8-a52f3d89ba53"}',
          '[2026-11-30 07:36:04] local.ERROR: Upstream timeout {"correlation":"bfe1b694-8cf4-4f33-96fb-7c16f700c8b1"}',
        ].join("\n") + "\n",
      );

      saveConfig(tmpDir, [
        { type: "file", path: "./app.log", name: "app" },
        { type: "file", path: "./auth.log", name: "auth" },
      ]);

      // Trace a correlation ID chronologically across both files
      const traced = await readLogs({
        cwd: tmpDir,
        search: "2a3aa080-ddff-4fe5-8cc8-a52f3d89ba53 !healthcheck",
        merged: true,
      });
      assert.equal(traced.totalEntries, 3);
      assert.deepEqual(
        traced.entries.map((e) => e.source),
        ["app", "auth", "app"],
      );
      assert.deepEqual(traced.entries[2].stackTrace, [
        "#0 /var/www/html/app/Http/Client.php(42)",
      ]);

      // Low-token summary deduplicates the two identical Upstream timeout errors across app & auth
      const summary = await summarizeLogs({ cwd: tmpDir });
      assert.equal(summary.totalErrors, 2);
      assert.equal(summary.topErrors.length, 1);
      assert.equal(summary.topErrors[0].count, 2);
      assert.deepEqual(summary.topErrors[0].sources.sort(), [
        "app",
        "auth",
      ]);
    } finally {
      fs.rmSync(tmpDir, { recursive: true, force: true });
    }
  });
});
