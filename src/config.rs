use std::fs;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::util::{config_base_dir, locale_cmp, posix_basename};

pub const CONFIG_FILENAME: &str = ".tail-log.json";

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type")]
pub enum LogSourceConfig {
    #[serde(rename = "file")]
    File {
        path: String,
        #[serde(skip_serializing_if = "Option::is_none", default)]
        name: Option<String>,
        #[serde(rename = "tailLines", skip_serializing_if = "Option::is_none", default)]
        tail_lines: Option<u64>,
    },
    #[serde(rename = "docker")]
    Docker {
        #[serde(skip_serializing_if = "Option::is_none", default)]
        container: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none", default)]
        containers: Option<Vec<String>>,
        #[serde(skip_serializing_if = "Option::is_none", default)]
        path: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none", default)]
        name: Option<String>,
        #[serde(rename = "tailLines", skip_serializing_if = "Option::is_none", default)]
        tail_lines: Option<u64>,
    },
    #[serde(rename = "docker-logs")]
    DockerLogs {
        container: String,
        #[serde(skip_serializing_if = "Option::is_none", default)]
        name: Option<String>,
        #[serde(rename = "tailLines", skip_serializing_if = "Option::is_none", default)]
        tail_lines: Option<u64>,
    },
}

impl LogSourceConfig {
    pub fn file(path: &str) -> Self {
        LogSourceConfig::File {
            path: path.to_string(),
            name: None,
            tail_lines: None,
        }
    }

    pub fn type_str(&self) -> &'static str {
        match self {
            LogSourceConfig::File { .. } => "file",
            LogSourceConfig::Docker { .. } => "docker",
            LogSourceConfig::DockerLogs { .. } => "docker-logs",
        }
    }

    pub fn name(&self) -> Option<&str> {
        match self {
            LogSourceConfig::File { name, .. }
            | LogSourceConfig::Docker { name, .. }
            | LogSourceConfig::DockerLogs { name, .. } => name.as_deref(),
        }
    }

    pub fn set_name(&mut self, value: Option<String>) {
        match self {
            LogSourceConfig::File { name, .. }
            | LogSourceConfig::Docker { name, .. }
            | LogSourceConfig::DockerLogs { name, .. } => *name = value,
        }
    }

    pub fn tail_lines(&self) -> Option<u64> {
        match self {
            LogSourceConfig::File { tail_lines, .. }
            | LogSourceConfig::Docker { tail_lines, .. }
            | LogSourceConfig::DockerLogs { tail_lines, .. } => *tail_lines,
        }
    }

    pub fn with_tail_lines(&self, value: u64) -> Self {
        let mut copy = self.clone();
        match &mut copy {
            LogSourceConfig::File { tail_lines, .. }
            | LogSourceConfig::Docker { tail_lines, .. }
            | LogSourceConfig::DockerLogs { tail_lines, .. } => *tail_lines = Some(value),
        }
        copy
    }

    pub fn container(&self) -> Option<&str> {
        match self {
            LogSourceConfig::File { .. } => None,
            LogSourceConfig::Docker {
                container,
                containers,
                ..
            } => container.as_deref().or_else(|| {
                containers
                    .as_deref()
                    .and_then(|c| c.first())
                    .map(String::as_str)
            }),
            LogSourceConfig::DockerLogs { container, .. } => Some(container),
        }
    }

    /// All configured Docker container candidates in priority order (deduplicated).
    pub fn containers(&self) -> Vec<&str> {
        match self {
            LogSourceConfig::File { .. } => Vec::new(),
            LogSourceConfig::Docker {
                container,
                containers,
                ..
            } => {
                let mut out: Vec<&str> = Vec::new();
                if let Some(c) = container.as_deref() {
                    out.push(c);
                }
                if let Some(list) = containers.as_deref() {
                    for c in list {
                        if !out.contains(&c.as_str()) {
                            out.push(c.as_str());
                        }
                    }
                }
                out
            }
            LogSourceConfig::DockerLogs { container, .. } => vec![container.as_str()],
        }
    }

    /// File path (local file, or file inside a Docker container).
    pub fn path(&self) -> Option<&str> {
        match self {
            LogSourceConfig::File { path, .. } => Some(path),
            LogSourceConfig::Docker { path, .. } => path.as_deref(),
            LogSourceConfig::DockerLogs { .. } => None,
        }
    }

    /// True when the source streams container stdout/stderr (`docker logs`).
    pub fn is_docker_stdout(&self) -> bool {
        match self {
            LogSourceConfig::DockerLogs { .. } => true,
            LogSourceConfig::Docker { path, .. } => path.is_none(),
            LogSourceConfig::File { .. } => false,
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UserPrefs {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub wrap_lines: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub notify_on_error: Option<bool>,
}

pub fn get_prefs_path() -> PathBuf {
    config_base_dir(std::env::var("XDG_CONFIG_HOME").ok())
        .join("tail-logs")
        .join("prefs.json")
}

pub fn load_user_prefs() -> UserPrefs {
    load_user_prefs_from(&get_prefs_path())
}

pub fn load_user_prefs_from(path: &Path) -> UserPrefs {
    let Ok(raw) = fs::read_to_string(path) else {
        return UserPrefs::default();
    };
    let Ok(Value::Object(rec)) = serde_json::from_str::<Value>(&raw) else {
        return UserPrefs::default();
    };
    UserPrefs {
        wrap_lines: rec.get("wrapLines").and_then(Value::as_bool),
        notify_on_error: rec.get("notifyOnError").and_then(Value::as_bool),
    }
}

pub fn save_user_prefs(prefs: &UserPrefs) {
    save_user_prefs_to(&get_prefs_path(), prefs);
}

pub fn save_user_prefs_to(path: &Path, prefs: &UserPrefs) {
    // Ignore persistence errors so TUI never crashes
    if let Some(parent) = path.parent() {
        let _ = fs::create_dir_all(parent);
    }
    if let Ok(json) = serde_json::to_string_pretty(prefs) {
        let _ = fs::write(path, json + "\n");
    }
}

pub fn get_config_path(cwd: &Path) -> PathBuf {
    cwd.join(CONFIG_FILENAME)
}

pub fn config_exists(cwd: &Path) -> bool {
    get_config_path(cwd).exists()
}

fn non_empty_str(rec: &serde_json::Map<String, Value>, key: &str) -> Option<String> {
    rec.get(key)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
}

fn non_empty_str_list(
    rec: &serde_json::Map<String, Value>,
    key: &str,
    entry_num: usize,
    type_name: &str,
) -> Result<Option<Vec<String>>, String> {
    let Some(val) = rec.get(key) else {
        return Ok(None);
    };
    if val.is_null() {
        return Ok(None);
    }
    let Value::Array(items) = val else {
        return Err(format!(
            "Entry #{entry_num} (\"{type_name}\") has an invalid \"{key}\" (expected an array of non-empty strings)."
        ));
    };
    let mut out = Vec::with_capacity(items.len());
    for item in items {
        let Some(s) = item.as_str().map(str::trim).filter(|s| !s.is_empty()) else {
            return Err(format!(
                "Entry #{entry_num} (\"{type_name}\") has an invalid \"{key}\" (expected an array of non-empty strings)."
            ));
        };
        out.push(s.to_string());
    }
    Ok((!out.is_empty()).then_some(out))
}

fn positive_tail_lines(rec: &serde_json::Map<String, Value>) -> Option<u64> {
    rec.get("tailLines")
        .and_then(Value::as_f64)
        .filter(|n| *n > 0.0)
        .map(|n| n.floor() as u64)
}

pub fn load_config(cwd: &Path) -> Result<Vec<LogSourceConfig>, String> {
    let config_path = get_config_path(cwd);
    if !config_path.exists() {
        return Err(format!("Config file not found: {}", config_path.display()));
    }

    let parsed: Value = fs::read_to_string(&config_path)
        .map_err(|e| e.to_string())
        .and_then(|raw| serde_json::from_str(&raw).map_err(|e| e.to_string()))
        .map_err(|e| format!("Failed to parse {CONFIG_FILENAME}: {e}"))?;

    let Value::Array(items) = parsed else {
        return Err(format!(
            "{CONFIG_FILENAME} must contain a JSON array of log sources."
        ));
    };

    let mut sources = Vec::with_capacity(items.len());
    for (i, item) in items.iter().enumerate() {
        let n = i + 1;
        let Value::Object(rec) = item else {
            return Err(format!(
                "Entry #{n} in {CONFIG_FILENAME} must be an object."
            ));
        };
        let name = non_empty_str(rec, "name");
        let tail_lines = positive_tail_lines(rec);
        match rec.get("type").and_then(Value::as_str) {
            Some("file") => {
                let path = non_empty_str(rec, "path")
                    .ok_or_else(|| format!("Entry #{n} (\"file\") is missing a valid \"path\"."))?;
                sources.push(LogSourceConfig::File {
                    path,
                    name,
                    tail_lines,
                });
            }
            Some("docker") => {
                let container = non_empty_str(rec, "container");
                let containers = non_empty_str_list(rec, "containers", n, "docker")?;
                if container.is_none() && containers.is_none() {
                    return Err(format!(
                        "Entry #{n} (\"docker\") is missing a valid \"container\" or \"containers\"."
                    ));
                }
                sources.push(LogSourceConfig::Docker {
                    container,
                    containers,
                    path: non_empty_str(rec, "path"),
                    name,
                    tail_lines,
                });
            }
            Some("docker-logs") => {
                let container = non_empty_str(rec, "container").ok_or_else(|| {
                    format!("Entry #{n} (\"docker-logs\") is missing a valid \"container\".")
                })?;
                sources.push(LogSourceConfig::DockerLogs {
                    container,
                    name,
                    tail_lines,
                });
            }
            _ => {
                let shown = match rec.get("type") {
                    Some(Value::String(s)) => s.clone(),
                    Some(Value::Null) => "null".to_string(),
                    None => "undefined".to_string(),
                    Some(other) => other.to_string(),
                };
                return Err(format!(
                    "Entry #{n} has unsupported type \"{shown}\". Expected \"file\", \"docker\", or \"docker-logs\"."
                ));
            }
        }
    }
    Ok(sources)
}

pub fn save_config(cwd: &Path, sources: &[LogSourceConfig]) -> Result<PathBuf, String> {
    let config_path = get_config_path(cwd);
    let json = serde_json::to_string_pretty(sources).map_err(|e| e.to_string())?;
    fs::write(&config_path, json + "\n").map_err(|e| e.to_string())?;
    Ok(config_path)
}

pub fn get_source_label(source: &LogSourceConfig) -> String {
    if let Some(name) = source.name() {
        return name.to_string();
    }
    match source {
        LogSourceConfig::File { path, .. } => {
            let base = posix_basename(&path.replace('\\', "/"));
            if base.is_empty() { path.clone() } else { base }
        }
        LogSourceConfig::DockerLogs { container, .. } => {
            format!("{container} (stdout)")
        }
        LogSourceConfig::Docker { path: None, .. } => {
            format!("{} (stdout)", source.container().unwrap_or_default())
        }
        LogSourceConfig::Docker {
            path: Some(path), ..
        } => format!(
            "{}:{}",
            source.container().unwrap_or_default(),
            posix_basename(path)
        ),
    }
}

pub fn get_source_subtitle(source: &LogSourceConfig) -> String {
    match source {
        LogSourceConfig::File { path, .. } => path.clone(),
        LogSourceConfig::DockerLogs { container, .. } => {
            format!("docker logs {container}")
        }
        LogSourceConfig::Docker { path: None, .. } => {
            format!("docker logs {}", source.containers().join("|"))
        }
        LogSourceConfig::Docker {
            path: Some(path), ..
        } => format!("docker:{} {path}", source.containers().join("|")),
    }
}

/// Scan common log directories in the current workspace so setup can suggest them immediately.
pub fn detect_common_log_files(cwd: &Path) -> Vec<String> {
    let candidates = ["storage/logs", "logs", "log", "var/log", "tmp/logs", "."];
    let mut found: Vec<String> = Vec::new();

    for rel_dir in candidates {
        let abs_dir = cwd.join(rel_dir);
        if !abs_dir.is_dir() {
            continue;
        }
        let Ok(entries) = fs::read_dir(&abs_dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let is_file = entry.file_type().map(|t| t.is_file()).unwrap_or(false);
            if !is_file {
                continue;
            }
            let name = entry.file_name().to_string_lossy().to_string();
            if name.ends_with(".log") || name.ends_with(".log.txt") {
                let rel = if rel_dir == "." {
                    format!("./{name}")
                } else {
                    format!("./{rel_dir}/{name}")
                };
                if !found.contains(&rel) {
                    found.push(rel);
                }
            }
        }
    }

    found.sort_by(|a, b| locale_cmp(a, b));
    found
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn saves_loads_and_validates_config_entries() {
        let tmp = tempfile::tempdir().unwrap();
        let sample = vec![
            LogSourceConfig::file("./storage/logs/laravel.log"),
            LogSourceConfig::Docker {
                container: Some("api".into()),
                containers: None,
                path: Some("/var/www/html/storage/logs/laravel.log".into()),
                name: None,
                tail_lines: None,
            },
            LogSourceConfig::Docker {
                container: None,
                containers: Some(vec!["api-dev".into(), "api-prod".into()]),
                path: Some("/var/www/html/storage/logs/laravel.log".into()),
                name: None,
                tail_lines: None,
            },
            LogSourceConfig::DockerLogs {
                container: "redis".into(),
                name: None,
                tail_lines: None,
            },
        ];
        save_config(tmp.path(), &sample).unwrap();
        let loaded = load_config(tmp.path()).unwrap();
        assert_eq!(loaded, sample);
        assert_eq!(get_source_label(&loaded[0]), "laravel.log");
        assert_eq!(get_source_label(&loaded[1]), "api:laravel.log");
        assert_eq!(get_source_label(&loaded[2]), "api-dev:laravel.log");
        assert_eq!(
            get_source_subtitle(&loaded[2]),
            "docker:api-dev|api-prod /var/www/html/storage/logs/laravel.log"
        );
        assert_eq!(loaded[2].containers(), vec!["api-dev", "api-prod"]);
        assert_eq!(get_source_label(&loaded[3]), "redis (stdout)");

        let raw = fs::read_to_string(get_config_path(tmp.path())).unwrap();
        assert!(raw.starts_with(
            "[\n  {\n    \"type\": \"file\",\n    \"path\": \"./storage/logs/laravel.log\"\n  },"
        ));
    }

    #[test]
    fn rejects_invalid_entries_with_descriptive_errors() {
        let tmp = tempfile::tempdir().unwrap();
        fs::write(get_config_path(tmp.path()), r#"[{"type":"docker"}]"#).unwrap();
        assert_eq!(
            load_config(tmp.path()).unwrap_err(),
            "Entry #1 (\"docker\") is missing a valid \"container\" or \"containers\"."
        );
        fs::write(
            get_config_path(tmp.path()),
            r#"[{"type":"docker","containers":[]}]"#,
        )
        .unwrap();
        assert_eq!(
            load_config(tmp.path()).unwrap_err(),
            "Entry #1 (\"docker\") is missing a valid \"container\" or \"containers\"."
        );
        fs::write(
            get_config_path(tmp.path()),
            r#"[{"type":"docker","containers":["api",""]}]"#,
        )
        .unwrap();
        assert!(
            load_config(tmp.path())
                .unwrap_err()
                .contains("invalid \"containers\"")
        );
        fs::write(
            get_config_path(tmp.path()),
            r#"[{"type":"docker","containers":"api"}]"#,
        )
        .unwrap();
        assert!(
            load_config(tmp.path())
                .unwrap_err()
                .contains("invalid \"containers\"")
        );
        fs::write(get_config_path(tmp.path()), r#"[{"type":"ftp"}]"#).unwrap();
        assert!(
            load_config(tmp.path())
                .unwrap_err()
                .contains("unsupported type \"ftp\"")
        );
        fs::write(get_config_path(tmp.path()), r#"{}"#).unwrap();
        assert!(
            load_config(tmp.path())
                .unwrap_err()
                .contains("must contain a JSON array")
        );
    }

    #[test]
    fn auto_detects_common_log_files() {
        let tmp = tempfile::tempdir().unwrap();
        fs::create_dir_all(tmp.path().join("storage").join("logs")).unwrap();
        fs::write(
            tmp.path().join("storage").join("logs").join("laravel.log"),
            "",
        )
        .unwrap();
        fs::write(tmp.path().join("app.log"), "").unwrap();
        assert_eq!(
            detect_common_log_files(tmp.path()),
            vec![
                "./app.log".to_string(),
                "./storage/logs/laravel.log".to_string()
            ]
        );
    }

    #[test]
    fn persists_and_loads_user_preferences() {
        let tmp = tempfile::tempdir().unwrap();
        let prefs_path = tmp.path().join("tail-logs").join("prefs.json");
        assert_eq!(load_user_prefs_from(&prefs_path), UserPrefs::default());
        save_user_prefs_to(
            &prefs_path,
            &UserPrefs {
                wrap_lines: Some(true),
                notify_on_error: Some(false),
            },
        );
        assert_eq!(
            load_user_prefs_from(&prefs_path),
            UserPrefs {
                wrap_lines: Some(true),
                notify_on_error: Some(false),
            }
        );
        assert_eq!(
            config_base_dir(Some(tmp.path().display().to_string()))
                .join("tail-logs")
                .join("prefs.json"),
            prefs_path
        );
    }
}
