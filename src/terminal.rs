use std::collections::HashMap;
use std::process::{Command, Stdio};
use std::time::Duration;

use crate::util::{exec_with_timeout, shell_quote};

fn apple_script_escape(s: &str) -> String {
    s.replace('\\', "\\\\").replace('"', "\\\"")
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SupportedTerminal {
    Tmux,
    Wezterm,
    Kitty,
    Ghostty,
    Iterm2,
    AppleTerminal,
    WindowsTerminal,
    GnomeTerminal,
    Konsole,
    Unknown,
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct OpenTabResult {
    pub opened: bool,
    pub terminal: Option<String>,
    pub reason: Option<String>,
}

/// Node-style platform name for the current OS ("darwin", "linux", "win32", ...).
pub fn current_platform() -> &'static str {
    match std::env::consts::OS {
        "macos" => "darwin",
        "windows" => "win32",
        other => other,
    }
}

pub fn current_env() -> HashMap<String, String> {
    std::env::vars().collect()
}

/// Detect the active terminal multiplexer or emulator from environment variables.
pub fn detect_terminal(env: &HashMap<String, String>, platform: &str) -> SupportedTerminal {
    let get = |k: &str| env.get(k).map(String::as_str).filter(|v| !v.is_empty());
    if get("TMUX").is_some() {
        return SupportedTerminal::Tmux;
    }

    let term_program = get("TERM_PROGRAM").unwrap_or("").to_lowercase();
    let term = get("TERM").unwrap_or("").to_lowercase();

    if term_program == "wezterm" || get("WEZTERM_PANE").is_some() {
        return SupportedTerminal::Wezterm;
    }
    if get("KITTY_WINDOW_ID").is_some() || term_program == "kitty" || term == "xterm-kitty" {
        return SupportedTerminal::Kitty;
    }
    if term_program == "ghostty" || get("GHOSTTY_RESOURCES_DIR").is_some() {
        return SupportedTerminal::Ghostty;
    }

    if platform == "darwin" {
        if term_program.contains("iterm") {
            return SupportedTerminal::Iterm2;
        }
        if term_program.contains("apple_terminal") {
            return SupportedTerminal::AppleTerminal;
        }
    }

    if platform == "win32" && get("WT_SESSION").is_some() {
        return SupportedTerminal::WindowsTerminal;
    }

    if platform == "linux" {
        if get("GNOME_TERMINAL_SCREEN").is_some() {
            return SupportedTerminal::GnomeTerminal;
        }
        if get("KONSOLE_DBUS_SESSION").is_some() || get("KONSOLE_VERSION").is_some() {
            return SupportedTerminal::Konsole;
        }
    }

    SupportedTerminal::Unknown
}

/// Executes a command and reports failure; injectable for tests.
pub type ExecFn<'a> = &'a mut dyn FnMut(&str, &[String]) -> Result<(), String>;

/// Opens a new terminal tab/window running the TUI in the active terminal (tmux, WezTerm, Kitty,
/// Ghostty, iTerm2, Terminal.app, Windows Terminal, GNOME Terminal, Konsole). Falls back cleanly to
/// running inline in any other terminal (Warp, Alacritty, Cursor/VS Code, SSH, etc.).
pub fn open_in_new_terminal_tab_with(
    cwd: &str,
    exe_path: &str,
    env: &HashMap<String, String>,
    platform: &str,
    exec: ExecFn,
) -> OpenTabResult {
    let detected = detect_terminal(env, platform);
    let tui_args: Vec<String> = vec!["--tui".into(), "--cwd".into(), cwd.into()];
    let raw_command = format!("{} --tui --cwd {}", shell_quote(exe_path), shell_quote(cwd));
    let shell_command = format!("cd {} && {raw_command} && exit", shell_quote(cwd));
    let escaped_shell_cmd = apple_script_escape(&shell_command);
    let escaped_raw_cmd = apple_script_escape(&raw_command);
    let escaped_cwd = apple_script_escape(cwd);

    let mut try_exec = |terminal: &str, file: &str, args: Vec<String>| match exec(file, &args) {
        Ok(()) => OpenTabResult {
            opened: true,
            terminal: Some(terminal.to_string()),
            reason: None,
        },
        Err(reason) => OpenTabResult {
            opened: false,
            terminal: Some(terminal.to_string()),
            reason: Some(reason),
        },
    };

    let with_exe = |prefix: &[&str]| -> Vec<String> {
        let mut v: Vec<String> = prefix.iter().map(|s| s.to_string()).collect();
        v.push(exe_path.to_string());
        v.extend(tui_args.iter().cloned());
        v
    };

    match detected {
        SupportedTerminal::Tmux => {
            try_exec("tmux", "tmux", with_exe(&["new-window", "-c", cwd, "--"]))
        }
        SupportedTerminal::Wezterm => try_exec(
            "WezTerm",
            "wezterm",
            with_exe(&["cli", "spawn", "--cwd", cwd, "--"]),
        ),
        SupportedTerminal::Kitty => {
            let cwd_flag = format!("--cwd={cwd}");
            try_exec(
                "Kitty",
                "kitty",
                with_exe(&["@", "launch", "--type=tab", &cwd_flag]),
            )
        }
        SupportedTerminal::Ghostty => {
            if platform == "darwin" {
                // Ghostty 1.3+ supports native AppleScript tab creation.
                // Older versions fail cleanly and fall back to running inline.
                let script = format!(
                    "\ntell application \"Ghostty\"\n  set cfg to new surface configuration\n  set initial working directory of cfg to \"{escaped_cwd}\"\n  set command of cfg to \"{escaped_raw_cmd}\"\n  new tab in front window with configuration cfg\n  activate\nend tell\n"
                );
                return try_exec("Ghostty", "osascript", vec!["-e".into(), script]);
            }
            if platform == "linux" {
                let wd = format!("--working-directory={cwd}");
                return try_exec("Ghostty", "ghostty", with_exe(&["+new-window", &wd, "-e"]));
            }
            OpenTabResult {
                opened: false,
                terminal: Some("Ghostty".into()),
                reason: Some("Ghostty new-tab launcher unavailable on this platform; running in current terminal.".into()),
            }
        }
        SupportedTerminal::Iterm2 => {
            let script = format!(
                "\ntell application \"iTerm2\"\n  if (count of windows) = 0 then\n    create window with default profile\n  end if\n  tell current window\n    set newTab to (create tab with default profile)\n    tell current session of newTab\n      write text \"{escaped_shell_cmd}\"\n    end tell\n  end tell\n  activate\nend tell\n"
            );
            try_exec("iTerm2", "osascript", vec!["-e".into(), script])
        }
        SupportedTerminal::AppleTerminal => {
            let script = format!(
                "\ntell application \"Terminal\"\n  activate\n  tell application \"System Events\" to keystroke \"t\" using command down\n  delay 0.15\n  do script \"{escaped_shell_cmd}\" in front window\nend tell\n"
            );
            try_exec("Terminal.app", "osascript", vec!["-e".into(), script])
        }
        SupportedTerminal::WindowsTerminal => try_exec(
            "Windows Terminal",
            "wt",
            with_exe(&["-w", "0", "new-tab", "-d", cwd]),
        ),
        SupportedTerminal::GnomeTerminal => {
            let wd = format!("--working-directory={cwd}");
            try_exec(
                "GNOME Terminal",
                "gnome-terminal",
                with_exe(&["--tab", &wd, "--"]),
            )
        }
        SupportedTerminal::Konsole => try_exec(
            "Konsole",
            "konsole",
            with_exe(&["--new-tab", "--workdir", cwd, "-e"]),
        ),
        SupportedTerminal::Unknown => {
            let shown = env
                .get("TERM_PROGRAM")
                .or_else(|| env.get("TERM"))
                .filter(|v| !v.is_empty())
                .cloned()
                .unwrap_or_else(|| "inline".into());
            OpenTabResult {
                opened: false,
                terminal: None,
                reason: Some(format!("Running in current terminal ({shown}).")),
            }
        }
    }
}

pub fn open_in_new_terminal_tab(cwd: &str, exe_path: &str) -> OpenTabResult {
    let mut exec = |file: &str, args: &[String]| {
        exec_with_timeout(file, args, Duration::from_secs(5)).map(|_| ())
    };
    open_in_new_terminal_tab_with(cwd, exe_path, &current_env(), current_platform(), &mut exec)
}

fn spawn_detached(file: &str, args: &[String]) {
    if let Ok(mut child) = Command::new(file)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
    {
        std::thread::spawn(move || {
            let _ = child.wait();
        });
    }
}

/// Send a fire-and-forget desktop notification (macOS osascript / Linux notify-send).
pub fn send_desktop_notification(title: &str, body: &str) {
    let safe_title: String = title.chars().take(80).collect();
    let safe_body: String = body
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .chars()
        .take(180)
        .collect();

    match current_platform() {
        "darwin" => {
            let script = format!(
                "display notification \"{}\" with title \"{}\"",
                apple_script_escape(&safe_body),
                apple_script_escape(&safe_title)
            );
            spawn_detached("osascript", &["-e".to_string(), script]);
        }
        "linux" => spawn_detached("notify-send", &[safe_title, safe_body]),
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn env(pairs: &[(&str, &str)]) -> HashMap<String, String> {
        pairs
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect()
    }

    #[test]
    fn detects_multiplexers_and_emulators() {
        assert_eq!(
            detect_terminal(
                &env(&[
                    ("TMUX", "/tmp/tmux-501/default,123,0"),
                    ("TERM_PROGRAM", "ghostty")
                ]),
                "darwin"
            ),
            SupportedTerminal::Tmux
        );
        assert_eq!(
            detect_terminal(&env(&[("TERM_PROGRAM", "ghostty")]), "darwin"),
            SupportedTerminal::Ghostty
        );
        assert_eq!(
            detect_terminal(
                &env(&[("GHOSTTY_RESOURCES_DIR", "/usr/share/ghostty")]),
                "linux"
            ),
            SupportedTerminal::Ghostty
        );
        assert_eq!(
            detect_terminal(&env(&[("TERM_PROGRAM", "WezTerm")]), "darwin"),
            SupportedTerminal::Wezterm
        );
        assert_eq!(
            detect_terminal(&env(&[("KITTY_WINDOW_ID", "1")]), "linux"),
            SupportedTerminal::Kitty
        );
        assert_eq!(
            detect_terminal(&env(&[("TERM_PROGRAM", "iTerm.app")]), "darwin"),
            SupportedTerminal::Iterm2
        );
        assert_eq!(
            detect_terminal(&env(&[("TERM_PROGRAM", "Apple_Terminal")]), "darwin"),
            SupportedTerminal::AppleTerminal
        );
        assert_eq!(
            detect_terminal(&env(&[("WT_SESSION", "abc-123")]), "win32"),
            SupportedTerminal::WindowsTerminal
        );
        assert_eq!(
            detect_terminal(
                &env(&[("GNOME_TERMINAL_SCREEN", "/org/gnome/Terminal/screen/1")]),
                "linux"
            ),
            SupportedTerminal::GnomeTerminal
        );
        assert_eq!(
            detect_terminal(&env(&[("KONSOLE_VERSION", "240200")]), "linux"),
            SupportedTerminal::Konsole
        );
        assert_eq!(
            detect_terminal(&env(&[("TERM_PROGRAM", "vscode")]), "darwin"),
            SupportedTerminal::Unknown
        );
    }

    #[test]
    fn opens_ghostty_via_applescript_on_macos_and_new_window_on_linux() {
        let mut calls: Vec<(String, Vec<String>)> = Vec::new();
        let mut exec = |file: &str, args: &[String]| {
            calls.push((file.to_string(), args.to_vec()));
            Ok(())
        };
        let mac = open_in_new_terminal_tab_with(
            "/tmp/my-app",
            "/usr/local/bin/tail-logs",
            &env(&[("TERM_PROGRAM", "ghostty")]),
            "darwin",
            &mut exec,
        );
        assert!(mac.opened);
        assert_eq!(mac.terminal.as_deref(), Some("Ghostty"));
        let linux = open_in_new_terminal_tab_with(
            "/tmp/my-app",
            "/usr/bin/tail-logs",
            &env(&[("TERM_PROGRAM", "ghostty")]),
            "linux",
            &mut exec,
        );
        assert!(linux.opened);
        assert_eq!(calls[0].0, "osascript");
        assert!(calls[0].1[1].contains("tell application \"Ghostty\""));
        assert!(calls[0].1[1].contains("new tab in front window"));
        assert!(calls[0].1[1].contains("'/usr/local/bin/tail-logs' --tui --cwd '/tmp/my-app'"));
        assert_eq!(calls[1].0, "ghostty");
        assert_eq!(calls[1].1[0], "+new-window");
        assert_eq!(
            calls[1].1[2..].to_vec(),
            vec!["-e", "/usr/bin/tail-logs", "--tui", "--cwd", "/tmp/my-app"]
        );
    }

    #[test]
    fn opens_tabs_in_tmux_wezterm_kitty_and_windows_terminal() {
        let mut calls: Vec<(String, Vec<String>)> = Vec::new();
        let mut exec = |file: &str, args: &[String]| {
            calls.push((file.to_string(), args.to_vec()));
            Ok(())
        };
        let tmux = open_in_new_terminal_tab_with(
            "/app",
            "tail-logs",
            &env(&[("TMUX", "/tmp/tmux")]),
            "linux",
            &mut exec,
        );
        assert!(tmux.opened);
        assert_eq!(tmux.terminal.as_deref(), Some("tmux"));
        let wez = open_in_new_terminal_tab_with(
            "/app",
            "tail-logs",
            &env(&[("TERM_PROGRAM", "WezTerm")]),
            "darwin",
            &mut exec,
        );
        assert_eq!(wez.terminal.as_deref(), Some("WezTerm"));
        let kitty = open_in_new_terminal_tab_with(
            "/app",
            "tail-logs",
            &env(&[("KITTY_WINDOW_ID", "42")]),
            "linux",
            &mut exec,
        );
        assert_eq!(kitty.terminal.as_deref(), Some("Kitty"));
        let wt = open_in_new_terminal_tab_with(
            "C:\\app",
            "tail-logs.exe",
            &env(&[("WT_SESSION", "1")]),
            "win32",
            &mut exec,
        );
        assert_eq!(wt.terminal.as_deref(), Some("Windows Terminal"));

        assert_eq!(calls[0].0, "tmux");
        assert_eq!(calls[0].1[0], "new-window");
        assert_eq!(calls[1].0, "wezterm");
        assert_eq!(calls[2].0, "kitty");
        assert_eq!(calls[3].0, "wt");
        assert_eq!(
            calls[3].1,
            vec![
                "-w",
                "0",
                "new-tab",
                "-d",
                "C:\\app",
                "tail-logs.exe",
                "--tui",
                "--cwd",
                "C:\\app"
            ]
        );
    }

    #[test]
    fn falls_back_inline_when_launch_fails_or_terminal_unknown() {
        let mut failing = |_: &str, _: &[String]| Err("remote control disabled".to_string());
        let kitty = open_in_new_terminal_tab_with(
            "/app",
            "tail-logs",
            &env(&[("KITTY_WINDOW_ID", "1")]),
            "darwin",
            &mut failing,
        );
        assert!(!kitty.opened);
        assert_eq!(kitty.terminal.as_deref(), Some("Kitty"));

        let unknown = open_in_new_terminal_tab_with(
            "/app",
            "tail-logs",
            &env(&[("TERM_PROGRAM", "WarpTerminal")]),
            "darwin",
            &mut failing,
        );
        assert!(!unknown.opened);
        assert!(
            unknown
                .reason
                .unwrap()
                .contains("Running in current terminal")
        );
    }
}
