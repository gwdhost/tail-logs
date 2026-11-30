export type InputEvent =
  | {
      type: "key";
      name: string;
      char?: string;
      ctrl?: boolean;
      shift?: boolean;
      cmd?: boolean;
    }
  | {
      type: "mouse";
      action:
        | "press"
        | "drag"
        | "release"
        | "wheelUp"
        | "wheelDown"
        | "wheelLeft"
        | "wheelRight";
      x: number;
      y: number;
    };

function decodeCsiUKey(
  codepoint: number,
  modParam: number,
): InputEvent | null {
  const mods = Math.max(0, modParam - 1);
  const shift = Boolean(mods & 1);
  const ctrl = Boolean(mods & 4);
  const cmd = Boolean(mods & 8);

  if (codepoint === 27)
    return { type: "key", name: "escape", shift, ctrl, cmd };
  if (codepoint === 13 || codepoint === 10)
    return { type: "key", name: "enter", shift, ctrl, cmd };
  if (codepoint === 9)
    return { type: "key", name: "tab", shift, ctrl, cmd };
  if (codepoint === 127 || codepoint === 8)
    return { type: "key", name: "backspace", shift, ctrl, cmd };

  if (codepoint >= 32 && codepoint <= 0x10ffff) {
    let ch = String.fromCodePoint(codepoint);
    if (shift && ch.length === 1 && ch >= "a" && ch <= "z") {
      ch = ch.toUpperCase();
    }
    const name = ctrl || cmd ? ch.toLowerCase() : ch;
    return {
      type: "key",
      name,
      ...(ctrl || cmd ? {} : { char: ch }),
      ...(ctrl ? { ctrl: true } : {}),
      ...(shift ? { shift: true } : {}),
      ...(cmd ? { cmd: true } : {}),
    };
  }
  return null;
}

/**
 * Parse raw stdin data chunks into structured keyboard and SGR mouse events.
 */
export function parseInputChunk(data: Buffer): InputEvent[] {
  const str = data.toString("utf8");
  const events: InputEvent[] = [];
  let i = 0;

  while (i < str.length) {
    const ch = str[i];

    // SGR mouse sequence: \x1b[<btn;x;yM or m
    if (ch === "\x1b" && str[i + 1] === "[" && str[i + 2] === "<") {
      const m = /^\x1b\[<(\d+);(\d+);(\d+)([Mm])/.exec(str.slice(i));
      if (m) {
        const btn = Number(m[1]);
        const x = Number(m[2]);
        const y = Number(m[3]);
        const kind = m[4];
        if (btn === 64) {
          events.push({ type: "mouse", action: "wheelUp", x, y });
        } else if (btn === 65) {
          events.push({ type: "mouse", action: "wheelDown", x, y });
        } else if (btn === 66) {
          events.push({ type: "mouse", action: "wheelLeft", x, y });
        } else if (btn === 67) {
          events.push({ type: "mouse", action: "wheelRight", x, y });
        } else if (btn === 32 && kind === "M") {
          events.push({ type: "mouse", action: "drag", x, y });
        } else if (btn === 0 && kind === "M") {
          events.push({ type: "mouse", action: "press", x, y });
        } else if (btn === 0 && kind === "m") {
          events.push({ type: "mouse", action: "release", x, y });
        }
        i += m[0].length;
        continue;
      }
    }

    // ANSI SS3 sequences (\x1bO...) used by application-mode cursor keys (tmux, screen, some terminals)
    if (ch === "\x1b" && str[i + 1] === "O") {
      const code = str[i + 2];
      if (code === "A") {
        events.push({ type: "key", name: "up" });
        i += 3;
        continue;
      }
      if (code === "B") {
        events.push({ type: "key", name: "down" });
        i += 3;
        continue;
      }
      if (code === "C") {
        events.push({ type: "key", name: "right" });
        i += 3;
        continue;
      }
      if (code === "D") {
        events.push({ type: "key", name: "left" });
        i += 3;
        continue;
      }
      if (code === "H") {
        events.push({ type: "key", name: "home" });
        i += 3;
        continue;
      }
      if (code === "F") {
        events.push({ type: "key", name: "end" });
        i += 3;
        continue;
      }
    }

    // ANSI CSI sequences (\x1b[...)
    if (ch === "\x1b" && str[i + 1] === "[") {
      const rest = str.slice(i);
      if (rest.startsWith("\x1b[A")) {
        events.push({ type: "key", name: "up" });
        i += 3;
        continue;
      }
      if (rest.startsWith("\x1b[B")) {
        events.push({ type: "key", name: "down" });
        i += 3;
        continue;
      }
      if (rest.startsWith("\x1b[1;2C")) {
        events.push({ type: "key", name: "right", shift: true });
        i += 6;
        continue;
      }
      if (rest.startsWith("\x1b[1;2D")) {
        events.push({ type: "key", name: "left", shift: true });
        i += 6;
        continue;
      }
      if (rest.startsWith("\x1b[C")) {
        events.push({ type: "key", name: "right" });
        i += 3;
        continue;
      }
      if (rest.startsWith("\x1b[D")) {
        events.push({ type: "key", name: "left" });
        i += 3;
        continue;
      }
      if (rest.startsWith("\x1b[Z")) {
        events.push({ type: "key", name: "tab", shift: true });
        i += 3;
        continue;
      }
      if (rest.startsWith("\x1b[5~")) {
        events.push({ type: "key", name: "pageup" });
        i += 4;
        continue;
      }
      if (rest.startsWith("\x1b[6~")) {
        events.push({ type: "key", name: "pagedown" });
        i += 4;
        continue;
      }
      if (
        rest.startsWith("\x1b[H") ||
        rest.startsWith("\x1b[1~") ||
        rest.startsWith("\x1b[7~")
      ) {
        events.push({ type: "key", name: "home" });
        i += rest.startsWith("\x1b[H") ? 3 : 4;
        continue;
      }
      if (
        rest.startsWith("\x1b[F") ||
        rest.startsWith("\x1b[4~") ||
        rest.startsWith("\x1b[8~")
      ) {
        events.push({ type: "key", name: "end" });
        i += rest.startsWith("\x1b[F") ? 3 : 4;
        continue;
      }
      if (rest.startsWith("\x1b[3~")) {
        events.push({ type: "key", name: "delete" });
        i += 4;
        continue;
      }
      // Kitty keyboard protocol / CSI u: \x1b[<codepoint>(:<subparams>)?(;<modifiers>(:<event>)?)?u
      const csiU = /^\x1b\[(\d+)(?::\d+)*(?:;(\d+)(?::\d+)*)?u/.exec(
        rest,
      );
      if (csiU) {
        const decoded = decodeCsiUKey(
          Number(csiU[1]),
          Number(csiU[2] || "1"),
        );
        if (decoded) events.push(decoded);
        i += csiU[0].length;
        continue;
      }
      // xterm modifyOtherKeys: \x1b[27;<modifiers>;<codepoint>~
      const modOther = /^\x1b\[27;(\d+);(\d+)~/.exec(rest);
      if (modOther) {
        const decoded = decodeCsiUKey(
          Number(modOther[2]),
          Number(modOther[1]),
        );
        if (decoded) events.push(decoded);
        i += modOther[0].length;
        continue;
      }
      // Skip unrecognized CSI sequence
      const csi = /^\x1b\[[0-9;?]*[a-zA-Z~]/.exec(rest);
      if (csi) {
        i += csi[0].length;
        continue;
      }
    }

    // Standalone Escape
    if (ch === "\x1b") {
      events.push({ type: "key", name: "escape" });
      i += 1;
      continue;
    }

    const code = ch.charCodeAt(0);

    if (code === 3) {
      events.push({ type: "key", name: "c", ctrl: true });
    } else if (code === 4) {
      events.push({ type: "key", name: "d", ctrl: true });
    } else if (code === 18) {
      events.push({ type: "key", name: "r", ctrl: true });
    } else if (code === 21) {
      events.push({ type: "key", name: "u", ctrl: true });
    } else if (code === 9) {
      events.push({ type: "key", name: "tab" });
    } else if (code === 13 || code === 10) {
      events.push({ type: "key", name: "enter" });
    } else if (code === 127 || code === 8) {
      events.push({ type: "key", name: "backspace" });
    } else if (code >= 32) {
      events.push({ type: "key", name: ch, char: ch });
    }

    i += 1;
  }

  return events;
}
