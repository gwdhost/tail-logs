use std::cmp::Ordering;
use std::collections::HashMap;
use std::io::IsTerminal;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Mutex;
use std::sync::mpsc::{self, Receiver};
use std::time::Duration;

use serde::{Deserialize, Serialize};

use crate::tui::ansi;
use crate::util::{config_base_dir, now_ms};

pub const PACKAGE_NAME: &str = "tail-logs";
pub const REGISTRY_LATEST_URL: &str = "https://registry.npmjs.org/tail-logs/latest";
pub const UPDATE_CHECK_INTERVAL_MS: i64 = 24 * 60 * 60 * 1000;
pub const INSTALL_SH_URL: &str =
    "https://github.com/gwdhost/tail-logs/releases/latest/download/tail-logs-installer.sh";
pub const INSTALL_PS1_URL: &str =
    "https://github.com/gwdhost/tail-logs/releases/latest/download/tail-logs-installer.ps1";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum InstallMethod {
    Npm,
    Bun,
    Pnpm,
    Yarn,
    Npx,
    Git,
    Homebrew,
    Cargo,
    Standalone,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InstallMethodInfo {
    pub method: InstallMethod,
    pub command: String,
    pub args: Vec<String>,
    pub display_command: String,
    pub cwd: Option<PathBuf>,
    pub env: Vec<(String, String)>,
}

impl InstallMethodInfo {
    fn simple(
        method: InstallMethod,
        command: &str,
        args: &[&str],
        display_command: String,
    ) -> Self {
        Self {
            method,
            command: command.to_string(),
            args: args.iter().map(|s| s.to_string()).collect(),
            display_command,
            cwd: None,
            env: Vec::new(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UpdateCache {
    pub last_checked_at: i64,
    pub latest_version: String,
}

#[derive(Debug, Clone, Default)]
pub struct UpdateCommandOptions {
    pub check_only: bool,
    pub force: bool,
    pub json: bool,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct UpdateCommandResult {
    pub current_version: String,
    pub latest_version: Option<String>,
    pub update_available: bool,
    pub install_method: InstallMethod,
    pub command: String,
    pub updated: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
}

pub fn get_current_version() -> &'static str {
    env!("CARGO_PKG_VERSION")
}

struct ParsedSemver {
    major: u64,
    minor: u64,
    patch: u64,
    prerelease: Vec<String>,
}

fn parse_semver(version: &str) -> Option<ParsedSemver> {
    let trimmed = version.trim();
    let cleaned = trimmed
        .strip_prefix('v')
        .or_else(|| trimmed.strip_prefix('V'))
        .unwrap_or(trimmed);
    let core_and_pre = cleaned.split('+').next().unwrap_or("");
    let (core, pre) = match core_and_pre.find('-') {
        Some(i) => (&core_and_pre[..i], &core_and_pre[i + 1..]),
        None => (core_and_pre, ""),
    };
    let parts: Vec<&str> = core.split('.').collect();
    if parts.len() != 3 {
        return None;
    }
    let nums: Vec<u64> = parts
        .iter()
        .map(|p| p.parse::<u64>().ok())
        .collect::<Option<_>>()?;
    Some(ParsedSemver {
        major: nums[0],
        minor: nums[1],
        patch: nums[2],
        prerelease: if pre.is_empty() {
            Vec::new()
        } else {
            pre.split('.').map(String::from).collect()
        },
    })
}

fn ord_to_i32(o: Ordering) -> i32 {
    match o {
        Ordering::Less => -1,
        Ordering::Equal => 0,
        Ordering::Greater => 1,
    }
}

/// Compare two semver strings. Returns -1 if a < b, 0 if equal, 1 if a > b.
pub fn compare_semver(a: &str, b: &str) -> i32 {
    let (Some(pa), Some(pb)) = (parse_semver(a), parse_semver(b)) else {
        return ord_to_i32(a.cmp(b));
    };
    let core = (pa.major, pa.minor, pa.patch).cmp(&(pb.major, pb.minor, pb.patch));
    if core != Ordering::Equal {
        return ord_to_i32(core);
    }
    // No prerelease > has prerelease (e.g. 1.0.0 > 1.0.0-beta.1)
    match (pa.prerelease.is_empty(), pb.prerelease.is_empty()) {
        (true, true) => return 0,
        (true, false) => return 1,
        (false, true) => return -1,
        _ => {}
    }
    let len = pa.prerelease.len().max(pb.prerelease.len());
    for i in 0..len {
        let (Some(ia), Some(ib)) = (pa.prerelease.get(i), pb.prerelease.get(i)) else {
            return if pa.prerelease.get(i).is_none() {
                -1
            } else {
                1
            };
        };
        if ia == ib {
            continue;
        }
        let is_num = |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit());
        return match (is_num(ia), is_num(ib)) {
            (true, true) => ord_to_i32(
                ia.parse::<u64>()
                    .unwrap_or(0)
                    .cmp(&ib.parse::<u64>().unwrap_or(0)),
            ),
            (true, false) => -1,
            (false, true) => 1,
            _ => ord_to_i32(ia.cmp(ib)),
        };
    }
    0
}

pub fn is_newer_version(current: &str, latest: &str) -> bool {
    compare_semver(current, latest) < 0
}

pub fn get_update_cache_path() -> PathBuf {
    config_base_dir(std::env::var("XDG_CONFIG_HOME").ok())
        .join("tail-logs")
        .join("update-check.json")
}

pub fn load_update_cache_from(path: &Path) -> Option<UpdateCache> {
    let raw = std::fs::read_to_string(path).ok()?;
    let parsed: UpdateCache = serde_json::from_str(&raw).ok()?;
    let latest = parsed.latest_version.trim();
    if latest.is_empty() {
        return None;
    }
    Some(UpdateCache {
        last_checked_at: parsed.last_checked_at,
        latest_version: latest.to_string(),
    })
}

pub fn save_update_cache_to(path: &Path, cache: &UpdateCache) {
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    if let Ok(json) = serde_json::to_string_pretty(cache) {
        let _ = std::fs::write(path, format!("{json}\n"));
    }
}

pub fn load_update_cache() -> Option<UpdateCache> {
    load_update_cache_from(&get_update_cache_path())
}

pub fn save_update_cache(cache: &UpdateCache) {
    save_update_cache_to(&get_update_cache_path(), cache);
}

pub fn is_cache_stale(cache: Option<&UpdateCache>, now: i64) -> bool {
    match cache {
        None => true,
        Some(c) => now - c.last_checked_at >= UPDATE_CHECK_INTERVAL_MS,
    }
}

pub fn is_update_check_disabled(env: &HashMap<String, String>) -> bool {
    let truthy = |k: &str| {
        env.get(k)
            .map(|v| v == "1" || v.eq_ignore_ascii_case("true"))
            .unwrap_or(false)
    };
    truthy("TAIL_LOGS_NO_UPDATE_CHECK") || truthy("NO_UPDATE_NOTIFIER") || truthy("CI")
}

fn update_check_disabled_now() -> bool {
    is_update_check_disabled(&std::env::vars().collect())
}

/// Fetches the latest published version from the npm registry using the system `curl`
/// (available on macOS, Linux, and Windows 10+), avoiding a bundled TLS stack.
pub fn fetch_latest_version(timeout: Duration) -> Option<String> {
    let output = Command::new("curl")
        .args([
            "-fsSL",
            "--max-time",
            &format!("{:.1}", timeout.as_secs_f64()),
            "-H",
            "Accept: application/json",
            REGISTRY_LATEST_URL,
        ])
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    let data: serde_json::Value = serde_json::from_slice(&output.stdout).ok()?;
    let version = data.get("version")?.as_str()?.trim();
    (!version.is_empty()).then(|| version.to_string())
}

fn git_install(root: &Path) -> InstallMethodInfo {
    InstallMethodInfo {
        method: InstallMethod::Git,
        command: "git".into(),
        args: vec!["pull".into(), "--ff-only".into()],
        display_command: format!(
            "git pull --ff-only && cargo build --release (in {})",
            root.display()
        ),
        cwd: Some(root.to_path_buf()),
        env: Vec::new(),
    }
}

/// Detects how the npm wrapper package at `package_root` was installed.
pub fn detect_install_method_from_package_root(package_root: &Path) -> InstallMethodInfo {
    let resolved =
        std::fs::canonicalize(package_root).unwrap_or_else(|_| package_root.to_path_buf());
    let normalized = resolved.to_string_lossy().replace('\\', "/").to_lowercase();

    // Installed from a local git clone (e.g. `npm link`)
    if resolved.join(".git").exists() {
        return git_install(&resolved);
    }

    let latest = format!("{PACKAGE_NAME}@latest");
    if normalized.contains("/_npx/") {
        return InstallMethodInfo::simple(
            InstallMethod::Npx,
            "npm",
            &["install", "-g", &latest],
            format!("npx {latest}"),
        );
    }
    if normalized.contains("/.bun/") {
        return InstallMethodInfo::simple(
            InstallMethod::Bun,
            "bun",
            &["install", "-g", &latest],
            format!("bun install -g {latest}"),
        );
    }
    if normalized.contains("/pnpm/") {
        return InstallMethodInfo::simple(
            InstallMethod::Pnpm,
            "pnpm",
            &["add", "-g", &latest],
            format!("pnpm add -g {latest}"),
        );
    }
    if normalized.contains("/yarn/") {
        return InstallMethodInfo::simple(
            InstallMethod::Yarn,
            "yarn",
            &["global", "add", &latest],
            format!("yarn global add {latest}"),
        );
    }
    InstallMethodInfo::simple(
        InstallMethod::Npm,
        "npm",
        &["install", "-g", &latest],
        format!("npm install -g {latest}"),
    )
}

/// Detects how a natively-run binary at `exe` was installed (Homebrew, Cargo, git checkout,
/// or the standalone installer script).
pub fn detect_install_method_from_exe(exe: &Path, windows: bool) -> InstallMethodInfo {
    let resolved = std::fs::canonicalize(exe).unwrap_or_else(|_| exe.to_path_buf());
    let normalized = resolved.to_string_lossy().replace('\\', "/").to_lowercase();

    if normalized.contains("/cellar/")
        || normalized.contains("/homebrew/")
        || normalized.contains("linuxbrew/")
    {
        return InstallMethodInfo::simple(
            InstallMethod::Homebrew,
            "brew",
            &["upgrade", PACKAGE_NAME],
            format!("brew upgrade {PACKAGE_NAME}"),
        );
    }
    if normalized.contains("/.cargo/bin/") {
        return InstallMethodInfo::simple(
            InstallMethod::Cargo,
            "cargo",
            &["install", PACKAGE_NAME, "--locked", "--force"],
            format!("cargo install {PACKAGE_NAME} --locked --force"),
        );
    }

    // Built from a local checkout: <repo>/target/<profile>/tail-logs
    if let Some(repo) = resolved
        .ancestors()
        .find(|dir| dir.file_name().is_some_and(|n| n == "target"))
        .and_then(Path::parent)
        && repo.join(".git").exists()
        && repo.join("Cargo.toml").exists()
    {
        return git_install(repo);
    }

    let install_dir = resolved
        .parent()
        .map(|p| p.to_string_lossy().into_owned())
        .unwrap_or_default();
    if windows {
        let script = format!("irm {INSTALL_PS1_URL} | iex");
        InstallMethodInfo {
            method: InstallMethod::Standalone,
            command: "powershell".into(),
            args: vec![
                "-NoProfile".into(),
                "-ExecutionPolicy".into(),
                "Bypass".into(),
                "-Command".into(),
                script.clone(),
            ],
            display_command: script,
            cwd: None,
            env: vec![("TAIL_LOGS_INSTALL_DIR".into(), install_dir)],
        }
    } else {
        let script = format!("curl -fsSL {INSTALL_SH_URL} | sh");
        InstallMethodInfo {
            method: InstallMethod::Standalone,
            command: "sh".into(),
            args: vec!["-c".into(), script.clone()],
            display_command: script,
            cwd: None,
            env: vec![("TAIL_LOGS_INSTALL_DIR".into(), install_dir)],
        }
    }
}

/// The npm launcher (`bin/tail-logs.js`) exports TAIL_LOGS_PACKAGE_ROOT so the native binary
/// can tell it was installed through a JavaScript package manager.
pub fn detect_install_method() -> InstallMethodInfo {
    if let Ok(root) = std::env::var("TAIL_LOGS_PACKAGE_ROOT")
        && !root.trim().is_empty()
    {
        return detect_install_method_from_package_root(Path::new(&root));
    }
    let exe = std::env::current_exe().unwrap_or_else(|_| PathBuf::from(PACKAGE_NAME));
    detect_install_method_from_exe(&exe, cfg!(windows))
}

fn build_command(command: &str, args: &[String]) -> Command {
    // npm/pnpm/yarn/bun are .cmd shims on Windows and need a shell to resolve.
    if cfg!(windows) && command != "powershell" {
        let mut cmd = Command::new("cmd");
        cmd.arg("/C").arg(command).args(args);
        cmd
    } else {
        let mut cmd = Command::new(command);
        cmd.args(args);
        cmd
    }
}

fn run_install_command(install: &InstallMethodInfo, quiet: bool) -> i32 {
    let mut cmd = build_command(&install.command, &install.args);
    if let Some(cwd) = &install.cwd {
        cmd.current_dir(cwd);
    }
    for (k, v) in &install.env {
        cmd.env(k, v);
    }
    if quiet {
        cmd.stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
    }
    match cmd.status() {
        Ok(status) => status.code().unwrap_or(1),
        Err(_) => 1,
    }
}

fn run_git_source_update(repo_dir: &Path, quiet: bool) -> Result<(), String> {
    let display = repo_dir.display();
    let status = Command::new("git")
        .args(["status", "--porcelain"])
        .current_dir(repo_dir)
        .output();
    if let Ok(out) = &status
        && out.status.success()
        && !String::from_utf8_lossy(&out.stdout).trim().is_empty()
    {
        return Err(format!(
            "Local git checkout at {display} has uncommitted changes. Commit or stash them, then run \"git pull && cargo build --release\"."
        ));
    }

    let stdio = || {
        if quiet {
            Stdio::null()
        } else {
            Stdio::inherit()
        }
    };
    let pull = Command::new("git")
        .args(["pull", "--ff-only"])
        .current_dir(repo_dir)
        .stdout(stdio())
        .stderr(stdio())
        .status();
    if !pull.map(|s| s.success()).unwrap_or(false) {
        return Err(format!("git pull --ff-only failed in {display}."));
    }

    let build = Command::new("cargo")
        .args(["build", "--release"])
        .current_dir(repo_dir)
        .stdout(stdio())
        .stderr(stdio())
        .status();
    if !build.map(|s| s.success()).unwrap_or(false) {
        return Err(format!("cargo build --release failed in {display}."));
    }
    Ok(())
}

fn print_result_json(result: &UpdateCommandResult) {
    println!(
        "{}",
        serde_json::to_string_pretty(result).unwrap_or_default()
    );
}

/// Runs `tail-logs update`. Returns the result and whether the process should exit non-zero.
pub async fn run_update_command(options: UpdateCommandOptions) -> (UpdateCommandResult, bool) {
    tokio::task::spawn_blocking(move || run_update_command_blocking(&options))
        .await
        .expect("update task panicked")
}

fn run_update_command_blocking(options: &UpdateCommandOptions) -> (UpdateCommandResult, bool) {
    let current_version = get_current_version().to_string();
    let install = detect_install_method();
    let use_color = std::io::stdout().is_terminal() && !options.json;
    let c = |code: &'static str| if use_color { code } else { "" };

    if !options.json {
        println!(
            "{}Checking npm registry for {PACKAGE_NAME}...{}",
            c(ansi::GRAY),
            c(ansi::RESET)
        );
    }

    let make = |latest: Option<String>, available: bool, updated: bool, message: Option<String>| {
        UpdateCommandResult {
            current_version: current_version.clone(),
            latest_version: latest,
            update_available: available,
            install_method: install.method,
            command: install.display_command.clone(),
            updated,
            message,
        }
    };

    let Some(latest_version) = fetch_latest_version(Duration::from_secs(8)) else {
        let result = make(
            None,
            false,
            false,
            Some(
                "Could not reach the npm registry. Check your internet connection and try again."
                    .into(),
            ),
        );
        if options.json {
            print_result_json(&result);
        } else {
            eprintln!(
                "{}✕ {}{}",
                c(ansi::RED),
                result.message.as_deref().unwrap_or(""),
                c(ansi::RESET)
            );
        }
        return (result, true);
    };

    save_update_cache(&UpdateCache {
        last_checked_at: now_ms(),
        latest_version: latest_version.clone(),
    });

    let update_available = is_newer_version(&current_version, &latest_version);

    if !update_available && !options.force {
        let result = make(
            Some(latest_version.clone()),
            false,
            false,
            Some(format!(
                "{PACKAGE_NAME} v{current_version} is already up to date."
            )),
        );
        if options.json {
            print_result_json(&result);
        } else {
            println!(
                "{}✔ {}{}",
                c(ansi::BRIGHT_GREEN),
                result.message.as_deref().unwrap_or(""),
                c(ansi::RESET)
            );
        }
        return (result, false);
    }

    if options.check_only {
        let result = make(
            Some(latest_version.clone()),
            update_available,
            false,
            Some(format!(
                "Update available: v{current_version} → v{latest_version}"
            )),
        );
        if options.json {
            print_result_json(&result);
        } else {
            println!(
                "{}↑ Update available:{} v{current_version} → {}v{latest_version}{}",
                c(ansi::BRIGHT_YELLOW),
                c(ansi::RESET),
                c(ansi::BRIGHT_GREEN),
                c(ansi::RESET)
            );
            println!(
                "  Run {}tail-logs update{} to upgrade.",
                c(ansi::BRIGHT_CYAN),
                c(ansi::RESET)
            );
        }
        return (result, false);
    }

    if install.method == InstallMethod::Npx {
        let msg = format!(
            "You are running via npx. Run \"npx {PACKAGE_NAME}@latest\" or install globally with \"npm install -g {PACKAGE_NAME}@latest\"."
        );
        let result = make(
            Some(latest_version.clone()),
            update_available,
            false,
            Some(msg.clone()),
        );
        if options.json {
            print_result_json(&result);
        } else {
            println!("{}ℹ {msg}{}", c(ansi::BRIGHT_YELLOW), c(ansi::RESET));
        }
        return (result, false);
    }

    if !options.json {
        println!(
            "{}Updating {PACKAGE_NAME}{} v{current_version} → {}v{latest_version}{} ({})",
            c(ansi::BRIGHT_CYAN),
            c(ansi::RESET),
            c(ansi::BRIGHT_GREEN),
            c(ansi::RESET),
            install.display_command
        );
    }

    let outcome = match (&install.method, &install.cwd) {
        (InstallMethod::Git, Some(cwd)) => run_git_source_update(cwd, options.json),
        _ => {
            let code = run_install_command(&install, options.json);
            if code == 0 {
                Ok(())
            } else {
                Err(format!(
                    "Upgrade command failed (exit code {code}). Try running manually: {}",
                    install.display_command
                ))
            }
        }
    };

    let ok = outcome.is_ok();
    let result = make(
        Some(latest_version.clone()),
        update_available,
        ok,
        Some(match &outcome {
            Ok(()) => format!("Updated {PACKAGE_NAME} to v{latest_version}."),
            Err(e) => e.clone(),
        }),
    );

    if options.json {
        print_result_json(&result);
    } else if let Err(e) = &outcome {
        eprintln!("{}✕ {e}{}", c(ansi::RED), c(ansi::RESET));
    } else {
        println!(
            "{}✔ Updated {PACKAGE_NAME} to v{latest_version}!{}",
            c(ansi::BRIGHT_GREEN),
            c(ansi::RESET)
        );
    }

    (result, !ok)
}

/// Formats a one-line update notice from a cache entry, without any I/O.
pub fn format_update_notice(
    current_version: &str,
    cache: Option<&UpdateCache>,
    use_color: bool,
) -> Option<String> {
    let cache = cache?;
    if !is_newer_version(current_version, &cache.latest_version) {
        return None;
    }
    let c = |code: &'static str| if use_color { code } else { "" };
    Some(format!(
        "{}↑ Update available:{} v{current_version} → {}v{}{} {}— run \"{PACKAGE_NAME} update\" to upgrade{}",
        c(ansi::BRIGHT_YELLOW),
        c(ansi::RESET),
        c(ansi::BRIGHT_GREEN),
        cache.latest_version,
        c(ansi::RESET),
        c(ansi::GRAY),
        c(ansi::RESET)
    ))
}

/// Returns a cached one-line update notice if a newer version was seen
/// within the last check, without doing any network I/O.
pub fn get_cached_update_notice(current_version: &str) -> Option<String> {
    if update_check_disabled_now() {
        return None;
    }
    format_update_notice(
        current_version,
        load_update_cache().as_ref(),
        std::io::stdout().is_terminal(),
    )
}

static BACKGROUND_REFRESH: Mutex<Option<Receiver<()>>> = Mutex::new(None);

/// Refreshes the cached latest version in the background at most once per 24h.
/// Never fails and uses a short timeout so it won't noticeably delay CLI exit.
pub fn refresh_update_cache_if_stale() {
    if update_check_disabled_now() {
        return;
    }
    let cache = load_update_cache();
    if !is_cache_stale(cache.as_ref(), now_ms()) {
        return;
    }

    // Mark as checked right away so concurrent runs don't stampede npm
    save_update_cache(&UpdateCache {
        last_checked_at: now_ms(),
        latest_version: cache
            .map(|c| c.latest_version)
            .unwrap_or_else(|| get_current_version().to_string()),
    });

    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        if let Some(latest) = fetch_latest_version(Duration::from_millis(1500)) {
            save_update_cache(&UpdateCache {
                last_checked_at: now_ms(),
                latest_version: latest,
            });
        }
        let _ = tx.send(());
    });
    if let Ok(mut guard) = BACKGROUND_REFRESH.lock() {
        *guard = Some(rx);
    }
}

/// Gives an in-flight background refresh a brief chance to finish before the process exits.
pub fn wait_for_background_refresh() {
    let rx = BACKGROUND_REFRESH.lock().ok().and_then(|mut g| g.take());
    if let Some(rx) = rx {
        let _ = rx.recv_timeout(Duration::from_millis(2000));
    }
}

pub fn print_cached_update_notice() {
    if !std::io::stdout().is_terminal() {
        return;
    }
    if let Some(notice) = get_cached_update_notice(get_current_version()) {
        println!("{notice}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_the_current_version_from_cargo_manifest() {
        let manifest = include_str!("../Cargo.toml");
        assert!(manifest.contains(&format!("version = \"{}\"", get_current_version())));
    }

    #[test]
    fn compares_semver_versions_accurately() {
        assert_eq!(compare_semver("1.0.0", "1.0.0"), 0);
        assert_eq!(compare_semver("v1.0.0", "1.0.0"), 0);
        assert_eq!(compare_semver("1.0.0", "1.0.1"), -1);
        assert_eq!(compare_semver("1.0.1", "1.0.0"), 1);
        assert_eq!(compare_semver("1.0.9", "1.0.10"), -1);
        assert_eq!(compare_semver("1.9.0", "2.0.0"), -1);
        assert_eq!(compare_semver("1.0.0-beta.1", "1.0.0"), -1);
        assert_eq!(compare_semver("1.0.0", "1.0.0-beta.1"), 1);
        assert_eq!(compare_semver("1.0.0-alpha.1", "1.0.0-alpha.2"), -1);

        assert!(is_newer_version("1.0.0", "1.0.1"));
        assert!(!is_newer_version("1.0.0", "1.0.0"));
        assert!(!is_newer_version("1.2.0", "1.1.9"));
    }

    #[test]
    fn detects_install_method_from_package_root_path() {
        let tmp = tempfile::tempdir().unwrap();
        let git_dir = tmp.path().join("repo");
        std::fs::create_dir_all(git_dir.join(".git")).unwrap();
        assert_eq!(
            detect_install_method_from_package_root(&git_dir).method,
            InstallMethod::Git
        );

        let m = |p: &str| detect_install_method_from_package_root(Path::new(p)).method;
        assert_eq!(
            m("/Users/me/.bun/install/global/node_modules/tail-logs"),
            InstallMethod::Bun
        );
        assert_eq!(
            m("/Users/me/Library/pnpm/global/5/node_modules/tail-logs"),
            InstallMethod::Pnpm
        );
        assert_eq!(
            m("/Users/me/.config/yarn/global/node_modules/tail-logs"),
            InstallMethod::Yarn
        );
        assert_eq!(
            m("/Users/me/.npm/_npx/12345/node_modules/tail-logs"),
            InstallMethod::Npx
        );
        assert_eq!(
            m("/usr/local/lib/node_modules/tail-logs"),
            InstallMethod::Npm
        );
    }

    #[test]
    fn detects_install_method_from_native_binary_path() {
        let m = |p: &str, win: bool| detect_install_method_from_exe(Path::new(p), win).method;
        assert_eq!(
            m("/opt/homebrew/Cellar/tail-logs/1.3.0/bin/tail-logs", false),
            InstallMethod::Homebrew
        );
        assert_eq!(
            m("/home/me/.linuxbrew/bin/tail-logs", false),
            InstallMethod::Homebrew
        );
        assert_eq!(
            m("/Users/me/.cargo/bin/tail-logs", false),
            InstallMethod::Cargo
        );
        assert_eq!(
            m("C:\\Users\\me\\.cargo\\bin\\tail-logs.exe", true),
            InstallMethod::Cargo
        );

        let standalone = detect_install_method_from_exe(
            Path::new("/nonexistent-tail-logs/bin/tail-logs"),
            false,
        );
        assert_eq!(standalone.method, InstallMethod::Standalone);
        assert_eq!(standalone.command, "sh");
        assert_eq!(
            standalone.env[0],
            (
                "TAIL_LOGS_INSTALL_DIR".into(),
                "/nonexistent-tail-logs/bin".into()
            )
        );

        let win = detect_install_method_from_exe(Path::new("C:\\tools\\tail-logs.exe"), true);
        assert_eq!(win.command, "powershell");
        assert!(win.display_command.contains("irm "));

        let tmp = tempfile::tempdir().unwrap();
        let repo = tmp.path().join("tail-logs");
        std::fs::create_dir_all(repo.join(".git")).unwrap();
        std::fs::create_dir_all(repo.join("target/release")).unwrap();
        std::fs::write(repo.join("Cargo.toml"), "").unwrap();
        let exe = repo.join("target/release/tail-logs");
        std::fs::write(&exe, "").unwrap();
        assert_eq!(
            detect_install_method_from_exe(&exe, false).method,
            InstallMethod::Git
        );
    }

    #[test]
    fn persists_update_cache_checks_staleness_and_formats_notice() {
        let tmp = tempfile::tempdir().unwrap();
        let cache_path = tmp.path().join("tail-logs").join("update-check.json");

        assert_eq!(load_update_cache_from(&cache_path), None);
        assert!(is_cache_stale(None, now_ms()));
        assert_eq!(format_update_notice("1.0.0", None, false), None);

        let now = 1_700_000_000_000;
        save_update_cache_to(
            &cache_path,
            &UpdateCache {
                last_checked_at: now,
                latest_version: "1.2.0".into(),
            },
        );
        let loaded = load_update_cache_from(&cache_path);
        assert_eq!(
            loaded,
            Some(UpdateCache {
                last_checked_at: now,
                latest_version: "1.2.0".into()
            })
        );
        assert!(!is_cache_stale(loaded.as_ref(), now + 1000));
        assert!(is_cache_stale(
            loaded.as_ref(),
            now + UPDATE_CHECK_INTERVAL_MS
        ));

        let notice = format_update_notice("1.0.0", loaded.as_ref(), false).unwrap();
        assert!(notice.contains("1.0.0"));
        assert!(notice.contains("1.2.0"));
        assert!(notice.contains("tail-logs update"));

        // Already on latest version -> no notice
        assert_eq!(format_update_notice("1.2.0", loaded.as_ref(), false), None);
        assert_eq!(format_update_notice("2.0.0", loaded.as_ref(), false), None);
    }

    #[test]
    fn respects_opt_out_environment_variables() {
        let env = |pairs: &[(&str, &str)]| -> HashMap<String, String> {
            pairs
                .iter()
                .map(|(k, v)| (k.to_string(), v.to_string()))
                .collect()
        };
        assert!(!is_update_check_disabled(&env(&[])));
        assert!(is_update_check_disabled(&env(&[(
            "TAIL_LOGS_NO_UPDATE_CHECK",
            "1"
        )])));
        assert!(is_update_check_disabled(&env(&[(
            "NO_UPDATE_NOTIFIER",
            "true"
        )])));
        assert!(is_update_check_disabled(&env(&[("CI", "true")])));
        assert!(is_update_check_disabled(&env(&[("CI", "1")])));
    }
}
