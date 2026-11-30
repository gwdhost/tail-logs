import { spawnSync } from "node:child_process";

export const ANSI = {
  reset: "\x1b[0m",
  bold: "\x1b[1m",
  dim: "\x1b[2m",
  italic: "\x1b[3m",
  underline: "\x1b[4m",
  inverse: "\x1b[7m",

  // Foreground colors
  black: "\x1b[30m",
  red: "\x1b[31m",
  green: "\x1b[32m",
  yellow: "\x1b[33m",
  blue: "\x1b[34m",
  magenta: "\x1b[35m",
  cyan: "\x1b[36m",
  white: "\x1b[37m",
  gray: "\x1b[90m",
  brightRed: "\x1b[91m",
  brightGreen: "\x1b[92m",
  brightYellow: "\x1b[93m",
  brightBlue: "\x1b[94m",
  brightMagenta: "\x1b[95m",
  brightCyan: "\x1b[96m",
  brightWhite: "\x1b[97m",

  // Background colors
  bgBlack: "\x1b[40m",
  bgRed: "\x1b[41m",
  bgGreen: "\x1b[42m",
  bgYellow: "\x1b[43m",
  bgBlue: "\x1b[44m",
  bgMagenta: "\x1b[45m",
  bgCyan: "\x1b[46m",
  bgWhite: "\x1b[47m",
  bgGray: "\x1b[100m",
  bgDark: "\x1b[48;5;235m",
  bgDarkActive: "\x1b[48;5;237m",
  bgHighlight: "\x1b[48;5;220m",

  // Screen & cursor controls
  enterAltScreen: "\x1b[?1049h",
  leaveAltScreen: "\x1b[?1049l",
  hideCursor: "\x1b[?25l",
  showCursor: "\x1b[?25h",
  clearScreen: "\x1b[2J\x1b[H",
  enableMouse: "\x1b[?1000h\x1b[?1002h\x1b[?1006h",
  disableMouse: "\x1b[?1006l\x1b[?1002l\x1b[?1000l",
  enableKittyKeys: "\x1b[>1u",
  disableKittyKeys: "\x1b[<u",
  syncStart: "\x1b[?2026h",
  syncEnd: "\x1b[?2026l",
} as const;

const ANSI_STRIP_RE = /\x1b\[[0-9;]*[a-zA-Z]/g;

export function moveTo(row: number, col: number): string {
  return `\x1b[${Math.max(1, row)};${Math.max(1, col)}H`;
}

export function stripAnsi(str: string): string {
  return str.replace(ANSI_STRIP_RE, "");
}

export function visibleLength(str: string): number {
  return stripAnsi(str).length;
}

/**
 * Truncate a plain string (no ANSI) to fit maxWidth columns.
 */
export function truncatePlain(str: string, maxWidth: number): string {
  if (maxWidth <= 0) return "";
  if (str.length <= maxWidth) return str;
  if (maxWidth === 1) return "…";
  return str.slice(0, maxWidth - 1) + "…";
}

/**
 * Pad or truncate a plain string to exact width.
 */
export function fitPlain(str: string, width: number): string {
  if (width <= 0) return "";
  const t = truncatePlain(str, width);
  if (t.length < width) return t + " ".repeat(width - t.length);
  return t;
}

/**
 * Pad an ANSI-styled string on the right so its visible length equals `width`.
 * If it exceeds `width`, falls back to truncating the stripped version safely.
 */
export function padAnsiRight(str: string, width: number): string {
  const vLen = visibleLength(str);
  if (vLen === width) return str;
  if (vLen < width) return str + " ".repeat(width - vLen);
  return truncatePlain(stripAnsi(str), width);
}

/**
 * Highlight occurrences of `query` in a plain string using yellow background + black text.
 * In plain-text mode, ignores `!exclude` terms and highlights all positive terms.
 */
export function highlightMatches(
  text: string,
  query: string,
  useRegex: boolean,
  baseColor: string,
): string {
  if (!query.trim()) return baseColor + text + ANSI.reset;

  let re: RegExp;
  if (useRegex) {
    try {
      re = new RegExp(query, "gi");
    } catch {
      const escaped = query.replace(/[.*+?^${}()|[\]\\]/g, "\\$&");
      re = new RegExp(escaped, "gi");
    }
  } else {
    const positiveTerms = query
      .trim()
      .split(/\s+/)
      .filter(
        (t) => t.length > 0 && !(t.startsWith("!") && t.length > 1),
      )
      .map((t) => t.replace(/[.*+?^${}()|[\]\\]/g, "\\$&"));
    if (positiveTerms.length === 0) {
      return baseColor + text + ANSI.reset;
    }
    re = new RegExp(positiveTerms.join("|"), "gi");
  }

  let result = "";
  let lastIndex = 0;
  let match: RegExpExecArray | null;

  while ((match = re.exec(text)) !== null) {
    if (match[0].length === 0) {
      re.lastIndex += 1;
      continue;
    }
    if (match.index > lastIndex) {
      result += baseColor + text.slice(lastIndex, match.index);
    }
    result +=
      ANSI.bgHighlight +
      ANSI.black +
      ANSI.bold +
      match[0] +
      ANSI.reset;
    lastIndex = match.index + match[0].length;
  }

  if (lastIndex < text.length) {
    result += baseColor + text.slice(lastIndex);
  }

  return result + ANSI.reset;
}

/**
 * Word-wrap a plain line to a fixed width for the Inspector Modal.
 */
export function wrapLine(line: string, width: number): string[] {
  if (width <= 1) return [line];
  if (line.length <= width) return [line];
  const result: string[] = [];
  let pos = 0;
  while (pos < line.length) {
    result.push(line.slice(pos, pos + width));
    pos += width;
  }
  return result;
}

/**
 * Copy text to system clipboard (macOS pbcopy, Windows clip, Linux wl-copy/xclip/xsel, plus OSC 52 fallback).
 */
export function copyToClipboard(text: string): boolean {
  let ok = false;
  if (process.platform === "darwin") {
    const res = spawnSync("/usr/bin/pbcopy", [], {
      input: text,
      encoding: "utf8",
    });
    ok = res.status === 0;
    if (!ok) {
      const res2 = spawnSync("pbcopy", [], {
        input: text,
        encoding: "utf8",
      });
      ok = res2.status === 0;
    }
  } else if (process.platform === "win32") {
    const res = spawnSync("clip", [], {
      input: text,
      encoding: "utf8",
    });
    ok = res.status === 0;
  } else {
    for (const [cmd, args] of [
      ["wl-copy", []],
      ["xclip", ["-selection", "clipboard"]],
      ["xsel", ["--clipboard", "--input"]],
    ] as const) {
      const res = spawnSync(cmd, args, {
        input: text,
        encoding: "utf8",
      });
      if (res.status === 0) {
        ok = true;
        break;
      }
    }
  }

  // Also emit OSC 52 clipboard sequence (supported by iTerm2, Ghostty, WezTerm, Kitty, Windows Terminal, tmux)
  if (process.stdout.isTTY) {
    try {
      const b64 = Buffer.from(text, "utf8").toString("base64");
      process.stdout.write(`\x1b]52;c;${b64}\x07`);
      ok = true;
    } catch {
      // ignore
    }
  }

  return ok;
}
