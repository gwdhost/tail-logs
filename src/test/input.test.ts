import assert from "node:assert/strict";
import { describe, it } from "node:test";
import { parseInputChunk } from "../tui/input.js";

describe("input parser", () => {
  it("parses horizontal mouse wheel events (SGR 66/67)", () => {
    const left = parseInputChunk(Buffer.from("\x1b[<66;12;8M"));
    const right = parseInputChunk(Buffer.from("\x1b[<67;12;8M"));
    assert.deepEqual(left, [
      { type: "mouse", action: "wheelLeft", x: 12, y: 8 },
    ]);
    assert.deepEqual(right, [
      { type: "mouse", action: "wheelRight", x: 12, y: 8 },
    ]);
  });

  it("parses Shift+Left and Shift+Right arrow keys", () => {
    const shiftLeft = parseInputChunk(Buffer.from("\x1b[1;2D"));
    const shiftRight = parseInputChunk(Buffer.from("\x1b[1;2C"));
    assert.deepEqual(shiftLeft, [
      { type: "key", name: "left", shift: true },
    ]);
    assert.deepEqual(shiftRight, [
      { type: "key", name: "right", shift: true },
    ]);
  });

  it("parses Cmd+C via Kitty CSI u and xterm modifyOtherKeys", () => {
    const kittyCmdC = parseInputChunk(Buffer.from("\x1b[99;9u"));
    const xtermCmdC = parseInputChunk(Buffer.from("\x1b[27;9;99~"));
    assert.deepEqual(kittyCmdC, [
      { type: "key", name: "c", cmd: true },
    ]);
    assert.deepEqual(xtermCmdC, [
      { type: "key", name: "c", cmd: true },
    ]);

    const kittyCtrlC = parseInputChunk(Buffer.from("\x1b[99;5u"));
    assert.deepEqual(kittyCtrlC, [
      { type: "key", name: "c", ctrl: true },
    ]);

    const kittyShiftW = parseInputChunk(Buffer.from("\x1b[119;2u"));
    assert.deepEqual(kittyShiftW, [
      { type: "key", name: "W", char: "W", shift: true },
    ]);
  });

  it("parses mouse drag and release events (SGR 32/0m)", () => {
    const drag = parseInputChunk(Buffer.from("\x1b[<32;15;10M"));
    const release = parseInputChunk(Buffer.from("\x1b[<0;15;10m"));
    assert.deepEqual(drag, [
      { type: "mouse", action: "drag", x: 15, y: 10 },
    ]);
    assert.deepEqual(release, [
      { type: "mouse", action: "release", x: 15, y: 10 },
    ]);
  });

  it("parses SS3 cursor keys, rxvt Home/End, and Kitty CSI u subparameters", () => {
    assert.deepEqual(
      parseInputChunk(
        Buffer.from("\x1bOA\x1bOB\x1bOC\x1bOD\x1bOH\x1bOF"),
      ),
      [
        { type: "key", name: "up" },
        { type: "key", name: "down" },
        { type: "key", name: "right" },
        { type: "key", name: "left" },
        { type: "key", name: "home" },
        { type: "key", name: "end" },
      ],
    );
    assert.deepEqual(parseInputChunk(Buffer.from("\x1b[7~\x1b[8~")), [
      { type: "key", name: "home" },
      { type: "key", name: "end" },
    ]);
    assert.deepEqual(
      parseInputChunk(Buffer.from("\x1b[99:67;9:1u")),
      [{ type: "key", name: "c", cmd: true }],
    );
  });
});
