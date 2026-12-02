use std::sync::{LazyLock, Mutex, Once};

use regex::Regex;
use tokio::sync::mpsc::{UnboundedReceiver, UnboundedSender, unbounded_channel};

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct KeyEvent {
    pub name: String,
    pub char: Option<String>,
    pub ctrl: bool,
    pub shift: bool,
    pub cmd: bool,
}

impl KeyEvent {
    pub fn named(name: &str) -> Self {
        Self {
            name: name.to_string(),
            ..Default::default()
        }
    }

    fn shifted(name: &str) -> Self {
        Self {
            name: name.to_string(),
            shift: true,
            ..Default::default()
        }
    }

    fn ctrl(name: &str) -> Self {
        Self {
            name: name.to_string(),
            ctrl: true,
            ..Default::default()
        }
    }

    fn printable(ch: &str) -> Self {
        Self {
            name: ch.to_string(),
            char: Some(ch.to_string()),
            ..Default::default()
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MouseAction {
    Press,
    Drag,
    Release,
    WheelUp,
    WheelDown,
    WheelLeft,
    WheelRight,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MouseEvent {
    pub action: MouseAction,
    pub x: i32,
    pub y: i32,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum InputEvent {
    Key(KeyEvent),
    Mouse(MouseEvent),
    Resize,
}

fn decode_csi_u_key(codepoint: u32, mod_param: u32) -> Option<InputEvent> {
    let mods = mod_param.saturating_sub(1);
    let shift = mods & 1 != 0;
    let ctrl = mods & 4 != 0;
    let cmd = mods & 8 != 0;
    let with_mods = |name: &str| {
        Some(InputEvent::Key(KeyEvent {
            name: name.to_string(),
            char: None,
            ctrl,
            shift,
            cmd,
        }))
    };

    match codepoint {
        27 => return with_mods("escape"),
        13 | 10 => return with_mods("enter"),
        9 => return with_mods("tab"),
        127 | 8 => return with_mods("backspace"),
        _ => {}
    }

    if codepoint >= 32 {
        let mut ch = char::from_u32(codepoint)?.to_string();
        if shift && ch.len() == 1 && ch.as_str() >= "a" && ch.as_str() <= "z" {
            ch = ch.to_uppercase();
        }
        let modified = ctrl || cmd;
        return Some(InputEvent::Key(KeyEvent {
            name: if modified {
                ch.to_lowercase()
            } else {
                ch.clone()
            },
            char: if modified { None } else { Some(ch) },
            ctrl,
            shift,
            cmd,
        }));
    }
    None
}

static SGR_MOUSE_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^\x1b\[<(\d+);(\d+);(\d+)([Mm])").unwrap());
static CSI_U_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^\x1b\[(\d+)(?::\d+)*(?:;(\d+)(?::\d+)*)?u").unwrap());
static MOD_OTHER_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^\x1b\[27;(\d+);(\d+)~").unwrap());
static CSI_RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^\x1b\[[0-9;?]*[a-zA-Z~]").unwrap());

const CSI_KEYS: &[(&str, &str, bool)] = &[
    ("\x1b[A", "up", false),
    ("\x1b[B", "down", false),
    ("\x1b[1;2C", "right", true),
    ("\x1b[1;2D", "left", true),
    ("\x1b[C", "right", false),
    ("\x1b[D", "left", false),
    ("\x1b[Z", "tab", true),
    ("\x1b[5~", "pageup", false),
    ("\x1b[6~", "pagedown", false),
    ("\x1b[H", "home", false),
    ("\x1b[1~", "home", false),
    ("\x1b[7~", "home", false),
    ("\x1b[F", "end", false),
    ("\x1b[4~", "end", false),
    ("\x1b[8~", "end", false),
    ("\x1b[3~", "delete", false),
];

/// Parse raw stdin data chunks into structured keyboard and SGR mouse events.
pub fn parse_input_chunk(data: &[u8]) -> Vec<InputEvent> {
    let s = String::from_utf8_lossy(data);
    let mut events = Vec::new();
    let mut i = 0;

    while i < s.len() {
        let rest = &s[i..];

        // SGR mouse sequence: \x1b[<btn;x;yM or m
        if rest.starts_with("\x1b[<")
            && let Some(m) = SGR_MOUSE_RE.captures(rest)
        {
            let btn: u32 = m[1].parse().unwrap_or(u32::MAX);
            let x: i32 = m[2].parse().unwrap_or(0);
            let y: i32 = m[3].parse().unwrap_or(0);
            let pressed = &m[4] == "M";
            let action = match btn {
                64 => Some(MouseAction::WheelUp),
                65 => Some(MouseAction::WheelDown),
                66 => Some(MouseAction::WheelLeft),
                67 => Some(MouseAction::WheelRight),
                32 if pressed => Some(MouseAction::Drag),
                0 if pressed => Some(MouseAction::Press),
                0 => Some(MouseAction::Release),
                _ => None,
            };
            if let Some(action) = action {
                events.push(InputEvent::Mouse(MouseEvent { action, x, y }));
            }
            i += m[0].len();
            continue;
        }

        // ANSI SS3 sequences (\x1bO...) used by application-mode cursor keys (tmux, screen, some terminals)
        if let Some(code) = rest.strip_prefix("\x1bO").and_then(|r| r.chars().next()) {
            let name = match code {
                'A' => Some("up"),
                'B' => Some("down"),
                'C' => Some("right"),
                'D' => Some("left"),
                'H' => Some("home"),
                'F' => Some("end"),
                _ => None,
            };
            if let Some(name) = name {
                events.push(InputEvent::Key(KeyEvent::named(name)));
                i += 3;
                continue;
            }
        }

        // ANSI CSI sequences (\x1b[...)
        if rest.starts_with("\x1b[") {
            if let Some((seq, name, shift)) =
                CSI_KEYS.iter().find(|(seq, _, _)| rest.starts_with(seq))
            {
                events.push(InputEvent::Key(if *shift {
                    KeyEvent::shifted(name)
                } else {
                    KeyEvent::named(name)
                }));
                i += seq.len();
                continue;
            }
            // Kitty keyboard protocol / CSI u: \x1b[<codepoint>(:<subparams>)?(;<modifiers>(:<event>)?)?u
            if let Some(m) = CSI_U_RE.captures(rest) {
                let codepoint = m[1].parse().unwrap_or(0);
                let mods = m.get(2).and_then(|g| g.as_str().parse().ok()).unwrap_or(1);
                if let Some(ev) = decode_csi_u_key(codepoint, mods) {
                    events.push(ev);
                }
                i += m[0].len();
                continue;
            }
            // xterm modifyOtherKeys: \x1b[27;<modifiers>;<codepoint>~
            if let Some(m) = MOD_OTHER_RE.captures(rest) {
                let mods = m[1].parse().unwrap_or(1);
                let codepoint = m[2].parse().unwrap_or(0);
                if let Some(ev) = decode_csi_u_key(codepoint, mods) {
                    events.push(ev);
                }
                i += m[0].len();
                continue;
            }
            // Skip unrecognized CSI sequence
            if let Some(m) = CSI_RE.find(rest) {
                i += m.end();
                continue;
            }
        }

        let ch = rest.chars().next().unwrap_or('\0');
        i += ch.len_utf8();

        // Standalone Escape
        if ch == '\x1b' {
            events.push(InputEvent::Key(KeyEvent::named("escape")));
            continue;
        }

        match ch as u32 {
            3 => events.push(InputEvent::Key(KeyEvent::ctrl("c"))),
            4 => events.push(InputEvent::Key(KeyEvent::ctrl("d"))),
            18 => events.push(InputEvent::Key(KeyEvent::ctrl("r"))),
            21 => events.push(InputEvent::Key(KeyEvent::ctrl("u"))),
            9 => events.push(InputEvent::Key(KeyEvent::named("tab"))),
            13 | 10 => events.push(InputEvent::Key(KeyEvent::named("enter"))),
            127 | 8 => events.push(InputEvent::Key(KeyEvent::named("backspace"))),
            code if code >= 32 => {
                events.push(InputEvent::Key(KeyEvent::printable(&ch.to_string())))
            }
            _ => {}
        }
    }

    events
}

/// Translates a crossterm event (used on Windows, where the console does not deliver raw VT input).
#[cfg_attr(not(windows), allow(dead_code))]
fn map_crossterm_event(event: crossterm::event::Event) -> Option<InputEvent> {
    use crossterm::event::{
        Event, KeyCode, KeyEventKind, KeyModifiers, MouseButton, MouseEventKind,
    };

    match event {
        Event::Resize(_, _) => Some(InputEvent::Resize),
        Event::Key(key) => {
            if key.kind == KeyEventKind::Release {
                return None;
            }
            let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
            let shift = key.modifiers.contains(KeyModifiers::SHIFT);
            let cmd = key.modifiers.contains(KeyModifiers::SUPER);
            let ev = match key.code {
                KeyCode::Char(c) if ctrl || cmd => KeyEvent {
                    name: c.to_lowercase().to_string(),
                    char: None,
                    ctrl,
                    shift: false,
                    cmd,
                },
                KeyCode::Char(c) => KeyEvent::printable(&c.to_string()),
                KeyCode::Enter => KeyEvent::named("enter"),
                KeyCode::Tab => KeyEvent::named("tab"),
                KeyCode::BackTab => KeyEvent::shifted("tab"),
                KeyCode::Backspace => KeyEvent::named("backspace"),
                KeyCode::Esc => KeyEvent::named("escape"),
                KeyCode::Up => KeyEvent::named("up"),
                KeyCode::Down => KeyEvent::named("down"),
                KeyCode::Left if shift => KeyEvent::shifted("left"),
                KeyCode::Right if shift => KeyEvent::shifted("right"),
                KeyCode::Left => KeyEvent::named("left"),
                KeyCode::Right => KeyEvent::named("right"),
                KeyCode::Home => KeyEvent::named("home"),
                KeyCode::End => KeyEvent::named("end"),
                KeyCode::PageUp => KeyEvent::named("pageup"),
                KeyCode::PageDown => KeyEvent::named("pagedown"),
                KeyCode::Delete => KeyEvent::named("delete"),
                _ => return None,
            };
            Some(InputEvent::Key(ev))
        }
        Event::Mouse(m) => {
            let action = match m.kind {
                MouseEventKind::Down(MouseButton::Left) => MouseAction::Press,
                MouseEventKind::Drag(MouseButton::Left) => MouseAction::Drag,
                MouseEventKind::Up(MouseButton::Left) => MouseAction::Release,
                MouseEventKind::ScrollUp => MouseAction::WheelUp,
                MouseEventKind::ScrollDown => MouseAction::WheelDown,
                MouseEventKind::ScrollLeft => MouseAction::WheelLeft,
                MouseEventKind::ScrollRight => MouseAction::WheelRight,
                _ => return None,
            };
            Some(InputEvent::Mouse(MouseEvent {
                action,
                x: m.column as i32 + 1,
                y: m.row as i32 + 1,
            }))
        }
        _ => None,
    }
}

static SUBSCRIBER: Mutex<Option<UnboundedSender<InputEvent>>> = Mutex::new(None);
static READER_STARTED: Once = Once::new();

fn dispatch(events: Vec<InputEvent>) {
    if let Ok(guard) = SUBSCRIBER.lock()
        && let Some(tx) = guard.as_ref()
    {
        for ev in events {
            let _ = tx.send(ev);
        }
    }
}

fn start_reader() {
    READER_STARTED.call_once(|| {
        std::thread::spawn(|| {
            #[cfg(windows)]
            while let Ok(ev) = crossterm::event::read() {
                if let Some(mapped) = map_crossterm_event(ev) {
                    dispatch(vec![mapped]);
                }
            }

            #[cfg(not(windows))]
            {
                use std::io::Read;
                let mut stdin = std::io::stdin();
                let mut buf = [0u8; 4096];
                loop {
                    match stdin.read(&mut buf) {
                        Ok(0) | Err(_) => break,
                        Ok(n) => dispatch(parse_input_chunk(&buf[..n])),
                    }
                }
            }
        });
    });
}

/// Routes terminal input (keys, mouse, resize on Windows) to a single receiver. A process-wide
/// reader thread is started on first use; subscribing again replaces the previous receiver, so the
/// setup wizard and the TUI can share stdin within one process.
pub fn subscribe() -> UnboundedReceiver<InputEvent> {
    let (tx, rx) = unbounded_channel();
    if let Ok(mut guard) = SUBSCRIBER.lock() {
        *guard = Some(tx);
    }
    start_reader();
    rx
}

pub fn unsubscribe() {
    if let Ok(mut guard) = SUBSCRIBER.lock() {
        *guard = None;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mouse(action: MouseAction, x: i32, y: i32) -> InputEvent {
        InputEvent::Mouse(MouseEvent { action, x, y })
    }

    fn key(name: &str) -> InputEvent {
        InputEvent::Key(KeyEvent::named(name))
    }

    #[test]
    fn parses_horizontal_mouse_wheel_events() {
        assert_eq!(
            parse_input_chunk(b"\x1b[<66;12;8M"),
            vec![mouse(MouseAction::WheelLeft, 12, 8)]
        );
        assert_eq!(
            parse_input_chunk(b"\x1b[<67;12;8M"),
            vec![mouse(MouseAction::WheelRight, 12, 8)]
        );
    }

    #[test]
    fn parses_shift_left_and_shift_right() {
        assert_eq!(
            parse_input_chunk(b"\x1b[1;2D"),
            vec![InputEvent::Key(KeyEvent::shifted("left"))]
        );
        assert_eq!(
            parse_input_chunk(b"\x1b[1;2C"),
            vec![InputEvent::Key(KeyEvent::shifted("right"))]
        );
    }

    #[test]
    fn parses_cmd_c_via_kitty_csi_u_and_xterm_modify_other_keys() {
        let cmd_c = InputEvent::Key(KeyEvent {
            name: "c".into(),
            cmd: true,
            ..Default::default()
        });
        assert_eq!(parse_input_chunk(b"\x1b[99;9u"), vec![cmd_c.clone()]);
        assert_eq!(parse_input_chunk(b"\x1b[27;9;99~"), vec![cmd_c]);
        assert_eq!(
            parse_input_chunk(b"\x1b[99;5u"),
            vec![InputEvent::Key(KeyEvent::ctrl("c"))]
        );
        assert_eq!(
            parse_input_chunk(b"\x1b[119;2u"),
            vec![InputEvent::Key(KeyEvent {
                name: "W".into(),
                char: Some("W".into()),
                shift: true,
                ..Default::default()
            })]
        );
    }

    #[test]
    fn parses_mouse_drag_and_release() {
        assert_eq!(
            parse_input_chunk(b"\x1b[<32;15;10M"),
            vec![mouse(MouseAction::Drag, 15, 10)]
        );
        assert_eq!(
            parse_input_chunk(b"\x1b[<0;15;10m"),
            vec![mouse(MouseAction::Release, 15, 10)]
        );
    }

    #[test]
    fn parses_ss3_keys_rxvt_home_end_and_kitty_subparameters() {
        assert_eq!(
            parse_input_chunk(b"\x1bOA\x1bOB\x1bOC\x1bOD\x1bOH\x1bOF"),
            vec![
                key("up"),
                key("down"),
                key("right"),
                key("left"),
                key("home"),
                key("end")
            ]
        );
        assert_eq!(
            parse_input_chunk(b"\x1b[7~\x1b[8~"),
            vec![key("home"), key("end")]
        );
        assert_eq!(
            parse_input_chunk(b"\x1b[99:67;9:1u"),
            vec![InputEvent::Key(KeyEvent {
                name: "c".into(),
                cmd: true,
                ..Default::default()
            })]
        );
    }

    #[test]
    fn parses_plain_text_and_control_bytes() {
        assert_eq!(
            parse_input_chunk("aé\r\x03\x7f\x1b".as_bytes()),
            vec![
                InputEvent::Key(KeyEvent::printable("a")),
                InputEvent::Key(KeyEvent::printable("é")),
                key("enter"),
                InputEvent::Key(KeyEvent::ctrl("c")),
                key("backspace"),
                key("escape"),
            ]
        );
    }

    #[test]
    fn maps_crossterm_events() {
        use crossterm::event::{Event, KeyCode, KeyEvent as CtKey, KeyModifiers, MouseEventKind};
        let ctrl_c = map_crossterm_event(Event::Key(CtKey::new(
            KeyCode::Char('c'),
            KeyModifiers::CONTROL,
        )));
        assert_eq!(ctrl_c, Some(InputEvent::Key(KeyEvent::ctrl("c"))));
        let wheel = map_crossterm_event(Event::Mouse(crossterm::event::MouseEvent {
            kind: MouseEventKind::ScrollDown,
            column: 4,
            row: 2,
            modifiers: KeyModifiers::NONE,
        }));
        assert_eq!(wheel, Some(mouse(MouseAction::WheelDown, 5, 3)));
    }
}
