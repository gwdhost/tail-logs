use std::cmp::Ordering;
use std::path::{Component, Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

pub fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

/// Base directory for tail-logs user state: `$XDG_CONFIG_HOME` or `~/.config` on every platform.
pub fn config_base_dir(xdg_config_home: Option<String>) -> PathBuf {
    if let Some(xdg) = xdg_config_home.filter(|v| !v.is_empty()) {
        return PathBuf::from(xdg);
    }
    home_dir().join(".config")
}

pub fn home_dir() -> PathBuf {
    directories::BaseDirs::new()
        .map(|b| b.home_dir().to_path_buf())
        .unwrap_or_else(|| PathBuf::from("."))
}

/// Approximation of JavaScript `localeCompare` for path-like ASCII strings.
pub fn locale_cmp(a: &str, b: &str) -> Ordering {
    a.to_lowercase()
        .cmp(&b.to_lowercase())
        .then_with(|| b.cmp(a))
}

/// Resolve `p` against `base` (absolute paths are returned as-is), without touching the filesystem.
pub fn resolve_path(base: &Path, p: &str) -> PathBuf {
    let joined = base.join(p);
    normalize_path(&joined)
}

pub fn normalize_path(p: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for comp in p.components() {
        match comp {
            Component::CurDir => {}
            Component::ParentDir => {
                if !out.pop() {
                    out.push("..");
                }
            }
            other => out.push(other.as_os_str()),
        }
    }
    if out.as_os_str().is_empty() {
        PathBuf::from(".")
    } else {
        out
    }
}

/// Equivalent of Node's `path.relative(from, to)` for absolute paths.
pub fn relative_path(from: &Path, to: &Path) -> PathBuf {
    let from_norm = normalize_path(from);
    let to_norm = normalize_path(to);
    let from_c: Vec<Component> = from_norm.components().collect();
    let to_c: Vec<Component> = to_norm.components().collect();
    let mut common = 0;
    while common < from_c.len() && common < to_c.len() && from_c[common] == to_c[common] {
        common += 1;
    }
    let mut out = PathBuf::new();
    for _ in common..from_c.len() {
        out.push("..");
    }
    for c in &to_c[common..] {
        out.push(c.as_os_str());
    }
    out
}

/// POSIX `path.posix.normalize` used for paths inside Docker containers.
pub fn posix_normalize(p: &str) -> String {
    if p.is_empty() {
        return ".".to_string();
    }
    let absolute = p.starts_with('/');
    let trailing = p.ends_with('/');
    let mut parts: Vec<&str> = Vec::new();
    for seg in p.split('/') {
        match seg {
            "" | "." => {}
            ".." => {
                if parts.last().is_some_and(|l| *l != "..") {
                    parts.pop();
                } else if !absolute {
                    parts.push("..");
                }
            }
            s => parts.push(s),
        }
    }
    let mut out = parts.join("/");
    if absolute {
        out = format!("/{out}");
    }
    if out.is_empty() {
        out = ".".to_string();
    }
    if trailing && out != "/" {
        out.push('/');
    }
    out
}

pub fn posix_dirname(p: &str) -> String {
    let trimmed = p.trim_end_matches('/');
    if trimmed.is_empty() {
        return if p.starts_with('/') {
            "/".into()
        } else {
            ".".into()
        };
    }
    match trimmed.rfind('/') {
        Some(0) => "/".to_string(),
        Some(idx) => trimmed[..idx].to_string(),
        None => ".".to_string(),
    }
}

pub fn posix_join(a: &str, b: &str) -> String {
    if a.is_empty() {
        return posix_normalize(b);
    }
    posix_normalize(&format!("{a}/{b}"))
}

pub fn posix_basename(p: &str) -> String {
    let trimmed = p.trim_end_matches('/');
    match trimmed.rfind('/') {
        Some(idx) => trimmed[idx + 1..].to_string(),
        None => trimmed.to_string(),
    }
}

/// Run a command synchronously, killing it if it exceeds `timeout`.
pub fn exec_with_timeout(file: &str, args: &[String], timeout: Duration) -> Result<Output, String> {
    let mut child = Command::new(file)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("spawn {file}: {e}"))?;
    let started = Instant::now();
    loop {
        match child.try_wait() {
            Ok(Some(_)) => break,
            Ok(None) => {
                if started.elapsed() >= timeout {
                    let _ = child.kill();
                    let _ = child.wait();
                    return Err(format!("Command timed out: {file}"));
                }
                std::thread::sleep(Duration::from_millis(20));
            }
            Err(e) => return Err(e.to_string()),
        }
    }
    let output = child.wait_with_output().map_err(|e| e.to_string())?;
    if output.status.success() {
        Ok(output)
    } else {
        let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
        Err(if stderr.is_empty() {
            format!(
                "Command failed: {file} {} (exit code {})",
                args.join(" "),
                output.status.code().unwrap_or(-1)
            )
        } else {
            format!("Command failed: {file} {}\n{stderr}", args.join(" "))
        })
    }
}

/// Async command runner with timeout; returns stdout/stderr on success (exit code 0).
pub async fn run_command(file: &str, args: &[String], timeout: Duration) -> Result<Output, String> {
    let child = tokio::process::Command::new(file)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .map_err(|e| {
            if e.kind() == std::io::ErrorKind::NotFound {
                format!("spawn {file} ENOENT")
            } else {
                format!("spawn {file}: {e}")
            }
        })?;
    let output = match tokio::time::timeout(timeout, child.wait_with_output()).await {
        Ok(res) => res.map_err(|e| e.to_string())?,
        Err(_) => {
            return Err(format!(
                "Command timed out after {}ms: {file} {}",
                timeout.as_millis(),
                args.join(" ")
            ));
        }
    };
    if output.status.success() {
        Ok(output)
    } else {
        let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
        Err(
            format!("Command failed: {file} {}\n{stderr}", args.join(" "))
                .trim()
                .to_string(),
        )
    }
}

/// Quote a string for POSIX `sh` (single quotes).
pub fn shell_quote(arg: &str) -> String {
    format!("'{}'", arg.replace('\'', "'\\''"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn posix_helpers_match_node_semantics() {
        assert_eq!(posix_normalize("/var/www/../log//app/"), "/var/log/app/");
        assert_eq!(posix_normalize("/"), "/");
        assert_eq!(posix_dirname("/var/www/html"), "/var/www");
        assert_eq!(posix_dirname("/var"), "/");
        assert_eq!(
            posix_join("/var/www", "laravel.log"),
            "/var/www/laravel.log"
        );
        assert_eq!(posix_basename("/var/www/html/app.log"), "app.log");
    }

    #[test]
    fn relative_paths() {
        assert_eq!(
            relative_path(Path::new("/a/b"), Path::new("/a/b/c/d.log")),
            PathBuf::from("c/d.log")
        );
        assert_eq!(
            relative_path(Path::new("/a/b"), Path::new("/a/x.log")),
            PathBuf::from("../x.log")
        );
    }
}
