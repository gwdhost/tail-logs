import assert from "node:assert/strict";
import { describe, it } from "node:test";
import {
  extractSelectedText,
  extractTokenAtPosition,
  getRowSelectionColumns,
} from "../tui/selection.js";

describe("character selection", () => {
  it("extracts a UUID wrapped across two lines of the same log entry without inserting a newline", () => {
    const rowTexts = [
      '{"correlation":"2a3aa080-ddff-4fe5-8',
      'cc8-a52f3d89ba53","service":"Laravel"}',
    ];
    const rowEntryIndices = [5, 5];

    const selected = extractSelectedText(
      rowTexts,
      rowEntryIndices,
      0,
      16,
      1,
      15,
    );
    assert.equal(selected, "2a3aa080-ddff-4fe5-8cc8-a52f3d89ba53");

    // Dragging backwards produces the exact same UUID
    const reversed = extractSelectedText(
      rowTexts,
      rowEntryIndices,
      1,
      15,
      0,
      16,
    );
    assert.equal(reversed, "2a3aa080-ddff-4fe5-8cc8-a52f3d89ba53");
  });

  it("inserts a newline when selecting across two different log entries", () => {
    const rowTexts = ["first log line", "second log line"];
    const rowEntryIndices = [1, 2];
    const selected = extractSelectedText(
      rowTexts,
      rowEntryIndices,
      0,
      6,
      1,
      5,
    );
    assert.equal(selected, "log line\nsecond");
  });

  it("extracts a full wrapped UUID on double-click", () => {
    const rowTexts = [
      '{"correlation":"2a3aa080-ddff-4fe5-8',
      'cc8-a52f3d89ba53","service":"Laravel"}',
    ];
    const rowEntryIndices = [5, 5];

    const token = extractTokenAtPosition(
      rowTexts,
      rowEntryIndices,
      1,
      5,
    );
    assert.ok(token);
    assert.equal(token.text, "2a3aa080-ddff-4fe5-8cc8-a52f3d89ba53");
    assert.equal(token.startRow, 0);
    assert.equal(token.startCol, 16);
    assert.equal(token.endRow, 1);
    assert.equal(token.endCol, 15);
  });

  it("computes per-row highlight columns for multi-row selection", () => {
    const sel = {
      paneIdx: 1,
      startRow: 2,
      startCol: 10,
      endRow: 4,
      endCol: 5,
      active: true,
    };
    assert.deepEqual(getRowSelectionColumns(sel, 1, 2, 40), {
      lo: 10,
      hi: 39,
    });
    assert.deepEqual(getRowSelectionColumns(sel, 1, 3, 40), {
      lo: 0,
      hi: 39,
    });
    assert.deepEqual(getRowSelectionColumns(sel, 1, 4, 40), {
      lo: 0,
      hi: 5,
    });
    assert.equal(getRowSelectionColumns(sel, 0, 3, 40), null);
  });
});
