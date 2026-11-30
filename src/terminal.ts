import { execFile } from "node:child_process";
import { promisify } from "node:util";

const execFileAsync = promisify(execFile);

function shellQuote(arg: string): string {
  return `'${arg.replace(/'/g, "'\\''")}'`;
}

function appleScriptEscape(str: string): string {
  return str.replace(/\\/g, "\\\\").replace(/"/g, '\\"');
}

export interface OpenTabResult {
  opened: boolean;
  terminal?: string;
  reason?: string;
}

/**
 * Opens a new terminal tab in macOS iTerm2 or Terminal.app running the TUI command.
 */
export async function openInNewTerminalTab(
  cwd: string,
  nodeExecPath: string,
  scriptPath: string,
): Promise<OpenTabResult> {
  if (process.platform !== "darwin") {
    return {
      opened: false,
      reason:
        "New-tab launcher currently supports macOS (iTerm2 / Terminal.app).",
    };
  }

  const command = `cd ${shellQuote(cwd)} && ${shellQuote(nodeExecPath)} ${shellQuote(scriptPath)} --tui --cwd ${shellQuote(cwd)} && exit`;
  const escapedCmd = appleScriptEscape(command);
  const termProgram = (process.env.TERM_PROGRAM || "").toLowerCase();

  // Prefer iTerm2 if running inside iTerm2
  if (termProgram.includes("iterm")) {
    const itermScript = `
tell application "iTerm2"
  if (count of windows) = 0 then
    create window with default profile
  end if
  tell current window
    set newTab to (create tab with default profile)
    tell current session of newTab
      write text "${escapedCmd}"
    end tell
  end tell
  activate
end tell
`;
    try {
      await execFileAsync("osascript", ["-e", itermScript], {
        timeout: 5000,
      });
      return { opened: true, terminal: "iTerm2" };
    } catch (err) {
      return {
        opened: false,
        terminal: "iTerm2",
        reason: err instanceof Error ? err.message : String(err),
      };
    }
  }

  // Prefer Terminal.app if running inside Apple_Terminal
  if (termProgram.includes("apple_terminal")) {
    const terminalScript = `
tell application "Terminal"
  activate
  tell application "System Events" to keystroke "t" using command down
  delay 0.15
  do script "${escapedCmd}" in front window
end tell
`;
    try {
      await execFileAsync("osascript", ["-e", terminalScript], {
        timeout: 5000,
      });
      return { opened: true, terminal: "Terminal.app" };
    } catch (err) {
      return {
        opened: false,
        terminal: "Terminal.app",
        reason: err instanceof Error ? err.message : String(err),
      };
    }
  }

  // If invoked from another terminal (e.g. Cursor integrated terminal / Ghostty / WezTerm),
  // check if iTerm2 is running and open a tab there, otherwise fall back to running inline.
  try {
    const { stdout } = await execFileAsync(
      "osascript",
      ["-e", 'application "iTerm2" is running'],
      { timeout: 3000 },
    );
    if (stdout.trim() === "true") {
      const itermScript = `
tell application "iTerm2"
  if (count of windows) = 0 then
    create window with default profile
  end if
  tell current window
    set newTab to (create tab with default profile)
    tell current session of newTab
      write text "${escapedCmd}"
    end tell
  end tell
  activate
end tell
`;
      await execFileAsync("osascript", ["-e", itermScript], {
        timeout: 5000,
      });
      return { opened: true, terminal: "iTerm2" };
    }
  } catch {
    // ignore and fall back
  }

  return {
    opened: false,
    reason: `Terminal "${process.env.TERM_PROGRAM || "unknown"}" does not support automatic new tabs; running in current terminal.`,
  };
}

/**
 * Send a fire-and-forget macOS desktop notification via osascript.
 */
export function sendDesktopNotification(
  title: string,
  body: string,
): void {
  if (process.platform !== "darwin") return;
  const safeTitle = appleScriptEscape(title.slice(0, 80));
  const safeBody = appleScriptEscape(
    body.replace(/\s+/g, " ").slice(0, 180),
  );
  const script = `display notification "${safeBody}" with title "${safeTitle}"`;
  execFile("osascript", ["-e", script], { timeout: 3000 }, () => {
    // ignore errors silently
  });
}
