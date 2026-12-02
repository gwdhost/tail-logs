use std::io::{IsTerminal, Write};
use std::process::{Command, Stdio};
use std::sync::{LazyLock, Mutex};

use regex::Regex;

pub const RESET: &str = "\x1b[0m";
pub const BOLD: &str = "\x1b[1m";
pub const DIM: &str = "\x1b[2m";
pub const ITALIC: &str = "\x1b[3m";
pub const UNDERLINE: &str = "\x1b[4m";
pub const INVERSE: &str = "\x1b[7m";

// Foreground colors
pub const BLACK: &str = "\x1b[30m";
pub const RED: &str = "\x1b[31m";
pub const GREEN: &str = "\x1b[32m";
pub const YELLOW: &str = "\x1b[33m";
pub const BLUE: &str = "\x1b[34m";
pub const MAGENTA: &str = "\x1b[35m";
pub const CYAN: &str = "\x1b[36m";
pub const WHITE: &str = "\x1b[37m";
pub const GRAY: &str = "\x1b[90m";
pub const BRIGHT_RED: &str = "\x1b[91m";
pub const BRIGHT_GREEN: &str = "\x1b[92m";
pub const BRIGHT_YELLOW: &str = "\x1b[93m";
pub const BRIGHT_BLUE: &str = "\x1b[94m";
pub const BRIGHT_MAGENTA: &str = "\x1b[95m";
pub const BRIGHT_CYAN: &str = "\x1b[96m";
pub const BRIGHT_WHITE: &str = "\x1b[97m";

// Background colors
pub const BG_BLACK: &str = "\x1b[40m";
pub const BG_RED: &str = "\x1b[41m";
pub const BG_GREEN: &str = "\x1b[42m";
pub const BG_YELLOW: &str = "\x1b[43m";
pub const BG_BLUE: &str = "\x1b[44m";
pub const BG_MAGENTA: &str = "\x1b[45m";
pub const BG_CYAN: &str = "\x1b[46m";
pub const BG_WHITE: &str = "\x1b[47m";
pub const BG_GRAY: &str = "\x1b[100m";
pub const BG_DARK: &str = "\x1b[48;5;235m";
pub const BG_DARK_ACTIVE: &str = "\x1b[48;5;237m";
pub const BG_HIGHLIGHT: &str = "\x1b[48;5;220m";

// Screen & cursor controls
pub const ENTER_ALT_SCREEN: &str = "\x1b[?1049h";
pub const LEAVE_ALT_SCREEN: &str = "\x1b[?1049l";
pub const HIDE_CURSOR: &str = "\x1b[?25l";
pub const SHOW_CURSOR: &str = "\x1b[?25h";
pub const CLEAR_SCREEN: &str = "\x1b[2J\x1b[H";
pub const ENABLE_MOUSE: &str = "\x1b[?1000h\x1b[?1002h\x1b[?1006h";
pub const DISABLE_MOUSE: &str = "\x1b[?1006l\x1b[?1002l\x1b[?1000l";
pub const ENABLE_KITTY_KEYS: &str = "\x1b[>1u";
pub const DISABLE_KITTY_KEYS: &str = "\x1b[<u";
pub const SYNC_START: &str = "\x1b[?2026h";
pub const SYNC_END: &str = "\x1b[?2026l";

static ANSI_STRIP_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\x1b\[[0-9;]*[a-zA-Z]").unwrap());

pub fn move_to(row: i32, col: i32) -> String {
    format!("\x1b[{};{}H", row.max(1), col.max(1))
}

pub fn strip_ansi(s: &str) -> String {
    ANSI_STRIP_RE.replace_all(s, "").into_owned()
}

pub fn char_len(s: &str) -> i32 {
    s.chars().count() as i32
}

pub fn visible_length(s: &str) -> i32 {
    char_len(&strip_ansi(s))
}

/// Character-based substring `[start, end)` (like JS `slice` for BMP text).
pub fn char_slice(s: &str, start: i32, end: i32) -> String {
    let start = start.max(0) as usize;
    let end = end.max(0) as usize;
    if end <= start {
        return String::new();
    }
    s.chars().skip(start).take(end - start).collect()
}

/// Truncate a plain string (no ANSI) to fit max_width columns.
pub fn truncate_plain(s: &str, max_width: i32) -> String {
    if max_width <= 0 {
        return String::new();
    }
    if char_len(s) <= max_width {
        return s.to_string();
    }
    if max_width == 1 {
        return "…".to_string();
    }
    let mut out: String = s.chars().take((max_width - 1) as usize).collect();
    out.push('…');
    out
}

/// Pad or truncate a plain string to exact width.
pub fn fit_plain(s: &str, width: i32) -> String {
    if width <= 0 {
        return String::new();
    }
    let t = truncate_plain(s, width);
    let len = char_len(&t);
    if len < width {
        format!("{t}{}", " ".repeat((width - len) as usize))
    } else {
        t
    }
}

/// Pad an ANSI-styled string on the right so its visible length equals `width`.
/// If it exceeds `width`, falls back to truncating the stripped version safely.
pub fn pad_ansi_right(s: &str, width: i32) -> String {
    let v_len = visible_length(s);
    if v_len == width {
        return s.to_string();
    }
    if v_len < width {
        return format!("{s}{}", " ".repeat((width - v_len) as usize));
    }
    truncate_plain(&strip_ansi(s), width)
}

/// Highlight occurrences of `query` in a plain string using yellow background + black text.
/// In plain-text mode, ignores `!exclude` terms and highlights all positive terms.
pub fn highlight_matches(text: &str, query: &str, use_regex: bool, base_color: &str) -> String {
    if query.trim().is_empty() {
        return format!("{base_color}{text}{RESET}");
    }

    let pattern = if use_regex {
        if Regex::new(query).is_ok() {
            query.to_string()
        } else {
            regex::escape(query)
        }
    } else {
        let positive: Vec<String> = query
            .split_whitespace()
            .filter(|t| !(t.starts_with('!') && t.chars().count() > 1))
            .map(regex::escape)
            .collect();
        if positive.is_empty() {
            return format!("{base_color}{text}{RESET}");
        }
        positive.join("|")
    };
    let Ok(re) = regex::RegexBuilder::new(&pattern)
        .case_insensitive(true)
        .build()
    else {
        return format!("{base_color}{text}{RESET}");
    };

    let mut result = String::new();
    let mut last = 0;
    for m in re.find_iter(text) {
        if m.as_str().is_empty() {
            continue;
        }
        if m.start() > last {
            result.push_str(base_color);
            result.push_str(&text[last..m.start()]);
        }
        result.push_str(BG_HIGHLIGHT);
        result.push_str(BLACK);
        result.push_str(BOLD);
        result.push_str(m.as_str());
        result.push_str(RESET);
        last = m.end();
    }
    if last < text.len() {
        result.push_str(base_color);
        result.push_str(&text[last..]);
    }
    result.push_str(RESET);
    result
}

/// Hard-wrap a plain line to a fixed width.
pub fn wrap_line(line: &str, width: i32) -> Vec<String> {
    if width <= 1 || char_len(line) <= width {
        return vec![line.to_string()];
    }
    let chars: Vec<char> = line.chars().collect();
    chars
        .chunks(width as usize)
        .map(|c| c.iter().collect())
        .collect()
}

fn base64_encode(data: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(data.len().div_ceil(3) * 4);
    for chunk in data.chunks(3) {
        let b = [
            chunk[0],
            *chunk.get(1).unwrap_or(&0),
            *chunk.get(2).unwrap_or(&0),
        ];
        let n = ((b[0] as u32) << 16) | ((b[1] as u32) << 8) | b[2] as u32;
        out.push(TABLE[(n >> 18) as usize & 63] as char);
        out.push(TABLE[(n >> 12) as usize & 63] as char);
        out.push(if chunk.len() > 1 {
            TABLE[(n >> 6) as usize & 63] as char
        } else {
            '='
        });
        out.push(if chunk.len() > 2 {
            TABLE[n as usize & 63] as char
        } else {
            '='
        });
    }
    out
}

// Kept alive for the whole process so clipboard ownership persists on X11.
static CLIPBOARD: LazyLock<Mutex<Option<arboard::Clipboard>>> =
    LazyLock::new(|| Mutex::new(arboard::Clipboard::new().ok()));

fn pipe_to_command(cmd: &str, args: &[&str], text: &str) -> bool {
    let Ok(mut child) = Command::new(cmd)
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
    else {
        return false;
    };
    if let Some(mut stdin) = child.stdin.take() {
        let _ = stdin.write_all(text.as_bytes());
    }
    child.wait().map(|s| s.success()).unwrap_or(false)
}

/// Copy text to the system clipboard (native clipboard API, CLI helpers, plus OSC 52 fallback).
pub fn copy_to_clipboard(text: &str) -> bool {
    let mut ok = CLIPBOARD
        .lock()
        .ok()
        .and_then(|mut guard| {
            guard
                .as_mut()
                .map(|cb| cb.set_text(text.to_string()).is_ok())
        })
        .unwrap_or(false);

    if !ok {
        ok = if cfg!(target_os = "macos") {
            pipe_to_command("pbcopy", &[], text)
        } else if cfg!(windows) {
            pipe_to_command("clip", &[], text)
        } else {
            pipe_to_command("wl-copy", &[], text)
                || pipe_to_command("xclip", &["-selection", "clipboard"], text)
                || pipe_to_command("xsel", &["--clipboard", "--input"], text)
        };
    }

    // Also emit OSC 52 clipboard sequence (supported by iTerm2, Ghostty, WezTerm, Kitty, Windows Terminal, tmux)
    let mut stdout = std::io::stdout();
    if stdout.is_terminal() {
        let seq = format!("\x1b]52;c;{}\x07", base64_encode(text.as_bytes()));
        if stdout
            .write_all(seq.as_bytes())
            .and_then(|_| stdout.flush())
            .is_ok()
        {
            ok = true;
        }
    }
    ok
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn truncates_and_pads_plain_text() {
        assert_eq!(truncate_plain("hello world", 5), "hell…");
        assert_eq!(truncate_plain("hi", 5), "hi");
        assert_eq!(truncate_plain("hi", 1), "…");
        assert_eq!(fit_plain("hi", 4), "hi  ");
        assert_eq!(
            pad_ansi_right(&format!("{RED}hi{RESET}"), 4),
            format!("{RED}hi{RESET}  ")
        );
        assert_eq!(visible_length(&format!("{BG_DARK}{BOLD}héllo{RESET}")), 5);
    }

    #[test]
    fn highlights_positive_terms_only() {
        let out = highlight_matches("GET /health ok", "health !ok", false, "");
        assert!(out.contains(&format!("{BG_HIGHLIGHT}{BLACK}{BOLD}health{RESET}")));
        assert!(!out.contains(&format!("{BOLD}ok")));
        let re = highlight_matches("order #42", r"#\d+", true, "");
        assert!(re.contains(&format!("{BOLD}#42{RESET}")));
    }

    #[test]
    fn wraps_and_encodes() {
        assert_eq!(wrap_line("abcdefg", 3), vec!["abc", "def", "g"]);
        assert_eq!(wrap_line("abc", 3), vec!["abc"]);
        assert_eq!(base64_encode(b"hello"), "aGVsbG8=");
        assert_eq!(base64_encode(b"hi!"), "aGkh");
    }
}
