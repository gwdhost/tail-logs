import { execFile } from "node:child_process";
import { promisify } from "node:util";

const execFileAsync = promisify(execFile);

function shellQuote(arg: string): string {
  return `'${arg.replace(/'/g, "'\\''")}'`;
}

function appleScriptEscape(str: string): string {
  return str.replace(/\\/g, "\\\\").replace(/"/g, '\\"');
}

export type SupportedTerminal =
  | "tmux"
  | "wezterm"
  | "kitty"
  | "ghostty"
  | "iterm2"
  | "apple_terminal"
  | "windows_terminal"
  | "gnome_terminal"
  | "konsole"
  | "unknown";

export interface OpenTabResult {
  opened: boolean;
  terminal?: string;
  reason?: string;
}

export type ExecFileFn = (
  file: string,
  args: string[],
  options: { timeout?: number },
) => Promise<{ stdout: string; stderr: string }>;

export interface OpenTabOptions {
  env?: NodeJS.ProcessEnv;
  platform?: NodeJS.Platform;
  exec?: ExecFileFn;
}

/**
 * Detect the active terminal multiplexer or emulator from environment variables.
 */
export function detectTerminal(
  env: NodeJS.ProcessEnv = process.env,
  platform: NodeJS.Platform = process.platform,
): SupportedTerminal {
  if (env.TMUX) return "tmux";

  const termProgram = (env.TERM_PROGRAM || "").toLowerCase();
  const term = (env.TERM || "").toLowerCase();

  if (termProgram === "wezterm" || env.WEZTERM_PANE) return "wezterm";
  if (
    env.KITTY_WINDOW_ID ||
    termProgram === "kitty" ||
    term === "xterm-kitty"
  ) {
    return "kitty";
  }
  if (termProgram === "ghostty" || env.GHOSTTY_RESOURCES_DIR) {
    return "ghostty";
  }

  if (platform === "darwin") {
    if (termProgram.includes("iterm")) return "iterm2";
    if (termProgram.includes("apple_terminal"))
      return "apple_terminal";
  }

  if (platform === "win32" && env.WT_SESSION) {
    return "windows_terminal";
  }

  if (platform === "linux") {
    if (env.GNOME_TERMINAL_SCREEN) return "gnome_terminal";
    if (env.KONSOLE_DBUS_SESSION || env.KONSOLE_VERSION)
      return "konsole";
  }

  return "unknown";
}

/**
 * Opens a new terminal tab/window running the TUI command in the active terminal
 * (tmux, WezTerm, Kitty, Ghostty, iTerm2, Terminal.app, Windows Terminal,
 * GNOME Terminal, Konsole). Falls back cleanly to running inline in any other
 * terminal (Warp, Alacritty, Cursor/VS Code, SSH, etc.).
 */
export async function openInNewTerminalTab(
  cwd: string,
  nodeExecPath: string,
  scriptPath: string,
  options: OpenTabOptions = {},
): Promise<OpenTabResult> {
  const env = options.env ?? process.env;
  const platform = options.platform ?? process.platform;
  const exec: ExecFileFn =
    options.exec ??
    ((file, args, opts) => execFileAsync(file, args, opts));

  const detected = detectTerminal(env, platform);
  const tuiArgs = [scriptPath, "--tui", "--cwd", cwd];
  const rawCommand = `${shellQuote(nodeExecPath)} ${shellQuote(scriptPath)} --tui --cwd ${shellQuote(cwd)}`;
  const shellCommand = `cd ${shellQuote(cwd)} && ${rawCommand} && exit`;
  const escapedShellCmd = appleScriptEscape(shellCommand);
  const escapedRawCmd = appleScriptEscape(rawCommand);
  const escapedCwd = appleScriptEscape(cwd);

  const tryExec = async (
    terminal: string,
    file: string,
    args: string[],
  ): Promise<OpenTabResult> => {
    try {
      await exec(file, args, { timeout: 5000 });
      return { opened: true, terminal };
    } catch (err) {
      return {
        opened: false,
        terminal,
        reason: err instanceof Error ? err.message : String(err),
      };
    }
  };

  switch (detected) {
    case "tmux":
      return tryExec("tmux", "tmux", [
        "new-window",
        "-c",
        cwd,
        "--",
        nodeExecPath,
        ...tuiArgs,
      ]);

    case "wezterm":
      return tryExec("WezTerm", "wezterm", [
        "cli",
        "spawn",
        "--cwd",
        cwd,
        "--",
        nodeExecPath,
        ...tuiArgs,
      ]);

    case "kitty":
      return tryExec("Kitty", "kitty", [
        "@",
        "launch",
        "--type=tab",
        `--cwd=${cwd}`,
        nodeExecPath,
        ...tuiArgs,
      ]);

    case "ghostty": {
      if (platform === "darwin") {
        // Ghostty 1.3+ supports native AppleScript tab creation.
        // Older versions fail cleanly and fall back to running inline.
        const ghosttyScript = `
tell application "Ghostty"
  set cfg to new surface configuration
  set initial working directory of cfg to "${escapedCwd}"
  set command of cfg to "${escapedRawCmd}"
  new tab in front window with configuration cfg
  activate
end tell
`;
        return tryExec("Ghostty", "osascript", ["-e", ghosttyScript]);
      }
      if (platform === "linux") {
        return tryExec("Ghostty", "ghostty", [
          "+new-window",
          `--working-directory=${cwd}`,
          "-e",
          nodeExecPath,
          ...tuiArgs,
        ]);
      }
      return {
        opened: false,
        terminal: "Ghostty",
        reason:
          "Ghostty new-tab launcher unavailable on this platform; running in current terminal.",
      };
    }

    case "iterm2": {
      const itermScript = `
tell application "iTerm2"
  if (count of windows) = 0 then
    create window with default profile
  end if
  tell current window
    set newTab to (create tab with default profile)
    tell current session of newTab
      write text "${escapedShellCmd}"
    end tell
  end tell
  activate
end tell
`;
      return tryExec("iTerm2", "osascript", ["-e", itermScript]);
    }

    case "apple_terminal": {
      const terminalScript = `
tell application "Terminal"
  activate
  tell application "System Events" to keystroke "t" using command down
  delay 0.15
  do script "${escapedShellCmd}" in front window
end tell
`;
      return tryExec("Terminal.app", "osascript", [
        "-e",
        terminalScript,
      ]);
    }

    case "windows_terminal":
      return tryExec("Windows Terminal", "wt", [
        "-w",
        "0",
        "new-tab",
        "-d",
        cwd,
        nodeExecPath,
        ...tuiArgs,
      ]);

    case "gnome_terminal":
      return tryExec("GNOME Terminal", "gnome-terminal", [
        "--tab",
        `--working-directory=${cwd}`,
        "--",
        nodeExecPath,
        ...tuiArgs,
      ]);

    case "konsole":
      return tryExec("Konsole", "konsole", [
        "--new-tab",
        "--workdir",
        cwd,
        "-e",
        nodeExecPath,
        ...tuiArgs,
      ]);

    default:
      return {
        opened: false,
        reason: `Running in current terminal (${env.TERM_PROGRAM || env.TERM || "inline"}).`,
      };
  }
}

/**
 * Send a fire-and-forget desktop notification (macOS osascript / Linux notify-send).
 */
export function sendDesktopNotification(
  title: string,
  body: string,
): void {
  const safeTitle = title.slice(0, 80);
  const safeBody = body.replace(/\s+/g, " ").slice(0, 180);

  if (process.platform === "darwin") {
    const script = `display notification "${appleScriptEscape(safeBody)}" with title "${appleScriptEscape(safeTitle)}"`;
    execFile("osascript", ["-e", script], { timeout: 3000 }, () => {
      // ignore errors silently
    });
    return;
  }

  if (process.platform === "linux") {
    execFile(
      "notify-send",
      [safeTitle, safeBody],
      { timeout: 3000 },
      () => {
        // ignore errors silently
      },
    );
  }
}
