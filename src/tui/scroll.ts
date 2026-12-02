export interface WrappedScrollState {
  selectedIndex: number;
  scrollTop: number;
  scrollRowOffset: number;
}

export interface VisualPos {
  entryIdx: number;
  rowOffset: number;
}

export type RowCountFn = (entryIdx: number) => number;

function safeRowCount(
  getRowCount: RowCountFn,
  entryIdx: number,
): number {
  return Math.max(1, getRowCount(entryIdx));
}

export function comparePos(a: VisualPos, b: VisualPos): number {
  if (a.entryIdx !== b.entryIdx) return a.entryIdx - b.entryIdx;
  return a.rowOffset - b.rowOffset;
}

export function stepPosForward(
  pos: VisualPos,
  steps: number,
  totalEntries: number,
  getRowCount: RowCountFn,
): VisualPos {
  if (totalEntries <= 0) return { entryIdx: 0, rowOffset: 0 };
  let e = Math.max(0, Math.min(totalEntries - 1, pos.entryIdx));
  let r = Math.max(
    0,
    Math.min(safeRowCount(getRowCount, e) - 1, pos.rowOffset),
  );
  let rem = Math.max(0, steps);

  while (rem > 0) {
    const count = safeRowCount(getRowCount, e);
    const availInEntry = count - 1 - r;
    if (availInEntry >= rem) {
      r += rem;
      rem = 0;
    } else {
      rem -= availInEntry;
      if (e >= totalEntries - 1) {
        r = count - 1;
        break;
      }
      e += 1;
      r = 0;
      rem -= 1;
    }
  }

  return { entryIdx: e, rowOffset: r };
}

export function stepPosBackward(
  pos: VisualPos,
  steps: number,
  getRowCount: RowCountFn,
): VisualPos {
  let e = Math.max(0, pos.entryIdx);
  let r = Math.max(
    0,
    Math.min(safeRowCount(getRowCount, e) - 1, pos.rowOffset),
  );
  let rem = Math.max(0, steps);

  while (rem > 0) {
    if (r >= rem) {
      r -= rem;
      rem = 0;
    } else {
      rem -= r;
      if (e === 0) {
        r = 0;
        break;
      }
      e -= 1;
      r = safeRowCount(getRowCount, e) - 1;
      rem -= 1;
    }
  }

  return { entryIdx: e, rowOffset: r };
}

/**
 * Compute the top visual position that pins the very last visual row of the last entry
 * to the bottom of a viewport of height `bodyH`.
 */
export function computeWrappedBottomTopPos(
  totalEntries: number,
  bodyH: number,
  getRowCount: RowCountFn,
): VisualPos {
  if (totalEntries <= 0) return { entryIdx: 0, rowOffset: 0 };
  const lastIdx = totalEntries - 1;
  const lastRow = safeRowCount(getRowCount, lastIdx) - 1;
  return stepPosBackward(
    { entryIdx: lastIdx, rowOffset: lastRow },
    Math.max(0, bodyH - 1),
    getRowCount,
  );
}

/**
 * Clamp wrapped scroll state to valid bounds and prevent trailing blank rows
 * when content exists above the current scroll top.
 */
export function clampWrappedScrollState(
  state: WrappedScrollState,
  totalEntries: number,
  bodyH: number,
  getRowCount: RowCountFn,
): WrappedScrollState {
  if (totalEntries <= 0) {
    return { selectedIndex: 0, scrollTop: 0, scrollRowOffset: 0 };
  }
  const h = Math.max(1, bodyH);
  const selectedIndex = Math.max(
    0,
    Math.min(totalEntries - 1, state.selectedIndex),
  );
  let scrollTop = Math.max(
    0,
    Math.min(totalEntries - 1, state.scrollTop),
  );
  let scrollRowOffset = Math.max(
    0,
    Math.min(
      safeRowCount(getRowCount, scrollTop) - 1,
      state.scrollRowOffset,
    ),
  );

  const maxTop = computeWrappedBottomTopPos(
    totalEntries,
    h,
    getRowCount,
  );
  if (
    comparePos(
      { entryIdx: scrollTop, rowOffset: scrollRowOffset },
      maxTop,
    ) > 0
  ) {
    scrollTop = maxTop.entryIdx;
    scrollRowOffset = maxTop.rowOffset;
  }

  return { selectedIndex, scrollTop, scrollRowOffset };
}

/**
 * Returns true if the last entry is selected and its final wrapped row is visible.
 */
export function isAtWrappedBottom(
  state: WrappedScrollState,
  totalEntries: number,
  bodyH: number,
  getRowCount: RowCountFn,
): boolean {
  if (totalEntries <= 0) return true;
  const h = Math.max(1, bodyH);
  const lastIdx = totalEntries - 1;
  if (state.selectedIndex < lastIdx) return false;

  const topPos: VisualPos = {
    entryIdx: state.scrollTop,
    rowOffset: state.scrollRowOffset,
  };
  const bottomPos = stepPosForward(
    topPos,
    h - 1,
    totalEntries,
    getRowCount,
  );
  const lastRowPos: VisualPos = {
    entryIdx: lastIdx,
    rowOffset: safeRowCount(getRowCount, lastIdx) - 1,
  };
  return comparePos(lastRowPos, bottomPos) <= 0;
}

/**
 * Perform a single wrapped vertical scroll step (+1 down, -1 up).
 *
 * - If the currently selected entry extends beyond the viewport in the scroll direction,
 *   scroll 1 wrapped visual row without changing `selectedIndex`.
 * - Once at the end (scrolling down) or start (scrolling up) of the selected entry,
 *   move `selectedIndex` to the next/previous entry:
 *   - If the newly selected entry fits within `bodyH`, ensure ALL of its wrapped rows are visible.
 *   - If the newly selected entry is taller than `bodyH`, align its start to the top (going down)
 *     or its end to the bottom (going up) so subsequent steps scroll through it 1 wrapped row at a time.
 */
export function stepWrappedScroll(
  rawState: WrappedScrollState,
  dir: 1 | -1,
  totalEntries: number,
  bodyH: number,
  getRowCount: RowCountFn,
): WrappedScrollState {
  if (totalEntries <= 0) {
    return { selectedIndex: 0, scrollTop: 0, scrollRowOffset: 0 };
  }
  const h = Math.max(1, bodyH);
  const state = clampWrappedScrollState(
    rawState,
    totalEntries,
    h,
    getRowCount,
  );

  const topPos: VisualPos = {
    entryIdx: state.scrollTop,
    rowOffset: state.scrollRowOffset,
  };
  const bottomPos = stepPosForward(
    topPos,
    h - 1,
    totalEntries,
    getRowCount,
  );

  const curCount = safeRowCount(getRowCount, state.selectedIndex);
  const selStart: VisualPos = {
    entryIdx: state.selectedIndex,
    rowOffset: 0,
  };
  const selEnd: VisualPos = {
    entryIdx: state.selectedIndex,
    rowOffset: curCount - 1,
  };

  if (dir === 1) {
    // If the selected entry is visible (or starts above) and its bottom extends below the viewport,
    // scroll down 1 wrapped line without advancing to the next entry yet.
    if (
      comparePos(selEnd, bottomPos) > 0 &&
      comparePos(selStart, bottomPos) <= 0
    ) {
      const nextTop = stepPosForward(
        topPos,
        1,
        totalEntries,
        getRowCount,
      );
      return clampWrappedScrollState(
        {
          selectedIndex: state.selectedIndex,
          scrollTop: nextTop.entryIdx,
          scrollRowOffset: nextTop.rowOffset,
        },
        totalEntries,
        h,
        getRowCount,
      );
    }

    // Already at the end of the selected entry: move to the next entry if one exists.
    if (state.selectedIndex >= totalEntries - 1) {
      return state;
    }

    const nextSel = state.selectedIndex + 1;
    const nextCount = safeRowCount(getRowCount, nextSel);
    const nextStart: VisualPos = { entryIdx: nextSel, rowOffset: 0 };
    const nextEnd: VisualPos = {
      entryIdx: nextSel,
      rowOffset: nextCount - 1,
    };

    let nextTop = topPos;
    if (nextCount > h) {
      // Entry cannot fit in the viewport: show from its first wrapped line.
      nextTop = nextStart;
    } else if (comparePos(nextEnd, bottomPos) > 0) {
      // Align the last wrapped line of the newly selected entry to the bottom of the viewport.
      nextTop = stepPosBackward(nextEnd, h - 1, getRowCount);
    } else if (comparePos(nextStart, topPos) < 0) {
      nextTop = nextStart;
    }

    return clampWrappedScrollState(
      {
        selectedIndex: nextSel,
        scrollTop: nextTop.entryIdx,
        scrollRowOffset: nextTop.rowOffset,
      },
      totalEntries,
      h,
      getRowCount,
    );
  }

  // dir === -1 (scrolling UP)
  // If the selected entry is visible (or ends below) and its top extends above the viewport,
  // scroll up 1 wrapped line without moving to the previous entry yet.
  if (
    comparePos(selStart, topPos) < 0 &&
    comparePos(selEnd, topPos) >= 0
  ) {
    const nextTop = stepPosBackward(topPos, 1, getRowCount);
    return clampWrappedScrollState(
      {
        selectedIndex: state.selectedIndex,
        scrollTop: nextTop.entryIdx,
        scrollRowOffset: nextTop.rowOffset,
      },
      totalEntries,
      h,
      getRowCount,
    );
  }

  // Already at the start of the selected entry: move to the previous entry if one exists.
  if (state.selectedIndex <= 0) {
    return state;
  }

  const nextSel = state.selectedIndex - 1;
  const nextCount = safeRowCount(getRowCount, nextSel);
  const nextStart: VisualPos = { entryIdx: nextSel, rowOffset: 0 };
  const nextEnd: VisualPos = {
    entryIdx: nextSel,
    rowOffset: nextCount - 1,
  };

  let nextTop = topPos;
  if (nextCount > h) {
    // Entry cannot fit in the viewport: show ending at its last wrapped line.
    nextTop = stepPosBackward(nextEnd, h - 1, getRowCount);
  } else if (comparePos(nextStart, topPos) < 0) {
    // Align the first wrapped line of the newly selected entry to the top of the viewport.
    nextTop = nextStart;
  } else if (comparePos(nextEnd, bottomPos) > 0) {
    nextTop = stepPosBackward(nextEnd, h - 1, getRowCount);
  }

  return clampWrappedScrollState(
    {
      selectedIndex: nextSel,
      scrollTop: nextTop.entryIdx,
      scrollRowOffset: nextTop.rowOffset,
    },
    totalEntries,
    h,
    getRowCount,
  );
}

/**
 * Scroll `delta` steps in wrapped mode (positive = down, negative = up),
 * memoizing entry row counts across the step loop.
 */
export function scrollWrapped(
  state: WrappedScrollState,
  delta: number,
  totalEntries: number,
  bodyH: number,
  getRowCount: RowCountFn,
): WrappedScrollState {
  if (totalEntries <= 0) {
    return { selectedIndex: 0, scrollTop: 0, scrollRowOffset: 0 };
  }
  const cache = new Map<number, number>();
  const cachedRowCount: RowCountFn = (idx) => {
    let v = cache.get(idx);
    if (v === undefined) {
      v = safeRowCount(getRowCount, idx);
      cache.set(idx, v);
    }
    return v;
  };

  if (delta === 0) {
    return clampWrappedScrollState(
      state,
      totalEntries,
      bodyH,
      cachedRowCount,
    );
  }

  const dir: 1 | -1 = delta > 0 ? 1 : -1;
  const steps = Math.abs(delta);
  let cur = clampWrappedScrollState(
    state,
    totalEntries,
    bodyH,
    cachedRowCount,
  );
  for (let i = 0; i < steps; i++) {
    const next = stepWrappedScroll(
      cur,
      dir,
      totalEntries,
      bodyH,
      cachedRowCount,
    );
    if (
      next.selectedIndex === cur.selectedIndex &&
      next.scrollTop === cur.scrollTop &&
      next.scrollRowOffset === cur.scrollRowOffset
    ) {
      break;
    }
    cur = next;
  }
  return cur;
}

/**
 * Ensure `selectedIndex` is visible during render when not auto-following.
 * Only adjusts the viewport if `selectedIndex` is completely off-screen (e.g. after a filter
 * change or terminal resize) so partially visible clicked rows or mid-scrolled tall entries
 * do not jump unexpectedly.
 */
export function ensureSelectedVisibleInWrappedWindow(
  rawState: WrappedScrollState,
  totalEntries: number,
  bodyH: number,
  getRowCount: RowCountFn,
): WrappedScrollState {
  if (totalEntries <= 0) {
    return { selectedIndex: 0, scrollTop: 0, scrollRowOffset: 0 };
  }
  const h = Math.max(1, bodyH);
  const state = clampWrappedScrollState(
    rawState,
    totalEntries,
    h,
    getRowCount,
  );

  const topPos: VisualPos = {
    entryIdx: state.scrollTop,
    rowOffset: state.scrollRowOffset,
  };
  const bottomPos = stepPosForward(
    topPos,
    h - 1,
    totalEntries,
    getRowCount,
  );
  const selCount = safeRowCount(getRowCount, state.selectedIndex);
  const selStart: VisualPos = {
    entryIdx: state.selectedIndex,
    rowOffset: 0,
  };
  const selEnd: VisualPos = {
    entryIdx: state.selectedIndex,
    rowOffset: selCount - 1,
  };

  if (comparePos(selEnd, topPos) < 0) {
    // Completely above the viewport
    return clampWrappedScrollState(
      {
        selectedIndex: state.selectedIndex,
        scrollTop: selStart.entryIdx,
        scrollRowOffset: selStart.rowOffset,
      },
      totalEntries,
      h,
      getRowCount,
    );
  }

  if (comparePos(selStart, bottomPos) > 0) {
    // Completely below the viewport
    const nextTop =
      selCount > h
        ? selStart
        : stepPosBackward(selEnd, h - 1, getRowCount);
    return clampWrappedScrollState(
      {
        selectedIndex: state.selectedIndex,
        scrollTop: nextTop.entryIdx,
        scrollRowOffset: nextTop.rowOffset,
      },
      totalEntries,
      h,
      getRowCount,
    );
  }

  return state;
}

/**
 * Determine whether a view should auto-follow new log entries after a scroll action.
 * Any upward scroll or any scroll position that is not at the bottom disables auto-follow
 * so incoming logs do not move the viewport. Scrolling down to the bottom re-enables
 * auto-follow unless the view is paused.
 */
export function nextAutoFollowAfterScroll(
  delta: number,
  isAtBottom: boolean,
  paused: boolean,
): boolean {
  if (delta < 0 || !isAtBottom) return false;
  return !paused;
}

/**
 * Compute the next scroll state for an unwrapped (1 visual row per entry) viewport.
 */
export function scrollUnwrapped(
  state: { selectedIndex: number; scrollTop: number },
  delta: number,
  totalEntries: number,
  bodyH: number,
): { selectedIndex: number; scrollTop: number; isAtBottom: boolean } {
  if (totalEntries <= 0) {
    return { selectedIndex: 0, scrollTop: 0, isAtBottom: true };
  }
  const h = Math.max(1, bodyH);
  const maxIdx = totalEntries - 1;
  const selectedIndex = Math.max(
    0,
    Math.min(maxIdx, state.selectedIndex + delta),
  );
  let scrollTop = state.scrollTop;

  // Keep selectedIndex visible inside [scrollTop, scrollTop + h - 1]
  if (selectedIndex < scrollTop) {
    scrollTop = selectedIndex;
  } else if (selectedIndex >= scrollTop + h) {
    scrollTop = selectedIndex - h + 1;
  }

  const maxScroll = Math.max(0, totalEntries - h);
  scrollTop = Math.max(0, Math.min(maxScroll, scrollTop));

  const isAtBottom =
    scrollTop >= maxScroll && selectedIndex >= maxIdx;
  return { selectedIndex, scrollTop, isAtBottom };
}

/**
 * Center a target entry in a wrapped viewport (or align its top to the viewport top
 * if it is taller than `bodyH`).
 */
export function centerWrappedEntry(
  entryIdx: number,
  totalEntries: number,
  bodyH: number,
  getRowCount: RowCountFn,
): WrappedScrollState {
  if (totalEntries <= 0) {
    return { selectedIndex: 0, scrollTop: 0, scrollRowOffset: 0 };
  }
  const h = Math.max(1, bodyH);
  const target = Math.max(0, Math.min(totalEntries - 1, entryIdx));
  const count = safeRowCount(getRowCount, target);
  const rowsAbove = count >= h ? 0 : Math.floor((h - count) / 2);
  const topPos = stepPosBackward(
    { entryIdx: target, rowOffset: 0 },
    rowsAbove,
    getRowCount,
  );
  return clampWrappedScrollState(
    {
      selectedIndex: target,
      scrollTop: topPos.entryIdx,
      scrollRowOffset: topPos.rowOffset,
    },
    totalEntries,
    h,
    getRowCount,
  );
}
