import assert from "node:assert/strict";
import { describe, it } from "node:test";
import {
  detectLogLevel,
  extractTimestamp,
  formatEntryForInspector,
  isContinuationLine,
  matchesFilter,
} from "../parser.js";
import type { LogEntry } from "../types.js";

describe("parser", () => {
  it("detects Laravel and JSON log levels accurately", () => {
    assert.equal(
      detectLogLevel(
        "[2026-11-30 07:55:00] local.ERROR: SQLSTATE[HY000]",
      ),
      "error",
    );
    assert.equal(
      detectLogLevel(
        "[2026-11-30 07:55:01] production.WARNING: Slow query",
      ),
      "warn",
    );
    assert.equal(
      detectLogLevel(
        "[2026-11-30 07:55:02] local.INFO: User logged in",
      ),
      "info",
    );
    assert.equal(
      detectLogLevel('{"level":"debug","msg":"cache hit"}'),
      "debug",
    );
    assert.equal(
      detectLogLevel("plain output without level"),
      "unknown",
    );
  });

  it("extracts timestamps and identifies stack trace continuations", () => {
    assert.equal(
      extractTimestamp("[2026-11-30 07:55:00] local.ERROR: boom"),
      "2026-11-30 07:55:00",
    );
    assert.equal(
      isContinuationLine(
        "#0 /var/www/html/vendor/laravel/framework/src/Pipeline.php(183): App\\Http\\Kernel->handle()",
      ),
      true,
    );
    assert.equal(
      isContinuationLine(
        "    at processTicksAndRejections (node:internal/process/task_queues:95:5)",
      ),
      true,
    );
    assert.equal(
      isContinuationLine(
        "[2026-11-30 07:55:05] local.INFO: next entry",
      ),
      false,
    );
  });

  it("filters by search query, regex, and min log level", () => {
    const entry: LogEntry = {
      id: 1,
      raw: "[2026-11-30 07:55:00] local.ERROR: Payment failed for order #42",
      continuation: [
        "#0 /var/www/html/app/Services/StripeService.php(88)",
      ],
      level: "error",
      receivedAt: Date.now(),
    };

    assert.equal(matchesFilter(entry, "payment", false, "all"), true);
    assert.equal(
      matchesFilter(entry, "StripeService", false, "error"),
      true,
    );
    assert.equal(
      matchesFilter(entry, "order #\\d+", true, "warn"),
      true,
    );
    assert.equal(
      matchesFilter(entry, "nonexistent", false, "all"),
      false,
    );

    const infoEntry: LogEntry = { ...entry, level: "info" };
    assert.equal(matchesFilter(infoEntry, "", false, "error"), false);
    assert.equal(matchesFilter(infoEntry, "", false, "info"), true);
  });

  it("supports !exclude negative filter terms and preserves markers", () => {
    const entry: LogEntry = {
      id: 3,
      raw: "[2026-11-30 08:20:00] local.INFO: GET /healthcheck 200 OK",
      continuation: [],
      level: "info",
      receivedAt: Date.now(),
    };
    assert.equal(
      matchesFilter(entry, "!healthcheck", false, "all"),
      false,
    );
    assert.equal(
      matchesFilter(entry, "GET !healthcheck", false, "all"),
      false,
    );
    assert.equal(
      matchesFilter(entry, "GET !deprecated", false, "all"),
      true,
    );

    const marker: LogEntry = {
      id: -1,
      raw: "────────── MARK 08:21:00 ──────────",
      continuation: [],
      level: "info",
      receivedAt: Date.now(),
      isMarker: true,
    };
    assert.equal(
      matchesFilter(marker, "onlyerrors !mark", false, "error"),
      true,
    );
  });

  it("pretty-prints JSON payloads for the inspector modal", () => {
    const jsonEntry: LogEntry = {
      id: 2,
      raw: '{"level":"error","message":"boom","code":500}',
      continuation: [],
      level: "error",
      receivedAt: Date.now(),
    };

    const lines = formatEntryForInspector(jsonEntry);
    assert.ok(lines.length > 3);
    assert.ok(lines.some((l) => l.includes('"message": "boom"')));
  });
});
