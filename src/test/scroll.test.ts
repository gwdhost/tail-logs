import assert from "node:assert/strict";
import { describe, it } from "node:test";
import { TailLogsApp } from "../tui/app.js";
import {
  centerWrappedEntry,
  computeWrappedBottomTopPos,
  ensureSelectedVisibleInWrappedWindow,
  isAtWrappedBottom,
  nextAutoFollowAfterScroll,
  scrollUnwrapped,
  scrollWrapped,
  stepWrappedScroll,
  type WrappedScrollState,
} from "../tui/scroll.js";
import type { LogEntry } from "../types.js";

function visibleRows(
  state: WrappedScrollState,
  rowCounts: number[],
  bodyH: number,
): Array<[number, number]> {
  const out: Array<[number, number]> = [];
  for (
    let e = state.scrollTop;
    e < rowCounts.length && out.length < bodyH;
    e++
  ) {
    const startR = e === state.scrollTop ? state.scrollRowOffset : 0;
    for (
      let r = startR;
      r < rowCounts[e] && out.length < bodyH;
      r++
    ) {
      out.push([e, r]);
    }
  }
  return out;
}

describe("wrapped scrolling", () => {
  it("keeps all wrapped lines of the selected entry visible when scrolling down", () => {
    // 10 entries, each wraps to 3 lines; viewport height is 10
    const rowCounts = Array(10).fill(3);
    const getRowCount = (i: number) => rowCounts[i];
    const bodyH = 10;

    // Start at top: entries 0 (0..2), 1 (0..2), 2 (0..2), 3 (0) are visible
    let state: WrappedScrollState = {
      selectedIndex: 2,
      scrollTop: 0,
      scrollRowOffset: 0,
    };

    // Press Down to select entry 3 (which only had row 0 visible at the bottom)
    state = stepWrappedScroll(
      state,
      1,
      rowCounts.length,
      bodyH,
      getRowCount,
    );
    assert.equal(state.selectedIndex, 3);

    // ALL 3 wrapped rows of entry 3 must be visible, aligned to the bottom of the viewport
    const rows = visibleRows(state, rowCounts, bodyH);
    assert.equal(rows.length, bodyH);
    assert.deepEqual(rows[rows.length - 3], [3, 0]);
    assert.deepEqual(rows[rows.length - 2], [3, 1]);
    assert.deepEqual(rows[rows.length - 1], [3, 2]);
    assert.equal(state.scrollTop, 0);
    assert.equal(state.scrollRowOffset, 2);
  });

  it("keeps all wrapped lines of the selected entry visible when scrolling up", () => {
    const rowCounts = Array(10).fill(3);
    const getRowCount = (i: number) => rowCounts[i];
    const bodyH = 10;

    // Viewport starts at (0, 2) so entry 0 only has row 2 visible at the top
    let state: WrappedScrollState = {
      selectedIndex: 1,
      scrollTop: 0,
      scrollRowOffset: 2,
    };

    // Press Up to select entry 0
    state = stepWrappedScroll(
      state,
      -1,
      rowCounts.length,
      bodyH,
      getRowCount,
    );
    assert.equal(state.selectedIndex, 0);
    assert.equal(state.scrollTop, 0);
    assert.equal(state.scrollRowOffset, 0);

    const rows = visibleRows(state, rowCounts, bodyH);
    assert.deepEqual(rows[0], [0, 0]);
    assert.deepEqual(rows[1], [0, 1]);
    assert.deepEqual(rows[2], [0, 2]);
  });

  it("scrolls 1 wrapped line at a time through an entry taller than the viewport before advancing down", () => {
    // Entry 0: 2 rows, Entry 1: 8 rows (taller than bodyH=5), Entry 2: 2 rows
    const rowCounts = [2, 8, 2];
    const getRowCount = (i: number) => rowCounts[i];
    const bodyH = 5;

    let state: WrappedScrollState = {
      selectedIndex: 0,
      scrollTop: 0,
      scrollRowOffset: 0,
    };

    // Down from entry 0 -> enters entry 1, showing its first 5 wrapped lines (0..4)
    state = stepWrappedScroll(
      state,
      1,
      rowCounts.length,
      bodyH,
      getRowCount,
    );
    assert.equal(state.selectedIndex, 1);
    assert.equal(state.scrollTop, 1);
    assert.equal(state.scrollRowOffset, 0);

    // Next 3 Down presses scroll 1 wrapped line at a time without leaving entry 1
    for (const expectedOffset of [1, 2, 3]) {
      state = stepWrappedScroll(
        state,
        1,
        rowCounts.length,
        bodyH,
        getRowCount,
      );
      assert.equal(state.selectedIndex, 1);
      assert.equal(state.scrollTop, 1);
      assert.equal(state.scrollRowOffset, expectedOffset);
    }

    // At scrollRowOffset=3, rows (1, 3..7) are visible — we are now at the end of entry 1
    const rowsAtEnd = visibleRows(state, rowCounts, bodyH);
    assert.deepEqual(rowsAtEnd[rowsAtEnd.length - 1], [1, 7]);

    // Next Down press advances to entry 2 and shows all of entry 2
    state = stepWrappedScroll(
      state,
      1,
      rowCounts.length,
      bodyH,
      getRowCount,
    );
    assert.equal(state.selectedIndex, 2);
    const rowsOnEntry2 = visibleRows(state, rowCounts, bodyH);
    assert.deepEqual(rowsOnEntry2[rowsOnEntry2.length - 2], [2, 0]);
    assert.deepEqual(rowsOnEntry2[rowsOnEntry2.length - 1], [2, 1]);
  });

  it("scrolls 1 wrapped line at a time upward through an entry taller than the viewport before moving to previous entry", () => {
    // Entry 0: 2 rows, Entry 1: 8 rows (taller than bodyH=5), Entry 2: 2 rows
    const rowCounts = [2, 8, 2];
    const getRowCount = (i: number) => rowCounts[i];
    const bodyH = 5;

    const bottomTop = computeWrappedBottomTopPos(
      rowCounts.length,
      bodyH,
      getRowCount,
    );
    let state: WrappedScrollState = {
      selectedIndex: 2,
      scrollTop: bottomTop.entryIdx,
      scrollRowOffset: bottomTop.rowOffset,
    };

    // Up from entry 2 -> enters entry 1, showing its last 5 wrapped lines (3..7)
    state = stepWrappedScroll(
      state,
      -1,
      rowCounts.length,
      bodyH,
      getRowCount,
    );
    assert.equal(state.selectedIndex, 1);
    assert.equal(state.scrollTop, 1);
    assert.equal(state.scrollRowOffset, 3);

    // Next 3 Up presses scroll 1 wrapped line upward at a time without leaving entry 1
    for (const expectedOffset of [2, 1, 0]) {
      state = stepWrappedScroll(
        state,
        -1,
        rowCounts.length,
        bodyH,
        getRowCount,
      );
      assert.equal(state.selectedIndex, 1);
      assert.equal(state.scrollTop, 1);
      assert.equal(state.scrollRowOffset, expectedOffset);
    }

    // At scrollRowOffset=0, (1, 0) is visible — next Up moves to entry 0
    state = stepWrappedScroll(
      state,
      -1,
      rowCounts.length,
      bodyH,
      getRowCount,
    );
    assert.equal(state.selectedIndex, 0);
    assert.equal(state.scrollTop, 0);
    assert.equal(state.scrollRowOffset, 0);
  });

  it("does not report isAtWrappedBottom until the final wrapped row of the last entry is visible", () => {
    const rowCounts = [2, 10];
    const getRowCount = (i: number) => rowCounts[i];
    const bodyH = 4;

    let state: WrappedScrollState = {
      selectedIndex: 0,
      scrollTop: 0,
      scrollRowOffset: 0,
    };

    // Step down into the tall last entry
    state = stepWrappedScroll(
      state,
      1,
      rowCounts.length,
      bodyH,
      getRowCount,
    );
    assert.equal(state.selectedIndex, 1);
    assert.equal(state.scrollRowOffset, 0);
    assert.equal(
      isAtWrappedBottom(state, rowCounts.length, bodyH, getRowCount),
      false,
    );

    // Scroll 5 lines down (showing rows 5..8, still not row 9)
    state = scrollWrapped(
      state,
      5,
      rowCounts.length,
      bodyH,
      getRowCount,
    );
    assert.equal(state.selectedIndex, 1);
    assert.equal(state.scrollRowOffset, 5);
    assert.equal(
      isAtWrappedBottom(state, rowCounts.length, bodyH, getRowCount),
      false,
    );

    // Scroll 1 more line down (showing rows 6..9 — now at the true bottom)
    state = stepWrappedScroll(
      state,
      1,
      rowCounts.length,
      bodyH,
      getRowCount,
    );
    assert.equal(state.selectedIndex, 1);
    assert.equal(state.scrollRowOffset, 6);
    assert.equal(
      isAtWrappedBottom(state, rowCounts.length, bodyH, getRowCount),
      true,
    );
  });

  it("handles large buffers where scrollTop exceeds totalEntries - bodyH", () => {
    // Simulates 397 entries of 3 wrapped lines each in a 35-row viewport
    const rowCounts = Array(397).fill(3);
    const getRowCount = (i: number) => rowCounts[i];
    const bodyH = 35;

    const bottomTop = computeWrappedBottomTopPos(
      rowCounts.length,
      bodyH,
      getRowCount,
    );
    // 35 rows = 11 full entries (33 rows) + 2 rows of the 12th from bottom -> entry 385, rowOffset 1
    assert.equal(bottomTop.entryIdx, 385);
    assert.equal(bottomTop.rowOffset, 1);
    assert.ok(bottomTop.entryIdx > rowCounts.length - bodyH);

    // Scroll up 10 entries from bottom, then back down 1 entry: selected entry must remain fully visible
    let state: WrappedScrollState = {
      selectedIndex: 396,
      scrollTop: bottomTop.entryIdx,
      scrollRowOffset: bottomTop.rowOffset,
    };
    state = scrollWrapped(
      state,
      -10,
      rowCounts.length,
      bodyH,
      getRowCount,
    );
    assert.equal(state.selectedIndex, 386);
    state = stepWrappedScroll(
      state,
      1,
      rowCounts.length,
      bodyH,
      getRowCount,
    );
    assert.equal(state.selectedIndex, 387);

    const rows = visibleRows(state, rowCounts, bodyH);
    const selRows = rows.filter(([e]) => e === 387);
    assert.equal(selRows.length, 3);
  });

  it("ensureSelectedVisibleInWrappedWindow preserves mid-entry scroll position on tall entries", () => {
    const rowCounts = [2, 12, 2];
    const getRowCount = (i: number) => rowCounts[i];
    const bodyH = 5;

    const midState: WrappedScrollState = {
      selectedIndex: 1,
      scrollTop: 1,
      scrollRowOffset: 4,
    };
    const ensured = ensureSelectedVisibleInWrappedWindow(
      midState,
      rowCounts.length,
      bodyH,
      getRowCount,
    );
    assert.deepEqual(ensured, midState);

    // If selectedIndex is completely off-screen below, bring it into view
    const offscreen: WrappedScrollState = {
      selectedIndex: 2,
      scrollTop: 0,
      scrollRowOffset: 0,
    };
    const recovered = ensureSelectedVisibleInWrappedWindow(
      offscreen,
      rowCounts.length,
      bodyH,
      getRowCount,
    );
    const rows = visibleRows(recovered, rowCounts, bodyH);
    assert.deepEqual(rows[rows.length - 1], [2, 1]);
  });

  it("centerWrappedEntry centers short entries and top-aligns tall entries", () => {
    const rowCounts = [2, 2, 2, 2, 10, 2, 2];
    const getRowCount = (i: number) => rowCounts[i];
    const bodyH = 6;

    const centeredShort = centerWrappedEntry(
      3,
      rowCounts.length,
      bodyH,
      getRowCount,
    );
    assert.equal(centeredShort.selectedIndex, 3);
    const shortRows = visibleRows(centeredShort, rowCounts, bodyH);
    assert.equal(shortRows.filter(([e]) => e === 3).length, 2);

    const centeredTall = centerWrappedEntry(
      4,
      rowCounts.length,
      bodyH,
      getRowCount,
    );
    assert.equal(centeredTall.selectedIndex, 4);
    assert.equal(centeredTall.scrollTop, 4);
    assert.equal(centeredTall.scrollRowOffset, 0);
  });
});

describe("auto-follow and scroll stability on incoming logs", () => {
  it("disables auto-follow whenever scrolling leaves the view away from bottom", () => {
    assert.equal(nextAutoFollowAfterScroll(-1, true, false), false);
    assert.equal(nextAutoFollowAfterScroll(-3, false, false), false);
    assert.equal(nextAutoFollowAfterScroll(1, false, false), false);
    assert.equal(nextAutoFollowAfterScroll(3, false, false), false);
    assert.equal(nextAutoFollowAfterScroll(1, true, false), true);
    assert.equal(nextAutoFollowAfterScroll(1, true, true), false);

    // Scrolling down from a mid-buffer selection that is still above the bottom
    const next = scrollUnwrapped(
      { selectedIndex: 10, scrollTop: 80 },
      1,
      100,
      20,
    );
    assert.equal(next.selectedIndex, 11);
    assert.equal(next.scrollTop, 11);
    assert.equal(next.isAtBottom, false);
    assert.equal(
      nextAutoFollowAfterScroll(1, next.isAtBottom, false),
      false,
    );
  });

  function makeEntry(
    id: number,
    level: LogEntry["level"] = "info",
    receivedAt = 1000 + id,
  ): LogEntry {
    return {
      id,
      raw: `[${level}] log line ${id}`,
      continuation: [],
      level,
      receivedAt,
    };
  }

  it("does not change pane scroll when new logs arrive after scrolling away from bottom (including scrolling down from non-bottom)", () => {
    const app = new TailLogsApp(
      [{ type: "file", path: "app.log", name: "app" }],
      process.cwd(),
    ) as unknown as {
      panes: Array<{
        entries: LogEntry[];
        autoFollow: boolean;
        paused: boolean;
        scrollTop: number;
        scrollRowOffset: number;
        selectedIndex: number;
      }>;
      createPaneState: (cfg: {
        type: "file";
        path: string;
        name: string;
      }) => unknown;
      handleEntry: (
        pane: unknown,
        entry: LogEntry,
        isUpdate: boolean,
      ) => void;
      scrollPane: (
        pane: unknown,
        delta: number,
        bodyHeight: number,
      ) => void;
      renderPane: (
        index: number,
        pane: unknown,
        rect: { x: number; y: number; width: number; height: number },
      ) => string;
    };

    const pane = app.createPaneState({
      type: "file",
      path: "app.log",
      name: "app",
    }) as (typeof app.panes)[0];
    app.panes = [pane];
    const rect = { x: 1, y: 2, width: 80, height: 12 }; // bodyH = 10

    for (let i = 0; i < 40; i++) {
      app.handleEntry(pane, makeEntry(i), false);
    }
    app.renderPane(0, pane, rect);
    assert.equal(pane.autoFollow, true);
    assert.equal(pane.scrollTop, 30);
    assert.equal(pane.selectedIndex, 39);

    // Scroll up away from bottom
    app.scrollPane(pane, -15, 10);
    assert.equal(pane.autoFollow, false);
    const savedScrollTop = pane.scrollTop;
    const savedSelected = pane.selectedIndex;

    // Adding new logs must not change scrollTop or selectedIndex
    for (let i = 40; i < 55; i++) {
      app.handleEntry(pane, makeEntry(i), false);
    }
    app.renderPane(0, pane, rect);
    assert.equal(pane.scrollTop, savedScrollTop);
    assert.equal(pane.selectedIndex, savedSelected);

    // Even if autoFollow was true while selection was not at bottom (e.g. clicked a line),
    // scrolling down to a non-bottom position must disable autoFollow so new logs do not jump scroll.
    pane.autoFollow = true;
    pane.selectedIndex = 10;
    app.scrollPane(pane, 1, 10);
    assert.equal(pane.autoFollow, false);
    assert.equal(pane.scrollTop, 11);
    assert.equal(pane.selectedIndex, 11);

    app.handleEntry(pane, makeEntry(55), false);
    app.renderPane(0, pane, rect);
    assert.equal(pane.scrollTop, 11);
    assert.equal(pane.selectedIndex, 11);
  });

  it("preserves filtered pane scroll when ring buffer evicts non-matching logs", () => {
    const app = new TailLogsApp(
      [{ type: "file", path: "app.log", name: "app" }],
      process.cwd(),
    ) as unknown as {
      panes: Array<{
        entries: LogEntry[];
        autoFollow: boolean;
        paused: boolean;
        scrollTop: number;
        scrollRowOffset: number;
        selectedIndex: number;
      }>;
      minLevel: "all" | "error";
      createPaneState: (cfg: {
        type: "file";
        path: string;
        name: string;
      }) => unknown;
      getFilteredEntries: (pane: unknown) => LogEntry[];
      handleEntry: (
        pane: unknown,
        entry: LogEntry,
        isUpdate: boolean,
      ) => void;
      scrollPane: (
        pane: unknown,
        delta: number,
        bodyHeight: number,
      ) => void;
      renderPane: (
        index: number,
        pane: unknown,
        rect: { x: number; y: number; width: number; height: number },
      ) => string;
    };

    const pane = app.createPaneState({
      type: "file",
      path: "app.log",
      name: "app",
    }) as (typeof app.panes)[0];
    app.panes = [pane];
    app.minLevel = "error";
    const rect = { x: 1, y: 2, width: 80, height: 12 }; // bodyH = 10

    // Fill pane to 5000 entries: first 4900 info, last 100 error
    for (let i = 0; i < 4900; i++) {
      pane.entries.push(makeEntry(i, "info"));
    }
    for (let i = 4900; i < 5000; i++) {
      pane.entries.push(makeEntry(i, "error"));
    }
    pane.selectedIndex = 99;
    app.renderPane(0, pane, rect);

    // Scroll up inside the filtered error list
    app.scrollPane(pane, -50, 10);
    assert.equal(pane.autoFollow, false);
    const topEntryBefore =
      app.getFilteredEntries(pane)[pane.scrollTop];

    // Push 20 new info logs (evicts 20 info logs from front; no errors evicted)
    for (let i = 5000; i < 5020; i++) {
      app.handleEntry(pane, makeEntry(i, "info"), false);
    }
    app.renderPane(0, pane, rect);
    const topEntryAfter =
      app.getFilteredEntries(pane)[pane.scrollTop];
    assert.equal(topEntryAfter.id, topEntryBefore.id);
  });

  it("preserves merged timeline scroll when ring buffer evicts old entries", () => {
    const app = new TailLogsApp(
      [
        { type: "file", path: "a.log", name: "a" },
        { type: "file", path: "b.log", name: "b" },
      ],
      process.cwd(),
    ) as unknown as {
      panes: Array<{
        entries: LogEntry[];
        autoFollow: boolean;
        paused: boolean;
        scrollTop: number;
        scrollRowOffset: number;
        selectedIndex: number;
      }>;
      mergedMode: boolean;
      mergedAutoFollow: boolean;
      mergedScrollTop: number;
      mergedSelectedIndex: number;
      createPaneState: (cfg: {
        type: "file";
        path: string;
        name: string;
      }) => unknown;
      getMergedItems: () => Array<{ entry: LogEntry }>;
      handleEntry: (
        pane: unknown,
        entry: LogEntry,
        isUpdate: boolean,
      ) => void;
      scrollMerged: (delta: number, bodyHeight: number) => void;
      renderMergedPane: (rect: {
        x: number;
        y: number;
        width: number;
        height: number;
      }) => string;
    };

    const paneA = app.createPaneState({
      type: "file",
      path: "a.log",
      name: "a",
    }) as (typeof app.panes)[0];
    const paneB = app.createPaneState({
      type: "file",
      path: "b.log",
      name: "b",
    }) as (typeof app.panes)[0];
    app.panes = [paneA, paneB];
    app.mergedMode = true;
    const rect = { x: 1, y: 2, width: 80, height: 12 }; // bodyH = 10

    for (let i = 0; i < 5000; i++) {
      paneA.entries.push(makeEntry(i, "info", 1000 + i * 2));
    }
    for (let i = 0; i < 50; i++) {
      paneB.entries.push(
        makeEntry(10000 + i, "info", 1000 + i * 2 + 1),
      );
    }
    app.renderMergedPane(rect);

    // Scroll up in merged timeline
    app.scrollMerged(-500, 10);
    assert.equal(app.mergedAutoFollow, false);
    const topEntryBefore =
      app.getMergedItems()[app.mergedScrollTop].entry;

    // Push 10 new entries to paneA (evicting 10 oldest entries from paneA)
    for (let i = 5000; i < 5010; i++) {
      app.handleEntry(
        paneA,
        makeEntry(i, "info", 1000 + i * 2),
        false,
      );
    }
    app.renderMergedPane(rect);
    const topEntryAfter =
      app.getMergedItems()[app.mergedScrollTop].entry;
    assert.equal(topEntryAfter.id, topEntryBefore.id);
  });

  it("does not evict top entries when scrolled to the very top at 5000+ entries", () => {
    const app = new TailLogsApp(
      [{ type: "file", path: "app.log", name: "app" }],
      process.cwd(),
    ) as unknown as {
      panes: Array<{
        entries: LogEntry[];
        autoFollow: boolean;
        paused: boolean;
        scrollTop: number;
        scrollRowOffset: number;
        selectedIndex: number;
      }>;
      createPaneState: (cfg: {
        type: "file";
        path: string;
        name: string;
      }) => unknown;
      handleEntry: (
        pane: unknown,
        entry: LogEntry,
        isUpdate: boolean,
      ) => void;
      renderPane: (
        index: number,
        pane: unknown,
        rect: { x: number; y: number; width: number; height: number },
      ) => string;
    };

    const pane = app.createPaneState({
      type: "file",
      path: "app.log",
      name: "app",
    }) as (typeof app.panes)[0];
    app.panes = [pane];
    const rect = { x: 1, y: 2, width: 80, height: 12 };

    for (let i = 0; i < 5000; i++) {
      pane.entries.push(makeEntry(i));
    }
    // User jumped to top
    pane.autoFollow = false;
    pane.scrollTop = 0;
    pane.selectedIndex = 0;
    app.renderPane(0, pane, rect);
    assert.equal(pane.entries[pane.scrollTop].id, 0);

    // 100 new logs arrive — top entry must remain id=0, not evicted
    for (let i = 5000; i < 5100; i++) {
      app.handleEntry(pane, makeEntry(i), false);
    }
    app.renderPane(0, pane, rect);
    assert.equal(pane.scrollTop, 0);
    assert.equal(pane.entries[pane.scrollTop].id, 0);
  });
});
