use std::io::{IsTerminal, Write};
use std::path::{Path, PathBuf};

use tokio::sync::mpsc::UnboundedReceiver;

use crate::config::{
    CONFIG_FILENAME, LogSourceConfig, config_exists, detect_common_log_files, get_source_label,
    get_source_subtitle, load_config, save_config,
};
use crate::docker::{
    get_container_workdir, is_docker_available, list_container_directory, list_docker_containers,
};
use crate::tui::ansi::{self, truncate_plain};
use crate::tui::input::{self, InputEvent, KeyEvent};
use crate::types::DirEntry;
use crate::util::{locale_cmp, posix_dirname, posix_join, posix_normalize, relative_path};

#[derive(Debug, Clone)]
pub struct SelectOption<T> {
    pub label: String,
    pub hint: Option<String>,
    pub value: T,
}

fn opt<T>(label: impl Into<String>, hint: Option<String>, value: T) -> SelectOption<T> {
    SelectOption {
        label: label.into(),
        hint,
        value,
    }
}

enum SelectResult<T> {
    Selected(T),
    Back,
    Jump,
}

#[derive(Debug)]
enum SetupError {
    Cancelled,
    Failed(String),
}

type SetupResult<T> = Result<T, SetupError>;

#[derive(Default)]
struct SelectOpts {
    searchable: bool,
    subtitle: Option<String>,
    extra_hint: Option<String>,
    can_go_back: bool,
    can_jump: bool,
}

fn out(s: &str) {
    let mut stdout = std::io::stdout();
    let _ = stdout.write_all(s.as_bytes());
    let _ = stdout.flush();
}

fn clear_rendered_lines(line_count: usize) {
    if line_count == 0 {
        return;
    }
    // Move up `line_count - 1` lines, go to col 1, clear to end of screen
    if line_count > 1 {
        out(&format!("\x1b[{}A", line_count - 1));
    }
    out("\r\x1b[0J");
}

fn fuzzy_match(text: &str, query: &str) -> bool {
    if query.is_empty() {
        return true;
    }
    let hay = text.to_lowercase();
    let needle = query.to_lowercase();
    if hay.contains(&needle) {
        return true;
    }
    // Subsequence match
    let mut needle_chars = needle.chars().peekable();
    for c in hay.chars() {
        if needle_chars.peek() == Some(&c) {
            needle_chars.next();
        }
    }
    needle_chars.peek().is_none()
}

fn terminal_size() -> (i32, i32) {
    crossterm::terminal::size()
        .map(|(c, r)| (c as i32, r as i32))
        .unwrap_or((80, 24))
}

/// Puts the terminal into raw mode for the lifetime of the guard (no-op when stdin is not a TTY).
struct RawGuard {
    enabled: bool,
}

impl RawGuard {
    fn new() -> Self {
        let enabled =
            std::io::stdin().is_terminal() && crossterm::terminal::enable_raw_mode().is_ok();
        Self { enabled }
    }
}

impl Drop for RawGuard {
    fn drop(&mut self) {
        if self.enabled {
            let _ = crossterm::terminal::disable_raw_mode();
        }
    }
}

struct Prompter {
    rx: UnboundedReceiver<InputEvent>,
}

impl Prompter {
    fn new() -> Self {
        Self {
            rx: input::subscribe(),
        }
    }

    async fn next_key(&mut self) -> SetupResult<KeyEvent> {
        loop {
            match self.rx.recv().await {
                Some(InputEvent::Key(k)) => return Ok(k),
                Some(_) => continue,
                None => return Err(SetupError::Cancelled),
            }
        }
    }

    /// Interactive fuzzy-filterable select list with arrow navigation.
    async fn select<T: Clone>(
        &mut self,
        title: &str,
        options: &[SelectOption<T>],
        opts: SelectOpts,
    ) -> SetupResult<SelectResult<T>> {
        let (_, rows) = terminal_size();
        let max_visible = 12.min(5.max(rows - 8)) as usize;
        let mut query = String::new();
        let mut selected_idx = 0usize;
        let mut scroll_top = 0usize;
        let mut last_rendered_lines = 0usize;

        let _raw = RawGuard::new();

        let filtered_of = |query: &str| -> Vec<usize> {
            options
                .iter()
                .enumerate()
                .filter(|(_, o)| {
                    query.is_empty()
                        || fuzzy_match(&o.label, query)
                        || o.hint.as_deref().is_some_and(|h| fuzzy_match(h, query))
                })
                .map(|(i, _)| i)
                .collect()
        };

        let render =
            |query: &str, selected_idx: &mut usize, scroll_top: &mut usize, last: &mut usize| {
                clear_rendered_lines(*last);
                let (cols, _) = terminal_size();
                let cols = cols.max(40);
                let filtered = filtered_of(query);
                if *selected_idx >= filtered.len() {
                    *selected_idx = filtered.len().saturating_sub(1);
                }
                if *selected_idx < *scroll_top {
                    *scroll_top = *selected_idx;
                }
                if *selected_idx >= *scroll_top + max_visible {
                    *scroll_top = *selected_idx + 1 - max_visible;
                }

                let mut lines: Vec<String> = Vec::new();
                lines.push(format!(
                    "{}?{} {}{title}{}",
                    ansi::BRIGHT_CYAN,
                    ansi::RESET,
                    ansi::BOLD,
                    ansi::RESET
                ));
                if let Some(subtitle) = &opts.subtitle {
                    lines.push(format!(
                        "  {}{}{}",
                        ansi::DIM,
                        truncate_plain(subtitle, cols - 3),
                        ansi::RESET
                    ));
                }
                if opts.searchable {
                    let filter_display = if query.is_empty() {
                        format!("{}type to filter…{}", ansi::GRAY, ansi::RESET)
                    } else {
                        format!("{}{query}{}", ansi::BRIGHT_WHITE, ansi::RESET)
                    };
                    let count_info = format!(
                        "{}({}/{}){}",
                        ansi::GRAY,
                        filtered.len(),
                        options.len(),
                        ansi::RESET
                    );
                    lines.push(format!(
                        "  {}Filter:{} {filter_display} {count_info}",
                        ansi::CYAN,
                        ansi::RESET
                    ));
                }

                if filtered.is_empty() {
                    lines.push(format!("  {}No matches found{}", ansi::YELLOW, ansi::RESET));
                } else {
                    for (i, &opt_idx) in filtered
                        .iter()
                        .enumerate()
                        .skip(*scroll_top)
                        .take(max_visible)
                    {
                        let item = &options[opt_idx];
                        let is_sel = i == *selected_idx;
                        let pointer = if is_sel {
                            format!("{}❯{}", ansi::BRIGHT_CYAN, ansi::RESET)
                        } else {
                            " ".to_string()
                        };
                        let label = if is_sel {
                            format!(
                                "{}{}{}{}",
                                ansi::BRIGHT_CYAN,
                                ansi::BOLD,
                                item.label,
                                ansi::RESET
                            )
                        } else {
                            item.label.clone()
                        };
                        let hint = item
                            .hint
                            .as_ref()
                            .map(|h| format!(" {}{h}{}", ansi::GRAY, ansi::RESET))
                            .unwrap_or_default();
                        lines.push(format!("  {pointer} {label}{hint}"));
                    }
                    if filtered.len() > max_visible {
                        lines.push(format!(
                            "  {}… showing {}-{} of {}{}",
                            ansi::GRAY,
                            *scroll_top + 1,
                            filtered.len().min(*scroll_top + max_visible),
                            filtered.len(),
                            ansi::RESET
                        ));
                    }
                }

                let hint = opts
                    .extra_hint
                    .as_deref()
                    .unwrap_or("↑↓ navigate  Enter select  Esc cancel");
                lines.push(format!(
                    "  {}{}{}",
                    ansi::DIM,
                    truncate_plain(hint, cols - 3),
                    ansi::RESET
                ));

                out(&lines.join("\r\n"));
                *last = lines.len();
            };

        let finish = |last: usize, summary: Option<String>| {
            clear_rendered_lines(last);
            if let Some(summary) = summary {
                out(&format!("{summary}\r\n"));
            }
        };

        render(
            &query,
            &mut selected_idx,
            &mut scroll_top,
            &mut last_rendered_lines,
        );

        loop {
            let ev = self.next_key().await?;

            if (ev.ctrl && ev.name == "c") || ev.name == "escape" {
                finish(last_rendered_lines, None);
                return Err(SetupError::Cancelled);
            }

            let filtered_len = filtered_of(&query).len();
            match ev.name.as_str() {
                "up" => {
                    if filtered_len > 0 {
                        selected_idx = (selected_idx + filtered_len - 1) % filtered_len;
                    }
                    render(
                        &query,
                        &mut selected_idx,
                        &mut scroll_top,
                        &mut last_rendered_lines,
                    );
                    continue;
                }
                "down" => {
                    if filtered_len > 0 {
                        selected_idx = (selected_idx + 1) % filtered_len;
                    }
                    render(
                        &query,
                        &mut selected_idx,
                        &mut scroll_top,
                        &mut last_rendered_lines,
                    );
                    continue;
                }
                _ => {}
            }

            if ev.name == "left" && opts.can_go_back && query.is_empty() {
                finish(last_rendered_lines, None);
                return Ok(SelectResult::Back);
            }

            if ev.name == "backspace" {
                if !query.is_empty() {
                    query.pop();
                    selected_idx = 0;
                    scroll_top = 0;
                    render(
                        &query,
                        &mut selected_idx,
                        &mut scroll_top,
                        &mut last_rendered_lines,
                    );
                    continue;
                } else if opts.can_go_back {
                    finish(last_rendered_lines, None);
                    return Ok(SelectResult::Back);
                }
            }

            if ev.name == "/" && opts.can_jump && query.is_empty() {
                finish(last_rendered_lines, None);
                return Ok(SelectResult::Jump);
            }

            if ev.name == "enter" {
                let filtered = filtered_of(&query);
                let Some(&chosen_idx) = filtered.get(selected_idx) else {
                    continue;
                };
                let chosen = &options[chosen_idx];
                finish(
                    last_rendered_lines,
                    Some(format!(
                        "{}✔{} {}{title}{} {}{}{}",
                        ansi::BRIGHT_GREEN,
                        ansi::RESET,
                        ansi::BOLD,
                        ansi::RESET,
                        ansi::CYAN,
                        chosen.label,
                        ansi::RESET
                    )),
                );
                return Ok(SelectResult::Selected(chosen.value.clone()));
            }

            if opts.searchable
                && !ev.ctrl
                && let Some(ch) = &ev.char
            {
                query.push_str(ch);
                selected_idx = 0;
                scroll_top = 0;
                render(
                    &query,
                    &mut selected_idx,
                    &mut scroll_top,
                    &mut last_rendered_lines,
                );
            }
        }
    }

    async fn select_value<T: Clone>(
        &mut self,
        title: &str,
        options: &[SelectOption<T>],
        opts: SelectOpts,
    ) -> SetupResult<T> {
        match self.select(title, options, opts).await? {
            SelectResult::Selected(v) => Ok(v),
            _ => Err(SetupError::Cancelled),
        }
    }

    /// Single-line text prompt with an optional default value.
    async fn input(&mut self, question: &str, default_value: Option<&str>) -> SetupResult<String> {
        let hint = default_value
            .filter(|d| !d.is_empty())
            .map(|d| format!(" {}({d}){}", ansi::GRAY, ansi::RESET))
            .unwrap_or_default();
        let _raw = RawGuard::new();
        out(&format!(
            "{}?{} {}{question}{}{hint}: ",
            ansi::BRIGHT_CYAN,
            ansi::RESET,
            ansi::BOLD,
            ansi::RESET
        ));

        let mut answer = String::new();
        loop {
            let ev = self.next_key().await?;
            if ev.ctrl && ev.name == "c" {
                out("\r\n");
                return Err(SetupError::Cancelled);
            }
            match ev.name.as_str() {
                "enter" => {
                    out("\r\n");
                    let trimmed = answer.trim();
                    return Ok(if trimmed.is_empty() {
                        default_value.unwrap_or("").to_string()
                    } else {
                        trimmed.to_string()
                    });
                }
                "backspace" => {
                    if answer.pop().is_some() {
                        out("\x08 \x08");
                    }
                }
                _ => {
                    if !ev.ctrl
                        && !ev.cmd
                        && let Some(ch) = &ev.char
                    {
                        answer.push_str(ch);
                        out(ch);
                    }
                }
            }
        }
    }

    async fn confirm(&mut self, question: &str, default_yes: bool) -> SetupResult<bool> {
        let suffix = if default_yes { "[Y/n]" } else { "[y/N]" };
        let options = if default_yes {
            vec![opt("Yes", None, true), opt("No", None, false)]
        } else {
            vec![opt("No", None, false), opt("Yes", None, true)]
        };
        let title = format!("{question} {}{suffix}{}", ansi::GRAY, ansi::RESET);
        match self.select(&title, &options, SelectOpts::default()).await? {
            SelectResult::Selected(v) => Ok(v),
            _ => Ok(default_yes),
        }
    }

    /// Fast interactive directory tree browser inside a running Docker container.
    async fn browse_container_tree(&mut self, container: &str) -> SetupResult<String> {
        #[derive(Clone)]
        enum Pick {
            Up(String),
            Dir(String),
            File(String),
            Manual,
        }

        let mut current_dir = get_container_workdir(container).await;
        loop {
            let (entries, load_error) =
                match list_container_directory(container, &current_dir).await {
                    Ok(entries) => (entries, None),
                    Err(e) => (Vec::new(), Some(e)),
                };

            let mut options: Vec<SelectOption<Pick>> = Vec::new();
            if current_dir != "/" {
                let parent = posix_dirname(&current_dir);
                options.push(opt("..", Some(format!("up to {parent}")), Pick::Up(parent)));
            }
            push_entry_options(&mut options, &entries, Pick::Dir, Pick::File);
            options.push(opt("✎ Enter file path manually…", None, Pick::Manual));

            let subtitle = match &load_error {
                Some(e) => format!("🐳 {container}:{current_dir}  (Error: {e})"),
                None => format!("🐳 {container}:{current_dir}"),
            };

            let res = self
                .select(
                    &format!("Browse container \"{container}\""),
                    &options,
                    SelectOpts {
                        searchable: true,
                        subtitle: Some(subtitle),
                        extra_hint: Some(
                            "Type to filter  Enter: open dir / pick file  ←/Backspace: up  /: jump to path".into(),
                        ),
                        can_go_back: current_dir != "/",
                        can_jump: true,
                    },
                )
                .await?;

            match res {
                SelectResult::Back => current_dir = posix_dirname(&current_dir),
                SelectResult::Jump => {
                    let target = self
                        .input("Jump to container directory", Some(&current_dir))
                        .await?;
                    if !target.is_empty() {
                        current_dir = posix_normalize(&if target.starts_with('/') {
                            target
                        } else {
                            posix_join(&current_dir, &target)
                        });
                    }
                }
                SelectResult::Selected(Pick::Up(p) | Pick::Dir(p)) => current_dir = p,
                SelectResult::Selected(Pick::Manual) => {
                    let default = posix_join(&current_dir, "laravel.log");
                    let manual = self
                        .input("Path to log file inside container", Some(&default))
                        .await?;
                    if !manual.is_empty() {
                        return Ok(manual);
                    }
                }
                SelectResult::Selected(Pick::File(p)) => return Ok(p),
            }
        }
    }

    /// Fast interactive local file browser starting from cwd.
    async fn browse_local_tree(&mut self, cwd: &Path) -> SetupResult<String> {
        #[derive(Clone)]
        enum Pick {
            Up(PathBuf),
            Dir(PathBuf),
            File(PathBuf),
            Manual,
        }

        let mut current_dir = cwd.to_path_buf();
        loop {
            let mut entries: Vec<(String, bool, PathBuf)> = std::fs::read_dir(&current_dir)
                .map(|rd| {
                    rd.flatten()
                        .filter_map(|d| {
                            let name = d.file_name().to_string_lossy().into_owned();
                            if name == "node_modules" || name == ".git" {
                                return None;
                            }
                            let is_dir = d.file_type().map(|t| t.is_dir()).unwrap_or(false);
                            Some((name, is_dir, current_dir.join(d.file_name())))
                        })
                        .collect()
                })
                .unwrap_or_default();
            entries.sort_by(|a, b| {
                if a.1 != b.1 {
                    return if a.1 {
                        std::cmp::Ordering::Less
                    } else {
                        std::cmp::Ordering::Greater
                    };
                }
                let a_log = !a.1 && a.0.ends_with(".log");
                let b_log = !b.1 && b.0.ends_with(".log");
                if a_log != b_log {
                    return if a_log {
                        std::cmp::Ordering::Less
                    } else {
                        std::cmp::Ordering::Greater
                    };
                }
                locale_cmp(&a.0, &b.0)
            });

            let mut options: Vec<SelectOption<Pick>> = Vec::new();
            let parent = current_dir.parent().map(Path::to_path_buf);
            if let Some(parent) = &parent {
                options.push(opt(
                    "..",
                    Some(format!("up to {}", parent.display())),
                    Pick::Up(parent.clone()),
                ));
            }
            for (name, is_dir, full) in &entries {
                if *is_dir {
                    options.push(opt(format!("📁 {name}/"), None, Pick::Dir(full.clone())));
                } else {
                    let is_log = name.ends_with(".log") || name.ends_with(".txt");
                    options.push(opt(
                        if is_log {
                            format!("{}📄 {name}{}", ansi::BRIGHT_GREEN, ansi::RESET)
                        } else {
                            format!("📄 {name}")
                        },
                        is_log.then(|| "log file".to_string()),
                        Pick::File(full.clone()),
                    ));
                }
            }
            options.push(opt("✎ Enter file path manually…", None, Pick::Manual));

            let rel = relative_path(cwd, &current_dir);
            let rel_display = if rel.as_os_str().is_empty() {
                ".".to_string()
            } else {
                rel.display().to_string()
            };
            let res = self
                .select(
                    "Browse local directory",
                    &options,
                    SelectOpts {
                        searchable: true,
                        subtitle: Some(format!("📂 {rel_display}")),
                        extra_hint: Some(
                            "Type to filter  Enter: open dir / pick file  ←/Backspace: up".into(),
                        ),
                        can_go_back: parent.is_some(),
                        can_jump: false,
                    },
                )
                .await?;

            match res {
                SelectResult::Back => {
                    if let Some(parent) = parent {
                        current_dir = parent;
                    }
                }
                SelectResult::Jump => {}
                SelectResult::Selected(Pick::Up(p) | Pick::Dir(p)) => current_dir = p,
                SelectResult::Selected(Pick::Manual) => {
                    let manual = self
                        .input("Local log file path", Some("./storage/logs/laravel.log"))
                        .await?;
                    if !manual.is_empty() {
                        return Ok(manual);
                    }
                }
                SelectResult::Selected(Pick::File(p)) => {
                    let rel = relative_path(cwd, &p);
                    let rel_str = rel.to_string_lossy();
                    return Ok(if rel_str.starts_with("..") {
                        p.to_string_lossy().into_owned()
                    } else {
                        let parts: Vec<String> = rel
                            .components()
                            .map(|c| c.as_os_str().to_string_lossy().into_owned())
                            .collect();
                        format!("./{}", parts.join("/"))
                    });
                }
            }
        }
    }

    async fn single_source(&mut self, cwd: &Path) -> SetupResult<LogSourceConfig> {
        let detected_logs = detect_common_log_files(cwd);

        let choice = self
            .select_value(
                "Select log source type",
                &[
                    opt(
                        "Local file",
                        Some(if detected_logs.is_empty() {
                            "tail a file on this machine".to_string()
                        } else {
                            format!("{} log file(s) auto-detected", detected_logs.len())
                        }),
                        "file",
                    ),
                    opt(
                        "Docker container file",
                        Some("pick a container & browse its folder tree".into()),
                        "docker",
                    ),
                    opt(
                        "Docker container stdout/stderr",
                        Some("stream `docker logs -f` directly".into()),
                        "docker-logs",
                    ),
                ],
                SelectOpts::default(),
            )
            .await?;

        if choice == "file" {
            let chosen_path = if !detected_logs.is_empty() {
                let mut file_options: Vec<SelectOption<String>> = detected_logs
                    .iter()
                    .map(|p| {
                        opt(
                            format!("{}📄 {p}{}", ansi::BRIGHT_GREEN, ansi::RESET),
                            Some("detected".into()),
                            p.clone(),
                        )
                    })
                    .collect();
                file_options.push(opt("📁 Browse folders…", None, "__browse__".into()));
                file_options.push(opt("✎ Enter path manually…", None, "__manual__".into()));
                let pick = self
                    .select_value(
                        "Select local log file",
                        &file_options,
                        SelectOpts {
                            searchable: true,
                            ..Default::default()
                        },
                    )
                    .await?;
                match pick.as_str() {
                    "__browse__" => self.browse_local_tree(cwd).await?,
                    "__manual__" => {
                        self.input("Path to log file", Some("./storage/logs/laravel.log"))
                            .await?
                    }
                    _ => pick,
                }
            } else {
                let mode = self
                    .select_value(
                        "How would you like to choose the local log file?",
                        &[
                            opt("📁 Browse folders", None, "browse"),
                            opt("✎ Type path manually", None, "manual"),
                        ],
                        SelectOpts::default(),
                    )
                    .await?;
                if mode == "browse" {
                    self.browse_local_tree(cwd).await?
                } else {
                    self.input("Path to log file", Some("./storage/logs/laravel.log"))
                        .await?
                }
            };
            return Ok(LogSourceConfig::file(&chosen_path));
        }

        let docker_logs = |container: String| LogSourceConfig::DockerLogs {
            container,
            name: None,
            tail_lines: None,
        };
        let docker_file = |container: String, path: String| LogSourceConfig::Docker {
            container: Some(container),
            containers: None,
            path: Some(path),
            name: None,
            tail_lines: None,
        };

        // Docker flows
        if let Err(e) = is_docker_available().await {
            out(&format!("{}⚠ {e}{}\n", ansi::YELLOW, ansi::RESET));
            let container = self.input("Container name", None).await?;
            if choice == "docker-logs" {
                return Ok(docker_logs(container));
            }
            let file_path = self
                .input(
                    "Log file path inside container",
                    Some("/var/www/html/storage/logs/laravel.log"),
                )
                .await?;
            return Ok(docker_file(container, file_path));
        }

        let containers = list_docker_containers().await.map_err(SetupError::Failed)?;
        let container_name = if containers.is_empty() {
            out(&format!(
                "{}No Docker containers found.{}\n",
                ansi::YELLOW,
                ansi::RESET
            ));
            self.input("Enter container name manually", None).await?
        } else {
            let mut container_options: Vec<SelectOption<String>> = containers
                .iter()
                .map(|c| {
                    opt(
                        if c.running {
                            format!("{}●{} {}", ansi::BRIGHT_GREEN, ansi::RESET, c.name)
                        } else {
                            format!("{}○{} {}", ansi::GRAY, ansi::RESET, c.name)
                        },
                        Some(format!("{} ({})", c.image, c.status)),
                        c.name.clone(),
                    )
                })
                .collect();
            container_options.push(opt(
                "✎ Enter container name manually…",
                None,
                "__manual__".into(),
            ));
            let pick = self
                .select_value(
                    "Select Docker container",
                    &container_options,
                    SelectOpts {
                        searchable: true,
                        ..Default::default()
                    },
                )
                .await?;
            if pick == "__manual__" {
                self.input("Container name", None).await?
            } else {
                pick
            }
        };

        if choice == "docker-logs" {
            return Ok(docker_logs(container_name));
        }

        // Check if selected container is running before browsing
        let selected_info = containers.iter().find(|c| c.name == container_name);
        let container_file_path = if selected_info.is_some_and(|c| !c.running) {
            out(&format!(
                "{}⚠ Container \"{container_name}\" is not running, so folder browsing is unavailable.{}\n",
                ansi::YELLOW,
                ansi::RESET
            ));
            self.input(
                "Log file path inside container",
                Some("/var/www/html/storage/logs/laravel.log"),
            )
            .await?
        } else {
            self.browse_container_tree(&container_name).await?
        };

        Ok(docker_file(container_name, container_file_path))
    }
}

impl Drop for Prompter {
    fn drop(&mut self) {
        input::unsubscribe();
    }
}

fn push_entry_options<T>(
    options: &mut Vec<SelectOption<T>>,
    entries: &[DirEntry],
    dir: impl Fn(String) -> T,
    file: impl Fn(String) -> T,
) {
    for entry in entries {
        if entry.is_dir {
            options.push(opt(
                format!("📁 {}/", entry.name),
                None,
                dir(entry.full_path.clone()),
            ));
        } else {
            let is_log = entry.name.ends_with(".log") || entry.name.ends_with(".txt");
            options.push(opt(
                if is_log {
                    format!("{}📄 {}{}", ansi::BRIGHT_GREEN, entry.name, ansi::RESET)
                } else {
                    format!("📄 {}", entry.name)
                },
                is_log.then(|| "log file".to_string()),
                file(entry.full_path.clone()),
            ));
        }
    }
}

fn added_line(index: usize, source: &LogSourceConfig) -> String {
    format!(
        "{}  Added #{index}: {} ({}){}\n",
        ansi::GRAY,
        get_source_label(source),
        get_source_subtitle(source),
        ansi::RESET
    )
}

async fn init_flow_inner(
    p: &mut Prompter,
    cwd: &Path,
    force_overwrite: bool,
) -> SetupResult<Option<Vec<LogSourceConfig>>> {
    println!(
        "\n{}{}tail-logs setup{} {}({}){}\n",
        ansi::BRIGHT_CYAN,
        ansi::BOLD,
        ansi::RESET,
        ansi::GRAY,
        cwd.display(),
        ansi::RESET
    );

    if config_exists(cwd) && !force_overwrite {
        let overwrite = p
            .confirm(
                &format!("{CONFIG_FILENAME} already exists. Overwrite it?"),
                false,
            )
            .await?;
        if !overwrite {
            println!(
                "{}Keeping existing {CONFIG_FILENAME}.{}",
                ansi::GRAY,
                ansi::RESET
            );
            return Ok(None);
        }
    }

    let mut sources: Vec<LogSourceConfig> = Vec::new();
    loop {
        let source = p.single_source(cwd).await?;
        sources.push(source);
        println!(
            "{}",
            added_line(sources.len(), sources.last().expect("just pushed"))
        );
        if !p.confirm("Add another log source?", false).await? {
            break;
        }
    }

    let saved_path = save_config(cwd, &sources).map_err(SetupError::Failed)?;
    println!(
        "\n{}✔ Saved {} log source(s) to {}{}\n",
        ansi::BRIGHT_GREEN,
        sources.len(),
        saved_path.display(),
        ansi::RESET
    );
    Ok(Some(sources))
}

/// Interactive `init` wizard. Returns the saved sources, or None if cancelled / kept existing.
pub async fn run_init_flow(
    cwd: &Path,
    force_overwrite: bool,
) -> Result<Option<Vec<LogSourceConfig>>, String> {
    let mut p = Prompter::new();
    match init_flow_inner(&mut p, cwd, force_overwrite).await {
        Ok(v) => Ok(v),
        Err(SetupError::Cancelled) => {
            println!("\n{}Setup cancelled.{}", ansi::GRAY, ansi::RESET);
            Ok(None)
        }
        Err(SetupError::Failed(e)) => Err(e),
    }
}

async fn add_flow_inner(p: &mut Prompter, cwd: &Path) -> SetupResult<Vec<LogSourceConfig>> {
    let mut existing = if config_exists(cwd) {
        load_config(cwd).map_err(SetupError::Failed)?
    } else {
        Vec::new()
    };
    println!(
        "\n{}{}tail-logs add{} {}({} existing source(s)){}\n",
        ansi::BRIGHT_CYAN,
        ansi::BOLD,
        ansi::RESET,
        ansi::GRAY,
        existing.len(),
        ansi::RESET
    );

    loop {
        let source = p.single_source(cwd).await?;
        existing.push(source);
        println!(
            "{}",
            added_line(existing.len(), existing.last().expect("just pushed"))
        );
        if !p.confirm("Add another log source?", false).await? {
            break;
        }
    }

    let saved_path = save_config(cwd, &existing).map_err(SetupError::Failed)?;
    println!(
        "\n{}✔ Updated {} ({} total source(s)){}\n",
        ansi::BRIGHT_GREEN,
        saved_path.display(),
        existing.len(),
        ansi::RESET
    );
    Ok(existing)
}

/// Interactive `add` flow: appends sources to the existing config.
pub async fn run_add_flow(cwd: &Path) -> Result<Option<Vec<LogSourceConfig>>, String> {
    let mut p = Prompter::new();
    match add_flow_inner(&mut p, cwd).await {
        Ok(v) => Ok(Some(v)),
        Err(SetupError::Cancelled) => {
            println!("\n{}Cancelled.{}", ansi::GRAY, ansi::RESET);
            Ok(None)
        }
        Err(SetupError::Failed(e)) => Err(e),
    }
}

async fn edit_flow_inner(p: &mut Prompter, cwd: &Path) -> SetupResult<()> {
    let mut sources = load_config(cwd).map_err(SetupError::Failed)?;

    loop {
        println!();
        let mut options: Vec<SelectOption<String>> = sources
            .iter()
            .enumerate()
            .map(|(idx, s)| {
                opt(
                    format!("[{}] {}", idx + 1, get_source_label(s)),
                    Some(get_source_subtitle(s)),
                    format!("item:{idx}"),
                )
            })
            .collect();
        options.push(opt("+ Add new log source", None, "add".into()));
        options.push(opt("✔ Save & exit", None, "save".into()));

        let pick = p
            .select_value(
                &format!("Edit {CONFIG_FILENAME} ({} source(s))", sources.len()),
                &options,
                SelectOpts::default(),
            )
            .await?;

        if pick == "save" {
            save_config(cwd, &sources).map_err(SetupError::Failed)?;
            println!(
                "{}✔ Saved {CONFIG_FILENAME}{}",
                ansi::BRIGHT_GREEN,
                ansi::RESET
            );
            return Ok(());
        }

        if pick == "add" {
            let added = p.single_source(cwd).await?;
            sources.push(added);
            continue;
        }

        let Some(idx) = pick
            .strip_prefix("item:")
            .and_then(|s| s.parse::<usize>().ok())
        else {
            continue;
        };
        let Some(item) = sources.get(idx).cloned() else {
            continue;
        };

        let mut actions = vec![opt("Rename display label", None, "rename")];
        if idx > 0 {
            actions.push(opt("Move up", None, "up"));
        }
        if idx + 1 < sources.len() {
            actions.push(opt("Move down", None, "down"));
        }
        actions.push(opt(
            format!("{}Remove source{}", ansi::BRIGHT_RED, ansi::RESET),
            None,
            "remove",
        ));
        actions.push(opt("Back", None, "back"));

        let SelectResult::Selected(action) = p
            .select(
                &format!("Action for \"{}\"", get_source_label(&item)),
                &actions,
                SelectOpts::default(),
            )
            .await?
        else {
            continue;
        };

        match action {
            "rename" => {
                let name = p
                    .input(
                        "Custom display name (leave blank for default)",
                        Some(item.name().unwrap_or("")),
                    )
                    .await?;
                sources[idx].set_name((!name.is_empty()).then_some(name));
            }
            "up" if idx > 0 => sources.swap(idx - 1, idx),
            "down" if idx + 1 < sources.len() => sources.swap(idx, idx + 1),
            "remove" => {
                sources.remove(idx);
            }
            _ => {}
        }
    }
}

/// Interactive `edit` flow: rename, reorder, remove, or add sources.
pub async fn run_edit_flow(cwd: &Path) -> Result<(), String> {
    if !config_exists(cwd) {
        println!(
            "{}No {CONFIG_FILENAME} found. Starting setup…{}",
            ansi::YELLOW,
            ansi::RESET
        );
        run_init_flow(cwd, true).await?;
        return Ok(());
    }
    let mut p = Prompter::new();
    match edit_flow_inner(&mut p, cwd).await {
        Ok(()) => Ok(()),
        Err(SetupError::Cancelled) => {
            println!(
                "\n{}Edit cancelled (no changes saved).{}",
                ansi::GRAY,
                ansi::RESET
            );
            Ok(())
        }
        Err(SetupError::Failed(e)) => Err(e),
    }
}

#[cfg(test)]
mod tests {
    use super::fuzzy_match;

    #[test]
    fn fuzzy_matches_substrings_and_subsequences() {
        assert!(fuzzy_match("storage/logs/laravel.log", ""));
        assert!(fuzzy_match("storage/logs/laravel.log", "LARAVEL"));
        assert!(fuzzy_match("storage/logs/laravel.log", "stlgs"));
        assert!(!fuzzy_match("storage/logs/laravel.log", "xyz"));
    }
}
