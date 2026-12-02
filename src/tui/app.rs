use std::cell::RefCell;
use std::collections::{HashMap, HashSet, VecDeque};
use std::io::Write;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::LazyLock;
use std::time::{Duration, SystemTime};

use regex::Regex;
use tokio::sync::mpsc;
use tokio::time::Instant;

use crate::config::{
    CONFIG_FILENAME, LogSourceConfig, UserPrefs, get_config_path, get_source_label,
    get_source_subtitle, load_config, load_user_prefs, save_user_prefs,
};
use crate::parser::{CompiledFilter, format_entry_for_inspector};
use crate::tailer::{LogSourceStream, StreamEvent, StreamSender};
use crate::terminal::send_desktop_notification;
use crate::types::{LayoutMode, LogEntry, LogLevel, MinLevel, StreamStatus};
use crate::util::now_ms;

use super::ansi::{
    self, char_len, char_slice, copy_to_clipboard, move_to, truncate_plain, wrap_line,
};
use super::input::{self, InputEvent, KeyEvent, MouseAction, MouseEvent};
use super::layout::{Rect, compute_pane_rects, point_in_rect};
use super::scroll::{
    WrappedScrollState, center_wrapped_entry, compute_wrapped_bottom_top_pos,
    ensure_selected_visible_in_wrapped_window, is_at_wrapped_bottom, next_auto_follow_after_scroll,
    scroll_unwrapped, scroll_wrapped,
};
use super::selection::{
    CharSelection, extract_selected_text, extract_token_at_position, get_row_selection_columns,
};

const MAX_ENTRIES_PER_PANE: usize = 5000;
const MAX_ENTRIES_WHILE_SCROLLED: usize = 50_000;
/// ~30fps cap for smooth high-throughput tailing
const RENDER_INTERVAL: Duration = Duration::from_millis(33);
const NOTIFY_COOLDOWN_MS: i64 = 4000;
const STARTUP_NOTIFY_GRACE_MS: i64 = 1500;
const CONFIG_POLL_INTERVAL: Duration = Duration::from_millis(300);
const CONFIG_RELOAD_DEBOUNCE: Duration = Duration::from_millis(250);
const DEFAULT_TOAST_MS: u64 = 2200;

const SOURCE_COLORS: [&str; 6] = [
    ansi::BRIGHT_CYAN,
    ansi::BRIGHT_GREEN,
    ansi::BRIGHT_YELLOW,
    ansi::BRIGHT_MAGENTA,
    ansi::BRIGHT_BLUE,
    ansi::CYAN,
];

static WHITESPACE_RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\s+").unwrap());

fn source_key(config: &LogSourceConfig) -> String {
    match config {
        LogSourceConfig::File { path, .. } => format!("file|{path}"),
        LogSourceConfig::Docker {
            container,
            path: Some(path),
            ..
        } if !path.is_empty() => format!("docker|{container}|{path}"),
        LogSourceConfig::Docker { container, .. }
        | LogSourceConfig::DockerLogs { container, .. } => {
            format!("docker-logs|{container}")
        }
    }
}

fn single_line(raw: &str) -> String {
    raw.replace('\t', "  ")
}

fn stack_suffix(entry: &LogEntry) -> String {
    if entry.continuation.is_empty() {
        String::new()
    } else {
        format!(" [+{} lines]", entry.continuation.len())
    }
}

fn collapse_whitespace(text: &str) -> String {
    WHITESPACE_RE.replace_all(text, " ").into_owned()
}

/// Raw terminal size (columns, rows), falling back to 80x24 when not attached to a TTY.
fn raw_term_size() -> (i32, i32) {
    match crossterm::terminal::size() {
        Ok((c, r)) if c > 0 && r > 0 => (c as i32, r as i32),
        _ => (80, 24),
    }
}

fn term_cols_rows() -> (i32, i32) {
    let (c, r) = raw_term_size();
    (c.max(40), r.max(10))
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VisualRow {
    pub entry_idx: i64,
    pub text: String,
    pub suffix: String,
}

/// Visual rows for a log entry when line wrapping is on (the `[+N lines]` stack suffix is
/// appended to the last row when it fits, otherwise placed on its own row).
pub fn wrapped_entry_rows(entry: &LogEntry, entry_idx: i64, width: i32) -> Vec<VisualRow> {
    let suffix = stack_suffix(entry);
    let mut rows: Vec<VisualRow> = wrap_line(&single_line(&entry.raw), width.max(1))
        .into_iter()
        .map(|text| VisualRow {
            entry_idx,
            text,
            suffix: String::new(),
        })
        .collect();

    if !suffix.is_empty() {
        let fits = rows
            .last()
            .is_some_and(|last| char_len(&last.text) + char_len(&suffix) <= width);
        if fits {
            if let Some(last) = rows.last_mut() {
                last.suffix = suffix;
            }
        } else {
            rows.push(VisualRow {
                entry_idx,
                text: String::new(),
                suffix: truncate_plain(suffix.trim_start(), width),
            });
        }
    }
    rows
}

/// Same as `wrapped_entry_rows(..).len()` without allocating the row strings.
pub fn wrapped_row_count(entry: &LogEntry, width: i32) -> i64 {
    let len: i64 = entry
        .raw
        .chars()
        .map(|c| if c == '\t' { 2 } else { 1 })
        .sum();
    let w = width.max(1) as i64;
    let (rows, last_len) = if w <= 1 || len <= w {
        (1, len)
    } else {
        let rows = (len + w - 1) / w;
        (rows, len - (rows - 1) * w)
    };
    if entry.continuation.is_empty() {
        return rows;
    }
    let suffix_len = char_len(&stack_suffix(entry)) as i64;
    if last_len + suffix_len <= width as i64 {
        rows
    } else {
        rows + 1
    }
}

pub struct PaneState {
    pub key: String,
    pub config: LogSourceConfig,
    pub label: String,
    pub subtitle: String,
    pub stream_id: u64,
    stream: Option<LogSourceStream>,
    pub entries: VecDeque<LogEntry>,
    /// Entries that arrived while paused
    pub paused_new_count: u64,
    pub paused: bool,
    pub auto_follow: bool,
    pub scroll_top: i64,
    pub scroll_row_offset: i64,
    pub scroll_left: i64,
    pub selected_index: i64,
    pub rendered_row_entry_indices: Vec<Option<usize>>,
    pub rendered_row_texts: Vec<String>,
    pub status: StreamStatus,
    pub status_message: Option<String>,
    pub error_count: u64,
    pub last_notified_at: i64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MergedItem {
    pub pane_idx: usize,
    /// Index into `panes[pane_idx].entries`
    pub entry_idx: usize,
}

#[derive(Debug, Clone, Copy)]
struct MergedRef {
    pane_idx: usize,
    id: i64,
    received_at: i64,
}

struct InspectorState {
    pane_label: String,
    entry: LogEntry,
    raw_lines: Vec<String>,
    lines: Vec<String>,
    wrapped_width: i32,
    scroll_top: i64,
    full_view: bool,
}

struct InspectorMetrics {
    start_x: i32,
    start_y: i32,
    modal_w: i32,
    modal_h: i32,
    inner_w: i32,
    body_h: i32,
}

type FilterKey = (String, bool, MinLevel);

pub struct TailLogsApp {
    sources: Vec<LogSourceConfig>,
    cwd: PathBuf,
    pub panes: Vec<PaneState>,
    pub active_pane_index: usize,
    pub layout_mode: LayoutMode,
    pub zoomed_pane_index: Option<usize>,
    pub wrap_lines: bool,
    pub merged_mode: bool,
    pub notify_on_error: bool,
    started_at: i64,
    next_marker_id: i64,
    next_stream_id: u64,
    stream_tx: Option<StreamSender>,

    // Merged timeline viewport state
    pub merged_scroll_top: i64,
    pub merged_scroll_row_offset: i64,
    pub merged_scroll_left: i64,
    pub merged_selected_index: i64,
    pub merged_auto_follow: bool,
    pub merged_paused: bool,
    pub merged_paused_new_count: u64,
    merged_rendered_row_indices: Vec<i64>,

    // Global search & filter state
    pub search_query: String,
    pub search_focused: bool,
    pub use_regex: bool,
    pub min_level: MinLevel,
    filter_cache: RefCell<Option<(FilterKey, Rc<CompiledFilter>)>>,

    // Overlays
    inspector: Option<InspectorState>,
    show_help: bool,

    // Toast notification
    toast_message: Option<String>,
    toast_deadline: Option<Instant>,

    // Pane-scoped character mouse selection & double-click token copy
    char_selection: Option<CharSelection>,
    is_dragging: bool,
    last_click_at: i64,
    last_click_pane: Option<usize>,
    last_click_row: i64,
    last_click_col: i64,

    // Rendering & lifecycle
    render_deadline: Option<Instant>,
    render_immediately: bool,
    last_rects: Vec<Option<Rect>>,
    running: bool,
}

impl TailLogsApp {
    pub fn new(sources: Vec<LogSourceConfig>, cwd: PathBuf) -> Self {
        Self::with_prefs(sources, cwd, load_user_prefs())
    }

    pub fn with_prefs(sources: Vec<LogSourceConfig>, cwd: PathBuf, prefs: UserPrefs) -> Self {
        // Default to grid if 4+ sources, vertical for 1-3
        let layout_mode = if sources.len() >= 4 {
            LayoutMode::Grid
        } else {
            LayoutMode::Vertical
        };
        Self {
            sources,
            cwd,
            panes: Vec::new(),
            active_pane_index: 0,
            layout_mode,
            zoomed_pane_index: None,
            wrap_lines: prefs.wrap_lines.unwrap_or(false),
            merged_mode: false,
            notify_on_error: prefs.notify_on_error.unwrap_or(false),
            started_at: 0,
            next_marker_id: -1,
            next_stream_id: 1,
            stream_tx: None,
            merged_scroll_top: 0,
            merged_scroll_row_offset: 0,
            merged_scroll_left: 0,
            merged_selected_index: 0,
            merged_auto_follow: true,
            merged_paused: false,
            merged_paused_new_count: 0,
            merged_rendered_row_indices: Vec::new(),
            search_query: String::new(),
            search_focused: false,
            use_regex: false,
            min_level: MinLevel::All,
            filter_cache: RefCell::new(None),
            inspector: None,
            show_help: false,
            toast_message: None,
            toast_deadline: None,
            char_selection: None,
            is_dragging: false,
            last_click_at: 0,
            last_click_pane: None,
            last_click_row: -1,
            last_click_col: -1,
            render_deadline: None,
            render_immediately: false,
            last_rects: Vec::new(),
            running: false,
        }
    }

    pub fn create_pane_state(&mut self, config: LogSourceConfig) -> PaneState {
        let stream_id = self.next_stream_id;
        self.next_stream_id += 1;
        PaneState {
            key: source_key(&config),
            label: get_source_label(&config),
            subtitle: get_source_subtitle(&config),
            config,
            stream_id,
            stream: None,
            entries: VecDeque::new(),
            paused_new_count: 0,
            paused: false,
            auto_follow: true,
            scroll_top: 0,
            scroll_row_offset: 0,
            scroll_left: 0,
            selected_index: 0,
            rendered_row_entry_indices: Vec::new(),
            rendered_row_texts: Vec::new(),
            status: StreamStatus::Connecting,
            status_message: None,
            error_count: 0,
            last_notified_at: 0,
        }
    }

    fn start_pane_stream(&self, pane: &mut PaneState) {
        if let Some(tx) = &self.stream_tx {
            pane.stream = Some(LogSourceStream::start(
                pane.stream_id,
                pane.config.clone(),
                self.cwd.clone(),
                tx.clone(),
            ));
        }
    }

    fn config_signature(&self) -> Option<(SystemTime, u64)> {
        let meta = std::fs::metadata(get_config_path(&self.cwd)).ok()?;
        Some((meta.modified().ok()?, meta.len()))
    }

    fn reload_config_live(&mut self) {
        if !self.running {
            return;
        }
        // Ignore transient parse errors while file is being edited
        let Ok(new_sources) = load_config(&self.cwd) else {
            return;
        };
        if new_sources.is_empty() {
            return;
        }

        let mut old_panes: Vec<Option<PaneState>> = std::mem::take(&mut self.panes)
            .into_iter()
            .map(Some)
            .collect();
        let mut next_panes: Vec<PaneState> = Vec::new();
        let mut kept_keys: HashSet<String> = HashSet::new();

        for cfg in new_sources {
            let key = source_key(&cfg);
            let existing_idx = old_panes
                .iter()
                .position(|p| p.as_ref().is_some_and(|p| p.key == key));
            match existing_idx {
                Some(idx) if !kept_keys.contains(&key) => {
                    let mut existing = old_panes[idx].take().expect("pane present");
                    existing.label = get_source_label(&cfg);
                    existing.subtitle = get_source_subtitle(&cfg);
                    existing.config = cfg;
                    kept_keys.insert(key);
                    next_panes.push(existing);
                }
                _ => {
                    let mut created = self.create_pane_state(cfg);
                    self.start_pane_stream(&mut created);
                    next_panes.push(created);
                }
            }
        }

        for old in old_panes.into_iter().flatten() {
            if let Some(mut stream) = old.stream {
                stream.stop();
            }
        }

        self.panes = next_panes;
        self.active_pane_index = self
            .active_pane_index
            .min(self.panes.len().saturating_sub(1));
        if self
            .zoomed_pane_index
            .is_some_and(|z| z >= self.panes.len())
        {
            self.zoomed_pane_index = None;
        }
        let n = self.panes.len();
        self.show_toast(
            &format!(
                "Reloaded {CONFIG_FILENAME} ({n} source{})",
                if n == 1 { "" } else { "s" }
            ),
            DEFAULT_TOAST_MS,
        );
    }

    /// Runs the interactive viewer until the user quits (q / Ctrl+C / SIGTERM).
    pub async fn start(mut self) {
        self.running = true;
        self.started_at = now_ms();

        let (tx, mut stream_rx) = mpsc::unbounded_channel::<(u64, StreamEvent)>();
        self.stream_tx = Some(tx);

        let configs = self.sources.clone();
        self.panes = configs
            .into_iter()
            .map(|c| self.create_pane_state(c))
            .collect();

        // Setup terminal raw mode & alternate screen
        let _ = crossterm::terminal::enable_raw_mode();
        let mut setup = String::new();
        setup.push_str(ansi::ENTER_ALT_SCREEN);
        setup.push_str(ansi::HIDE_CURSOR);
        setup.push_str(ansi::ENABLE_MOUSE);
        if cfg!(not(windows)) {
            setup.push_str(ansi::ENABLE_KITTY_KEYS);
        }
        setup.push_str(ansi::CLEAR_SCREEN);
        write_stdout(&setup);
        #[cfg(windows)]
        {
            let _ = crossterm::execute!(std::io::stdout(), crossterm::event::EnableMouseCapture);
        }

        let mut input_rx = input::subscribe();
        let mut signal_rx = spawn_signal_listener();

        // Start tailing all sources and watch .tail-log.json for live reload
        let mut panes = std::mem::take(&mut self.panes);
        for pane in &mut panes {
            self.start_pane_stream(pane);
        }
        self.panes = panes;

        let mut config_sig = self.config_signature();
        let watch_config = config_sig.is_some();
        let mut reload_deadline: Option<Instant> = None;
        let mut config_tick = tokio::time::interval(CONFIG_POLL_INTERVAL);

        self.render_now();

        while self.running {
            tokio::select! {
                Some(ev) = input_rx.recv() => {
                    self.handle_input(ev);
                    while self.running {
                        match input_rx.try_recv() {
                            Ok(ev) => self.handle_input(ev),
                            Err(_) => break,
                        }
                    }
                }
                Some((id, ev)) = stream_rx.recv() => {
                    self.handle_stream_event(id, ev);
                    for _ in 0..10_000 {
                        match stream_rx.try_recv() {
                            Ok((id, ev)) => self.handle_stream_event(id, ev),
                            Err(_) => break,
                        }
                    }
                }
                Some(sig) = signal_rx.recv() => match sig {
                    AppSignal::Resize => self.schedule_render(true),
                    AppSignal::Quit => self.finish(),
                },
                _ = sleep_until_opt(self.render_deadline) => {
                    self.render_deadline = None;
                    self.render_now();
                }
                _ = sleep_until_opt(self.toast_deadline) => {
                    self.toast_deadline = None;
                    self.toast_message = None;
                    self.schedule_render(false);
                }
                _ = config_tick.tick(), if watch_config => {
                    let sig = self.config_signature();
                    if sig != config_sig {
                        config_sig = sig;
                        reload_deadline = Some(Instant::now() + CONFIG_RELOAD_DEBOUNCE);
                    }
                }
                _ = sleep_until_opt(reload_deadline) => {
                    reload_deadline = None;
                    self.reload_config_live();
                }
            }

            if self.running && self.render_immediately {
                self.render_immediately = false;
                self.render_deadline = None;
                self.render_now();
            }
        }

        for pane in &mut self.panes {
            if let Some(mut stream) = pane.stream.take() {
                stream.stop();
            }
        }
        input::unsubscribe();

        #[cfg(windows)]
        {
            let _ = crossterm::execute!(std::io::stdout(), crossterm::event::DisableMouseCapture);
        }
        let mut teardown = String::new();
        if cfg!(not(windows)) {
            teardown.push_str(ansi::DISABLE_KITTY_KEYS);
        }
        teardown.push_str(ansi::DISABLE_MOUSE);
        teardown.push_str(ansi::SHOW_CURSOR);
        teardown.push_str(ansi::RESET);
        teardown.push_str(ansi::LEAVE_ALT_SCREEN);
        write_stdout(&teardown);
        let _ = crossterm::terminal::disable_raw_mode();
    }

    fn finish(&mut self) {
        self.running = false;
    }

    fn handle_stream_event(&mut self, stream_id: u64, ev: StreamEvent) {
        let Some(pane_idx) = self.panes.iter().position(|p| p.stream_id == stream_id) else {
            return;
        };
        match ev {
            StreamEvent::Entry(entry) => self.handle_entry(pane_idx, entry, false),
            StreamEvent::Continuation(line) => {
                let pane = &mut self.panes[pane_idx];
                if let Some(last) = pane.entries.iter_mut().rev().find(|e| !e.is_marker) {
                    last.continuation.push(line);
                    self.schedule_render(false);
                }
            }
            StreamEvent::Status(status, message) => {
                let pane = &mut self.panes[pane_idx];
                pane.status = status;
                pane.status_message = message;
                self.schedule_render(false);
            }
        }
    }

    fn compiled_filter(&self) -> Option<Rc<CompiledFilter>> {
        if self.search_query.is_empty() && self.min_level == MinLevel::All {
            return None;
        }
        let key: FilterKey = (self.search_query.clone(), self.use_regex, self.min_level);
        let mut cache = self.filter_cache.borrow_mut();
        if let Some((cached_key, filter)) = cache.as_ref()
            && *cached_key == key
        {
            return Some(filter.clone());
        }
        let filter = Rc::new(CompiledFilter::new(
            &self.search_query,
            self.use_regex,
            self.min_level,
        ));
        *cache = Some((key, filter.clone()));
        Some(filter)
    }

    pub fn handle_entry(&mut self, pane_idx: usize, entry: LogEntry, is_update: bool) {
        if !is_update {
            let filter = self.compiled_filter();
            let has_filter = filter.is_some();
            let entry_matches = filter.as_ref().is_none_or(|f| f.matches(&entry));

            let mut prev_filtered_len = self.panes[pane_idx].entries.len() as i64;
            {
                let pane = &self.panes[pane_idx];
                if has_filter && entry_matches && pane.auto_follow && !pane.paused {
                    prev_filtered_len = self.filtered_indices(pane_idx).len() as i64;
                }
            }

            let is_error = entry.level == LogLevel::Error && !entry.is_marker;
            let raw_for_notify = (is_error && self.notify_on_error).then(|| entry.raw.clone());
            let now = now_ms();
            let notify_enabled = self.notify_on_error;
            let started_at = self.started_at;
            {
                let pane = &mut self.panes[pane_idx];
                let was_at_bottom = pane.selected_index >= prev_filtered_len - 1;
                pane.entries.push_back(entry);
                if pane.auto_follow && !pane.paused && entry_matches && was_at_bottom {
                    pane.selected_index = prev_filtered_len;
                }
                if is_error {
                    pane.error_count += 1;
                    if notify_enabled
                        && now - started_at > STARTUP_NOTIFY_GRACE_MS
                        && now - pane.last_notified_at >= NOTIFY_COOLDOWN_MS
                    {
                        pane.last_notified_at = now;
                        send_desktop_notification(
                            &format!("tail-logs: {}", pane.label),
                            raw_for_notify.as_deref().unwrap_or(""),
                        );
                    }
                }
            }

            let merged_scrolled_away =
                self.merged_mode && (!self.merged_auto_follow || self.merged_paused);
            let is_scrolled_away = {
                let pane = &self.panes[pane_idx];
                !pane.auto_follow || pane.paused || merged_scrolled_away
            };
            let max_entries = if is_scrolled_away {
                MAX_ENTRIES_WHILE_SCROLLED
            } else {
                MAX_ENTRIES_PER_PANE
            };

            if self.panes[pane_idx].entries.len() > max_entries {
                let overflow = self.panes[pane_idx].entries.len() - max_entries;

                let track_merged_eviction = merged_scrolled_away;
                let (merged_top, merged_sel) = if track_merged_eviction {
                    let items = self.get_merged_items();
                    let to_ref = |idx: i64| {
                        usize::try_from(idx)
                            .ok()
                            .and_then(|i| items.get(i))
                            .map(|it| {
                                let e = &self.panes[it.pane_idx].entries[it.entry_idx];
                                MergedRef {
                                    pane_idx: it.pane_idx,
                                    id: e.id,
                                    received_at: e.received_at,
                                }
                            })
                    };
                    (
                        to_ref(self.merged_scroll_top),
                        to_ref(self.merged_selected_index),
                    )
                } else {
                    (None, None)
                };

                let evicted: Vec<LogEntry> =
                    self.panes[pane_idx].entries.drain(..overflow).collect();
                let evicted_matching: Vec<&LogEntry> = match &filter {
                    Some(f) => evicted.iter().filter(|e| f.matches(e)).collect(),
                    None => evicted.iter().collect(),
                };
                let evicted_count = evicted_matching.len() as i64;

                if evicted_count > 0 {
                    let pane = &mut self.panes[pane_idx];
                    if pane.scroll_top < evicted_count {
                        pane.scroll_top = 0;
                        pane.scroll_row_offset = 0;
                    } else {
                        pane.scroll_top -= evicted_count;
                    }
                    pane.selected_index = (pane.selected_index - evicted_count).max(0);

                    if track_merged_eviction {
                        let is_before = |e: &LogEntry, r: &MergedRef| {
                            e.received_at < r.received_at
                                || (e.received_at == r.received_at && e.id < r.id)
                        };
                        let is_same =
                            |e: &LogEntry, r: &MergedRef| r.pane_idx == pane_idx && r.id == e.id;
                        let mut dropped_before_top = 0;
                        let mut dropped_top = false;
                        let mut dropped_before_sel = 0;
                        for e in &evicted_matching {
                            if let Some(top) = &merged_top {
                                if is_same(e, top) {
                                    dropped_top = true;
                                } else if is_before(e, top) {
                                    dropped_before_top += 1;
                                }
                            }
                            if let Some(sel) = &merged_sel
                                && !is_same(e, sel)
                                && is_before(e, sel)
                            {
                                dropped_before_sel += 1;
                            }
                        }
                        if dropped_top {
                            self.merged_scroll_top =
                                (self.merged_scroll_top - dropped_before_top).max(0);
                            self.merged_scroll_row_offset = 0;
                        } else if dropped_before_top > 0 {
                            self.merged_scroll_top =
                                (self.merged_scroll_top - dropped_before_top).max(0);
                        }
                        if dropped_before_sel > 0 {
                            self.merged_selected_index =
                                (self.merged_selected_index - dropped_before_sel).max(0);
                        }
                    }
                }
            }

            if self.panes[pane_idx].paused {
                self.panes[pane_idx].paused_new_count += 1;
            }
            if self.merged_paused {
                self.merged_paused_new_count += 1;
            }
        }

        self.schedule_render(false);
    }

    /// Indices into `panes[pane_idx].entries` that match the active search & level filter.
    pub fn filtered_indices(&self, pane_idx: usize) -> Vec<usize> {
        let pane = &self.panes[pane_idx];
        match self.compiled_filter() {
            None => (0..pane.entries.len()).collect(),
            Some(f) => pane
                .entries
                .iter()
                .enumerate()
                .filter(|(_, e)| f.matches(e))
                .map(|(i, _)| i)
                .collect(),
        }
    }

    pub fn get_filtered_entries(&self, pane_idx: usize) -> Vec<&LogEntry> {
        let pane = &self.panes[pane_idx];
        self.filtered_indices(pane_idx)
            .into_iter()
            .map(|i| &pane.entries[i])
            .collect()
    }

    fn show_toast(&mut self, msg: &str, duration_ms: u64) {
        self.toast_message = Some(msg.to_string());
        self.toast_deadline = Some(Instant::now() + Duration::from_millis(duration_ms));
        self.schedule_render(false);
    }

    fn toast(&mut self, msg: &str) {
        self.show_toast(msg, DEFAULT_TOAST_MS);
    }

    fn active_body_height(&self) -> i64 {
        if self.merged_mode {
            (raw_term_size().1 - 4).max(1) as i64
        } else {
            self.get_pane_body_height(self.active_pane_index)
        }
    }

    pub fn handle_input(&mut self, ev: InputEvent) {
        match ev {
            InputEvent::Mouse(m) => self.handle_mouse(m),
            InputEvent::Resize => self.schedule_render(true),
            InputEvent::Key(k) => self.handle_key(k),
        }
    }

    fn handle_key(&mut self, ev: KeyEvent) {
        // Global force quit
        if ev.ctrl && ev.name == "c" {
            self.finish();
            return;
        }

        // Global Cmd+C: copy selected line (or bottom line) of active session / inspector
        if ev.cmd && ev.name == "c" {
            self.copy_selected_entry();
            return;
        }

        // Help overlay captures keys
        if self.show_help {
            if matches!(ev.name.as_str(), "escape" | "?" | "q" | "enter") {
                self.show_help = false;
                self.schedule_render(true);
            }
            return;
        }

        // Inspector modal captures keys
        if self.inspector.is_some() {
            self.handle_inspector_key(&ev);
            return;
        }

        // Search bar input mode
        if self.search_focused {
            self.handle_search_key(&ev);
            return;
        }

        // Normal navigation & command mode
        let has_pane = self.active_pane_index < self.panes.len();
        let pane_idx = self.active_pane_index;
        let body_height = self.active_body_height();

        match ev.name.as_str() {
            "q" => self.finish(),
            "?" => {
                self.show_help = true;
                self.schedule_render(true);
            }
            "/" => {
                self.search_focused = true;
                self.schedule_render(true);
            }
            "escape" => {
                if self.char_selection.is_some_and(|s| s.active) {
                    self.char_selection = None;
                    self.is_dragging = false;
                } else if self.merged_mode {
                    self.merged_mode = false;
                    self.toast("Exited merged timeline view");
                } else if self.zoomed_pane_index.is_some() {
                    self.zoomed_pane_index = None;
                    self.toast("Restored split view");
                } else if !self.search_query.is_empty() || self.min_level != MinLevel::All {
                    self.search_query.clear();
                    self.min_level = MinLevel::All;
                    self.toast("Filters cleared");
                }
                self.schedule_render(true);
            }
            "tab" => {
                let n = self.panes.len();
                if !self.merged_mode && n > 1 {
                    let step = |i: usize| {
                        if ev.shift {
                            (i + n - 1) % n
                        } else {
                            (i + 1) % n
                        }
                    };
                    if let Some(z) = self.zoomed_pane_index {
                        let next = step(z);
                        self.zoomed_pane_index = Some(next);
                        self.active_pane_index = next;
                    } else {
                        self.active_pane_index = step(self.active_pane_index);
                    }
                    self.schedule_render(true);
                }
            }
            " " | "p" => {
                if self.merged_mode {
                    self.merged_paused = !self.merged_paused;
                    if !self.merged_paused {
                        self.merged_paused_new_count = 0;
                        self.merged_auto_follow = true;
                        self.toast("Resumed merged timeline");
                    } else {
                        self.merged_auto_follow = false;
                        self.toast("Paused merged timeline");
                    }
                    self.schedule_render(true);
                } else if has_pane {
                    self.toggle_pane_pause(pane_idx);
                }
            }
            "P" => {
                let all_paused = self.panes.iter().all(|p| p.paused);
                for p in &mut self.panes {
                    p.paused = !all_paused;
                    if !p.paused {
                        p.paused_new_count = 0;
                        p.auto_follow = true;
                    }
                }
                self.merged_paused = !all_paused;
                if !self.merged_paused {
                    self.merged_paused_new_count = 0;
                    self.merged_auto_follow = true;
                }
                self.toast(if all_paused {
                    "Resumed all panes"
                } else {
                    "Paused all panes"
                });
            }
            "l" => {
                self.merged_mode = false;
                self.layout_mode = match self.layout_mode {
                    LayoutMode::Vertical => LayoutMode::Horizontal,
                    LayoutMode::Horizontal => LayoutMode::Grid,
                    LayoutMode::Grid => LayoutMode::Vertical,
                };
                self.zoomed_pane_index = None;
                let msg = format!("Layout: {}", self.layout_mode.as_upper());
                self.toast(&msg);
            }
            "f" | "z" => {
                if self.merged_mode {
                    self.merged_mode = false;
                    self.toast("Exited merged timeline view");
                    self.schedule_render(true);
                    return;
                }
                if self.zoomed_pane_index == Some(self.active_pane_index) {
                    self.zoomed_pane_index = None;
                    self.toast("Restored split view");
                } else {
                    self.zoomed_pane_index = Some(self.active_pane_index);
                    let label = self
                        .panes
                        .get(pane_idx)
                        .map(|p| p.label.clone())
                        .unwrap_or_default();
                    self.toast(&format!(
                        "Full tab: {label} (press Esc to return to split view)"
                    ));
                }
                self.schedule_render(true);
            }
            "M" => {
                self.merged_mode = !self.merged_mode;
                if self.merged_mode {
                    self.merged_auto_follow = true;
                    self.merged_paused = false;
                    self.merged_paused_new_count = 0;
                    self.toast("Merged chronological timeline: ON");
                } else {
                    self.toast("Merged timeline: OFF");
                }
                self.schedule_render(true);
            }
            "m" => self.insert_marker(),
            "c" => {
                if self.merged_mode {
                    self.clear_all_buffers();
                } else if has_pane {
                    self.clear_pane_buffer(pane_idx);
                    let msg = format!("Cleared buffer: {}", self.panes[pane_idx].label);
                    self.toast(&msg);
                }
            }
            "C" => self.clear_all_buffers(),
            "s" => self.export_filtered_logs(false),
            "S" => self.export_filtered_logs(true),
            "o" => {
                self.notify_on_error = !self.notify_on_error;
                self.save_prefs();
                self.toast(if self.notify_on_error {
                    "macOS error notifications: ON (saved)"
                } else {
                    "macOS error notifications: OFF (saved)"
                });
                self.schedule_render(true);
            }
            // Log-level quick filter toggles
            "e" => {
                self.min_level = if self.min_level == MinLevel::Error {
                    MinLevel::All
                } else {
                    MinLevel::Error
                };
                self.toast(if self.min_level == MinLevel::Error {
                    "Filter: ERRORS only"
                } else {
                    "Filter: ALL levels"
                });
            }
            "w" => {
                self.min_level = if self.min_level == MinLevel::Warn {
                    MinLevel::All
                } else {
                    MinLevel::Warn
                };
                self.toast(if self.min_level == MinLevel::Warn {
                    "Filter: WARN + ERROR"
                } else {
                    "Filter: ALL levels"
                });
            }
            "W" => {
                self.wrap_lines = !self.wrap_lines;
                for p in &mut self.panes {
                    p.scroll_row_offset = 0;
                }
                self.merged_scroll_row_offset = 0;
                self.save_prefs();
                self.toast(if self.wrap_lines {
                    "Line wrap: ON (saved)"
                } else {
                    "Line wrap: OFF (saved — use ←/→ to scroll sideways)"
                });
                self.schedule_render(true);
            }
            "i" => {
                self.min_level = if self.min_level == MinLevel::Info {
                    MinLevel::All
                } else {
                    MinLevel::Info
                };
                self.toast(if self.min_level == MinLevel::Info {
                    "Filter: INFO+"
                } else {
                    "Filter: ALL levels"
                });
            }
            "d" if ev.ctrl => {
                // Ctrl+D half-page down
                let half = (body_height / 2).max(1);
                self.scroll_active(half, body_height);
            }
            "d" | "a" => {
                self.min_level = MinLevel::All;
                self.toast("Filter: ALL levels");
            }
            "r" => {
                if ev.ctrl {
                    self.use_regex = !self.use_regex;
                    let msg = format!(
                        "Search mode: {}",
                        if self.use_regex { "REGEX" } else { "TEXT" }
                    );
                    self.toast(&msg);
                }
            }
            "x" => {
                if has_pane {
                    self.panes[pane_idx].error_count = 0;
                    let msg = format!("Reset error counter for {}", self.panes[pane_idx].label);
                    self.toast(&msg);
                }
            }
            // Scrolling & selection inside active pane (or merged timeline)
            "up" | "k" => self.scroll_active(-1, body_height),
            "down" | "j" => self.scroll_active(1, body_height),
            "left" | "h" => {
                let step = if ev.shift { 24 } else { 8 };
                if self.wrap_lines {
                    self.toast("Line wrap is ON — press W to disable wrap & scroll sideways");
                } else if self.merged_mode {
                    self.merged_scroll_left = (self.merged_scroll_left - step).max(0);
                    self.schedule_render(true);
                } else if has_pane {
                    let pane = &mut self.panes[pane_idx];
                    pane.scroll_left = (pane.scroll_left - step).max(0);
                    self.schedule_render(true);
                }
            }
            "right" => {
                let step = if ev.shift { 24 } else { 8 };
                if self.wrap_lines {
                    if self.merged_mode {
                        let items = self.get_merged_items();
                        if let Some(item) = usize::try_from(self.merged_selected_index)
                            .ok()
                            .and_then(|i| items.get(i))
                        {
                            let entry = self.panes[item.pane_idx].entries[item.entry_idx].clone();
                            if !entry.continuation.is_empty() {
                                self.merged_auto_follow = false;
                                let label = self.panes[item.pane_idx].label.clone();
                                self.open_inspector_for_entry(label, entry, true);
                                return;
                            }
                        }
                    } else if has_pane {
                        let filtered = self.filtered_indices(pane_idx);
                        let pane = &self.panes[pane_idx];
                        if let Some(&ei) = usize::try_from(pane.selected_index)
                            .ok()
                            .and_then(|i| filtered.get(i))
                        {
                            let entry = pane.entries[ei].clone();
                            if !entry.continuation.is_empty() {
                                let label = pane.label.clone();
                                self.panes[pane_idx].auto_follow = false;
                                self.open_inspector_for_entry(label, entry, true);
                                return;
                            }
                        }
                    }
                    self.toast("Line wrap is ON — → expands multi-line entries (Enter: inspect, W: unwrap)");
                } else if self.merged_mode {
                    self.merged_scroll_left += step;
                    self.schedule_render(true);
                } else if has_pane {
                    self.panes[pane_idx].scroll_left += step;
                    self.schedule_render(true);
                }
            }
            "0" => {
                if self.merged_mode && self.merged_scroll_left > 0 {
                    self.merged_scroll_left = 0;
                    self.toast("Reset horizontal scroll");
                    self.schedule_render(true);
                } else if has_pane && self.panes[pane_idx].scroll_left > 0 {
                    self.panes[pane_idx].scroll_left = 0;
                    let msg = format!("Reset horizontal scroll: {}", self.panes[pane_idx].label);
                    self.toast(&msg);
                    self.schedule_render(true);
                }
            }
            "pageup" => self.scroll_active(-(body_height - 2).max(1), body_height),
            "pagedown" => self.scroll_active((body_height - 2).max(1), body_height),
            "u" => {
                if ev.ctrl {
                    let half = -(body_height / 2).max(1);
                    self.scroll_active(half, body_height);
                }
            }
            "home" | "g" => {
                if self.merged_mode {
                    self.merged_auto_follow = false;
                    self.merged_selected_index = 0;
                    self.merged_scroll_top = 0;
                    self.merged_scroll_row_offset = 0;
                    self.schedule_render(true);
                } else if has_pane {
                    let pane = &mut self.panes[pane_idx];
                    pane.auto_follow = false;
                    pane.selected_index = 0;
                    pane.scroll_top = 0;
                    pane.scroll_row_offset = 0;
                    self.schedule_render(true);
                }
            }
            "end" | "G" | "b" => {
                if self.merged_mode {
                    self.scroll_merged_to_bottom(body_height);
                    self.toast("Scrolled merged timeline to bottom");
                } else if has_pane {
                    self.scroll_pane_to_bottom(pane_idx, body_height);
                    let msg = format!("Scrolled to bottom: {}", self.panes[pane_idx].label);
                    self.toast(&msg);
                }
            }
            "B" => {
                self.scroll_all_panes_to_bottom();
                self.scroll_merged_to_bottom(body_height);
                self.toast("Scrolled all panes to bottom");
            }
            // Jump to next/previous error
            "n" | "]" => {
                if self.merged_mode {
                    self.jump_to_merged_error(1, body_height);
                } else if has_pane {
                    self.jump_to_error(pane_idx, 1, body_height);
                }
            }
            "N" | "[" => {
                if self.merged_mode {
                    self.jump_to_merged_error(-1, body_height);
                } else if has_pane {
                    self.jump_to_error(pane_idx, -1, body_height);
                }
            }
            // Open Inspector Modal for selected entry
            "enter" => {
                if self.merged_mode {
                    self.open_merged_inspector();
                } else if has_pane {
                    self.open_inspector(pane_idx);
                }
            }
            // Copy selected entry (or bottom line) to clipboard
            "y" => self.copy_selected_entry(),
            _ => {
                // Number keys 1-9 jump directly to pane
                if let Some(ch) = ev.char.as_deref()
                    && let Some(digit @ 1..=9) = ch.parse::<usize>().ok().filter(|_| ch.len() == 1)
                {
                    let idx = digit - 1;
                    if idx < self.panes.len() {
                        self.merged_mode = false;
                        self.active_pane_index = idx;
                        if self.zoomed_pane_index.is_some() {
                            self.zoomed_pane_index = Some(idx);
                        }
                        self.schedule_render(true);
                    }
                }
            }
        }
    }

    fn scroll_active(&mut self, delta: i64, body_height: i64) {
        if self.merged_mode {
            self.scroll_merged(delta, body_height);
        } else if self.active_pane_index < self.panes.len() {
            self.scroll_pane(self.active_pane_index, delta, body_height);
        }
    }

    fn save_prefs(&self) {
        save_user_prefs(&UserPrefs {
            wrap_lines: Some(self.wrap_lines),
            notify_on_error: Some(self.notify_on_error),
        });
    }

    fn handle_search_key(&mut self, ev: &KeyEvent) {
        if ev.name == "escape" || ev.name == "enter" {
            self.search_focused = false;
            self.schedule_render(true);
            return;
        }
        if ev.ctrl && ev.name == "u" {
            self.search_query.clear();
            self.schedule_render(true);
            return;
        }
        if ev.ctrl && ev.name == "r" {
            self.use_regex = !self.use_regex;
            let msg = format!(
                "Search mode: {}",
                if self.use_regex { "REGEX" } else { "TEXT" }
            );
            self.toast(&msg);
            return;
        }
        if ev.name == "backspace" {
            self.search_query.pop();
            self.schedule_render(true);
            return;
        }
        if !ev.ctrl
            && let Some(ch) = &ev.char
        {
            self.search_query.push_str(ch);
            self.schedule_render(true);
        }
    }

    fn get_inspector_metrics(cols: i32, rows: i32, full_view: bool) -> InspectorMetrics {
        if full_view {
            let modal_w = cols.max(20);
            let modal_h = (rows - 2).max(3);
            return InspectorMetrics {
                start_x: 1,
                start_y: 2,
                modal_w,
                modal_h,
                inner_w: (modal_w - 4).max(1),
                body_h: (modal_h - 2).max(1),
            };
        }
        let modal_w = (cols - 4).clamp(40, 120);
        let modal_h = (rows - 4).max(8);
        InspectorMetrics {
            start_x: ((cols - modal_w) / 2 + 1).max(1),
            start_y: ((rows - modal_h) / 2 + 1).max(1),
            modal_w,
            modal_h,
            inner_w: (modal_w - 4).max(1),
            body_h: (modal_h - 4).max(1),
        }
    }

    fn sync_inspector_lines(&mut self, inner_w: i32) {
        let Some(insp) = self.inspector.as_mut() else {
            return;
        };
        if insp.wrapped_width == inner_w {
            return;
        }
        insp.lines = insp
            .raw_lines
            .iter()
            .flat_map(|l| wrap_line(l, inner_w))
            .collect();
        insp.wrapped_width = inner_w;
    }

    fn handle_inspector_key(&mut self, ev: &KeyEvent) {
        let Some(full_view) = self.inspector.as_ref().map(|i| i.full_view) else {
            return;
        };
        let (cols, rows) = term_cols_rows();
        let m = Self::get_inspector_metrics(cols, rows, full_view);
        self.sync_inspector_lines(m.inner_w);
        let body_h = m.body_h as i64;
        let insp = self.inspector.as_mut().expect("inspector open");
        let max_scroll = (insp.lines.len() as i64 - body_h).max(0);
        let half = (body_h / 2).max(1);

        match ev.name.as_str() {
            "escape" | "left" | "h" | "enter" | "q" => {
                self.inspector = None;
                self.schedule_render(true);
            }
            "up" | "k" => {
                insp.scroll_top = (insp.scroll_top - 1).max(0);
                self.schedule_render(true);
            }
            "down" | "j" => {
                insp.scroll_top = (insp.scroll_top + 1).min(max_scroll);
                self.schedule_render(true);
            }
            "pageup" => {
                insp.scroll_top = (insp.scroll_top - body_h).max(0);
                self.schedule_render(true);
            }
            "pagedown" => {
                insp.scroll_top = (insp.scroll_top + body_h).min(max_scroll);
                self.schedule_render(true);
            }
            "u" if ev.ctrl => {
                insp.scroll_top = (insp.scroll_top - half).max(0);
                self.schedule_render(true);
            }
            "d" if ev.ctrl => {
                insp.scroll_top = (insp.scroll_top + half).min(max_scroll);
                self.schedule_render(true);
            }
            "home" | "g" => {
                insp.scroll_top = 0;
                self.schedule_render(true);
            }
            "end" | "G" | "b" => {
                insp.scroll_top = max_scroll;
                self.schedule_render(true);
            }
            "y" => {
                let full = insp.entry.full_text();
                let ok = copy_to_clipboard(&full);
                self.toast(if ok {
                    "Copied full entry to clipboard!"
                } else {
                    "Clipboard copy unavailable"
                });
            }
            _ => {}
        }
    }

    fn copy_text_with_toast(&mut self, text: &str) {
        let ok = copy_to_clipboard(text);
        let preview = truncate_plain(&collapse_whitespace(text), 48);
        self.toast(&if ok {
            format!("Copied: \"{preview}\"")
        } else {
            "Clipboard copy unavailable".to_string()
        });
    }

    fn handle_mouse(&mut self, ev: MouseEvent) {
        if self.show_help {
            if ev.action == MouseAction::Press {
                self.show_help = false;
                self.schedule_render(true);
            }
            return;
        }

        if let Some(full_view) = self.inspector.as_ref().map(|i| i.full_view) {
            let (cols, rows) = term_cols_rows();
            let m = Self::get_inspector_metrics(cols, rows, full_view);
            self.sync_inspector_lines(m.inner_w);

            if ev.action == MouseAction::Press && full_view && ev.y == m.start_y {
                let back_btn_width = 13; // " ← Esc: Back "
                let back_right_edge = m.start_x + m.modal_w - 2;
                let back_left_edge = back_right_edge - back_btn_width;
                if ev.x >= back_left_edge && ev.x <= back_right_edge {
                    self.inspector = None;
                    self.schedule_render(true);
                    return;
                }
            }

            let insp = self.inspector.as_mut().expect("inspector open");
            match ev.action {
                MouseAction::WheelUp => {
                    insp.scroll_top = (insp.scroll_top - 3).max(0);
                    self.schedule_render(true);
                }
                MouseAction::WheelDown => {
                    let max_scroll = (insp.lines.len() as i64 - m.body_h as i64).max(0);
                    insp.scroll_top = (insp.scroll_top + 3).min(max_scroll);
                    self.schedule_render(true);
                }
                _ => {}
            }
            return;
        }

        // Clicking row 1 focuses the search bar
        if ev.action == MouseAction::Press && ev.y == 1 {
            self.search_focused = true;
            self.schedule_render(true);
            return;
        }

        // Merged timeline mouse handling
        if self.merged_mode {
            let (cols, rows) = term_cols_rows();
            let body_height = (rows - 4).max(1) as i64;
            match ev.action {
                MouseAction::Press => {
                    self.search_focused = false;
                    let is_bottom_border = ev.y == rows - 1;
                    if is_bottom_border
                        && (!self.merged_auto_follow || self.merged_paused)
                        && ev.x >= cols - 12
                    {
                        self.scroll_merged_to_bottom(body_height);
                        self.toast("Scrolled merged timeline to bottom");
                        return;
                    }
                    let row_offset = (ev.y - 3) as i64;
                    if row_offset >= 0 && row_offset < body_height {
                        let total = self.get_merged_items().len() as i64;
                        let target_idx = self
                            .merged_rendered_row_indices
                            .get(row_offset as usize)
                            .copied()
                            .unwrap_or(self.merged_scroll_top + row_offset);
                        if target_idx >= 0 && target_idx < total {
                            self.merged_selected_index = target_idx;
                        }
                    }
                    self.schedule_render(true);
                }
                MouseAction::WheelUp => self.scroll_merged(-3, body_height),
                MouseAction::WheelDown => self.scroll_merged(3, body_height),
                MouseAction::WheelLeft if !self.wrap_lines => {
                    self.merged_scroll_left = (self.merged_scroll_left - 6).max(0);
                    self.schedule_render(true);
                }
                MouseAction::WheelRight if !self.wrap_lines => {
                    self.merged_scroll_left += 6;
                    self.schedule_render(true);
                }
                _ => {}
            }
            return;
        }

        // Handle ongoing pane-scoped character mouse drag / release even if cursor drifts outside the pane
        if ev.action == MouseAction::Drag && self.is_dragging {
            if let Some(mut sel) = self.char_selection
                && sel.pane_idx < self.panes.len()
                && let Some(Some(rect)) = self.last_rects.get(sel.pane_idx).copied()
            {
                let body_h = (rect.height - 2).max(1);
                let inner_w = (rect.width - 2).max(1);
                sel.end_row = (ev.y - (rect.y + 1)).clamp(0, body_h - 1);
                sel.end_col = (ev.x - (rect.x + 1)).clamp(0, inner_w - 1);
                sel.active = sel.start_row != sel.end_row || sel.start_col != sel.end_col;
                self.char_selection = Some(sel);
                self.schedule_render(true);
            }
            if self.char_selection.is_some() {
                return;
            }
        }

        if ev.action == MouseAction::Release {
            self.is_dragging = false;
            match self.char_selection {
                Some(sel) if sel.active => {
                    if let Some(pane) = self.panes.get(sel.pane_idx) {
                        let text = extract_selected_text(
                            &pane.rendered_row_texts,
                            &pane.rendered_row_entry_indices,
                            sel.start_row,
                            sel.start_col,
                            sel.end_row,
                            sel.end_col,
                        );
                        if !text.is_empty() {
                            self.copy_text_with_toast(&text);
                        }
                    }
                    self.schedule_render(true);
                }
                _ => self.char_selection = None,
            }
            return;
        }

        // Find which pane contains (x, y)
        let Some(hit_idx) = self
            .last_rects
            .iter()
            .position(|r| point_in_rect(ev.x, ev.y, r.as_ref()))
        else {
            return;
        };
        if hit_idx >= self.panes.len() {
            return;
        }
        let rect = self.last_rects[hit_idx].expect("hit rect");
        let body_height = (rect.height - 2).max(1) as i64;

        match ev.action {
            MouseAction::Press => self.handle_pane_press(hit_idx, rect, ev),
            MouseAction::WheelUp => self.scroll_pane(hit_idx, -3, body_height),
            MouseAction::WheelDown => self.scroll_pane(hit_idx, 3, body_height),
            MouseAction::WheelLeft => {
                if !self.wrap_lines {
                    let pane = &mut self.panes[hit_idx];
                    pane.scroll_left = (pane.scroll_left - 6).max(0);
                    self.schedule_render(true);
                }
            }
            MouseAction::WheelRight if !self.wrap_lines => {
                self.panes[hit_idx].scroll_left += 6;
                self.schedule_render(true);
            }
            _ => {}
        }
    }

    fn handle_pane_press(&mut self, hit_idx: usize, rect: Rect, ev: MouseEvent) {
        let body_height = (rect.height - 2).max(1) as i64;
        self.search_focused = false;
        self.active_pane_index = hit_idx;
        let pane_count = self.panes.len();

        // Clicking "Copy" or "Full" / "Esc: Split" buttons on the pane's top border
        if ev.y == rect.y {
            let is_zoomed = self.zoomed_pane_index == Some(hit_idx);
            // " Esc: Split " or " Full "
            let full_btn_width = if pane_count > 1 {
                if is_zoomed { 12 } else { 6 }
            } else {
                0
            };
            let full_right_edge = rect.x + rect.width - 2; // right before "─┐"
            let full_left_edge = full_right_edge - full_btn_width;

            if pane_count > 1 && ev.x >= full_left_edge && ev.x <= full_right_edge {
                if is_zoomed {
                    self.zoomed_pane_index = None;
                    self.toast("Restored split view");
                } else {
                    self.zoomed_pane_index = Some(hit_idx);
                    let msg = format!(
                        "Full tab: {} (press Esc to return to split view)",
                        self.panes[hit_idx].label
                    );
                    self.toast(&msg);
                }
                self.schedule_render(true);
                return;
            }

            // " Copy " button sits immediately to the left of Full button (separated by "─")
            let copy_right_edge = if pane_count > 1 {
                full_left_edge - 2
            } else {
                rect.x + rect.width - 2
            };
            let copy_left_edge = copy_right_edge - 6; // " Copy "
            if ev.x >= copy_left_edge && ev.x <= copy_right_edge {
                self.copy_selected_entry();
                return;
            }
        }

        // Clicking the "↓ Bottom" button on the pane's bottom border jumps to bottom
        let is_bottom_border = ev.y == rect.y + rect.height - 1;
        let bottom_btn_width = 10; // " ↓ Bottom "
        let pane = &self.panes[hit_idx];
        if is_bottom_border
            && (!pane.auto_follow || pane.paused)
            && ev.x >= rect.x + rect.width - 2 - bottom_btn_width
        {
            self.scroll_pane_to_bottom(hit_idx, body_height);
            let msg = format!("Scrolled to bottom: {}", self.panes[hit_idx].label);
            self.toast(&msg);
            return;
        }

        // If clicking on a log row inside the pane, select that row (double-click copies word/UUID, drag selects exact text)
        let row_offset = (ev.y - (rect.y + 1)) as i64;
        let inner_w = (rect.width - 2).max(1);
        let col_offset = (ev.x - (rect.x + 1)).clamp(0, inner_w - 1) as i64;

        if row_offset >= 0 && row_offset < body_height {
            let total = self.filtered_indices(hit_idx).len() as i64;
            let pane = &self.panes[hit_idx];
            let target_idx = pane
                .rendered_row_entry_indices
                .get(row_offset as usize)
                .copied()
                .flatten()
                .map(|i| i as i64)
                .unwrap_or(pane.scroll_top + row_offset);
            if target_idx >= 0 && target_idx < total {
                self.panes[hit_idx].selected_index = target_idx;

                let now = now_ms();
                if now - self.last_click_at < 400
                    && self.last_click_pane == Some(hit_idx)
                    && self.last_click_row == row_offset
                    && (self.last_click_col - col_offset).abs() <= 1
                {
                    self.last_click_at = 0;
                    self.is_dragging = false;
                    let pane = &self.panes[hit_idx];
                    let token = extract_token_at_position(
                        &pane.rendered_row_texts,
                        &pane.rendered_row_entry_indices,
                        row_offset as i32,
                        col_offset as i32,
                    );
                    if let Some(token) = token.filter(|t| !t.text.is_empty()) {
                        self.char_selection = Some(CharSelection {
                            pane_idx: hit_idx,
                            start_row: token.start_row,
                            start_col: token.start_col,
                            end_row: token.end_row,
                            end_col: token.end_col,
                            active: true,
                        });
                        let ok = copy_to_clipboard(&token.text);
                        let preview = truncate_plain(&token.text, 48);
                        self.toast(&if ok {
                            format!("Copied: \"{preview}\"")
                        } else {
                            "Clipboard copy unavailable".to_string()
                        });
                        self.schedule_render(true);
                        return;
                    }
                    self.char_selection = None;
                    self.copy_selected_entry();
                    return;
                }

                self.last_click_at = now;
                self.last_click_pane = Some(hit_idx);
                self.last_click_row = row_offset;
                self.last_click_col = col_offset;
                self.is_dragging = true;
                self.char_selection = Some(CharSelection {
                    pane_idx: hit_idx,
                    start_row: row_offset as i32,
                    start_col: col_offset as i32,
                    end_row: row_offset as i32,
                    end_col: col_offset as i32,
                    active: false,
                });
            } else {
                self.char_selection = None;
                self.is_dragging = false;
            }
        } else {
            self.char_selection = None;
            self.is_dragging = false;
        }
        self.schedule_render(true);
    }

    fn toggle_pane_pause(&mut self, pane_idx: usize) {
        let pane = &mut self.panes[pane_idx];
        pane.paused = !pane.paused;
        let msg = if !pane.paused {
            pane.paused_new_count = 0;
            pane.auto_follow = true;
            format!("Resumed: {}", pane.label)
        } else {
            pane.auto_follow = false;
            format!("Paused: {}", pane.label)
        };
        self.toast(&msg);
        self.schedule_render(true);
    }

    fn scroll_pane_to_bottom(&mut self, pane_idx: usize, body_height: i64) {
        let total = self.filtered_indices(pane_idx).len() as i64;
        let pane = &mut self.panes[pane_idx];
        pane.paused = false;
        pane.paused_new_count = 0;
        pane.auto_follow = true;
        pane.selected_index = (total - 1).max(0);
        pane.scroll_top = (total - body_height).max(0);
        pane.scroll_row_offset = 0;
        self.schedule_render(true);
    }

    fn scroll_all_panes_to_bottom(&mut self) {
        for i in 0..self.panes.len() {
            let bh = self.get_pane_body_height(i);
            let total = self.filtered_indices(i).len() as i64;
            let p = &mut self.panes[i];
            p.paused = false;
            p.paused_new_count = 0;
            p.auto_follow = true;
            p.selected_index = (total - 1).max(0);
            p.scroll_top = (total - bh).max(0);
            p.scroll_row_offset = 0;
        }
        self.schedule_render(true);
    }

    pub fn scroll_pane(&mut self, pane_idx: usize, delta: i64, body_height: i64) {
        self.char_selection = None;
        let filtered = self.filtered_indices(pane_idx);
        if filtered.is_empty() {
            return;
        }
        let total = filtered.len() as i64;

        if self.wrap_lines {
            let inner_w = self.get_pane_inner_width(pane_idx);
            let pane = &self.panes[pane_idx];
            let row_count =
                |idx: i64| wrapped_row_count(&pane.entries[filtered[idx as usize]], inner_w);
            let state = WrappedScrollState {
                selected_index: pane.selected_index,
                scroll_top: pane.scroll_top,
                scroll_row_offset: pane.scroll_row_offset,
            };
            let next = scroll_wrapped(state, delta, total, body_height, &row_count);
            let at_bottom = is_at_wrapped_bottom(next, total, body_height, &row_count);

            let pane = &mut self.panes[pane_idx];
            pane.selected_index = next.selected_index;
            pane.scroll_top = next.scroll_top;
            pane.scroll_row_offset = next.scroll_row_offset;
            pane.auto_follow = next_auto_follow_after_scroll(delta, at_bottom, pane.paused);
            self.schedule_render(true);
            return;
        }

        let pane = &mut self.panes[pane_idx];
        let next = scroll_unwrapped(
            pane.selected_index,
            pane.scroll_top,
            delta,
            total,
            body_height,
        );
        pane.selected_index = next.selected_index;
        pane.scroll_top = next.scroll_top;
        pane.scroll_row_offset = 0;
        pane.auto_follow = next_auto_follow_after_scroll(delta, next.is_at_bottom, pane.paused);
        self.schedule_render(true);
    }

    fn jump_to_error(&mut self, pane_idx: usize, direction: i64, body_height: i64) {
        let filtered = self.filtered_indices(pane_idx);
        if filtered.is_empty() {
            return;
        }
        let total = filtered.len() as i64;
        let idx = self.panes[pane_idx].selected_index;
        for step in 1..=total {
            let candidate = (idx + direction * step).rem_euclid(total);
            if self.panes[pane_idx].entries[filtered[candidate as usize]].level != LogLevel::Error {
                continue;
            }
            self.panes[pane_idx].auto_follow = false;
            if self.wrap_lines {
                let inner_w = self.get_pane_inner_width(pane_idx);
                let pane = &self.panes[pane_idx];
                let row_count =
                    |i: i64| wrapped_row_count(&pane.entries[filtered[i as usize]], inner_w);
                let next = center_wrapped_entry(candidate, total, body_height, &row_count);
                let pane = &mut self.panes[pane_idx];
                pane.selected_index = next.selected_index;
                pane.scroll_top = next.scroll_top;
                pane.scroll_row_offset = next.scroll_row_offset;
            } else {
                let pane = &mut self.panes[pane_idx];
                pane.selected_index = candidate;
                pane.scroll_top = (candidate - body_height / 2)
                    .min((total - body_height).max(0))
                    .max(0);
                pane.scroll_row_offset = 0;
            }
            self.schedule_render(true);
            return;
        }
        self.toast("No ERROR lines in current view");
    }

    fn copy_selected_entry(&mut self) {
        // If the user has an active character selection (e.g. a UUID), copy that exact selection
        if self.inspector.is_none()
            && !self.merged_mode
            && let Some(sel) = self.char_selection.filter(|s| s.active)
            && let Some(pane) = self.panes.get(sel.pane_idx)
        {
            let text = extract_selected_text(
                &pane.rendered_row_texts,
                &pane.rendered_row_entry_indices,
                sel.start_row,
                sel.start_col,
                sel.end_row,
                sel.end_col,
            );
            if !text.is_empty() {
                self.copy_text_with_toast(&text);
                return;
            }
        }

        let (entry, source_label): (Option<LogEntry>, String) = if let Some(insp) = &self.inspector
        {
            (Some(insp.entry.clone()), insp.pane_label.clone())
        } else if self.merged_mode {
            let items = self.get_merged_items();
            let item = usize::try_from(self.merged_selected_index)
                .ok()
                .and_then(|i| items.get(i))
                .or(items.last());
            match item {
                Some(it) => (
                    Some(self.panes[it.pane_idx].entries[it.entry_idx].clone()),
                    self.panes[it.pane_idx].label.clone(),
                ),
                None => (None, "merged".to_string()),
            }
        } else if let Some(pane) = self.panes.get(self.active_pane_index) {
            let filtered = self.filtered_indices(self.active_pane_index);
            let ei = usize::try_from(pane.selected_index)
                .ok()
                .and_then(|i| filtered.get(i))
                .or(filtered.last());
            (ei.map(|&i| pane.entries[i].clone()), pane.label.clone())
        } else {
            (None, String::new())
        };

        let Some(entry) = entry else {
            self.toast("No log line to copy");
            return;
        };
        let ok = copy_to_clipboard(&entry.full_text());
        self.toast(&if ok {
            format!("Copied line from {source_label} to clipboard!")
        } else {
            "Clipboard copy unavailable".to_string()
        });
    }

    fn open_inspector(&mut self, pane_idx: usize) {
        let filtered = self.filtered_indices(pane_idx);
        let pane = &self.panes[pane_idx];
        let Some(&ei) = usize::try_from(pane.selected_index)
            .ok()
            .and_then(|i| filtered.get(i))
        else {
            return;
        };
        let (label, entry) = (pane.label.clone(), pane.entries[ei].clone());
        self.open_inspector_for_entry(label, entry, false);
    }

    fn open_merged_inspector(&mut self) {
        let items = self.get_merged_items();
        let Some(item) = usize::try_from(self.merged_selected_index)
            .ok()
            .and_then(|i| items.get(i))
        else {
            return;
        };
        let label = self.panes[item.pane_idx].label.clone();
        let entry = self.panes[item.pane_idx].entries[item.entry_idx].clone();
        self.open_inspector_for_entry(label, entry, false);
    }

    fn open_inspector_for_entry(&mut self, pane_label: String, entry: LogEntry, full_view: bool) {
        let (cols, rows) = term_cols_rows();
        let m = Self::get_inspector_metrics(cols, rows, full_view);
        let raw_lines = format_entry_for_inspector(&entry);
        let lines = raw_lines
            .iter()
            .flat_map(|l| wrap_line(l, m.inner_w))
            .collect();
        self.inspector = Some(InspectorState {
            pane_label,
            entry,
            raw_lines,
            lines,
            wrapped_width: m.inner_w,
            scroll_top: 0,
            full_view,
        });
        self.schedule_render(true);
    }

    fn insert_marker(&mut self) {
        let now = chrono::Local::now();
        let ts = now.format("%H:%M:%S").to_string();
        let received_at = now.timestamp_millis();
        let marker_id = self.next_marker_id;
        self.next_marker_id -= 1;

        for pane in &mut self.panes {
            pane.entries.push_back(LogEntry {
                id: marker_id,
                raw: format!("────────── MARK {ts} ──────────"),
                continuation: Vec::new(),
                level: LogLevel::Info,
                timestamp: None,
                received_at,
                is_marker: true,
            });
        }
        self.toast(&format!("Inserted marker ({ts}) across all panes"));
        self.schedule_render(true);
    }

    fn reset_pane(pane: &mut PaneState) {
        pane.entries.clear();
        pane.paused_new_count = 0;
        pane.scroll_top = 0;
        pane.scroll_row_offset = 0;
        pane.selected_index = 0;
        pane.auto_follow = !pane.paused;
    }

    fn clear_pane_buffer(&mut self, pane_idx: usize) {
        Self::reset_pane(&mut self.panes[pane_idx]);
        self.schedule_render(true);
    }

    fn clear_all_buffers(&mut self) {
        for pane in &mut self.panes {
            Self::reset_pane(pane);
        }
        self.merged_scroll_top = 0;
        self.merged_scroll_row_offset = 0;
        self.merged_selected_index = 0;
        self.merged_paused_new_count = 0;
        self.merged_auto_follow = !self.merged_paused;
        self.toast("Cleared buffers for all panes");
        self.schedule_render(true);
    }

    fn export_filtered_logs(&mut self, export_all: bool) {
        let stamp = chrono::Local::now().format("%Y-%m-%d_%H-%M-%S").to_string();
        let filename = format!("tail-logs-export-{stamp}.log");
        let file_path = self.cwd.join(&filename);

        let mut lines: Vec<String> = Vec::new();
        let mut entry_count = 0;

        if self.merged_mode && !export_all {
            for item in self.get_merged_items() {
                entry_count += 1;
                let pane = &self.panes[item.pane_idx];
                let entry = &pane.entries[item.entry_idx];
                lines.push(format!("[{}] {}", pane.label, entry.raw));
                lines.extend(entry.continuation.iter().map(|c| format!("  {c}")));
            }
        } else if export_all {
            for i in 0..self.panes.len() {
                let filtered = self.filtered_indices(i);
                let pane = &self.panes[i];
                lines.push(format!(
                    "===== {} ({}) [{} entries] =====",
                    pane.label,
                    pane.subtitle,
                    filtered.len()
                ));
                for ei in filtered {
                    entry_count += 1;
                    let entry = &pane.entries[ei];
                    lines.push(entry.raw.clone());
                    lines.extend(entry.continuation.iter().cloned());
                }
                lines.push(String::new());
            }
        } else {
            if self.active_pane_index >= self.panes.len() {
                return;
            }
            let filtered = self.filtered_indices(self.active_pane_index);
            let pane = &self.panes[self.active_pane_index];
            for ei in filtered {
                entry_count += 1;
                let entry = &pane.entries[ei];
                lines.push(entry.raw.clone());
                lines.extend(entry.continuation.iter().cloned());
            }
        }

        match std::fs::write(&file_path, format!("{}\n", lines.join("\n"))) {
            Ok(()) => self.show_toast(
                &format!("Exported {entry_count} entries → {filename}"),
                3500,
            ),
            Err(e) => self.show_toast(&format!("Export failed: {e}"), 3500),
        }
    }

    pub fn get_merged_items(&self) -> Vec<MergedItem> {
        let mut items: Vec<MergedItem> = Vec::new();
        let mut seen_markers: HashSet<i64> = HashSet::new();

        for pane_idx in 0..self.panes.len() {
            let pane = &self.panes[pane_idx];
            for entry_idx in self.filtered_indices(pane_idx) {
                let entry = &pane.entries[entry_idx];
                if entry.is_marker && !seen_markers.insert(entry.id) {
                    continue;
                }
                items.push(MergedItem {
                    pane_idx,
                    entry_idx,
                });
            }
        }

        items.sort_by_key(|it| {
            let e = &self.panes[it.pane_idx].entries[it.entry_idx];
            (e.received_at, e.id)
        });
        items
    }

    pub fn merged_entry(&self, item: &MergedItem) -> &LogEntry {
        &self.panes[item.pane_idx].entries[item.entry_idx]
    }

    fn max_label_len(&self) -> i32 {
        self.panes
            .iter()
            .map(|p| char_len(&p.label))
            .fold(6, i32::max)
            .min(22)
    }

    fn get_merged_text_width(&self, inner_w: Option<i32>) -> i32 {
        let w = inner_w.unwrap_or_else(|| (term_cols_rows().0 - 2).max(1));
        let prefix_width = self.max_label_len() + 3; // "[label] "
        (w - prefix_width).max(8)
    }

    pub fn scroll_merged(&mut self, delta: i64, body_height: i64) {
        let items = self.get_merged_items();
        if items.is_empty() {
            return;
        }
        let total = items.len() as i64;

        if self.wrap_lines {
            let text_width = self.get_merged_text_width(None);
            let row_count = |idx: i64| {
                let e = self.merged_entry(&items[idx as usize]);
                wrap_line(&single_line(&e.raw), text_width).len() as i64
            };
            let state = WrappedScrollState {
                selected_index: self.merged_selected_index,
                scroll_top: self.merged_scroll_top,
                scroll_row_offset: self.merged_scroll_row_offset,
            };
            let next = scroll_wrapped(state, delta, total, body_height, &row_count);
            let at_bottom = is_at_wrapped_bottom(next, total, body_height, &row_count);
            self.merged_selected_index = next.selected_index;
            self.merged_scroll_top = next.scroll_top;
            self.merged_scroll_row_offset = next.scroll_row_offset;
            self.merged_auto_follow =
                next_auto_follow_after_scroll(delta, at_bottom, self.merged_paused);
            self.schedule_render(true);
            return;
        }

        let next = scroll_unwrapped(
            self.merged_selected_index,
            self.merged_scroll_top,
            delta,
            total,
            body_height,
        );
        self.merged_selected_index = next.selected_index;
        self.merged_scroll_top = next.scroll_top;
        self.merged_scroll_row_offset = 0;
        self.merged_auto_follow =
            next_auto_follow_after_scroll(delta, next.is_at_bottom, self.merged_paused);
        self.schedule_render(true);
    }

    fn scroll_merged_to_bottom(&mut self, body_height: i64) {
        self.merged_paused = false;
        self.merged_paused_new_count = 0;
        self.merged_auto_follow = true;
        let total = self.get_merged_items().len() as i64;
        self.merged_selected_index = (total - 1).max(0);
        self.merged_scroll_top = (total - body_height).max(0);
        self.merged_scroll_row_offset = 0;
        self.schedule_render(true);
    }

    fn jump_to_merged_error(&mut self, direction: i64, body_height: i64) {
        let items = self.get_merged_items();
        if items.is_empty() {
            return;
        }
        let total = items.len() as i64;
        let idx = self.merged_selected_index;
        for step in 1..=total {
            let candidate = (idx + direction * step).rem_euclid(total);
            let e = self.merged_entry(&items[candidate as usize]);
            if e.level != LogLevel::Error || e.is_marker {
                continue;
            }
            self.merged_auto_follow = false;
            if self.wrap_lines {
                let text_width = self.get_merged_text_width(None);
                let row_count = |i: i64| {
                    wrap_line(
                        &single_line(&self.merged_entry(&items[i as usize]).raw),
                        text_width,
                    )
                    .len() as i64
                };
                let next = center_wrapped_entry(candidate, total, body_height, &row_count);
                self.merged_selected_index = next.selected_index;
                self.merged_scroll_top = next.scroll_top;
                self.merged_scroll_row_offset = next.scroll_row_offset;
            } else {
                self.merged_selected_index = candidate;
                self.merged_scroll_top = (candidate - body_height / 2)
                    .min((total - body_height).max(0))
                    .max(0);
                self.merged_scroll_row_offset = 0;
            }
            self.schedule_render(true);
            return;
        }
        self.toast("No ERROR lines in merged timeline");
    }

    fn get_pane_body_height(&self, pane_idx: usize) -> i64 {
        match self.last_rects.get(pane_idx).copied().flatten() {
            Some(rect) => (rect.height - 2).max(1) as i64,
            None => 10,
        }
    }

    fn get_pane_inner_width(&self, pane_idx: usize) -> i32 {
        match self.last_rects.get(pane_idx).copied().flatten() {
            Some(rect) => (rect.width - 2).max(1),
            None => (term_cols_rows().0 - 2).max(1),
        }
    }

    fn schedule_render(&mut self, immediate: bool) {
        if !self.running {
            return;
        }
        if immediate {
            self.render_immediately = true;
            return;
        }
        if self.render_deadline.is_none() {
            self.render_deadline = Some(Instant::now() + RENDER_INTERVAL);
        }
    }

    fn render_now(&mut self) {
        if !self.running {
            return;
        }
        let (cols, rows) = term_cols_rows();

        let mut out = String::with_capacity(64 * 1024);
        out.push_str(ansi::SYNC_START);
        out.push_str(if self.search_focused {
            ansi::SHOW_CURSOR
        } else {
            ansi::HIDE_CURSOR
        });

        // 1. Top Search & Filter Bar (row 1)
        out.push_str(&self.render_top_bar(cols));

        // 2. Pane Viewport Area (rows 2 .. rows - 1)
        let viewport = Rect {
            x: 1,
            y: 2,
            width: cols,
            height: (rows - 2).max(3),
        };

        if self.merged_mode {
            self.last_rects = vec![Some(viewport)];
            out.push_str(&self.render_merged_pane(viewport));
        } else {
            let rects = compute_pane_rects(
                self.panes.len(),
                viewport,
                self.layout_mode,
                self.zoomed_pane_index,
            );
            self.last_rects = rects.clone();
            for (i, rect) in rects.into_iter().enumerate() {
                if let Some(rect) = rect {
                    out.push_str(&self.render_pane(i, rect));
                }
            }
        }

        // 3. Bottom Keyhint / Toast Bar (row = rows)
        out.push_str(&self.render_bottom_bar(cols, rows));

        // 4. Optional Overlays
        if self.inspector.is_some() {
            out.push_str(&self.render_inspector_modal(cols, rows));
        } else if self.show_help {
            out.push_str(&Self::render_help_modal(cols, rows));
        }

        // Place cursor inside search bar when focused
        if self.search_focused && self.inspector.is_none() && !self.show_help {
            let prefix_len = 11; // " / Filter: "
            let cursor_col = (cols - 2).min(prefix_len + char_len(&self.search_query) + 1);
            out.push_str(&move_to(1, cursor_col));
        }

        out.push_str(ansi::SYNC_END);
        write_stdout(&out);
    }

    fn render_top_bar(&self, cols: i32) -> String {
        use ansi::*;
        let mode_tag = if self.use_regex {
            format!("{BRIGHT_MAGENTA}[RE]{RESET}{BG_DARK}")
        } else {
            format!("{GRAY}[TXT]{RESET}{BG_DARK}")
        };
        let level_tag = match self.min_level {
            MinLevel::Error => format!("{BRIGHT_RED}{BOLD}LVL:ERR"),
            MinLevel::Warn => format!("{BRIGHT_YELLOW}{BOLD}LVL:WARN+"),
            MinLevel::Info | MinLevel::Debug => format!("{BRIGHT_CYAN}LVL:INFO+"),
            MinLevel::All => format!("{GRAY}LVL:ALL"),
        };
        let layout_tag = if self.merged_mode {
            format!("{BRIGHT_MAGENTA}{BOLD}MERGED")
        } else if self.zoomed_pane_index.is_some() {
            format!("{BRIGHT_YELLOW}{BOLD}FULL TAB")
        } else {
            format!("{CYAN}{}", self.layout_mode.as_upper())
        };
        let wrap_tag = if self.wrap_lines {
            format!("{BRIGHT_GREEN}{BOLD}WRAP{RESET}{BG_DARK} ")
        } else {
            String::new()
        };
        let notify_tag = if self.notify_on_error {
            format!("{BRIGHT_YELLOW}{BOLD}NOTIFY{RESET}{BG_DARK} ")
        } else {
            String::new()
        };

        let right_controls = format!(
            " {mode_tag} {level_tag}{RESET}{BG_DARK} {GRAY}|{RESET}{BG_DARK} {notify_tag}{wrap_tag}{layout_tag}{RESET}{BG_DARK} {GRAY}? help{RESET}{BG_DARK} "
        );
        let right_len = visible_length(&right_controls);

        let avail_left = (cols - right_len).max(12);
        let label = if self.search_focused {
            format!("{BRIGHT_CYAN}{BOLD} / Filter: {RESET}{BG_DARK}")
        } else {
            format!("{CYAN} / Filter: {RESET}{BG_DARK}")
        };
        let query_max = (avail_left - 11).max(4);
        let query_text = if self.search_query.is_empty() {
            format!(
                "{GRAY}{}",
                truncate_plain("type / to search all panes…", query_max)
            )
        } else {
            format!(
                "{BRIGHT_WHITE}{}",
                truncate_plain(&self.search_query, query_max)
            )
        };
        let left_part = pad_ansi_right(&format!("{label}{query_text}{RESET}{BG_DARK}"), avail_left);

        format!(
            "{}{BG_DARK}{left_part}{right_controls}{RESET}",
            move_to(1, 1)
        )
    }

    fn level_color(entry: &LogEntry) -> &'static str {
        match entry.level {
            LogLevel::Error => ansi::BRIGHT_RED,
            LogLevel::Warn => ansi::BRIGHT_YELLOW,
            LogLevel::Info => ansi::BRIGHT_CYAN,
            LogLevel::Debug => ansi::GRAY,
            LogLevel::Unknown => ansi::WHITE,
        }
    }

    fn status_badge(
        paused: bool,
        paused_new_count: u64,
        auto_follow: bool,
        status: Option<StreamStatus>,
    ) -> String {
        use ansi::*;
        if paused {
            let extra = if paused_new_count > 0 {
                format!(" +{paused_new_count}")
            } else {
                String::new()
            };
            return format!("{BRIGHT_YELLOW}⏸ PAUSED{extra}{RESET}");
        }
        if !auto_follow {
            return format!("{YELLOW}↕ SCROLL{RESET}");
        }
        match status {
            None | Some(StreamStatus::Live) => format!("{BRIGHT_GREEN}● LIVE{RESET}"),
            Some(StreamStatus::Reconnecting) => format!("{BRIGHT_CYAN}↻ RECONNECT{RESET}"),
            Some(StreamStatus::Connecting) => format!("{CYAN}○ INIT{RESET}"),
            Some(_) => format!("{BRIGHT_RED}✕ STOPPED{RESET}"),
        }
    }

    fn border_row(rect: &Rect, row: i32, border_color: &str, content: &str) -> String {
        format!(
            "{}{border_color}│{}{content}{border_color}│{}",
            move_to(rect.y + 1 + row, rect.x),
            ansi::RESET,
            ansi::RESET
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn bottom_border(
        rect: &Rect,
        inner_w: i32,
        border_color: &str,
        footer_info: &str,
        show_bottom_btn: bool,
        h_scroll: i64,
        show_h_scroll: bool,
    ) -> String {
        use ansi::*;
        let bottom_btn_text = " ↓ Bottom ";
        let bottom_btn_reserve = if show_bottom_btn {
            char_len(bottom_btn_text) + 1
        } else {
            0
        };
        let h_scroll_text = if show_h_scroll {
            format!(" ↔ +{h_scroll} ")
        } else {
            String::new()
        };
        let h_scroll_reserve =
            if show_h_scroll && inner_w - bottom_btn_reserve >= char_len(&h_scroll_text) + 6 {
                char_len(&h_scroll_text) + 1
            } else {
                0
            };
        let footer_trunc = truncate_plain(
            footer_info,
            (inner_w - 2 - bottom_btn_reserve - h_scroll_reserve).max(0),
        );
        let right_dash_count =
            (inner_w - 1 - char_len(&footer_trunc) - bottom_btn_reserve - h_scroll_reserve).max(0)
                as usize;
        let h_scroll_rendered = if h_scroll_reserve > 0 {
            format!("{BRIGHT_YELLOW}{h_scroll_text}{RESET}{border_color}─")
        } else {
            String::new()
        };
        let bottom_btn_rendered = if show_bottom_btn {
            format!("{BG_CYAN}{BLACK}{BOLD}{bottom_btn_text}{RESET}{border_color}─")
        } else {
            String::new()
        };
        format!(
            "{}{border_color}└─{DIM}{footer_trunc}{RESET}{border_color}{}{h_scroll_rendered}{bottom_btn_rendered}┘{RESET}",
            move_to(rect.y + rect.height - 1, rect.x),
            "─".repeat(right_dash_count)
        )
    }

    pub fn render_pane(&mut self, index: usize, rect: Rect) -> String {
        use ansi::*;
        let is_active = index == self.active_pane_index;
        let border_color = if is_active { BRIGHT_CYAN } else { GRAY };
        let inner_w = (rect.width - 2).max(1);
        let body_h = (rect.height - 2).max(1);

        let filtered = self.filtered_indices(index);
        let total_filtered = filtered.len() as i64;
        let wrap_lines = self.wrap_lines;

        // Keep autoFollow pinned to bottom without clobbering a clicked line's selection
        {
            let pane = &mut self.panes[index];
            pane.selected_index = pane.selected_index.min((total_filtered - 1).max(0)).max(0);
            if !wrap_lines {
                if pane.auto_follow && !pane.paused {
                    pane.scroll_top = (total_filtered - body_h as i64).max(0);
                } else {
                    pane.scroll_top = pane
                        .scroll_top
                        .min((total_filtered - body_h as i64).max(0))
                        .max(0);
                }
                pane.scroll_row_offset = 0;
            }
        }

        let mut buf = String::new();
        let pane_count = self.panes.len();
        let is_zoomed = self.zoomed_pane_index == Some(index);

        // --- Top border with Pane Header ---
        {
            let pane = &self.panes[index];
            let status_badge = Self::status_badge(
                pane.paused,
                pane.paused_new_count,
                pane.auto_follow,
                Some(pane.status),
            );
            let err_badge = if pane.error_count > 0 {
                format!(
                    " {BG_RED}{BRIGHT_WHITE}{BOLD} ! {} {RESET}",
                    pane.error_count
                )
            } else {
                String::new()
            };
            let count_badge = if total_filtered > 0 {
                format!(" {GRAY}{}/{total_filtered}{RESET}", pane.selected_index + 1)
            } else {
                format!(" {GRAY}0{RESET}")
            };
            let title_plain = format!("[{}] {}", index + 1, pane.label);
            let title_colored = if is_active {
                format!("{BRIGHT_WHITE}{BOLD}{title_plain}{RESET}")
            } else {
                format!("{WHITE}{title_plain}{RESET}")
            };
            let header_content =
                format!(" {title_colored} {status_badge}{err_badge}{count_badge} ");
            let header_visible_len = visible_length(&header_content);

            let full_btn_plain = if is_zoomed { " Esc: Split " } else { " Full " };
            let copy_btn_plain = " Copy ";
            let show_full_btn = pane_count > 1
                && (is_zoomed || is_active)
                && header_visible_len + char_len(full_btn_plain) + 2 <= inner_w;
            let full_btn_reserve = if show_full_btn {
                char_len(full_btn_plain) + 1
            } else {
                0
            };
            let show_copy_btn = (is_zoomed || is_active)
                && header_visible_len + full_btn_reserve + char_len(copy_btn_plain) + 2 <= inner_w;
            let copy_btn_reserve = if show_copy_btn {
                char_len(copy_btn_plain) + 1
            } else {
                0
            };
            let copy_btn_rendered = if show_copy_btn {
                format!("{BG_DARK_ACTIVE}{BRIGHT_GREEN}{copy_btn_plain}{RESET}{border_color}─")
            } else {
                String::new()
            };
            let full_btn_rendered = match (show_full_btn, is_zoomed) {
                (false, _) => String::new(),
                (true, true) => {
                    format!("{BG_YELLOW}{BLACK}{BOLD}{full_btn_plain}{RESET}{border_color}─")
                }
                (true, false) => {
                    format!("{BG_DARK_ACTIVE}{BRIGHT_CYAN}{full_btn_plain}{RESET}{border_color}─")
                }
            };
            let total_btn_reserve = copy_btn_reserve + full_btn_reserve;

            let top_bar = if header_visible_len + total_btn_reserve <= inner_w {
                format!(
                    "{border_color}┌{RESET}{header_content}{border_color}{}{copy_btn_rendered}{full_btn_rendered}┐{RESET}",
                    "─".repeat((inner_w - header_visible_len - total_btn_reserve) as usize)
                )
            } else {
                let compact = truncate_plain(&format!(" {title_plain} "), inner_w);
                format!(
                    "{border_color}┌{BOLD}{compact}{RESET}{border_color}{}┐{RESET}",
                    "─".repeat((inner_w - char_len(&compact)).max(0) as usize)
                )
            };
            buf.push_str(&move_to(rect.y, rect.x));
            buf.push_str(&top_bar);
        }

        // --- Body rows ---
        let mut row_entry_indices: Vec<Option<usize>> = Vec::new();
        let mut row_texts: Vec<String> = Vec::new();
        let blank = " ".repeat(inner_w as usize);

        if total_filtered == 0 {
            let pane = &self.panes[index];
            for row in 0..body_h {
                let line_content = if row == 0 {
                    let empty_msg = match (&pane.status, &pane.status_message) {
                        (StreamStatus::Reconnecting, Some(msg)) => format!("Reconnecting… ({msg})"),
                        _ if pane.entries.is_empty() => {
                            format!("Waiting for logs from {}…", pane.subtitle)
                        }
                        _ => format!("No lines matching filter ({} total)", pane.entries.len()),
                    };
                    format!("{DIM}{}{RESET}", fit_plain(&empty_msg, inner_w))
                } else {
                    blank.clone()
                };
                buf.push_str(&Self::border_row(&rect, row, border_color, &line_content));
            }
        } else if wrap_lines {
            let visual_rows = self.build_wrapped_window(index, &filtered, body_h as i64, inner_w);
            let pane = &self.panes[index];
            for row in 0..body_h {
                let line_content = match visual_rows.get(row as usize) {
                    Some(v_row) => {
                        row_entry_indices.push(Some(v_row.entry_idx as usize));
                        row_texts.push(format!("{}{}", v_row.text, v_row.suffix));
                        let is_selected = is_active && v_row.entry_idx == pane.selected_index;
                        let sel_cols = get_row_selection_columns(
                            self.char_selection.as_ref(),
                            index,
                            row,
                            inner_w,
                        );
                        self.format_styled_segment(
                            &pane.entries[filtered[v_row.entry_idx as usize]],
                            &v_row.text,
                            &v_row.suffix,
                            inner_w,
                            is_selected,
                            false,
                            sel_cols,
                        )
                    }
                    None => {
                        row_entry_indices.push(None);
                        row_texts.push(String::new());
                        blank.clone()
                    }
                };
                buf.push_str(&Self::border_row(&rect, row, border_color, &line_content));
            }
        } else {
            let pane = &self.panes[index];
            for row in 0..body_h {
                let entry_idx = pane.scroll_top + row as i64;
                let line_content = if entry_idx < total_filtered {
                    row_entry_indices.push(Some(entry_idx as usize));
                    let entry = &pane.entries[filtered[entry_idx as usize]];
                    let is_selected = is_active && entry_idx == pane.selected_index;
                    let sel_cols = get_row_selection_columns(
                        self.char_selection.as_ref(),
                        index,
                        row,
                        inner_w,
                    );
                    let (styled, plain) = self.format_unwrapped_row(
                        entry,
                        inner_w,
                        is_selected,
                        pane.scroll_left,
                        sel_cols,
                    );
                    row_texts.push(plain);
                    styled
                } else {
                    row_entry_indices.push(None);
                    row_texts.push(String::new());
                    blank.clone()
                };
                buf.push_str(&Self::border_row(&rect, row, border_color, &line_content));
            }
        }

        // --- Bottom border with source path / status message + horizontal offset + clickable "↓ Bottom" action ---
        {
            let pane = &self.panes[index];
            let footer_info = match (&pane.status, &pane.status_message) {
                (StreamStatus::Reconnecting, Some(msg)) => format!(" ↻ {msg} "),
                _ => format!(" {} ", pane.subtitle),
            };
            buf.push_str(&Self::bottom_border(
                &rect,
                inner_w,
                border_color,
                &footer_info,
                (!pane.auto_follow || pane.paused) && inner_w >= 16,
                pane.scroll_left,
                !wrap_lines && pane.scroll_left > 0,
            ));
        }

        let pane = &mut self.panes[index];
        pane.rendered_row_entry_indices = row_entry_indices;
        pane.rendered_row_texts = row_texts;
        buf
    }

    fn build_wrapped_window(
        &mut self,
        pane_idx: usize,
        filtered: &[usize],
        body_h: i64,
        width: i32,
    ) -> Vec<VisualRow> {
        let total = filtered.len() as i64;
        if total == 0 {
            return Vec::new();
        }

        let row_cache: RefCell<HashMap<i64, Rc<Vec<VisualRow>>>> = RefCell::new(HashMap::new());
        let next = {
            let pane = &self.panes[pane_idx];
            let get_rows = |idx: i64| -> Rc<Vec<VisualRow>> {
                if let Some(rows) = row_cache.borrow().get(&idx) {
                    return rows.clone();
                }
                let rows = Rc::new(wrapped_entry_rows(
                    &pane.entries[filtered[idx as usize]],
                    idx,
                    width,
                ));
                row_cache.borrow_mut().insert(idx, rows.clone());
                rows
            };
            let row_count = |idx: i64| get_rows(idx).len() as i64;

            // Pin bottom of last entry when auto-following
            let next = if pane.auto_follow && !pane.paused {
                let top = compute_wrapped_bottom_top_pos(total, body_h, &row_count);
                WrappedScrollState {
                    selected_index: pane.selected_index,
                    scroll_top: top.entry_idx,
                    scroll_row_offset: top.row_offset,
                }
            } else {
                ensure_selected_visible_in_wrapped_window(
                    WrappedScrollState {
                        selected_index: pane.selected_index,
                        scroll_top: pane.scroll_top,
                        scroll_row_offset: pane.scroll_row_offset,
                    },
                    total,
                    body_h,
                    &row_count,
                )
            };

            let mut out: Vec<VisualRow> = Vec::new();
            let mut idx = next.scroll_top;
            while idx < total && (out.len() as i64) < body_h {
                let entry_rows = get_rows(idx);
                let start_row = if idx == next.scroll_top {
                    next.scroll_row_offset
                } else {
                    0
                };
                for r in entry_rows.iter().skip(start_row as usize) {
                    if out.len() as i64 >= body_h {
                        break;
                    }
                    out.push(r.clone());
                }
                idx += 1;
            }
            (next, out)
        };

        let (state, out) = next;
        let pane = &mut self.panes[pane_idx];
        pane.selected_index = state.selected_index;
        pane.scroll_top = state.scroll_top;
        pane.scroll_row_offset = state.scroll_row_offset;
        out
    }

    fn format_unwrapped_row(
        &self,
        entry: &LogEntry,
        width: i32,
        is_selected: bool,
        scroll_left: i64,
        sel_cols: Option<(i32, i32)>,
    ) -> (String, String) {
        let suffix = stack_suffix(entry);
        let raw_single = single_line(&entry.raw);

        if scroll_left <= 0 {
            let avail_for_main = (width - char_len(&suffix)).max(1);
            let truncated_main = truncate_plain(&raw_single, avail_for_main);
            let styled = self.format_styled_segment(
                entry,
                &truncated_main,
                &suffix,
                width,
                is_selected,
                false,
                sel_cols,
            );
            return (styled, format!("{truncated_main}{suffix}"));
        }

        let combined = format!("{raw_single}{suffix}");
        let combined_len = char_len(&combined);
        let has_left_overflow = combined_len > 0;
        let content_width = (width - i32::from(has_left_overflow)).max(1);
        let sliced = if scroll_left < combined_len as i64 {
            char_slice(&combined, scroll_left as i32, combined_len)
        } else {
            String::new()
        };
        let truncated = truncate_plain(&sliced, content_width);
        let plain = format!("{}{truncated}", if has_left_overflow { "◀" } else { "" });
        let styled = self.format_styled_segment(
            entry,
            &truncated,
            "",
            width,
            is_selected,
            has_left_overflow,
            sel_cols,
        );
        (styled, plain)
    }

    #[allow(clippy::too_many_arguments)]
    fn format_styled_segment(
        &self,
        entry: &LogEntry,
        main_text: &str,
        suffix_text: &str,
        width: i32,
        is_selected: bool,
        show_left_arrow: bool,
        sel_cols: Option<(i32, i32)>,
    ) -> String {
        use ansi::*;
        let left_prefix_len = i32::from(show_left_arrow);
        let pad_len =
            (width - left_prefix_len - char_len(main_text) - char_len(suffix_text)).max(0) as usize;
        let base_bg = if is_selected { BG_DARK_ACTIVE } else { "" };

        if entry.is_marker {
            let marker_text = fit_plain(main_text, (width - left_prefix_len).max(1));
            let arrow = if show_left_arrow {
                format!("{base_bg}{DIM}{CYAN}◀")
            } else {
                String::new()
            };
            return format!("{arrow}{base_bg}{BRIGHT_MAGENTA}{BOLD}{marker_text}{RESET}");
        }

        let level_color = Self::level_color(entry);

        // When a character-level selection overlaps this row, render the exact selected slice in inverse cyan
        if let Some((sel_lo, sel_hi)) = sel_cols {
            let full_plain = fit_plain(
                &format!(
                    "{}{main_text}{suffix_text}",
                    if show_left_arrow { "◀" } else { "" }
                ),
                width,
            );
            let lo = sel_lo.clamp(0, width);
            let hi = (sel_hi + 1).min(width).max(lo);
            let before = char_slice(&full_plain, 0, lo);
            let selected = char_slice(&full_plain, lo, hi);
            let after = char_slice(&full_plain, hi, char_len(&full_plain));
            return format!(
                "{base_bg}{level_color}{before}{BG_CYAN}{BLACK}{BOLD}{selected}{RESET}{base_bg}{level_color}{after}{RESET}"
            );
        }

        let left_arrow = if show_left_arrow {
            format!("{base_bg}{DIM}{CYAN}◀")
        } else {
            String::new()
        };
        let rendered_main = if !self.search_query.is_empty() && !main_text.is_empty() {
            highlight_matches(
                main_text,
                &self.search_query,
                self.use_regex,
                &format!("{base_bg}{level_color}"),
            )
        } else {
            format!("{base_bg}{level_color}{main_text}")
        };
        let rendered_suffix = if suffix_text.is_empty() {
            String::new()
        } else {
            format!("{base_bg}{DIM}{MAGENTA}{suffix_text}")
        };
        format!(
            "{left_arrow}{rendered_main}{rendered_suffix}{base_bg}{}{RESET}",
            " ".repeat(pad_len)
        )
    }

    pub fn render_merged_pane(&mut self, rect: Rect) -> String {
        use ansi::*;
        let border_color = BRIGHT_MAGENTA;
        let inner_w = (rect.width - 2).max(1);
        let body_h = (rect.height - 2).max(1);

        let items = self.get_merged_items();
        let total = items.len() as i64;

        if self.merged_auto_follow && !self.merged_paused {
            if !self.wrap_lines {
                self.merged_scroll_top = (total - body_h as i64).max(0);
                self.merged_scroll_row_offset = 0;
            }
            self.merged_selected_index = (total - 1).max(0);
        } else {
            self.merged_selected_index = self.merged_selected_index.min((total - 1).max(0)).max(0);
            if !self.wrap_lines {
                self.merged_scroll_top = self
                    .merged_scroll_top
                    .min((total - body_h as i64).max(0))
                    .max(0);
                self.merged_scroll_row_offset = 0;
            }
        }

        let mut buf = String::new();

        let status_badge = Self::status_badge(
            self.merged_paused,
            self.merged_paused_new_count,
            self.merged_auto_follow,
            None,
        );
        let total_errors: u64 = self.panes.iter().map(|p| p.error_count).sum();
        let err_badge = if total_errors > 0 {
            format!(" {BG_RED}{BRIGHT_WHITE}{BOLD} ! {total_errors} {RESET}")
        } else {
            String::new()
        };
        let count_badge = if total > 0 {
            format!(" {GRAY}{}/{total}{RESET}", self.merged_selected_index + 1)
        } else {
            format!(" {GRAY}0{RESET}")
        };
        let title = format!(
            "{BRIGHT_WHITE}{BOLD}Merged Timeline ({} sources){RESET}",
            self.panes.len()
        );
        let header_content = format!(" {title} {status_badge}{err_badge}{count_badge} ");
        let header_visible_len = visible_length(&header_content);

        let top_bar = if header_visible_len <= inner_w {
            format!(
                "{border_color}┌{RESET}{header_content}{border_color}{}┐{RESET}",
                "─".repeat((inner_w - header_visible_len) as usize)
            )
        } else {
            format!(
                "{border_color}┌{BOLD}{}{RESET}{border_color}{}┐{RESET}",
                truncate_plain(" Merged Timeline ", inner_w),
                "─".repeat((inner_w - inner_w.min(17)).max(0) as usize)
            )
        };
        buf.push_str(&move_to(rect.y, rect.x));
        buf.push_str(&top_bar);

        let mut rendered_indices: Vec<i64> = Vec::new();
        let blank = " ".repeat(inner_w as usize);

        if total == 0 {
            for row in 0..body_h {
                let content = if row == 0 {
                    format!(
                        "{DIM}{}{RESET}",
                        fit_plain("Waiting for logs across all sources…", inner_w)
                    )
                } else {
                    blank.clone()
                };
                buf.push_str(&Self::border_row(&rect, row, border_color, &content));
            }
        } else {
            // Build visual rows (supporting both wrapped and unwrapped modes): (item index, text, suffix, show prefix)
            let mut visual_rows: Vec<(i64, String, String, bool)> = Vec::new();
            let max_label_len = self.max_label_len();
            let prefix_width = max_label_len + 3; // "[label] "

            if self.wrap_lines {
                let text_width = self.get_merged_text_width(Some(inner_w));
                let build_item_rows = |idx: i64| -> Vec<(i64, String, String, bool)> {
                    let entry = self.merged_entry(&items[idx as usize]);
                    let suffix = stack_suffix(entry);
                    let wrapped = wrap_line(&single_line(&entry.raw), text_width);
                    let n = wrapped.len();
                    wrapped
                        .into_iter()
                        .enumerate()
                        .map(|(wi, text)| {
                            (
                                idx,
                                text,
                                if wi == n - 1 {
                                    suffix.clone()
                                } else {
                                    String::new()
                                },
                                wi == 0,
                            )
                        })
                        .collect()
                };
                let row_count = |idx: i64| {
                    wrap_line(
                        &single_line(&self.merged_entry(&items[idx as usize]).raw),
                        text_width,
                    )
                    .len() as i64
                };

                let next = if self.merged_auto_follow && !self.merged_paused {
                    let top = compute_wrapped_bottom_top_pos(total, body_h as i64, &row_count);
                    WrappedScrollState {
                        selected_index: total - 1,
                        scroll_top: top.entry_idx,
                        scroll_row_offset: top.row_offset,
                    }
                } else {
                    ensure_selected_visible_in_wrapped_window(
                        WrappedScrollState {
                            selected_index: self.merged_selected_index,
                            scroll_top: self.merged_scroll_top,
                            scroll_row_offset: self.merged_scroll_row_offset,
                        },
                        total,
                        body_h as i64,
                        &row_count,
                    )
                };

                let mut idx = next.scroll_top;
                while idx < total && (visual_rows.len() as i32) < body_h {
                    let item_rows = build_item_rows(idx);
                    let start_row = if idx == next.scroll_top {
                        next.scroll_row_offset
                    } else {
                        0
                    };
                    for r in item_rows.into_iter().skip(start_row as usize) {
                        if visual_rows.len() as i32 >= body_h {
                            break;
                        }
                        visual_rows.push(r);
                    }
                    idx += 1;
                }
                self.merged_selected_index = next.selected_index;
                self.merged_scroll_top = next.scroll_top;
                self.merged_scroll_row_offset = next.scroll_row_offset;
            } else {
                for row in 0..body_h as i64 {
                    let idx = self.merged_scroll_top + row;
                    if idx >= total {
                        break;
                    }
                    let entry = self.merged_entry(&items[idx as usize]);
                    visual_rows.push((idx, single_line(&entry.raw), stack_suffix(entry), true));
                }
            }

            for row in 0..body_h {
                let content = match visual_rows.get(row as usize) {
                    None => blank.clone(),
                    Some((item_idx, text, suffix, show_prefix)) => {
                        rendered_indices.push(*item_idx);
                        let item = &items[*item_idx as usize];
                        let entry = self.merged_entry(item);
                        let is_selected = *item_idx == self.merged_selected_index;
                        let base_bg = if is_selected { BG_DARK_ACTIVE } else { "" };

                        if entry.is_marker {
                            format!(
                                "{base_bg}{BRIGHT_MAGENTA}{BOLD}{}{RESET}",
                                fit_plain(text, inner_w)
                            )
                        } else {
                            let pane_label = &self.panes[item.pane_idx].label;
                            let source_color = SOURCE_COLORS[item.pane_idx % SOURCE_COLORS.len()];
                            let label_padded = fit_plain(pane_label, max_label_len);
                            let prefix_styled = if *show_prefix {
                                format!("{base_bg}{source_color}[{label_padded}]{RESET}{base_bg} ")
                            } else {
                                format!("{base_bg}{}", " ".repeat(prefix_width as usize))
                            };

                            let avail_w = (inner_w - prefix_width).max(1);
                            let segment = if !self.wrap_lines && self.merged_scroll_left > 0 {
                                let combined = format!("{text}{suffix}");
                                let combined_len = char_len(&combined);
                                let content_w = (avail_w - 1).max(1);
                                let sliced = if self.merged_scroll_left < combined_len as i64 {
                                    char_slice(
                                        &combined,
                                        self.merged_scroll_left as i32,
                                        combined_len,
                                    )
                                } else {
                                    String::new()
                                };
                                self.format_styled_segment(
                                    entry,
                                    &truncate_plain(&sliced, content_w),
                                    "",
                                    avail_w,
                                    is_selected,
                                    true,
                                    None,
                                )
                            } else {
                                let main_trunc =
                                    truncate_plain(text, (avail_w - char_len(suffix)).max(1));
                                self.format_styled_segment(
                                    entry,
                                    &main_trunc,
                                    suffix,
                                    avail_w,
                                    is_selected,
                                    false,
                                    None,
                                )
                            };
                            format!("{prefix_styled}{segment}")
                        }
                    }
                };
                buf.push_str(&Self::border_row(&rect, row, border_color, &content));
            }
        }
        self.merged_rendered_row_indices = rendered_indices;

        buf.push_str(&Self::bottom_border(
            &rect,
            inner_w,
            border_color,
            " Press M or Esc to return to split panes ",
            (!self.merged_auto_follow || self.merged_paused) && inner_w >= 16,
            self.merged_scroll_left,
            !self.wrap_lines && self.merged_scroll_left > 0,
        ));
        buf
    }

    fn render_bottom_bar(&self, cols: i32, rows: i32) -> String {
        use ansi::*;
        if let Some(toast) = &self.toast_message {
            let msg = format!(" ✓ {toast} ");
            return format!(
                "{}{BG_CYAN}{BLACK}{BOLD}{}{RESET}",
                move_to(rows, 1),
                fit_plain(&msg, cols)
            );
        }

        let hints = if self.search_focused {
            " [SEARCH] Type to filter (!term excludes)  |  Ctrl+R: regex  |  Ctrl+U: clear  |  Enter/Esc: done"
        } else if self.inspector.is_some() {
            " [ENTRY VIEW] ← or Esc: back to logs  |  ↑↓/j/k:scroll  PgUp/PgDn  g/G:top/bottom  y:copy"
        } else if self.zoomed_pane_index.is_some() {
            " [FULL TAB] Esc or f: back to split  |  /:search  ↑↓←→:scroll  W:wrap  b:bottom  Space:pause  m:mark  s:export  Enter:inspect  ?:help  q:quit"
        } else {
            " /:search(!excl)  f:full-tab  ↑↓←→:scroll  W:wrap  b/B:bottom  Space:pause  m:mark  c/C:clear  M:merge  s/S:export  o:notify  ?:help  q:quit"
        };
        format!(
            "{}{BG_DARK}{GRAY}{}{RESET}",
            move_to(rows, 1),
            fit_plain(hints, cols)
        )
    }

    fn inspector_line_color(
        level: LogLevel,
        row: i32,
        scroll_top: i64,
        text: &str,
    ) -> &'static str {
        let trimmed = text.trim_start();
        if level == LogLevel::Error && row == 0 && scroll_top == 0 {
            ansi::BRIGHT_RED
        } else if trimmed.starts_with('#') || trimmed.starts_with("at ") {
            ansi::YELLOW
        } else {
            ansi::WHITE
        }
    }

    fn render_inspector_modal(&mut self, cols: i32, rows: i32) -> String {
        use ansi::*;
        let Some(full_view) = self.inspector.as_ref().map(|i| i.full_view) else {
            return String::new();
        };
        let m = Self::get_inspector_metrics(cols, rows, full_view);
        self.sync_inspector_lines(m.inner_w);
        let insp = self.inspector.as_mut().expect("inspector open");

        let total = insp.lines.len() as i64;
        let max_scroll = (total - m.body_h as i64).max(0);
        insp.scroll_top = insp.scroll_top.clamp(0, max_scroll);
        let insp = &*insp;
        let level = insp.entry.level;
        let level_upper = level.as_str().to_uppercase();
        let line_at = |r: i32| -> &str {
            let idx = insp.scroll_top + r as i64;
            if idx < total {
                &insp.lines[idx as usize]
            } else {
                ""
            }
        };

        let mut out = String::new();

        if full_view {
            let border_color = BRIGHT_CYAN;
            let pane_inner_w = (m.modal_w - 2).max(1);
            let extra_tag = if insp.entry.continuation.is_empty() {
                String::new()
            } else {
                format!(" (+{} lines)", insp.entry.continuation.len())
            };
            let title_plain = format!(" {} [{level_upper}]{extra_tag} ", insp.pane_label);
            let back_btn_plain = " ← Esc: Back ";
            let show_back_btn =
                char_len(&title_plain) + char_len(back_btn_plain) + 2 <= pane_inner_w;
            let back_btn_reserve = if show_back_btn {
                char_len(back_btn_plain) + 1
            } else {
                0
            };
            let title_trunc =
                truncate_plain(&title_plain, (pane_inner_w - back_btn_reserve).max(1));
            let back_btn_rendered = if show_back_btn {
                format!("{BG_YELLOW}{BLACK}{BOLD}{back_btn_plain}{RESET}{border_color}─")
            } else {
                String::new()
            };
            out.push_str(&format!(
                "{}{border_color}┌{BOLD}{BRIGHT_WHITE}{title_trunc}{RESET}{border_color}{}{back_btn_rendered}┐{RESET}",
                move_to(m.start_y, m.start_x),
                "─".repeat((pane_inner_w - char_len(&title_trunc) - back_btn_reserve).max(0) as usize)
            ));

            for r in 0..m.body_h {
                let text = line_at(r);
                let color = Self::inspector_line_color(level, r, insp.scroll_top, text);
                out.push_str(&format!(
                    "{}{border_color}│ {color}{}{RESET}{border_color} │{RESET}",
                    move_to(m.start_y + 1 + r, m.start_x),
                    fit_plain(text, m.inner_w)
                ));
            }

            let start_line = if total > 0 { insp.scroll_top + 1 } else { 0 };
            let end_line = total.min(insp.scroll_top + m.body_h as i64);
            let pos_info = format!(
                " Lines {start_line}-{end_line} of {total}  |  ↑↓:scroll  y:copy  ←/Esc:back "
            );
            let pos_trunc = truncate_plain(&pos_info, (pane_inner_w - 1).max(0));
            out.push_str(&format!(
                "{}{border_color}└─{GRAY}{pos_trunc}{RESET}{border_color}{}┘{RESET}",
                move_to(m.start_y + m.modal_h - 1, m.start_x),
                "─".repeat((pane_inner_w - 1 - char_len(&pos_trunc)).max(0) as usize)
            ));
            return out;
        }

        let title = format!(
            " Inspect Entry #{} ({}) [{level_upper}] ",
            insp.entry.id, insp.pane_label
        );
        let title_trunc = truncate_plain(&title, m.modal_w - 4);
        out.push_str(&format!(
            "{}{BG_BLACK}{BRIGHT_CYAN}╔═{BOLD}{title_trunc}{RESET}{BG_BLACK}{BRIGHT_CYAN}{}╗{RESET}",
            move_to(m.start_y, m.start_x),
            "═".repeat((m.modal_w - 3 - char_len(&title_trunc)).max(0) as usize)
        ));

        for r in 0..m.body_h {
            let text = line_at(r);
            let color = Self::inspector_line_color(level, r, insp.scroll_top, text);
            out.push_str(&format!(
                "{}{BG_BLACK}{BRIGHT_CYAN}║ {color}{}{BRIGHT_CYAN} ║{RESET}",
                move_to(m.start_y + 1 + r, m.start_x),
                fit_plain(text, m.inner_w)
            ));
        }

        let pos_info = format!(
            " Lines {}-{} of {total}  |  ↑↓:scroll  y:copy  ←/Esc:close ",
            insp.scroll_top + 1,
            total.min(insp.scroll_top + m.body_h as i64)
        );
        out.push_str(&format!(
            "{}{BG_BLACK}{BRIGHT_CYAN}╟{}╢{RESET}",
            move_to(m.start_y + m.modal_h - 2, m.start_x),
            "─".repeat((m.modal_w - 2).max(0) as usize)
        ));
        out.push_str(&format!(
            "{}{BG_BLACK}{BRIGHT_CYAN}╚{GRAY}{}{BRIGHT_CYAN}╝{RESET}",
            move_to(m.start_y + m.modal_h - 1, m.start_x),
            fit_plain(&pos_info, m.modal_w - 2)
        ));
        out
    }

    fn render_help_modal(cols: i32, rows: i32) -> String {
        use ansi::*;
        const HELP_LINES: &[&str] = &[
            "Navigation & Panes",
            "  Tab / Shift+Tab / 1-9    Switch active pane (or click with mouse)",
            "  ↑/↓ or j/k / MouseWheel  Scroll vertically inside pane",
            "  ←/→ (Shift: fast) / 0    Scroll sideways (in WRAP: → expands stacktrace, ←/Esc returns)",
            "  W (Shift+W)              Toggle multi-line text wrapping ON / OFF",
            "  PgUp / PgDn              Scroll full page",
            "  g / b (or G, End)        Jump to top / scroll to bottom (resumes tail)",
            "  B (Shift+B)              Scroll ALL panes to bottom (resumes all)",
            "  f / z                    Full-tab active session (Esc returns to split)",
            "  l                        Cycle layout (Vertical / Horizontal / Grid)",
            "  M (Shift+M)              Toggle Merged chronological timeline view",
            "",
            "Search & Filtering (applies across ALL panes)",
            "  /                        Focus search bar (use !term to exclude)",
            "  Ctrl+R                   Toggle Regex vs plain-text search",
            "  e / w / i / a            Filter: Errors / Warn+ / Info+ / All",
            "  Esc                      Clear filters, exit zoom, or exit merge",
            "",
            "Debugging, Markers & Export",
            "  Space or p / P           Pause active pane / Pause ALL panes",
            "  m                        Insert timestamped request MARK across panes",
            "  c / C                    Clear active pane / Clear ALL buffers",
            "  n / N (or ] / [)         Jump to next / previous ERROR line",
            "  x                        Reset error counter badge on active pane",
            "  o                        Toggle macOS desktop alerts on new ERRORs",
            "  s / S                    Export filtered active pane / ALL panes",
            "  Enter / Cmd+C / y        Inspect full entry / Copy selected (or bottom) line",
            "  q / Ctrl+C               Quit tail-logs",
        ];

        let modal_w = (cols - 4).min(76);
        let modal_h = (rows - 2).min(HELP_LINES.len() as i32 + 4);
        let start_x = ((cols - modal_w) / 2 + 1).max(1);
        let start_y = ((rows - modal_h) / 2 + 1).max(1);
        let inner_w = modal_w - 4;

        let mut out = String::new();
        let title = " tail-logs Keyboard Shortcuts ";
        out.push_str(&format!(
            "{}{BG_BLACK}{BRIGHT_CYAN}╔═{BOLD}{title}{RESET}{BG_BLACK}{BRIGHT_CYAN}{}╗{RESET}",
            move_to(start_y, start_x),
            "═".repeat((modal_w - 3 - char_len(title)).max(0) as usize)
        ));

        let body_h = modal_h - 3;
        for i in 0..body_h.max(0) {
            let line = HELP_LINES.get(i as usize).copied().unwrap_or("");
            let is_header = !line.is_empty() && !line.starts_with(' ');
            let style = if is_header {
                format!("{BRIGHT_YELLOW}{BOLD}")
            } else {
                WHITE.to_string()
            };
            out.push_str(&format!(
                "{}{BG_BLACK}{BRIGHT_CYAN}║ {style}{}{RESET}{BG_BLACK}{BRIGHT_CYAN} ║{RESET}",
                move_to(start_y + 1 + i, start_x),
                fit_plain(line, inner_w)
            ));
        }

        let footer = " Press Esc, ?, or Enter to close ";
        out.push_str(&format!(
            "{}{BG_BLACK}{BRIGHT_CYAN}╚{GRAY}{}{BRIGHT_CYAN}╝{RESET}",
            move_to(start_y + modal_h - 1, start_x),
            fit_plain(footer, modal_w - 2)
        ));
        out
    }
}

fn write_stdout(s: &str) {
    let mut stdout = std::io::stdout().lock();
    let _ = stdout.write_all(s.as_bytes());
    let _ = stdout.flush();
}

async fn sleep_until_opt(deadline: Option<Instant>) {
    match deadline {
        Some(d) => tokio::time::sleep_until(d).await,
        None => std::future::pending::<()>().await,
    }
}

enum AppSignal {
    #[cfg_attr(not(unix), allow(dead_code))]
    Resize,
    Quit,
}

fn spawn_signal_listener() -> mpsc::UnboundedReceiver<AppSignal> {
    let (tx, rx) = mpsc::unbounded_channel();

    #[cfg(unix)]
    tokio::spawn(async move {
        use tokio::signal::unix::{SignalKind, signal};
        let (Ok(mut winch), Ok(mut term), Ok(mut int)) = (
            signal(SignalKind::window_change()),
            signal(SignalKind::terminate()),
            signal(SignalKind::interrupt()),
        ) else {
            return;
        };
        loop {
            let sig = tokio::select! {
                _ = winch.recv() => AppSignal::Resize,
                _ = term.recv() => AppSignal::Quit,
                _ = int.recv() => AppSignal::Quit,
            };
            if tx.send(sig).is_err() {
                break;
            }
        }
    });

    #[cfg(not(unix))]
    tokio::spawn(async move {
        while tokio::signal::ctrl_c().await.is_ok() {
            if tx.send(AppSignal::Quit).is_err() {
                break;
            }
        }
    });

    rx
}

#[cfg(test)]
mod tests {
    use super::*;

    fn make_entry(id: i64, level: LogLevel, received_at: i64) -> LogEntry {
        LogEntry {
            id,
            raw: format!("[{}] log line {id}", level.as_str()),
            continuation: Vec::new(),
            level,
            timestamp: None,
            received_at,
            is_marker: false,
        }
    }

    fn info(id: i64) -> LogEntry {
        make_entry(id, LogLevel::Info, 1000 + id)
    }

    fn app_with(paths: &[&str]) -> TailLogsApp {
        let sources: Vec<LogSourceConfig> =
            paths.iter().map(|p| LogSourceConfig::file(p)).collect();
        let mut app =
            TailLogsApp::with_prefs(sources.clone(), std::env::temp_dir(), UserPrefs::default());
        app.panes = sources
            .into_iter()
            .map(|s| app.create_pane_state(s))
            .collect();
        app
    }

    const RECT: Rect = Rect {
        x: 1,
        y: 2,
        width: 80,
        height: 12,
    }; // bodyH = 10

    #[test]
    fn wrapped_row_count_matches_wrapped_rows() {
        let mut entry = info(1);
        for (raw, cont) in [
            ("short", 0),
            ("x".repeat(25).as_str(), 0),
            ("a\tb".repeat(9).as_str(), 3),
            ("y".repeat(20).as_str(), 2),
        ] {
            entry.raw = raw.to_string();
            entry.continuation = vec!["  at foo".to_string(); cont];
            for width in [1, 5, 10, 20, 40] {
                assert_eq!(
                    wrapped_row_count(&entry, width),
                    wrapped_entry_rows(&entry, 0, width).len() as i64,
                    "raw={raw:?} cont={cont} width={width}"
                );
            }
        }
    }

    #[test]
    fn keeps_pane_scroll_stable_when_new_logs_arrive_after_scrolling_away() {
        let mut app = app_with(&["app.log"]);
        for i in 0..40 {
            app.handle_entry(0, info(i), false);
        }
        app.render_pane(0, RECT);
        assert!(app.panes[0].auto_follow);
        assert_eq!(app.panes[0].scroll_top, 30);
        assert_eq!(app.panes[0].selected_index, 39);

        // Scroll up away from bottom
        app.scroll_pane(0, -15, 10);
        assert!(!app.panes[0].auto_follow);
        let saved = (app.panes[0].scroll_top, app.panes[0].selected_index);

        // Adding new logs must not change scrollTop or selectedIndex
        for i in 40..55 {
            app.handle_entry(0, info(i), false);
        }
        app.render_pane(0, RECT);
        assert_eq!(
            (app.panes[0].scroll_top, app.panes[0].selected_index),
            saved
        );

        // Scrolling down to a non-bottom position must disable autoFollow so new logs do not jump scroll.
        app.panes[0].auto_follow = true;
        app.panes[0].selected_index = 10;
        app.scroll_pane(0, 1, 10);
        assert!(!app.panes[0].auto_follow);
        assert_eq!(app.panes[0].scroll_top, 11);
        assert_eq!(app.panes[0].selected_index, 11);

        app.handle_entry(0, info(55), false);
        app.render_pane(0, RECT);
        assert_eq!(app.panes[0].scroll_top, 11);
        assert_eq!(app.panes[0].selected_index, 11);
    }

    #[test]
    fn preserves_filtered_pane_scroll_when_ring_buffer_evicts_non_matching_logs() {
        let mut app = app_with(&["app.log"]);
        app.min_level = MinLevel::Error;
        for i in 0..4900 {
            app.panes[0]
                .entries
                .push_back(make_entry(i, LogLevel::Info, 1000 + i));
        }
        for i in 4900..5000 {
            app.panes[0]
                .entries
                .push_back(make_entry(i, LogLevel::Error, 1000 + i));
        }
        app.panes[0].selected_index = 99;
        app.render_pane(0, RECT);

        app.scroll_pane(0, -50, 10);
        assert!(!app.panes[0].auto_follow);
        let top_before = app.get_filtered_entries(0)[app.panes[0].scroll_top as usize].id;

        for i in 5000..5020 {
            app.handle_entry(0, make_entry(i, LogLevel::Info, 1000 + i), false);
        }
        app.render_pane(0, RECT);
        let top_after = app.get_filtered_entries(0)[app.panes[0].scroll_top as usize].id;
        assert_eq!(top_after, top_before);
    }

    #[test]
    fn preserves_merged_timeline_scroll_when_ring_buffer_evicts_old_entries() {
        let mut app = app_with(&["a.log", "b.log"]);
        app.merged_mode = true;
        for i in 0..5000 {
            app.panes[0]
                .entries
                .push_back(make_entry(i, LogLevel::Info, 1000 + i * 2));
        }
        for i in 0..50 {
            app.panes[1]
                .entries
                .push_back(make_entry(10000 + i, LogLevel::Info, 1000 + i * 2 + 1));
        }
        app.render_merged_pane(RECT);

        app.scroll_merged(-500, 10);
        assert!(!app.merged_auto_follow);
        let items = app.get_merged_items();
        let top_before = app.merged_entry(&items[app.merged_scroll_top as usize]).id;

        for i in 5000..5010 {
            app.handle_entry(0, make_entry(i, LogLevel::Info, 1000 + i * 2), false);
        }
        app.render_merged_pane(RECT);
        let items = app.get_merged_items();
        let top_after = app.merged_entry(&items[app.merged_scroll_top as usize]).id;
        assert_eq!(top_after, top_before);
    }

    #[test]
    fn does_not_evict_top_entries_when_scrolled_to_very_top() {
        let mut app = app_with(&["app.log"]);
        for i in 0..5000 {
            app.panes[0].entries.push_back(info(i));
        }
        app.panes[0].auto_follow = false;
        app.panes[0].scroll_top = 0;
        app.panes[0].selected_index = 0;
        app.render_pane(0, RECT);
        assert_eq!(app.panes[0].entries[0].id, 0);

        for i in 5000..5100 {
            app.handle_entry(0, info(i), false);
        }
        app.render_pane(0, RECT);
        assert_eq!(app.panes[0].scroll_top, 0);
        assert_eq!(app.panes[0].entries[app.panes[0].scroll_top as usize].id, 0);
    }

    #[test]
    fn renders_wrapped_rows_and_selection_text() {
        let mut app = app_with(&["app.log"]);
        app.wrap_lines = true;
        let mut entry = info(1);
        entry.raw = format!("correlation={}", "x".repeat(100));
        entry.continuation = vec!["  at Foo".into()];
        app.handle_entry(0, entry, false);
        let out = app.render_pane(0, RECT);
        assert!(out.contains("[+1 lines]"));
        let pane = &app.panes[0];
        assert_eq!(pane.rendered_row_texts.len(), 10);
        assert_eq!(pane.rendered_row_entry_indices[0], Some(0));
        assert_eq!(pane.rendered_row_entry_indices[1], Some(0));
        assert_eq!(pane.rendered_row_entry_indices[2], None);
    }
}
