export interface CharSelection {
  paneIdx: number;
  startRow: number;
  startCol: number;
  endRow: number;
  endCol: number;
  active: boolean;
}

export interface NormalizedRange {
  startRow: number;
  startCol: number;
  endRow: number;
  endCol: number;
}

export function normalizeSelection(
  startRow: number,
  startCol: number,
  endRow: number,
  endCol: number,
): NormalizedRange {
  if (
    startRow < endRow ||
    (startRow === endRow && startCol <= endCol)
  ) {
    return { startRow, startCol, endRow, endCol };
  }
  return {
    startRow: endRow,
    startCol: endCol,
    endRow: startRow,
    endCol: startCol,
  };
}

/**
 * Extract selected text across visible pane rows.
 * Rows belonging to the same wrapped log entry are joined without inserting a newline,
 * so selecting a wrapped UUID or URL produces the exact unbroken string.
 */
export function extractSelectedText(
  rowTexts: string[],
  rowEntryIndices: number[],
  startRow: number,
  startCol: number,
  endRow: number,
  endCol: number,
): string {
  if (rowTexts.length === 0) return "";
  const norm = normalizeSelection(startRow, startCol, endRow, endCol);
  const rStart = Math.max(
    0,
    Math.min(rowTexts.length - 1, norm.startRow),
  );
  const rEnd = Math.max(
    0,
    Math.min(rowTexts.length - 1, norm.endRow),
  );

  let result = "";
  let prevEntryIdx: number | undefined = undefined;

  for (let r = rStart; r <= rEnd; r++) {
    const line = rowTexts[r] ?? "";
    const lo = r === rStart ? Math.max(0, norm.startCol) : 0;
    const hi =
      r === rEnd
        ? Math.min(line.length, norm.endCol + 1)
        : line.length;
    const slice = lo < hi ? line.slice(lo, hi) : "";

    const entryIdx = rowEntryIndices[r];
    if (r > rStart) {
      if (entryIdx !== undefined && entryIdx === prevEntryIdx) {
        // Same wrapped log entry — join directly with no newline
        result += slice;
      } else {
        result += "\n" + slice;
      }
    } else {
      result = slice;
    }
    prevEntryIdx = entryIdx;
  }

  return result;
}

const TOKEN_CHAR_RE = /[A-Za-z0-9_-]/;

/**
 * Expand a click at (row, col) to the surrounding token (e.g. a UUID, correlation ID, or word),
 * even if that token wraps across consecutive visible rows of the same log entry.
 */
export function extractTokenAtPosition(
  rowTexts: string[],
  rowEntryIndices: number[],
  row: number,
  col: number,
): {
  text: string;
  startRow: number;
  startCol: number;
  endRow: number;
  endCol: number;
} | null {
  if (row < 0 || row >= rowTexts.length) return null;
  const entryIdx = rowEntryIndices[row];
  if (entryIdx === undefined) return null;

  // Find contiguous visible rows belonging to this same log entry
  let firstRow = row;
  while (firstRow > 0 && rowEntryIndices[firstRow - 1] === entryIdx) {
    firstRow--;
  }
  let lastRow = row;
  while (
    lastRow < rowTexts.length - 1 &&
    rowEntryIndices[lastRow + 1] === entryIdx
  ) {
    lastRow++;
  }

  // Build flat text and row offset table
  const rowOffsets: Array<{
    row: number;
    start: number;
    len: number;
  }> = [];
  let flat = "";
  for (let r = firstRow; r <= lastRow; r++) {
    const t = rowTexts[r] ?? "";
    rowOffsets.push({ row: r, start: flat.length, len: t.length });
    flat += t;
  }

  const clickedRowMeta = rowOffsets.find((m) => m.row === row);
  if (!clickedRowMeta || col < 0 || col >= clickedRowMeta.len)
    return null;

  const flatPos = clickedRowMeta.start + col;
  if (!TOKEN_CHAR_RE.test(flat[flatPos] ?? "")) return null;

  let lo = flatPos;
  while (lo > 0 && TOKEN_CHAR_RE.test(flat[lo - 1])) lo--;
  let hi = flatPos;
  while (hi < flat.length - 1 && TOKEN_CHAR_RE.test(flat[hi + 1]))
    hi++;

  const mapOffset = (
    offset: number,
  ): { row: number; col: number } => {
    for (const m of rowOffsets) {
      if (offset >= m.start && offset < m.start + m.len) {
        return { row: m.row, col: offset - m.start };
      }
    }
    const last = rowOffsets[rowOffsets.length - 1];
    return { row: last.row, col: Math.max(0, last.len - 1) };
  };

  const startPos = mapOffset(lo);
  const endPos = mapOffset(hi);

  return {
    text: flat.slice(lo, hi + 1),
    startRow: startPos.row,
    startCol: startPos.col,
    endRow: endPos.row,
    endCol: endPos.col,
  };
}

/**
 * Get the highlighted column range [lo, hi] (inclusive) on a specific row, or null if not selected.
 */
export function getRowSelectionColumns(
  sel: CharSelection | null,
  paneIdx: number,
  row: number,
  rowWidth: number,
): { lo: number; hi: number } | null {
  if (!sel || !sel.active || sel.paneIdx !== paneIdx) return null;
  const norm = normalizeSelection(
    sel.startRow,
    sel.startCol,
    sel.endRow,
    sel.endCol,
  );
  if (row < norm.startRow || row > norm.endRow) return null;
  const lo = row === norm.startRow ? Math.max(0, norm.startCol) : 0;
  const hi =
    row === norm.endRow
      ? Math.min(rowWidth - 1, norm.endCol)
      : rowWidth - 1;
  if (lo > hi) return null;
  return { lo, hi };
}
