import assert from "node:assert/strict";
import { describe, it } from "node:test";
import {
  detectTerminal,
  openInNewTerminalTab,
  type ExecFileFn,
} from "../terminal.js";

describe("terminal detection and new-tab launcher", () => {
  it("detects multiplexers and emulators across macOS, Linux, and Windows", () => {
    assert.equal(
      detectTerminal(
        {
          TMUX: "/tmp/tmux-501/default,123,0",
          TERM_PROGRAM: "ghostty",
        },
        "darwin",
      ),
      "tmux",
    );
    assert.equal(
      detectTerminal({ TERM_PROGRAM: "ghostty" }, "darwin"),
      "ghostty",
    );
    assert.equal(
      detectTerminal(
        { GHOSTTY_RESOURCES_DIR: "/usr/share/ghostty" },
        "linux",
      ),
      "ghostty",
    );
    assert.equal(
      detectTerminal({ TERM_PROGRAM: "WezTerm" }, "darwin"),
      "wezterm",
    );
    assert.equal(
      detectTerminal({ KITTY_WINDOW_ID: "1" }, "linux"),
      "kitty",
    );
    assert.equal(
      detectTerminal({ TERM_PROGRAM: "iTerm.app" }, "darwin"),
      "iterm2",
    );
    assert.equal(
      detectTerminal({ TERM_PROGRAM: "Apple_Terminal" }, "darwin"),
      "apple_terminal",
    );
    assert.equal(
      detectTerminal({ WT_SESSION: "abc-123" }, "win32"),
      "windows_terminal",
    );
    assert.equal(
      detectTerminal(
        { GNOME_TERMINAL_SCREEN: "/org/gnome/Terminal/screen/1" },
        "linux",
      ),
      "gnome_terminal",
    );
    assert.equal(
      detectTerminal({ KONSOLE_VERSION: "240200" }, "linux"),
      "konsole",
    );
    assert.equal(
      detectTerminal({ TERM_PROGRAM: "vscode" }, "darwin"),
      "unknown",
    );
  });

  it("opens a Ghostty tab via AppleScript on macOS and +new-window on Linux", async () => {
    const calls: Array<{ file: string; args: string[] }> = [];
    const mockExec: ExecFileFn = async (file, args) => {
      calls.push({ file, args });
      return { stdout: "", stderr: "" };
    };

    const macRes = await openInNewTerminalTab(
      "/tmp/my-app",
      "/usr/local/bin/node",
      "/pkg/dist/index.js",
      {
        env: { TERM_PROGRAM: "ghostty" },
        platform: "darwin",
        exec: mockExec,
      },
    );
    assert.equal(macRes.opened, true);
    assert.equal(macRes.terminal, "Ghostty");
    assert.equal(calls[0].file, "osascript");
    assert.match(calls[0].args[1], /tell application "Ghostty"/);
    assert.match(calls[0].args[1], /new tab in front window/);

    const linuxRes = await openInNewTerminalTab(
      "/tmp/my-app",
      "/usr/bin/node",
      "/pkg/dist/index.js",
      {
        env: { TERM_PROGRAM: "ghostty" },
        platform: "linux",
        exec: mockExec,
      },
    );
    assert.equal(linuxRes.opened, true);
    assert.equal(linuxRes.terminal, "Ghostty");
    assert.equal(calls[1].file, "ghostty");
    assert.equal(calls[1].args[0], "+new-window");
  });

  it("opens tabs in tmux, WezTerm, Kitty, and Windows Terminal", async () => {
    const calls: Array<{ file: string; args: string[] }> = [];
    const mockExec: ExecFileFn = async (file, args) => {
      calls.push({ file, args });
      return { stdout: "", stderr: "" };
    };

    const tmuxRes = await openInNewTerminalTab(
      "/app",
      "node",
      "index.js",
      {
        env: { TMUX: "/tmp/tmux" },
        platform: "linux",
        exec: mockExec,
      },
    );
    assert.equal(tmuxRes.opened, true);
    assert.equal(tmuxRes.terminal, "tmux");
    assert.equal(calls[0].file, "tmux");
    assert.equal(calls[0].args[0], "new-window");

    const wezRes = await openInNewTerminalTab(
      "/app",
      "node",
      "index.js",
      {
        env: { TERM_PROGRAM: "WezTerm" },
        platform: "darwin",
        exec: mockExec,
      },
    );
    assert.equal(wezRes.opened, true);
    assert.equal(wezRes.terminal, "WezTerm");
    assert.equal(calls[1].file, "wezterm");

    const kittyRes = await openInNewTerminalTab(
      "/app",
      "node",
      "index.js",
      {
        env: { KITTY_WINDOW_ID: "42" },
        platform: "linux",
        exec: mockExec,
      },
    );
    assert.equal(kittyRes.opened, true);
    assert.equal(kittyRes.terminal, "Kitty");
    assert.equal(calls[2].file, "kitty");

    const wtRes = await openInNewTerminalTab(
      "C:\\app",
      "node",
      "index.js",
      {
        env: { WT_SESSION: "1" },
        platform: "win32",
        exec: mockExec,
      },
    );
    assert.equal(wtRes.opened, true);
    assert.equal(wtRes.terminal, "Windows Terminal");
    assert.equal(calls[3].file, "wt");
  });

  it("falls back cleanly to inline without hijacking another terminal when launch fails or terminal is unknown", async () => {
    const failingExec: ExecFileFn = async () => {
      throw new Error("remote control disabled");
    };

    const kittyFail = await openInNewTerminalTab(
      "/app",
      "node",
      "index.js",
      {
        env: { KITTY_WINDOW_ID: "1" },
        platform: "darwin",
        exec: failingExec,
      },
    );
    assert.equal(kittyFail.opened, false);
    assert.equal(kittyFail.terminal, "Kitty");

    const unknownRes = await openInNewTerminalTab(
      "/app",
      "node",
      "index.js",
      {
        env: { TERM_PROGRAM: "WarpTerminal" },
        platform: "darwin",
        exec: failingExec,
      },
    );
    assert.equal(unknownRes.opened, false);
    assert.match(
      unknownRes.reason ?? "",
      /Running in current terminal/,
    );
  });
});
