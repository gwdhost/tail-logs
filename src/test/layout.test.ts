import assert from "node:assert/strict";
import { describe, it } from "node:test";
import { computePaneRects, pointInRect } from "../tui/layout.js";

describe("layout", () => {
  const area = { x: 1, y: 2, width: 100, height: 40 };

  it("splits vertically across columns covering exact width", () => {
    const rects = computePaneRects(3, area, "vertical", null);
    assert.equal(rects.length, 3);
    const totalW = rects.reduce((sum, r) => sum + (r?.width ?? 0), 0);
    assert.equal(totalW, 100);
    assert.equal(rects[0]?.x, 1);
    assert.equal(rects[1]?.x, 1 + rects[0]!.width);
    assert.equal(rects[2]?.x, 1 + rects[0]!.width + rects[1]!.width);
  });

  it("splits horizontally across rows covering exact height", () => {
    const rects = computePaneRects(3, area, "horizontal", null);
    const totalH = rects.reduce(
      (sum, r) => sum + (r?.height ?? 0),
      0,
    );
    assert.equal(totalH, 40);
  });

  it("computes 2x2 grid for 4 panes", () => {
    const rects = computePaneRects(4, area, "grid", null);
    assert.equal(rects.length, 4);
    assert.deepEqual(rects[0], { x: 1, y: 2, width: 50, height: 20 });
    assert.deepEqual(rects[1], {
      x: 51,
      y: 2,
      width: 50,
      height: 20,
    });
    assert.deepEqual(rects[2], {
      x: 1,
      y: 22,
      width: 50,
      height: 20,
    });
    assert.deepEqual(rects[3], {
      x: 51,
      y: 22,
      width: 50,
      height: 20,
    });
  });

  it("maximizes zoomed pane and hides others", () => {
    const rects = computePaneRects(3, area, "vertical", 1);
    assert.equal(rects[0], null);
    assert.deepEqual(rects[1], area);
    assert.equal(rects[2], null);
    assert.equal(pointInRect(10, 10, rects[1]), true);
    assert.equal(pointInRect(10, 10, rects[0]), false);
  });
});
