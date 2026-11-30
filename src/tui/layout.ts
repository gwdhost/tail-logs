import type { LayoutMode } from "../types.js";

export interface Rect {
  x: number; // 1-based column
  y: number; // 1-based row
  width: number;
  height: number;
}

/**
 * Compute screen rectangles for N panes within the viewport area (below top bar, above footer).
 */
export function computePaneRects(
  count: number,
  area: Rect,
  mode: LayoutMode,
  zoomedIndex: number | null,
): Array<Rect | null> {
  if (count <= 0) return [];

  if (
    zoomedIndex !== null &&
    zoomedIndex >= 0 &&
    zoomedIndex < count
  ) {
    return Array.from({ length: count }, (_, idx) =>
      idx === zoomedIndex ? { ...area } : null,
    );
  }

  if (count === 1) {
    return [{ ...area }];
  }

  if (mode === "vertical") {
    const rects: Rect[] = [];
    const baseWidth = Math.floor(area.width / count);
    let remainder = area.width - baseWidth * count;
    let curX = area.x;

    for (let i = 0; i < count; i++) {
      const w = baseWidth + (remainder > 0 ? 1 : 0);
      if (remainder > 0) remainder--;
      rects.push({
        x: curX,
        y: area.y,
        width: w,
        height: area.height,
      });
      curX += w;
    }
    return rects;
  }

  if (mode === "horizontal") {
    const rects: Rect[] = [];
    const baseHeight = Math.floor(area.height / count);
    let remainder = area.height - baseHeight * count;
    let curY = area.y;

    for (let i = 0; i < count; i++) {
      const h = baseHeight + (remainder > 0 ? 1 : 0);
      if (remainder > 0) remainder--;
      rects.push({
        x: area.x,
        y: curY,
        width: area.width,
        height: h,
      });
      curY += h;
    }
    return rects;
  }

  // Grid layout: ceil(sqrt(count)) columns, rows as needed
  const cols = Math.ceil(Math.sqrt(count));
  const rows = Math.ceil(count / cols);
  const rects: Rect[] = [];

  const baseH = Math.floor(area.height / rows);
  let remH = area.height - baseH * rows;
  let curY = area.y;

  let idx = 0;
  for (let r = 0; r < rows; r++) {
    const h = baseH + (remH > 0 ? 1 : 0);
    if (remH > 0) remH--;

    const itemsInRow = Math.min(cols, count - idx);
    const baseW = Math.floor(area.width / itemsInRow);
    let remW = area.width - baseW * itemsInRow;
    let curX = area.x;

    for (let c = 0; c < itemsInRow; c++) {
      const w = baseW + (remW > 0 ? 1 : 0);
      if (remW > 0) remW--;
      rects.push({ x: curX, y: curY, width: w, height: h });
      curX += w;
      idx++;
    }
    curY += h;
  }

  return rects;
}

export function pointInRect(
  x: number,
  y: number,
  rect: Rect | null,
): boolean {
  if (!rect) return false;
  return (
    x >= rect.x &&
    x < rect.x + rect.width &&
    y >= rect.y &&
    y < rect.y + rect.height
  );
}
