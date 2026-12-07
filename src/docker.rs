use std::time::Duration;

use crate::types::{DirEntry, DockerContainerInfo};
use crate::util::{locale_cmp, posix_join, posix_normalize, run_command, shell_quote};

fn args(list: &[&str]) -> Vec<String> {
    list.iter().map(|s| s.to_string()).collect()
}

pub async fn is_docker_available() -> Result<(), String> {
    match run_command(
        "docker",
        &args(&["info", "--format", "{{.ServerVersion}}"]),
        Duration::from_secs(5),
    )
    .await
    {
        Ok(_) => Ok(()),
        Err(message) => Err(if message.contains("ENOENT") {
            "Docker CLI not found in PATH.".to_string()
        } else {
            "Docker daemon is not running or not accessible.".to_string()
        }),
    }
}

pub fn parse_container_list(stdout: &str) -> Vec<DockerContainerInfo> {
    let mut containers: Vec<DockerContainerInfo> = stdout
        .lines()
        .filter_map(|line| {
            let trimmed = line.trim();
            if trimmed.is_empty() {
                return None;
            }
            let mut parts = trimmed.split('\t');
            let name = parts.next().unwrap_or("").to_string();
            if name.is_empty() {
                return None;
            }
            let image = parts.next().unwrap_or("").to_string();
            let status = parts.next().unwrap_or("").to_string();
            let state = parts.next().unwrap_or("").to_string();
            let running = state.eq_ignore_ascii_case("running");
            Some(DockerContainerInfo {
                name,
                image,
                status,
                state,
                running,
            })
        })
        .collect();

    // Running containers first, then alphabetical
    containers.sort_by(|a, b| {
        b.running
            .cmp(&a.running)
            .then_with(|| locale_cmp(&a.name, &b.name))
    });
    containers
}

pub async fn list_docker_containers() -> Result<Vec<DockerContainerInfo>, String> {
    let output = run_command(
        "docker",
        &args(&[
            "ps",
            "-a",
            "--format",
            "{{.Names}}\t{{.Image}}\t{{.Status}}\t{{.State}}",
        ]),
        Duration::from_secs(8),
    )
    .await?;
    Ok(parse_container_list(&String::from_utf8_lossy(
        &output.stdout,
    )))
}

/// Pick the first candidate container that matches an existing Docker container,
/// preferring running containers over stopped ones while respecting candidate order.
pub fn pick_matching_container<'a>(
    candidates: &[&str],
    containers: &'a [DockerContainerInfo],
) -> Option<&'a DockerContainerInfo> {
    for candidate in candidates {
        if let Some(info) = containers
            .iter()
            .find(|c| c.running && c.name == *candidate)
        {
            return Some(info);
        }
    }
    for candidate in candidates {
        if let Some(info) = containers.iter().find(|c| c.name == *candidate) {
            return Some(info);
        }
    }
    None
}

/// Resolve the first matching container name from `candidates` against live Docker containers.
/// If only one candidate is provided, returns it directly without an extra `docker ps` call.
pub async fn resolve_container(candidates: &[&str]) -> Result<String, String> {
    if candidates.is_empty() {
        return Err("No Docker container configured.".to_string());
    }
    if candidates.len() == 1 {
        return Ok(candidates[0].to_string());
    }
    let containers = list_docker_containers().await?;
    pick_matching_container(candidates, &containers)
        .map(|c| c.name.clone())
        .ok_or_else(|| {
            format!(
                "No matching Docker container found (tried: {})",
                candidates.join(", ")
            )
        })
}

pub async fn get_container_workdir(container: &str) -> String {
    if let Ok(output) = run_command(
        "docker",
        &args(&["inspect", "--format", "{{.Config.WorkingDir}}", container]),
        Duration::from_secs(5),
    )
    .await
    {
        let dir = String::from_utf8_lossy(&output.stdout).trim().to_string();
        if dir.starts_with('/') {
            return dir;
        }
    }
    "/".to_string()
}

pub fn parse_directory_listing(dir_path: &str, stdout: &str) -> Vec<DirEntry> {
    let normalized = posix_normalize(if dir_path.is_empty() { "/" } else { dir_path });
    let mut entries: Vec<DirEntry> = stdout
        .lines()
        .map(|l| l.trim_end_matches('\r'))
        .filter(|l| !l.is_empty() && !matches!(*l, "." | ".." | "./" | "../"))
        .map(|line| {
            let is_dir = line.ends_with('/');
            let name = if is_dir {
                &line[..line.len() - 1]
            } else {
                line
            }
            .to_string();
            let full_path = if normalized == "/" {
                format!("/{name}")
            } else {
                posix_join(&normalized, &name)
            };
            DirEntry {
                name,
                is_dir,
                full_path,
            }
        })
        .collect();
    sort_dir_entries(&mut entries);
    entries
}

/// Directories first, then .log files, then everything else alphabetically
pub fn sort_dir_entries(entries: &mut [DirEntry]) {
    entries.sort_by(|a, b| {
        b.is_dir
            .cmp(&a.is_dir)
            .then_with(|| {
                let a_log = !a.is_dir && a.name.ends_with(".log");
                let b_log = !b.is_dir && b.name.ends_with(".log");
                b_log.cmp(&a_log)
            })
            .then_with(|| locale_cmp(&a.name, &b.name))
    });
}

/// List entries inside a directory of a running Docker container.
/// Uses POSIX-compatible `ls -1pA` so it works on both Alpine/BusyBox and Debian/Ubuntu.
pub async fn list_container_directory(
    container: &str,
    dir_path: &str,
) -> Result<Vec<DirEntry>, String> {
    let normalized = posix_normalize(if dir_path.is_empty() { "/" } else { dir_path });
    let quoted = shell_quote(&normalized);
    let script = format!("ls -1pA {quoted} 2>/dev/null || ls -1p {quoted} 2>/dev/null");
    let output = run_command(
        "docker",
        &args(&["exec", container, "sh", "-c", &script]),
        Duration::from_secs(8),
    )
    .await?;
    Ok(parse_directory_listing(
        &normalized,
        &String::from_utf8_lossy(&output.stdout),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_and_sorts_container_list() {
        let out = "web\tnginx:1\tExited (0) 2 hours ago\texited\napi\tphp:8\tUp 3 hours\trunning\n";
        let list = parse_container_list(out);
        assert_eq!(list[0].name, "api");
        assert!(list[0].running);
        assert_eq!(list[1].name, "web");
        assert!(!list[1].running);
    }

    #[test]
    fn parses_directory_listing_dirs_then_logs() {
        let out = "./\n../\nzeta.txt\nlogs/\napp.log\n.env\n";
        let entries = parse_directory_listing("/var/www/html", out);
        let names: Vec<&str> = entries.iter().map(|e| e.name.as_str()).collect();
        assert_eq!(names, vec!["logs", "app.log", ".env", "zeta.txt"]);
        assert_eq!(entries[0].full_path, "/var/www/html/logs");
        assert!(entries[0].is_dir);
        let root = parse_directory_listing("/", "etc/\n");
        assert_eq!(root[0].full_path, "/etc");
    }

    #[test]
    fn picks_first_matching_container_preferring_running() {
        let out = "api-old\tphp:8\tExited (0) 2 hours ago\texited\n\
                   api-blue\tphp:8\tUp 1 hour\trunning\n\
                   api-green\tphp:8\tUp 3 hours\trunning\n";
        let list = parse_container_list(out);

        // Respects candidate order among running containers
        assert_eq!(
            pick_matching_container(&["api-green", "api-blue"], &list).map(|c| c.name.as_str()),
            Some("api-green")
        );
        // Prefers a running candidate over an earlier stopped candidate
        assert_eq!(
            pick_matching_container(&["api-old", "api-blue"], &list).map(|c| c.name.as_str()),
            Some("api-blue")
        );
        // Skips missing candidates and matches the first present one
        assert_eq!(
            pick_matching_container(&["missing", "api-blue", "api-green"], &list)
                .map(|c| c.name.as_str()),
            Some("api-blue")
        );
        // Falls back to first stopped candidate when none are running
        assert_eq!(
            pick_matching_container(&["missing", "api-old"], &list).map(|c| c.name.as_str()),
            Some("api-old")
        );
        // Returns None when nothing matches
        assert!(pick_matching_container(&["nope", "nada"], &list).is_none());
    }
}
