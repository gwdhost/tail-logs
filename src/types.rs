use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum LogLevel {
    Error,
    Warn,
    Info,
    Debug,
    Unknown,
}

impl LogLevel {
    pub fn rank(self) -> u8 {
        match self {
            LogLevel::Error => 4,
            LogLevel::Warn => 3,
            LogLevel::Info => 2,
            LogLevel::Debug => 1,
            LogLevel::Unknown => 0,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            LogLevel::Error => "error",
            LogLevel::Warn => "warn",
            LogLevel::Info => "info",
            LogLevel::Debug => "debug",
            LogLevel::Unknown => "unknown",
        }
    }
}

/// Minimum level filter (`all` keeps every entry).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Default)]
pub enum MinLevel {
    #[default]
    All,
    Error,
    Warn,
    Info,
    Debug,
}

impl MinLevel {
    pub fn parse(value: &str) -> Option<MinLevel> {
        match value.to_ascii_lowercase().as_str() {
            "all" => Some(MinLevel::All),
            "error" => Some(MinLevel::Error),
            "warn" => Some(MinLevel::Warn),
            "info" => Some(MinLevel::Info),
            "debug" => Some(MinLevel::Debug),
            _ => None,
        }
    }

    pub fn rank(self) -> u8 {
        match self {
            MinLevel::All => 0,
            MinLevel::Error => LogLevel::Error.rank(),
            MinLevel::Warn => LogLevel::Warn.rank(),
            MinLevel::Info => LogLevel::Info.rank(),
            MinLevel::Debug => LogLevel::Debug.rank(),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StreamStatus {
    Connecting,
    Live,
    Reconnecting,
    Stopped,
    Error,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LayoutMode {
    Vertical,
    Horizontal,
    Grid,
}

impl LayoutMode {
    pub fn as_upper(self) -> &'static str {
        match self {
            LayoutMode::Vertical => "VERTICAL",
            LayoutMode::Horizontal => "HORIZONTAL",
            LayoutMode::Grid => "GRID",
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct LogEntry {
    pub id: i64,
    pub raw: String,
    /// Continuation lines (e.g. stack trace lines) attached to this entry
    pub continuation: Vec<String>,
    pub level: LogLevel,
    pub timestamp: Option<String>,
    pub received_at: i64,
    /// Synthetic request marker divider inserted by user
    pub is_marker: bool,
}

impl LogEntry {
    pub fn full_text(&self) -> String {
        if self.continuation.is_empty() {
            self.raw.clone()
        } else {
            let mut out = self.raw.clone();
            for line in &self.continuation {
                out.push('\n');
                out.push_str(line);
            }
            out
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DockerContainerInfo {
    pub name: String,
    pub image: String,
    pub status: String,
    pub state: String,
    pub running: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DirEntry {
    pub name: String,
    pub is_dir: bool,
    pub full_path: String,
}
