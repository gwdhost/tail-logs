import fs from "node:fs";
import path from "node:path";
import {
  CONFIG_FILENAME,
  getConfigPath,
  getSourceLabel,
  getSourceSubtitle,
  loadConfig,
  loadUserPrefs,
  saveUserPrefs,
} from "../config.js";
import { formatEntryForInspector, matchesFilter } from "../parser.js";
import { LogSourceStream } from "../tailer.js";
import { sendDesktopNotification } from "../terminal.js";
import type {
  LayoutMode,
  LogEntry,
  LogLevel,
  LogSourceConfig,
  StreamStatus,
} from "../types.js";
import {
  ANSI,
  copyToClipboard,
  fitPlain,
  highlightMatches,
  moveTo,
  padAnsiRight,
  truncatePlain,
  visibleLength,
  wrapLine,
} from "./ansi.js";
import { parseInputChunk, type InputEvent } from "./input.js";
import {
  computePaneRects,
  pointInRect,
  type Rect,
} from "./layout.js";
import {
  centerWrappedEntry,
  computeWrappedBottomTopPos,
  ensureSelectedVisibleInWrappedWindow,
  isAtWrappedBottom,
  nextAutoFollowAfterScroll,
  scrollUnwrapped,
  scrollWrapped,
} from "./scroll.js";
import {
  extractSelectedText,
  extractTokenAtPosition,
  getRowSelectionColumns,
  type CharSelection,
} from "./selection.js";

const MAX_ENTRIES_PER_PANE = 5000;
const MAX_ENTRIES_WHILE_SCROLLED = 50_000;
const RENDER_INTERVAL_MS = 33; // ~30fps cap for smooth high-throughput tailing
const NOTIFY_COOLDOWN_MS = 4000;
const STARTUP_NOTIFY_GRACE_MS = 1500;

const SOURCE_COLORS = [
  ANSI.brightCyan,
  ANSI.brightGreen,
  ANSI.brightYellow,
  ANSI.brightMagenta,
  ANSI.brightBlue,
  ANSI.cyan,
];

function sourceKey(config: LogSourceConfig): string {
  if (config.type === "file") return `file|${config.path}`;
  if (config.type === "docker-logs" || !config.path) {
    return `docker-logs|${config.container}`;
  }
  return `docker|${config.container}|${config.path}`;
}

interface PaneState {
  key: string;
  config: LogSourceConfig;
  label: string;
  subtitle: string;
  stream: LogSourceStream;
  entries: LogEntry[];
  /** Buffered entries that arrived while paused */
  pausedNewCount: number;
  paused: boolean;
  autoFollow: boolean;
  scrollTop: number;
  scrollRowOffset: number;
  scrollLeft: number;
  selectedIndex: number;
  renderedRowEntryIndices: number[];
  renderedRowTexts: string[];
  status: StreamStatus;
  statusMessage?: string;
  errorCount: number;
  lastNotifiedAt: number;
}

interface MergedItem {
  paneIdx: number;
  paneLabel: string;
  sourceColor: string;
  entry: LogEntry;
}

interface InspectorState {
  paneLabel: string;
  entry: LogEntry;
  rawLines: string[];
  lines: string[];
  wrappedWidth: number;
  scrollTop: number;
  fullView: boolean;
}

export class TailLogsApp {
  private panes: PaneState[] = [];
  private activePaneIndex = 0;
  private layoutMode: LayoutMode = "vertical";
  private zoomedPaneIndex: number | null = null;
  private wrapLines = false;
  private mergedMode = false;
  private notifyOnError = false;
  private startedAt = 0;
  private nextMarkerId = -1;

  // Merged timeline viewport state
  private mergedScrollTop = 0;
  private mergedScrollRowOffset = 0;
  private mergedScrollLeft = 0;
  private mergedSelectedIndex = 0;
  private mergedAutoFollow = true;
  private mergedPaused = false;
  private mergedPausedNewCount = 0;
  private mergedRenderedRowIndices: number[] = [];

  // Live config reload watcher
  private configWatcher: fs.FSWatcher | null = null;
  private reloadDebounceTimer: ReturnType<typeof setTimeout> | null =
    null;

  // Global search & filter state
  private searchQuery = "";
  private searchFocused = false;
  private useRegex = false;
  private minLevel: LogLevel | "all" = "all";

  // Overlays
  private inspector: InspectorState | null = null;
  private showHelp = false;

  // Toast notification
  private toastMessage: string | null = null;
  private toastTimer: ReturnType<typeof setTimeout> | null = null;

  // Pane-scoped character mouse selection & double-click token copy
  private charSelection: CharSelection | null = null;
  private isDragging = false;
  private lastClickAt = 0;
  private lastClickPane = -1;
  private lastClickRow = -1;
  private lastClickCol = -1;

  // Rendering & lifecycle
  private renderScheduled = false;
  private renderTimer: ReturnType<typeof setTimeout> | null = null;
  private lastRects: Array<Rect | null> = [];
  private running = false;
  private cleanupDone = false;

  constructor(
    private readonly sources: LogSourceConfig[],
    private readonly cwd: string,
  ) {
    // Default to grid if 4+ sources, vertical for 1-3
    if (sources.length >= 4) {
      this.layoutMode = "grid";
    }
    const prefs = loadUserPrefs();
    if (typeof prefs.wrapLines === "boolean") {
      this.wrapLines = prefs.wrapLines;
    }
    if (typeof prefs.notifyOnError === "boolean") {
      this.notifyOnError = prefs.notifyOnError;
    }
  }

  private createPaneState(config: LogSourceConfig): PaneState {
    const pane: PaneState = {
      key: sourceKey(config),
      config,
      label: getSourceLabel(config),
      subtitle: getSourceSubtitle(config),
      stream: null as unknown as LogSourceStream,
      entries: [],
      pausedNewCount: 0,
      paused: false,
      autoFollow: true,
      scrollTop: 0,
      scrollRowOffset: 0,
      scrollLeft: 0,
      selectedIndex: 0,
      renderedRowEntryIndices: [],
      renderedRowTexts: [],
      status: "connecting",
      errorCount: 0,
      lastNotifiedAt: 0,
    };

    pane.stream = new LogSourceStream(config, this.cwd, {
      onEntry: (entry, isUpdate) =>
        this.handleEntry(pane, entry, isUpdate),
      onStatus: (status, message) => {
        pane.status = status;
        pane.statusMessage = message;
        this.scheduleRender();
      },
    });

    return pane;
  }

  private startConfigWatcher(): void {
    const cfgPath = getConfigPath(this.cwd);
    if (!fs.existsSync(cfgPath)) return;

    try {
      this.configWatcher = fs.watch(cfgPath, () => {
        if (this.reloadDebounceTimer)
          clearTimeout(this.reloadDebounceTimer);
        this.reloadDebounceTimer = setTimeout(() => {
          this.reloadDebounceTimer = null;
          this.reloadConfigLive();
        }, 250);
      });
      this.configWatcher.on("error", () => {
        // ignore watch errors
      });
    } catch {
      // ignore if filesystem does not support watch
    }
  }

  private reloadConfigLive(): void {
    if (!this.running) return;
    let newSources: LogSourceConfig[];
    try {
      newSources = loadConfig(this.cwd);
    } catch {
      // Ignore transient parse errors while file is being edited
      return;
    }

    if (newSources.length === 0) return;

    const existingByKey = new Map<string, PaneState>();
    for (const p of this.panes) {
      existingByKey.set(p.key, p);
    }

    const nextPanes: PaneState[] = [];
    const keptKeys = new Set<string>();

    for (const cfg of newSources) {
      const k = sourceKey(cfg);
      const existing = existingByKey.get(k);
      if (existing && !keptKeys.has(k)) {
        existing.config = cfg;
        existing.label = getSourceLabel(cfg);
        existing.subtitle = getSourceSubtitle(cfg);
        nextPanes.push(existing);
        keptKeys.add(k);
      } else {
        const created = this.createPaneState(cfg);
        created.stream.start();
        nextPanes.push(created);
      }
    }

    for (const oldPane of this.panes) {
      if (!keptKeys.has(oldPane.key)) {
        oldPane.stream.stop();
      }
    }

    this.panes = nextPanes;
    this.activePaneIndex = Math.min(
      this.activePaneIndex,
      Math.max(0, this.panes.length - 1),
    );
    if (
      this.zoomedPaneIndex !== null &&
      this.zoomedPaneIndex >= this.panes.length
    ) {
      this.zoomedPaneIndex = null;
    }
    this.showToast(
      `Reloaded ${CONFIG_FILENAME} (${this.panes.length} source${this.panes.length === 1 ? "" : "s"})`,
    );
  }

  start(): Promise<void> {
    return new Promise((resolve) => {
      this.running = true;
      this.startedAt = Date.now();

      // Initialize panes & streams
      this.panes = this.sources.map((config) =>
        this.createPaneState(config),
      );

      // Setup terminal raw mode & alternate screen
      const stdout = process.stdout;
      const stdin = process.stdin;

      stdout.write(
        ANSI.enterAltScreen +
          ANSI.hideCursor +
          ANSI.enableMouse +
          ANSI.enableKittyKeys +
          ANSI.clearScreen,
      );

      if (stdin.isTTY) {
        stdin.setRawMode(true);
      }
      stdin.resume();

      const onData = (chunk: Buffer) => {
        const events = parseInputChunk(chunk);
        for (const ev of events) {
          if (!this.running) break;
          this.handleInput(ev, finish);
        }
      };

      const onResize = () => {
        this.scheduleRender(true);
      };

      const finish = () => {
        if (this.cleanupDone) return;
        this.cleanupDone = true;
        this.running = false;

        if (this.renderTimer) clearTimeout(this.renderTimer);
        if (this.toastTimer) clearTimeout(this.toastTimer);
        if (this.reloadDebounceTimer)
          clearTimeout(this.reloadDebounceTimer);
        if (this.configWatcher) {
          this.configWatcher.close();
          this.configWatcher = null;
        }

        for (const p of this.panes) {
          p.stream.stop();
        }

        stdin.off("data", onData);
        stdout.off("resize", onResize);
        process.off("SIGINT", finish);
        process.off("SIGTERM", finish);

        if (stdin.isTTY) {
          try {
            stdin.setRawMode(false);
          } catch {
            // ignore
          }
        }
        stdin.pause();

        stdout.write(
          ANSI.disableKittyKeys +
            ANSI.disableMouse +
            ANSI.showCursor +
            ANSI.reset +
            ANSI.leaveAltScreen,
        );

        resolve();
      };

      stdin.on("data", onData);
      stdout.on("resize", onResize);
      process.on("SIGINT", finish);
      process.on("SIGTERM", finish);

      // Start tailing all sources and watch .tail-log.json for live reload
      for (const pane of this.panes) {
        pane.stream.start();
      }
      this.startConfigWatcher();

      this.renderNow();
    });
  }

  private handleEntry(
    pane: PaneState,
    entry: LogEntry,
    isUpdate: boolean,
  ): void {
    if (!isUpdate) {
      const hasFilter = Boolean(
        this.searchQuery || this.minLevel !== "all",
      );
      const entryMatches =
        !hasFilter ||
        matchesFilter(
          entry,
          this.searchQuery,
          this.useRegex,
          this.minLevel,
        );

      let prevFilteredLen = pane.entries.length;
      if (
        hasFilter &&
        entryMatches &&
        pane.autoFollow &&
        !pane.paused
      ) {
        prevFilteredLen = this.getFilteredEntries(pane).length;
      }
      const wasAtBottom = pane.selectedIndex >= prevFilteredLen - 1;
      pane.entries.push(entry);
      if (
        pane.autoFollow &&
        !pane.paused &&
        entryMatches &&
        wasAtBottom
      ) {
        pane.selectedIndex = prevFilteredLen;
      }
      if (entry.level === "error" && !entry.isMarker) {
        pane.errorCount += 1;
        const now = Date.now();
        if (
          this.notifyOnError &&
          now - this.startedAt > STARTUP_NOTIFY_GRACE_MS &&
          now - pane.lastNotifiedAt >= NOTIFY_COOLDOWN_MS
        ) {
          pane.lastNotifiedAt = now;
          sendDesktopNotification(
            `tail-logs: ${pane.label}`,
            entry.raw,
          );
        }
      }

      const isScrolledAway =
        !pane.autoFollow ||
        pane.paused ||
        (this.mergedMode &&
          (!this.mergedAutoFollow || this.mergedPaused));
      const maxEntries = isScrolledAway
        ? MAX_ENTRIES_WHILE_SCROLLED
        : MAX_ENTRIES_PER_PANE;

      if (pane.entries.length > maxEntries) {
        const overflow = pane.entries.length - maxEntries;

        let mergedTopEntry: LogEntry | null = null;
        let mergedSelEntry: LogEntry | null = null;
        const trackMergedEviction =
          this.mergedMode &&
          (!this.mergedAutoFollow || this.mergedPaused);
        if (trackMergedEviction) {
          const mergedItems = this.getMergedItems();
          mergedTopEntry =
            mergedItems[this.mergedScrollTop]?.entry ?? null;
          mergedSelEntry =
            mergedItems[this.mergedSelectedIndex]?.entry ?? null;
        }

        const evicted = pane.entries.splice(0, overflow);
        const evictedMatching = hasFilter
          ? evicted.filter((e) =>
              matchesFilter(
                e,
                this.searchQuery,
                this.useRegex,
                this.minLevel,
              ),
            )
          : evicted;
        const evictedCount = evictedMatching.length;

        if (evictedCount > 0) {
          if (pane.scrollTop < evictedCount) {
            pane.scrollTop = 0;
            pane.scrollRowOffset = 0;
          } else {
            pane.scrollTop -= evictedCount;
          }
          pane.selectedIndex = Math.max(
            0,
            pane.selectedIndex - evictedCount,
          );

          if (trackMergedEviction) {
            let droppedBeforeTop = 0;
            let droppedTop = false;
            let droppedBeforeSel = 0;
            for (const e of evictedMatching) {
              if (mergedTopEntry) {
                if (e === mergedTopEntry) {
                  droppedTop = true;
                } else if (
                  e.receivedAt < mergedTopEntry.receivedAt ||
                  (e.receivedAt === mergedTopEntry.receivedAt &&
                    e.id < mergedTopEntry.id)
                ) {
                  droppedBeforeTop++;
                }
              }
              if (mergedSelEntry) {
                if (
                  e !== mergedSelEntry &&
                  (e.receivedAt < mergedSelEntry.receivedAt ||
                    (e.receivedAt === mergedSelEntry.receivedAt &&
                      e.id < mergedSelEntry.id))
                ) {
                  droppedBeforeSel++;
                }
              }
            }
            if (droppedTop) {
              this.mergedScrollTop = Math.max(
                0,
                this.mergedScrollTop - droppedBeforeTop,
              );
              this.mergedScrollRowOffset = 0;
            } else if (droppedBeforeTop > 0) {
              this.mergedScrollTop = Math.max(
                0,
                this.mergedScrollTop - droppedBeforeTop,
              );
            }
            if (droppedBeforeSel > 0) {
              this.mergedSelectedIndex = Math.max(
                0,
                this.mergedSelectedIndex - droppedBeforeSel,
              );
            }
          }
        }
      }

      if (pane.paused) {
        pane.pausedNewCount += 1;
      }
      if (this.mergedPaused) {
        this.mergedPausedNewCount += 1;
      }
    }

    this.scheduleRender();
  }

  private getFilteredEntries(pane: PaneState): LogEntry[] {
    if (!this.searchQuery && this.minLevel === "all") {
      return pane.entries;
    }
    return pane.entries.filter((e) =>
      matchesFilter(
        e,
        this.searchQuery,
        this.useRegex,
        this.minLevel,
      ),
    );
  }

  private showToast(msg: string, durationMs = 2200): void {
    this.toastMessage = msg;
    if (this.toastTimer) clearTimeout(this.toastTimer);
    this.toastTimer = setTimeout(() => {
      this.toastMessage = null;
      this.scheduleRender();
    }, durationMs);
    this.scheduleRender();
  }

  private handleInput(ev: InputEvent, finish: () => void): void {
    if (ev.type === "mouse") {
      this.handleMouse(ev);
      return;
    }

    // Global force quit
    if (ev.ctrl && ev.name === "c") {
      finish();
      return;
    }

    // Global Cmd+C: copy selected line (or bottom line) of active session / inspector
    if (ev.cmd && ev.name === "c") {
      this.copySelectedEntry();
      return;
    }

    // Help overlay captures keys
    if (this.showHelp) {
      if (
        ev.name === "escape" ||
        ev.name === "?" ||
        ev.name === "q" ||
        ev.name === "enter"
      ) {
        this.showHelp = false;
        this.scheduleRender(true);
      }
      return;
    }

    // Inspector modal captures keys
    if (this.inspector) {
      this.handleInspectorKey(ev);
      return;
    }

    // Search bar input mode
    if (this.searchFocused) {
      this.handleSearchKey(ev);
      return;
    }

    // Normal navigation & command mode
    const pane = this.panes[this.activePaneIndex];
    const bodyHeight = this.mergedMode
      ? Math.max(1, (process.stdout.rows || 24) - 4)
      : this.getPaneBodyHeight(this.activePaneIndex);

    switch (ev.name) {
      case "q":
        finish();
        return;

      case "?":
        this.showHelp = true;
        this.scheduleRender(true);
        return;

      case "/":
        this.searchFocused = true;
        this.scheduleRender(true);
        return;

      case "escape":
        if (this.charSelection?.active) {
          this.charSelection = null;
          this.isDragging = false;
        } else if (this.mergedMode) {
          this.mergedMode = false;
          this.showToast("Exited merged timeline view");
        } else if (this.zoomedPaneIndex !== null) {
          this.zoomedPaneIndex = null;
          this.showToast("Restored split view");
        } else if (this.searchQuery || this.minLevel !== "all") {
          this.searchQuery = "";
          this.minLevel = "all";
          this.showToast("Filters cleared");
        }
        this.scheduleRender(true);
        return;

      case "tab":
        if (!this.mergedMode && this.panes.length > 1) {
          if (this.zoomedPaneIndex !== null) {
            this.zoomedPaneIndex =
              (this.zoomedPaneIndex +
                (ev.shift ? -1 : 1) +
                this.panes.length) %
              this.panes.length;
            this.activePaneIndex = this.zoomedPaneIndex;
          } else {
            this.activePaneIndex =
              (this.activePaneIndex +
                (ev.shift ? -1 : 1) +
                this.panes.length) %
              this.panes.length;
          }
          this.scheduleRender(true);
        }
        return;

      case " ":
      case "p":
        if (this.mergedMode) {
          this.mergedPaused = !this.mergedPaused;
          if (!this.mergedPaused) {
            this.mergedPausedNewCount = 0;
            this.mergedAutoFollow = true;
            this.showToast("Resumed merged timeline");
          } else {
            this.mergedAutoFollow = false;
            this.showToast("Paused merged timeline");
          }
          this.scheduleRender(true);
        } else if (pane) {
          this.togglePanePause(pane);
        }
        return;

      case "P": {
        const allPaused = this.panes.every((p) => p.paused);
        for (const p of this.panes) {
          p.paused = !allPaused;
          if (!p.paused) {
            p.pausedNewCount = 0;
            p.autoFollow = true;
          }
        }
        this.mergedPaused = !allPaused;
        if (!this.mergedPaused) {
          this.mergedPausedNewCount = 0;
          this.mergedAutoFollow = true;
        }
        this.showToast(
          allPaused ? "Resumed all panes" : "Paused all panes",
        );
        return;
      }

      case "l": {
        this.mergedMode = false;
        const order: LayoutMode[] = [
          "vertical",
          "horizontal",
          "grid",
        ];
        const nextIdx =
          (order.indexOf(this.layoutMode) + 1) % order.length;
        this.layoutMode = order[nextIdx];
        this.zoomedPaneIndex = null;
        this.showToast(`Layout: ${this.layoutMode.toUpperCase()}`);
        return;
      }

      case "f":
      case "z":
        if (this.mergedMode) {
          this.mergedMode = false;
          this.showToast("Exited merged timeline view");
          this.scheduleRender(true);
          return;
        }
        if (this.zoomedPaneIndex === this.activePaneIndex) {
          this.zoomedPaneIndex = null;
          this.showToast("Restored split view");
        } else {
          this.zoomedPaneIndex = this.activePaneIndex;
          this.showToast(
            `Full tab: ${pane?.label ?? ""} (press Esc to return to split view)`,
          );
        }
        this.scheduleRender(true);
        return;

      case "M":
        this.mergedMode = !this.mergedMode;
        if (this.mergedMode) {
          this.mergedAutoFollow = true;
          this.mergedPaused = false;
          this.mergedPausedNewCount = 0;
          this.showToast("Merged chronological timeline: ON");
        } else {
          this.showToast("Merged timeline: OFF");
        }
        this.scheduleRender(true);
        return;

      case "m":
        this.insertMarker();
        return;

      case "c":
        if (this.mergedMode) {
          this.clearAllBuffers();
        } else if (pane) {
          this.clearPaneBuffer(pane);
          this.showToast(`Cleared buffer: ${pane.label}`);
        }
        return;

      case "C":
        this.clearAllBuffers();
        return;

      case "s":
        this.exportFilteredLogs(false);
        return;

      case "S":
        this.exportFilteredLogs(true);
        return;

      case "o":
        this.notifyOnError = !this.notifyOnError;
        saveUserPrefs({
          wrapLines: this.wrapLines,
          notifyOnError: this.notifyOnError,
        });
        this.showToast(
          this.notifyOnError
            ? "macOS error notifications: ON (saved)"
            : "macOS error notifications: OFF (saved)",
        );
        this.scheduleRender(true);
        return;

      // Log-level quick filter toggles
      case "e":
        this.minLevel = this.minLevel === "error" ? "all" : "error";
        this.showToast(
          this.minLevel === "error"
            ? "Filter: ERRORS only"
            : "Filter: ALL levels",
        );
        return;
      case "w":
        this.minLevel = this.minLevel === "warn" ? "all" : "warn";
        this.showToast(
          this.minLevel === "warn"
            ? "Filter: WARN + ERROR"
            : "Filter: ALL levels",
        );
        return;
      case "W":
        this.wrapLines = !this.wrapLines;
        for (const p of this.panes) {
          p.scrollRowOffset = 0;
        }
        this.mergedScrollRowOffset = 0;
        saveUserPrefs({
          wrapLines: this.wrapLines,
          notifyOnError: this.notifyOnError,
        });
        this.showToast(
          this.wrapLines
            ? "Line wrap: ON (saved)"
            : "Line wrap: OFF (saved — use ←/→ to scroll sideways)",
        );
        this.scheduleRender(true);
        return;
      case "i":
        this.minLevel = this.minLevel === "info" ? "all" : "info";
        this.showToast(
          this.minLevel === "info"
            ? "Filter: INFO+"
            : "Filter: ALL levels",
        );
        return;
      case "d":
      case "a":
        this.minLevel = "all";
        this.showToast("Filter: ALL levels");
        return;

      case "r":
        if (ev.ctrl) {
          this.useRegex = !this.useRegex;
          this.showToast(
            `Search mode: ${this.useRegex ? "REGEX" : "TEXT"}`,
          );
          return;
        }
        return;

      case "x":
        if (pane) {
          pane.errorCount = 0;
          this.showToast(`Reset error counter for ${pane.label}`);
        }
        return;

      // Scrolling & selection inside active pane (or merged timeline)
      case "up":
      case "k":
        if (this.mergedMode) this.scrollMerged(-1, bodyHeight);
        else if (pane) this.scrollPane(pane, -1, bodyHeight);
        return;
      case "down":
      case "j":
        if (this.mergedMode) this.scrollMerged(1, bodyHeight);
        else if (pane) this.scrollPane(pane, 1, bodyHeight);
        return;
      case "left":
      case "h":
        if (this.wrapLines) {
          this.showToast(
            "Line wrap is ON — press W to disable wrap & scroll sideways",
          );
        } else if (this.mergedMode) {
          const step = ev.shift ? 24 : 8;
          this.mergedScrollLeft = Math.max(
            0,
            this.mergedScrollLeft - step,
          );
          this.scheduleRender(true);
        } else if (pane) {
          const step = ev.shift ? 24 : 8;
          pane.scrollLeft = Math.max(0, pane.scrollLeft - step);
          this.scheduleRender(true);
        }
        return;
      case "right":
        if (this.wrapLines) {
          if (this.mergedMode) {
            const items = this.getMergedItems();
            const item = items[this.mergedSelectedIndex];
            if (item && item.entry.continuation.length > 0) {
              this.mergedAutoFollow = false;
              this.openInspectorForEntry(
                item.paneLabel,
                item.entry,
                true,
              );
              return;
            }
          } else if (pane) {
            const filtered = this.getFilteredEntries(pane);
            const entry = filtered[pane.selectedIndex];
            if (entry && entry.continuation.length > 0) {
              pane.autoFollow = false;
              this.openInspectorForEntry(pane.label, entry, true);
              return;
            }
          }
          this.showToast(
            "Line wrap is ON — → expands multi-line entries (Enter: inspect, W: unwrap)",
          );
        } else if (this.mergedMode) {
          const step = ev.shift ? 24 : 8;
          this.mergedScrollLeft += step;
          this.scheduleRender(true);
        } else if (pane) {
          const step = ev.shift ? 24 : 8;
          pane.scrollLeft += step;
          this.scheduleRender(true);
        }
        return;
      case "0":
        if (this.mergedMode && this.mergedScrollLeft > 0) {
          this.mergedScrollLeft = 0;
          this.showToast("Reset horizontal scroll");
          this.scheduleRender(true);
        } else if (pane && pane.scrollLeft > 0) {
          pane.scrollLeft = 0;
          this.showToast(`Reset horizontal scroll: ${pane.label}`);
          this.scheduleRender(true);
        }
        return;
      case "pageup":
        if (this.mergedMode)
          this.scrollMerged(-Math.max(1, bodyHeight - 2), bodyHeight);
        else if (pane)
          this.scrollPane(
            pane,
            -Math.max(1, bodyHeight - 2),
            bodyHeight,
          );
        return;
      case "pagedown":
        if (this.mergedMode)
          this.scrollMerged(Math.max(1, bodyHeight - 2), bodyHeight);
        else if (pane)
          this.scrollPane(
            pane,
            Math.max(1, bodyHeight - 2),
            bodyHeight,
          );
        return;
      case "u":
        if (ev.ctrl) {
          const half = -Math.max(1, Math.floor(bodyHeight / 2));
          if (this.mergedMode) this.scrollMerged(half, bodyHeight);
          else if (pane) this.scrollPane(pane, half, bodyHeight);
        }
        return;
      case "home":
      case "g":
        if (this.mergedMode) {
          this.mergedAutoFollow = false;
          this.mergedSelectedIndex = 0;
          this.mergedScrollTop = 0;
          this.mergedScrollRowOffset = 0;
          this.scheduleRender(true);
        } else if (pane) {
          pane.autoFollow = false;
          pane.selectedIndex = 0;
          pane.scrollTop = 0;
          pane.scrollRowOffset = 0;
          this.scheduleRender(true);
        }
        return;
      case "end":
      case "G":
      case "b":
        if (this.mergedMode) {
          this.scrollMergedToBottom(bodyHeight);
          this.showToast("Scrolled merged timeline to bottom");
        } else if (pane) {
          this.scrollPaneToBottom(pane, bodyHeight);
          this.showToast(`Scrolled to bottom: ${pane.label}`);
        }
        return;

      case "B":
        this.scrollAllPanesToBottom();
        this.scrollMergedToBottom(bodyHeight);
        this.showToast("Scrolled all panes to bottom");
        return;

      // Jump to next/previous error
      case "n":
      case "]":
        if (this.mergedMode) this.jumpToMergedError(1, bodyHeight);
        else if (pane) this.jumpToError(pane, 1, bodyHeight);
        return;
      case "N":
      case "[":
        if (this.mergedMode) this.jumpToMergedError(-1, bodyHeight);
        else if (pane) this.jumpToError(pane, -1, bodyHeight);
        return;

      // Open Inspector Modal for selected entry
      case "enter":
        if (this.mergedMode) this.openMergedInspector();
        else if (pane) this.openInspector(this.activePaneIndex);
        return;

      // Copy selected entry (or bottom line) to clipboard
      case "y":
        this.copySelectedEntry();
        return;

      default:
        // Ctrl+D half-page down
        if (ev.ctrl && ev.name === "d") {
          const half = Math.max(1, Math.floor(bodyHeight / 2));
          if (this.mergedMode) this.scrollMerged(half, bodyHeight);
          else if (pane) this.scrollPane(pane, half, bodyHeight);
          return;
        }
        // Number keys 1-9 jump directly to pane
        if (ev.char && ev.char >= "1" && ev.char <= "9") {
          const idx = Number(ev.char) - 1;
          if (idx < this.panes.length) {
            this.mergedMode = false;
            this.activePaneIndex = idx;
            if (this.zoomedPaneIndex !== null) {
              this.zoomedPaneIndex = idx;
            }
            this.scheduleRender(true);
          }
        }
    }
  }

  private handleSearchKey(ev: InputEvent): void {
    if (ev.type !== "key") return;

    if (ev.name === "escape" || ev.name === "enter") {
      this.searchFocused = false;
      this.scheduleRender(true);
      return;
    }
    if (ev.ctrl && ev.name === "u") {
      this.searchQuery = "";
      this.scheduleRender(true);
      return;
    }
    if (ev.ctrl && ev.name === "r") {
      this.useRegex = !this.useRegex;
      this.showToast(
        `Search mode: ${this.useRegex ? "REGEX" : "TEXT"}`,
      );
      return;
    }
    if (ev.name === "backspace") {
      this.searchQuery = this.searchQuery.slice(0, -1);
      this.scheduleRender(true);
      return;
    }
    if (ev.char && !ev.ctrl) {
      this.searchQuery += ev.char;
      this.scheduleRender(true);
    }
  }

  private getInspectorMetrics(
    cols: number,
    rows: number,
    fullView: boolean,
  ): {
    startX: number;
    startY: number;
    modalW: number;
    modalH: number;
    innerW: number;
    bodyH: number;
  } {
    if (fullView) {
      const modalW = Math.max(20, cols);
      const modalH = Math.max(3, rows - 2);
      return {
        startX: 1,
        startY: 2,
        modalW,
        modalH,
        innerW: Math.max(1, modalW - 4),
        bodyH: Math.max(1, modalH - 2),
      };
    }
    const modalW = Math.max(40, Math.min(cols - 4, 120));
    const modalH = Math.max(8, rows - 4);
    return {
      startX: Math.max(1, Math.floor((cols - modalW) / 2) + 1),
      startY: Math.max(1, Math.floor((rows - modalH) / 2) + 1),
      modalW,
      modalH,
      innerW: Math.max(1, modalW - 4),
      bodyH: Math.max(1, modalH - 4),
    };
  }

  private syncInspectorLines(innerW: number): void {
    if (!this.inspector || this.inspector.wrappedWidth === innerW) {
      return;
    }
    const wrapped: string[] = [];
    for (const line of this.inspector.rawLines) {
      wrapped.push(...wrapLine(line, innerW));
    }
    this.inspector.lines = wrapped;
    this.inspector.wrappedWidth = innerW;
  }

  private handleInspectorKey(ev: InputEvent): void {
    if (ev.type !== "key" || !this.inspector) return;
    const cols = Math.max(40, process.stdout.columns || 80);
    const rows = Math.max(10, process.stdout.rows || 24);
    const { innerW, bodyH } = this.getInspectorMetrics(
      cols,
      rows,
      this.inspector.fullView,
    );
    this.syncInspectorLines(innerW);
    const maxScroll = Math.max(
      0,
      this.inspector.lines.length - bodyH,
    );

    switch (ev.name) {
      case "escape":
      case "left":
      case "h":
      case "enter":
      case "q":
        this.inspector = null;
        this.scheduleRender(true);
        return;
      case "up":
      case "k":
        this.inspector.scrollTop = Math.max(
          0,
          this.inspector.scrollTop - 1,
        );
        this.scheduleRender(true);
        return;
      case "down":
      case "j":
        this.inspector.scrollTop = Math.min(
          maxScroll,
          this.inspector.scrollTop + 1,
        );
        this.scheduleRender(true);
        return;
      case "pageup":
        this.inspector.scrollTop = Math.max(
          0,
          this.inspector.scrollTop - bodyH,
        );
        this.scheduleRender(true);
        return;
      case "pagedown":
        this.inspector.scrollTop = Math.min(
          maxScroll,
          this.inspector.scrollTop + bodyH,
        );
        this.scheduleRender(true);
        return;
      case "u":
        if (ev.ctrl) {
          this.inspector.scrollTop = Math.max(
            0,
            this.inspector.scrollTop -
              Math.max(1, Math.floor(bodyH / 2)),
          );
          this.scheduleRender(true);
        }
        return;
      case "d":
        if (ev.ctrl) {
          this.inspector.scrollTop = Math.min(
            maxScroll,
            this.inspector.scrollTop +
              Math.max(1, Math.floor(bodyH / 2)),
          );
          this.scheduleRender(true);
        }
        return;
      case "home":
      case "g":
        this.inspector.scrollTop = 0;
        this.scheduleRender(true);
        return;
      case "end":
      case "G":
      case "b":
        this.inspector.scrollTop = maxScroll;
        this.scheduleRender(true);
        return;
      case "y": {
        const entry = this.inspector.entry;
        const full =
          entry.continuation.length > 0
            ? [entry.raw, ...entry.continuation].join("\n")
            : entry.raw;
        const ok = copyToClipboard(full);
        this.showToast(
          ok
            ? "Copied full entry to clipboard!"
            : "Clipboard copy unavailable",
        );
        return;
      }
    }
  }

  private handleMouse(
    ev: Extract<InputEvent, { type: "mouse" }>,
  ): void {
    if (this.showHelp) {
      if (ev.action === "press") {
        this.showHelp = false;
        this.scheduleRender(true);
      }
      return;
    }

    if (this.inspector) {
      const cols = Math.max(40, process.stdout.columns || 80);
      const rows = Math.max(10, process.stdout.rows || 24);
      const { startX, startY, modalW, innerW, bodyH } =
        this.getInspectorMetrics(cols, rows, this.inspector.fullView);
      this.syncInspectorLines(innerW);

      if (
        ev.action === "press" &&
        this.inspector.fullView &&
        ev.y === startY
      ) {
        const backBtnWidth = 13; // " ← Esc: Back "
        const backRightEdge = startX + modalW - 2;
        const backLeftEdge = backRightEdge - backBtnWidth;
        if (ev.x >= backLeftEdge && ev.x <= backRightEdge) {
          this.inspector = null;
          this.scheduleRender(true);
          return;
        }
      }

      if (ev.action === "wheelUp") {
        this.inspector.scrollTop = Math.max(
          0,
          this.inspector.scrollTop - 3,
        );
        this.scheduleRender(true);
      } else if (ev.action === "wheelDown") {
        this.inspector.scrollTop = Math.min(
          Math.max(0, this.inspector.lines.length - bodyH),
          this.inspector.scrollTop + 3,
        );
        this.scheduleRender(true);
      }
      return;
    }

    // Clicking row 1 focuses the search bar
    if (ev.action === "press" && ev.y === 1) {
      this.searchFocused = true;
      this.scheduleRender(true);
      return;
    }

    // Merged timeline mouse handling
    if (this.mergedMode) {
      const rows = Math.max(10, process.stdout.rows || 24);
      const cols = Math.max(40, process.stdout.columns || 80);
      const bodyHeight = Math.max(1, rows - 4);
      if (ev.action === "press") {
        this.searchFocused = false;
        const isBottomBorder = ev.y === rows - 1;
        if (
          isBottomBorder &&
          (!this.mergedAutoFollow || this.mergedPaused) &&
          ev.x >= cols - 12
        ) {
          this.scrollMergedToBottom(bodyHeight);
          this.showToast("Scrolled merged timeline to bottom");
          return;
        }
        const rowOffset = ev.y - 3;
        if (rowOffset >= 0 && rowOffset < bodyHeight) {
          const items = this.getMergedItems();
          const mappedIdx = this.mergedRenderedRowIndices[rowOffset];
          const targetIdx =
            mappedIdx !== undefined
              ? mappedIdx
              : this.mergedScrollTop + rowOffset;
          if (targetIdx >= 0 && targetIdx < items.length) {
            this.mergedSelectedIndex = targetIdx;
          }
        }
        this.scheduleRender(true);
      } else if (ev.action === "wheelUp") {
        this.scrollMerged(-3, bodyHeight);
      } else if (ev.action === "wheelDown") {
        this.scrollMerged(3, bodyHeight);
      } else if (ev.action === "wheelLeft" && !this.wrapLines) {
        this.mergedScrollLeft = Math.max(
          0,
          this.mergedScrollLeft - 6,
        );
        this.scheduleRender(true);
      } else if (ev.action === "wheelRight" && !this.wrapLines) {
        this.mergedScrollLeft += 6;
        this.scheduleRender(true);
      }
      return;
    }

    // Handle ongoing pane-scoped character mouse drag / release even if cursor drifts outside the pane
    if (
      ev.action === "drag" &&
      this.isDragging &&
      this.charSelection
    ) {
      const sel = this.charSelection;
      const pane = this.panes[sel.paneIdx];
      const rect = this.lastRects[sel.paneIdx];
      if (pane && rect) {
        const bodyH = Math.max(1, rect.height - 2);
        const innerW = Math.max(1, rect.width - 2);
        const clampedRow = Math.max(
          0,
          Math.min(bodyH - 1, ev.y - (rect.y + 1)),
        );
        const clampedCol = Math.max(
          0,
          Math.min(innerW - 1, ev.x - (rect.x + 1)),
        );
        sel.endRow = clampedRow;
        sel.endCol = clampedCol;
        sel.active =
          sel.startRow !== sel.endRow || sel.startCol !== sel.endCol;
        this.scheduleRender(true);
      }
      return;
    }

    if (ev.action === "release") {
      this.isDragging = false;
      if (this.charSelection?.active) {
        const sel = this.charSelection;
        const pane = this.panes[sel.paneIdx];
        if (pane) {
          const text = extractSelectedText(
            pane.renderedRowTexts,
            pane.renderedRowEntryIndices,
            sel.startRow,
            sel.startCol,
            sel.endRow,
            sel.endCol,
          );
          if (text.length > 0) {
            const ok = copyToClipboard(text);
            const preview = truncatePlain(
              text.replace(/\s+/g, " "),
              48,
            );
            this.showToast(
              ok
                ? `Copied: "${preview}"`
                : "Clipboard copy unavailable",
            );
          }
        }
        this.scheduleRender(true);
      } else {
        this.charSelection = null;
      }
      return;
    }

    // Find which pane contains (x, y)
    const hitIdx = this.lastRects.findIndex((r) =>
      pointInRect(ev.x, ev.y, r),
    );
    if (hitIdx === -1) return;

    const pane = this.panes[hitIdx];
    const rect = this.lastRects[hitIdx]!;
    const bodyHeight = Math.max(1, rect.height - 2);

    if (ev.action === "press") {
      this.searchFocused = false;
      this.activePaneIndex = hitIdx;

      // Clicking "Copy" or "Full" / "Esc: Split" buttons on the pane's top border
      const isTopBorder = ev.y === rect.y;
      if (isTopBorder) {
        const isZoomed = this.zoomedPaneIndex === hitIdx;
        const fullBtnWidth =
          this.panes.length > 1 ? (isZoomed ? 12 : 6) : 0; // " Esc: Split " or " Full "
        const fullRightEdge = rect.x + rect.width - 2; // right before "─┐"
        const fullLeftEdge = fullRightEdge - fullBtnWidth;

        if (
          this.panes.length > 1 &&
          ev.x >= fullLeftEdge &&
          ev.x <= fullRightEdge
        ) {
          if (isZoomed) {
            this.zoomedPaneIndex = null;
            this.showToast("Restored split view");
          } else {
            this.zoomedPaneIndex = hitIdx;
            this.showToast(
              `Full tab: ${pane.label} (press Esc to return to split view)`,
            );
          }
          this.scheduleRender(true);
          return;
        }

        // " Copy " button sits immediately to the left of Full button (separated by "─")
        const copyRightEdge =
          this.panes.length > 1
            ? fullLeftEdge - 2
            : rect.x + rect.width - 2;
        const copyLeftEdge = copyRightEdge - 6; // " Copy "
        if (ev.x >= copyLeftEdge && ev.x <= copyRightEdge) {
          this.copySelectedEntry();
          return;
        }
      }

      // Clicking the "↓ Bottom" button on the pane's bottom border jumps to bottom
      const isBottomBorder = ev.y === rect.y + rect.height - 1;
      const bottomBtnWidth = 10; // " ↓ Bottom "
      if (
        isBottomBorder &&
        (!pane.autoFollow || pane.paused) &&
        ev.x >= rect.x + rect.width - 2 - bottomBtnWidth
      ) {
        this.scrollPaneToBottom(pane, bodyHeight);
        this.showToast(`Scrolled to bottom: ${pane.label}`);
        return;
      }

      // If clicking on a log row inside the pane, select that row (double-click copies word/UUID, drag selects exact text)
      const rowOffset = ev.y - (rect.y + 1);
      const innerW = Math.max(1, rect.width - 2);
      const colOffset = Math.max(
        0,
        Math.min(innerW - 1, ev.x - (rect.x + 1)),
      );

      if (rowOffset >= 0 && rowOffset < bodyHeight) {
        const filtered = this.getFilteredEntries(pane);
        const mappedIdx = pane.renderedRowEntryIndices[rowOffset];
        const targetIdx =
          mappedIdx !== undefined
            ? mappedIdx
            : pane.scrollTop + rowOffset;
        if (targetIdx >= 0 && targetIdx < filtered.length) {
          pane.selectedIndex = targetIdx;

          const now = Date.now();
          if (
            now - this.lastClickAt < 400 &&
            this.lastClickPane === hitIdx &&
            this.lastClickRow === rowOffset &&
            Math.abs(this.lastClickCol - colOffset) <= 1
          ) {
            this.lastClickAt = 0;
            this.isDragging = false;
            const token = extractTokenAtPosition(
              pane.renderedRowTexts,
              pane.renderedRowEntryIndices,
              rowOffset,
              colOffset,
            );
            if (token && token.text.length > 0) {
              this.charSelection = {
                paneIdx: hitIdx,
                startRow: token.startRow,
                startCol: token.startCol,
                endRow: token.endRow,
                endCol: token.endCol,
                active: true,
              };
              const ok = copyToClipboard(token.text);
              const preview = truncatePlain(token.text, 48);
              this.showToast(
                ok
                  ? `Copied: "${preview}"`
                  : "Clipboard copy unavailable",
              );
              this.scheduleRender(true);
              return;
            }
            this.charSelection = null;
            this.copySelectedEntry();
            return;
          }

          this.lastClickAt = now;
          this.lastClickPane = hitIdx;
          this.lastClickRow = rowOffset;
          this.lastClickCol = colOffset;
          this.isDragging = true;
          this.charSelection = {
            paneIdx: hitIdx,
            startRow: rowOffset,
            startCol: colOffset,
            endRow: rowOffset,
            endCol: colOffset,
            active: false,
          };
        } else {
          this.charSelection = null;
          this.isDragging = false;
        }
      } else {
        this.charSelection = null;
        this.isDragging = false;
      }
      this.scheduleRender(true);
    } else if (ev.action === "wheelUp") {
      this.scrollPane(pane, -3, bodyHeight);
    } else if (ev.action === "wheelDown") {
      this.scrollPane(pane, 3, bodyHeight);
    } else if (ev.action === "wheelLeft") {
      if (!this.wrapLines) {
        pane.scrollLeft = Math.max(0, pane.scrollLeft - 6);
        this.scheduleRender(true);
      }
    } else if (ev.action === "wheelRight") {
      if (!this.wrapLines) {
        pane.scrollLeft += 6;
        this.scheduleRender(true);
      }
    }
  }

  private togglePanePause(pane: PaneState): void {
    pane.paused = !pane.paused;
    if (!pane.paused) {
      pane.pausedNewCount = 0;
      pane.autoFollow = true;
      this.showToast(`Resumed: ${pane.label}`);
    } else {
      pane.autoFollow = false;
      this.showToast(`Paused: ${pane.label}`);
    }
    this.scheduleRender(true);
  }

  private scrollPaneToBottom(
    pane: PaneState,
    bodyHeight: number,
  ): void {
    pane.paused = false;
    pane.pausedNewCount = 0;
    pane.autoFollow = true;
    const filtered = this.getFilteredEntries(pane);
    pane.selectedIndex = Math.max(0, filtered.length - 1);
    pane.scrollTop = Math.max(0, filtered.length - bodyHeight);
    pane.scrollRowOffset = 0;
    this.scheduleRender(true);
  }

  private scrollAllPanesToBottom(): void {
    for (let i = 0; i < this.panes.length; i++) {
      const p = this.panes[i];
      const bh = this.getPaneBodyHeight(i);
      p.paused = false;
      p.pausedNewCount = 0;
      p.autoFollow = true;
      const filtered = this.getFilteredEntries(p);
      p.selectedIndex = Math.max(0, filtered.length - 1);
      p.scrollTop = Math.max(0, filtered.length - bh);
      p.scrollRowOffset = 0;
    }
    this.scheduleRender(true);
  }

  private scrollPane(
    pane: PaneState,
    delta: number,
    bodyHeight: number,
  ): void {
    this.charSelection = null;
    const filtered = this.getFilteredEntries(pane);
    if (filtered.length === 0) return;

    if (this.wrapLines) {
      const paneIdx = this.panes.indexOf(pane);
      const innerW = this.getPaneInnerWidth(paneIdx);
      const getRowCount = (idx: number) =>
        this.getWrappedEntryRows(filtered[idx], idx, innerW).length;
      const next = scrollWrapped(
        {
          selectedIndex: pane.selectedIndex,
          scrollTop: pane.scrollTop,
          scrollRowOffset: pane.scrollRowOffset,
        },
        delta,
        filtered.length,
        bodyHeight,
        getRowCount,
      );
      pane.selectedIndex = next.selectedIndex;
      pane.scrollTop = next.scrollTop;
      pane.scrollRowOffset = next.scrollRowOffset;

      const atBottom = isAtWrappedBottom(
        next,
        filtered.length,
        bodyHeight,
        getRowCount,
      );
      pane.autoFollow = nextAutoFollowAfterScroll(
        delta,
        atBottom,
        pane.paused,
      );

      this.scheduleRender(true);
      return;
    }

    const next = scrollUnwrapped(
      {
        selectedIndex: pane.selectedIndex,
        scrollTop: pane.scrollTop,
      },
      delta,
      filtered.length,
      bodyHeight,
    );
    pane.selectedIndex = next.selectedIndex;
    pane.scrollTop = next.scrollTop;
    pane.scrollRowOffset = 0;
    pane.autoFollow = nextAutoFollowAfterScroll(
      delta,
      next.isAtBottom,
      pane.paused,
    );

    this.scheduleRender(true);
  }

  private jumpToError(
    pane: PaneState,
    direction: 1 | -1,
    bodyHeight: number,
  ): void {
    const filtered = this.getFilteredEntries(pane);
    if (filtered.length === 0) return;

    const total = filtered.length;
    let idx = pane.selectedIndex;
    for (let step = 1; step <= total; step++) {
      const candidate = (idx + direction * step + total) % total;
      if (filtered[candidate].level === "error") {
        pane.autoFollow = false;
        if (this.wrapLines) {
          const paneIdx = this.panes.indexOf(pane);
          const innerW = this.getPaneInnerWidth(paneIdx);
          const next = centerWrappedEntry(
            candidate,
            total,
            bodyHeight,
            (i) =>
              this.getWrappedEntryRows(filtered[i], i, innerW).length,
          );
          pane.selectedIndex = next.selectedIndex;
          pane.scrollTop = next.scrollTop;
          pane.scrollRowOffset = next.scrollRowOffset;
        } else {
          pane.selectedIndex = candidate;
          pane.scrollTop = Math.max(
            0,
            Math.min(
              Math.max(0, total - bodyHeight),
              candidate - Math.floor(bodyHeight / 2),
            ),
          );
          pane.scrollRowOffset = 0;
        }
        this.scheduleRender(true);
        return;
      }
    }

    this.showToast("No ERROR lines in current view");
  }

  private copySelectedEntry(): void {
    // If the user has an active character selection (e.g. a UUID), copy that exact selection
    if (
      !this.inspector &&
      !this.mergedMode &&
      this.charSelection?.active
    ) {
      const sel = this.charSelection;
      const pane = this.panes[sel.paneIdx];
      if (pane) {
        const text = extractSelectedText(
          pane.renderedRowTexts,
          pane.renderedRowEntryIndices,
          sel.startRow,
          sel.startCol,
          sel.endRow,
          sel.endCol,
        );
        if (text.length > 0) {
          const ok = copyToClipboard(text);
          const preview = truncatePlain(
            text.replace(/\s+/g, " "),
            48,
          );
          this.showToast(
            ok
              ? `Copied: "${preview}"`
              : "Clipboard copy unavailable",
          );
          return;
        }
      }
    }

    let entry: LogEntry | undefined;
    let sourceLabel = "";

    if (this.inspector) {
      entry = this.inspector.entry;
      sourceLabel = this.inspector.paneLabel;
    } else if (this.mergedMode) {
      const items = this.getMergedItems();
      const item =
        items[this.mergedSelectedIndex] ?? items[items.length - 1];
      entry = item?.entry;
      sourceLabel = item?.paneLabel ?? "merged";
    } else {
      const pane = this.panes[this.activePaneIndex];
      if (pane) {
        const filtered = this.getFilteredEntries(pane);
        entry =
          filtered[pane.selectedIndex] ??
          filtered[filtered.length - 1];
        sourceLabel = pane.label;
      }
    }

    if (!entry) {
      this.showToast("No log line to copy");
      return;
    }

    const full =
      entry.continuation.length > 0
        ? [entry.raw, ...entry.continuation].join("\n")
        : entry.raw;
    const ok = copyToClipboard(full);
    this.showToast(
      ok
        ? `Copied line from ${sourceLabel} to clipboard!`
        : "Clipboard copy unavailable",
    );
  }

  private openInspector(paneIndex: number): void {
    const pane = this.panes[paneIndex];
    if (!pane) return;
    const filtered = this.getFilteredEntries(pane);
    const entry = filtered[pane.selectedIndex];
    if (!entry) return;
    this.openInspectorForEntry(pane.label, entry);
  }

  private openMergedInspector(): void {
    const items = this.getMergedItems();
    const item = items[this.mergedSelectedIndex];
    if (!item) return;
    this.openInspectorForEntry(item.paneLabel, item.entry);
  }

  private openInspectorForEntry(
    paneLabel: string,
    entry: LogEntry,
    fullView = false,
  ): void {
    const cols = Math.max(40, process.stdout.columns || 80);
    const rows = Math.max(10, process.stdout.rows || 24);
    const { innerW } = this.getInspectorMetrics(cols, rows, fullView);

    const rawLines = formatEntryForInspector(entry);
    const wrapped: string[] = [];
    for (const line of rawLines) {
      wrapped.push(...wrapLine(line, innerW));
    }

    this.inspector = {
      paneLabel,
      entry,
      rawLines,
      lines: wrapped,
      wrappedWidth: innerW,
      scrollTop: 0,
      fullView,
    };
    this.scheduleRender(true);
  }

  private insertMarker(): void {
    const now = new Date();
    const hh = String(now.getHours()).padStart(2, "0");
    const mm = String(now.getMinutes()).padStart(2, "0");
    const ss = String(now.getSeconds()).padStart(2, "0");
    const ts = `${hh}:${mm}:${ss}`;
    const receivedAt = now.getTime();
    const markerId = this.nextMarkerId--;

    for (const pane of this.panes) {
      pane.entries.push({
        id: markerId,
        raw: `────────── MARK ${ts} ──────────`,
        continuation: [],
        level: "info",
        receivedAt,
        isMarker: true,
      });
    }
    this.showToast(`Inserted marker (${ts}) across all panes`);
    this.scheduleRender(true);
  }

  private clearPaneBuffer(pane: PaneState): void {
    pane.entries = [];
    pane.pausedNewCount = 0;
    pane.scrollTop = 0;
    pane.scrollRowOffset = 0;
    pane.selectedIndex = 0;
    pane.autoFollow = !pane.paused;
    this.scheduleRender(true);
  }

  private clearAllBuffers(): void {
    for (const pane of this.panes) {
      pane.entries = [];
      pane.pausedNewCount = 0;
      pane.scrollTop = 0;
      pane.scrollRowOffset = 0;
      pane.selectedIndex = 0;
      pane.autoFollow = !pane.paused;
    }
    this.mergedScrollTop = 0;
    this.mergedScrollRowOffset = 0;
    this.mergedSelectedIndex = 0;
    this.mergedPausedNewCount = 0;
    this.mergedAutoFollow = !this.mergedPaused;
    this.showToast("Cleared buffers for all panes");
    this.scheduleRender(true);
  }

  private exportFilteredLogs(exportAll: boolean): void {
    const now = new Date();
    const pad = (n: number) => String(n).padStart(2, "0");
    const stamp = `${now.getFullYear()}-${pad(now.getMonth() + 1)}-${pad(now.getDate())}_${pad(now.getHours())}-${pad(now.getMinutes())}-${pad(now.getSeconds())}`;
    const filename = `tail-logs-export-${stamp}.log`;
    const filePath = path.join(this.cwd, filename);

    const lines: string[] = [];
    let entryCount = 0;

    if (this.mergedMode && !exportAll) {
      const items = this.getMergedItems();
      for (const item of items) {
        entryCount++;
        lines.push(`[${item.paneLabel}] ${item.entry.raw}`);
        for (const c of item.entry.continuation) {
          lines.push(`  ${c}`);
        }
      }
    } else if (exportAll) {
      for (const pane of this.panes) {
        const filtered = this.getFilteredEntries(pane);
        lines.push(
          `===== ${pane.label} (${pane.subtitle}) [${filtered.length} entries] =====`,
        );
        for (const entry of filtered) {
          entryCount++;
          lines.push(entry.raw);
          for (const c of entry.continuation) {
            lines.push(c);
          }
        }
        lines.push("");
      }
    } else {
      const pane = this.panes[this.activePaneIndex];
      if (!pane) return;
      const filtered = this.getFilteredEntries(pane);
      for (const entry of filtered) {
        entryCount++;
        lines.push(entry.raw);
        for (const c of entry.continuation) {
          lines.push(c);
        }
      }
    }

    try {
      fs.writeFileSync(filePath, lines.join("\n") + "\n", "utf8");
      this.showToast(
        `Exported ${entryCount} entries → ${filename}`,
        3500,
      );
    } catch (err) {
      this.showToast(
        `Export failed: ${err instanceof Error ? err.message : String(err)}`,
        3500,
      );
    }
  }

  private getMergedItems(): MergedItem[] {
    const items: MergedItem[] = [];
    const seenMarkers = new Set<number>();

    for (let i = 0; i < this.panes.length; i++) {
      const pane = this.panes[i];
      const color = SOURCE_COLORS[i % SOURCE_COLORS.length];
      const filtered = this.getFilteredEntries(pane);
      for (const entry of filtered) {
        if (entry.isMarker) {
          if (seenMarkers.has(entry.id)) continue;
          seenMarkers.add(entry.id);
        }
        items.push({
          paneIdx: i,
          paneLabel: pane.label,
          sourceColor: color,
          entry,
        });
      }
    }

    items.sort((a, b) => {
      if (a.entry.receivedAt !== b.entry.receivedAt) {
        return a.entry.receivedAt - b.entry.receivedAt;
      }
      return a.entry.id - b.entry.id;
    });

    return items;
  }

  private getMergedTextWidth(innerW?: number): number {
    const w =
      innerW ??
      Math.max(1, Math.max(40, process.stdout.columns || 80) - 2);
    const maxLabelLen = Math.min(
      22,
      Math.max(6, ...this.panes.map((p) => p.label.length)),
    );
    const prefixWidth = maxLabelLen + 3; // "[label] "
    return Math.max(8, w - prefixWidth);
  }

  private scrollMerged(delta: number, bodyHeight: number): void {
    const items = this.getMergedItems();
    if (items.length === 0) return;

    if (this.wrapLines) {
      const textWidth = this.getMergedTextWidth();
      const getRowCount = (idx: number) =>
        wrapLine(items[idx].entry.raw.replace(/\t/g, "  "), textWidth)
          .length;
      const next = scrollWrapped(
        {
          selectedIndex: this.mergedSelectedIndex,
          scrollTop: this.mergedScrollTop,
          scrollRowOffset: this.mergedScrollRowOffset,
        },
        delta,
        items.length,
        bodyHeight,
        getRowCount,
      );
      this.mergedSelectedIndex = next.selectedIndex;
      this.mergedScrollTop = next.scrollTop;
      this.mergedScrollRowOffset = next.scrollRowOffset;

      const atBottom = isAtWrappedBottom(
        next,
        items.length,
        bodyHeight,
        getRowCount,
      );
      this.mergedAutoFollow = nextAutoFollowAfterScroll(
        delta,
        atBottom,
        this.mergedPaused,
      );
      this.scheduleRender(true);
      return;
    }

    const next = scrollUnwrapped(
      {
        selectedIndex: this.mergedSelectedIndex,
        scrollTop: this.mergedScrollTop,
      },
      delta,
      items.length,
      bodyHeight,
    );
    this.mergedSelectedIndex = next.selectedIndex;
    this.mergedScrollTop = next.scrollTop;
    this.mergedScrollRowOffset = 0;
    this.mergedAutoFollow = nextAutoFollowAfterScroll(
      delta,
      next.isAtBottom,
      this.mergedPaused,
    );
    this.scheduleRender(true);
  }

  private scrollMergedToBottom(bodyHeight: number): void {
    this.mergedPaused = false;
    this.mergedPausedNewCount = 0;
    this.mergedAutoFollow = true;
    const items = this.getMergedItems();
    this.mergedSelectedIndex = Math.max(0, items.length - 1);
    this.mergedScrollTop = Math.max(0, items.length - bodyHeight);
    this.mergedScrollRowOffset = 0;
    this.scheduleRender(true);
  }

  private jumpToMergedError(
    direction: 1 | -1,
    bodyHeight: number,
  ): void {
    const items = this.getMergedItems();
    if (items.length === 0) return;

    const total = items.length;
    const idx = this.mergedSelectedIndex;
    for (let step = 1; step <= total; step++) {
      const candidate = (idx + direction * step + total) % total;
      if (
        items[candidate].entry.level === "error" &&
        !items[candidate].entry.isMarker
      ) {
        this.mergedAutoFollow = false;
        if (this.wrapLines) {
          const textWidth = this.getMergedTextWidth();
          const next = centerWrappedEntry(
            candidate,
            total,
            bodyHeight,
            (i) =>
              wrapLine(
                items[i].entry.raw.replace(/\t/g, "  "),
                textWidth,
              ).length,
          );
          this.mergedSelectedIndex = next.selectedIndex;
          this.mergedScrollTop = next.scrollTop;
          this.mergedScrollRowOffset = next.scrollRowOffset;
        } else {
          this.mergedSelectedIndex = candidate;
          this.mergedScrollTop = Math.max(
            0,
            Math.min(
              Math.max(0, total - bodyHeight),
              candidate - Math.floor(bodyHeight / 2),
            ),
          );
          this.mergedScrollRowOffset = 0;
        }
        this.scheduleRender(true);
        return;
      }
    }
    this.showToast("No ERROR lines in merged timeline");
  }

  private getPaneBodyHeight(paneIndex: number): number {
    const rect = this.lastRects[paneIndex];
    return rect ? Math.max(1, rect.height - 2) : 10;
  }

  private getPaneInnerWidth(paneIndex: number): number {
    const rect = this.lastRects[paneIndex];
    return rect
      ? Math.max(1, rect.width - 2)
      : Math.max(1, Math.max(40, process.stdout.columns || 80) - 2);
  }

  private scheduleRender(immediate = false): void {
    if (!this.running) return;
    if (immediate) {
      if (this.renderTimer) {
        clearTimeout(this.renderTimer);
        this.renderTimer = null;
      }
      this.renderScheduled = false;
      this.renderNow();
      return;
    }

    if (this.renderScheduled) return;
    this.renderScheduled = true;
    this.renderTimer = setTimeout(() => {
      this.renderScheduled = false;
      this.renderTimer = null;
      this.renderNow();
    }, RENDER_INTERVAL_MS);
  }

  private renderNow(): void {
    if (!this.running) return;

    const cols = Math.max(40, process.stdout.columns || 80);
    const rows = Math.max(10, process.stdout.rows || 24);

    const out: string[] = [];
    out.push(ANSI.syncStart);
    out.push(this.searchFocused ? ANSI.showCursor : ANSI.hideCursor);

    // 1. Top Search & Filter Bar (row 1)
    out.push(this.renderTopBar(cols));

    // 2. Pane Viewport Area (rows 2 .. rows - 1)
    const viewport: Rect = {
      x: 1,
      y: 2,
      width: cols,
      height: Math.max(3, rows - 2),
    };

    if (this.mergedMode) {
      this.lastRects = [viewport];
      out.push(this.renderMergedPane(viewport));
    } else {
      const rects = computePaneRects(
        this.panes.length,
        viewport,
        this.layoutMode,
        this.zoomedPaneIndex,
      );
      this.lastRects = rects;

      for (let i = 0; i < this.panes.length; i++) {
        const rect = rects[i];
        if (!rect) continue;
        out.push(this.renderPane(i, this.panes[i], rect));
      }
    }

    // 3. Bottom Keyhint / Toast Bar (row = rows)
    out.push(this.renderBottomBar(cols, rows));

    // 4. Optional Overlays
    if (this.inspector) {
      out.push(this.renderInspectorModal(cols, rows));
    } else if (this.showHelp) {
      out.push(this.renderHelpModal(cols, rows));
    }

    // Place cursor inside search bar when focused
    if (this.searchFocused && !this.inspector && !this.showHelp) {
      const prefixLen = 11; // " 🔍 Filter: "
      const cursorCol = Math.min(
        cols - 2,
        prefixLen + this.searchQuery.length + 1,
      );
      out.push(moveTo(1, cursorCol));
    }

    out.push(ANSI.syncEnd);
    process.stdout.write(out.join(""));
  }

  private renderTopBar(cols: number): string {
    const modeTag = this.useRegex
      ? ANSI.brightMagenta + "[RE]" + ANSI.reset + ANSI.bgDark
      : ANSI.gray + "[TXT]" + ANSI.reset + ANSI.bgDark;

    const levelTag =
      this.minLevel === "all"
        ? ANSI.gray + "LVL:ALL"
        : this.minLevel === "error"
          ? ANSI.brightRed + ANSI.bold + "LVL:ERR"
          : this.minLevel === "warn"
            ? ANSI.brightYellow + ANSI.bold + "LVL:WARN+"
            : ANSI.brightCyan + "LVL:INFO+";

    const layoutTag = this.mergedMode
      ? ANSI.brightMagenta + ANSI.bold + "MERGED"
      : this.zoomedPaneIndex !== null
        ? ANSI.brightYellow + ANSI.bold + "FULL TAB"
        : ANSI.cyan + this.layoutMode.toUpperCase();

    const wrapTag = this.wrapLines
      ? `${ANSI.brightGreen}${ANSI.bold}WRAP${ANSI.reset}${ANSI.bgDark} `
      : "";

    const notifyTag = this.notifyOnError
      ? `${ANSI.brightYellow}${ANSI.bold}NOTIFY${ANSI.reset}${ANSI.bgDark} `
      : "";

    const rightControls = ` ${modeTag} ${levelTag}${ANSI.reset}${ANSI.bgDark} ${ANSI.gray}|${ANSI.reset}${ANSI.bgDark} ${notifyTag}${wrapTag}${layoutTag}${ANSI.reset}${ANSI.bgDark} ${ANSI.gray}? help${ANSI.reset}${ANSI.bgDark} `;
    const rightLen = visibleLength(rightControls);

    const availLeft = Math.max(12, cols - rightLen);
    const label = this.searchFocused
      ? ANSI.brightCyan +
        ANSI.bold +
        " / Filter: " +
        ANSI.reset +
        ANSI.bgDark
      : ANSI.cyan + " / Filter: " + ANSI.reset + ANSI.bgDark;

    const queryMax = Math.max(4, availLeft - 11);
    const queryText = this.searchQuery
      ? ANSI.brightWhite + truncatePlain(this.searchQuery, queryMax)
      : ANSI.gray +
        truncatePlain("type / to search all panes…", queryMax);

    const leftPart = padAnsiRight(
      label + queryText + ANSI.reset + ANSI.bgDark,
      availLeft,
    );

    return (
      moveTo(1, 1) +
      ANSI.bgDark +
      leftPart +
      rightControls +
      ANSI.reset
    );
  }

  private renderPane(
    index: number,
    pane: PaneState,
    rect: Rect,
  ): string {
    const isActive = index === this.activePaneIndex;
    const borderColor = isActive ? ANSI.brightCyan : ANSI.gray;
    const innerW = Math.max(1, rect.width - 2);
    const bodyH = Math.max(1, rect.height - 2);

    const filtered = this.getFilteredEntries(pane);
    const totalFiltered = filtered.length;

    // Keep autoFollow pinned to bottom without clobbering a clicked line's selection
    if (pane.autoFollow && !pane.paused) {
      if (!this.wrapLines) {
        pane.scrollTop = Math.max(0, totalFiltered - bodyH);
        pane.scrollRowOffset = 0;
      }
      pane.selectedIndex = Math.max(
        0,
        Math.min(Math.max(0, totalFiltered - 1), pane.selectedIndex),
      );
    } else {
      pane.selectedIndex = Math.max(
        0,
        Math.min(Math.max(0, totalFiltered - 1), pane.selectedIndex),
      );
      if (!this.wrapLines) {
        pane.scrollTop = Math.max(
          0,
          Math.min(
            Math.max(0, totalFiltered - bodyH),
            pane.scrollTop,
          ),
        );
        pane.scrollRowOffset = 0;
      }
    }

    const buf: string[] = [];

    // --- Top border with Pane Header ---
    const statusBadge = pane.paused
      ? `${ANSI.brightYellow}⏸ PAUSED${pane.pausedNewCount > 0 ? ` +${pane.pausedNewCount}` : ""}${ANSI.reset}`
      : !pane.autoFollow
        ? `${ANSI.yellow}↕ SCROLL${ANSI.reset}`
        : pane.status === "live"
          ? `${ANSI.brightGreen}● LIVE${ANSI.reset}`
          : pane.status === "reconnecting"
            ? `${ANSI.brightCyan}↻ RECONNECT${ANSI.reset}`
            : pane.status === "connecting"
              ? `${ANSI.cyan}○ INIT${ANSI.reset}`
              : `${ANSI.brightRed}✕ STOPPED${ANSI.reset}`;

    const errBadge =
      pane.errorCount > 0
        ? ` ${ANSI.bgRed}${ANSI.brightWhite}${ANSI.bold} ! ${pane.errorCount} ${ANSI.reset}`
        : "";

    const countBadge =
      totalFiltered > 0
        ? ` ${ANSI.gray}${pane.selectedIndex + 1}/${totalFiltered}${ANSI.reset}`
        : ` ${ANSI.gray}0${ANSI.reset}`;

    const titlePlain = `[${index + 1}] ${pane.label}`;
    const titleColored = isActive
      ? `${ANSI.brightWhite}${ANSI.bold}${titlePlain}${ANSI.reset}`
      : `${ANSI.white}${titlePlain}${ANSI.reset}`;

    const headerContent = ` ${titleColored} ${statusBadge}${errBadge}${countBadge} `;
    const headerVisibleLen = visibleLength(headerContent);

    const isZoomed = this.zoomedPaneIndex === index;
    const fullBtnPlain = isZoomed ? " Esc: Split " : " Full ";
    const copyBtnPlain = " Copy ";

    const showFullBtn =
      this.panes.length > 1 &&
      (isZoomed || isActive) &&
      headerVisibleLen + fullBtnPlain.length + 2 <= innerW;
    const fullBtnReserve = showFullBtn ? fullBtnPlain.length + 1 : 0;

    const showCopyBtn =
      (isZoomed || isActive) &&
      headerVisibleLen + fullBtnReserve + copyBtnPlain.length + 2 <=
        innerW;
    const copyBtnReserve = showCopyBtn ? copyBtnPlain.length + 1 : 0;

    const copyBtnRendered = showCopyBtn
      ? `${ANSI.bgDarkActive}${ANSI.brightGreen}${copyBtnPlain}${ANSI.reset}${borderColor}─`
      : "";
    const fullBtnRendered = showFullBtn
      ? isZoomed
        ? `${ANSI.bgYellow}${ANSI.black}${ANSI.bold}${fullBtnPlain}${ANSI.reset}${borderColor}─`
        : `${ANSI.bgDarkActive}${ANSI.brightCyan}${fullBtnPlain}${ANSI.reset}${borderColor}─`
      : "";

    const totalBtnReserve = copyBtnReserve + fullBtnReserve;

    let topBar: string;
    if (headerVisibleLen + totalBtnReserve <= innerW) {
      topBar =
        borderColor +
        "┌" +
        ANSI.reset +
        headerContent +
        borderColor +
        "─".repeat(innerW - headerVisibleLen - totalBtnReserve) +
        copyBtnRendered +
        fullBtnRendered +
        "┐" +
        ANSI.reset;
    } else {
      const compact = truncatePlain(` ${titlePlain} `, innerW);
      topBar =
        borderColor +
        "┌" +
        ANSI.bold +
        compact +
        ANSI.reset +
        borderColor +
        "─".repeat(Math.max(0, innerW - compact.length)) +
        "┐" +
        ANSI.reset;
    }
    buf.push(moveTo(rect.y, rect.x) + topBar);

    // --- Body rows ---
    pane.renderedRowEntryIndices = [];
    pane.renderedRowTexts = [];

    if (totalFiltered === 0) {
      for (let row = 0; row < bodyH; row++) {
        const screenY = rect.y + 1 + row;
        let lineContent: string;
        if (row === 0) {
          const emptyMsg =
            pane.status === "reconnecting" && pane.statusMessage
              ? `Reconnecting… (${pane.statusMessage})`
              : pane.entries.length === 0
                ? `Waiting for logs from ${pane.subtitle}…`
                : `No lines matching filter (${pane.entries.length} total)`;
          lineContent =
            ANSI.dim + fitPlain(emptyMsg, innerW) + ANSI.reset;
        } else {
          lineContent = " ".repeat(innerW);
        }
        buf.push(
          moveTo(screenY, rect.x) +
            borderColor +
            "│" +
            ANSI.reset +
            lineContent +
            borderColor +
            "│" +
            ANSI.reset,
        );
      }
    } else if (this.wrapLines) {
      const visualRows = this.buildWrappedWindow(
        filtered,
        pane,
        bodyH,
        innerW,
      );
      for (let row = 0; row < bodyH; row++) {
        const screenY = rect.y + 1 + row;
        const vRow = visualRows[row];
        let lineContent: string;
        if (vRow) {
          pane.renderedRowEntryIndices.push(vRow.entryIdx);
          pane.renderedRowTexts.push(vRow.text + vRow.suffix);
          const isSelected =
            isActive && vRow.entryIdx === pane.selectedIndex;
          const selCols = getRowSelectionColumns(
            this.charSelection,
            index,
            row,
            innerW,
          );
          lineContent = this.formatStyledSegment(
            vRow.entry,
            vRow.text,
            vRow.suffix,
            innerW,
            isSelected,
            false,
            selCols,
          );
        } else {
          pane.renderedRowTexts.push("");
          lineContent = " ".repeat(innerW);
        }

        buf.push(
          moveTo(screenY, rect.x) +
            borderColor +
            "│" +
            ANSI.reset +
            lineContent +
            borderColor +
            "│" +
            ANSI.reset,
        );
      }
    } else {
      for (let row = 0; row < bodyH; row++) {
        const screenY = rect.y + 1 + row;
        const entryIdx = pane.scrollTop + row;
        let lineContent: string;

        if (entryIdx < totalFiltered) {
          pane.renderedRowEntryIndices.push(entryIdx);
          const entry = filtered[entryIdx];
          const isSelected =
            isActive && entryIdx === pane.selectedIndex;
          const selCols = getRowSelectionColumns(
            this.charSelection,
            index,
            row,
            innerW,
          );
          const unwrapped = this.formatUnwrappedRow(
            entry,
            innerW,
            isSelected,
            pane.scrollLeft,
            selCols,
          );
          pane.renderedRowTexts.push(unwrapped.plain);
          lineContent = unwrapped.styled;
        } else {
          pane.renderedRowTexts.push("");
          lineContent = " ".repeat(innerW);
        }

        buf.push(
          moveTo(screenY, rect.x) +
            borderColor +
            "│" +
            ANSI.reset +
            lineContent +
            borderColor +
            "│" +
            ANSI.reset,
        );
      }
    }

    // --- Bottom border with source path / status message + horizontal offset + clickable "↓ Bottom" action ---
    const showBottomBtn =
      (!pane.autoFollow || pane.paused) && innerW >= 16;
    const bottomBtnText = " ↓ Bottom ";
    const bottomBtnReserve = showBottomBtn
      ? bottomBtnText.length + 1
      : 0;

    const showHScroll = !this.wrapLines && pane.scrollLeft > 0;
    const hScrollText = showHScroll ? ` ↔ +${pane.scrollLeft} ` : "";
    const hScrollReserve =
      showHScroll &&
      innerW - bottomBtnReserve >= hScrollText.length + 6
        ? hScrollText.length + 1
        : 0;

    const footerInfo =
      pane.status === "reconnecting" && pane.statusMessage
        ? ` ↻ ${pane.statusMessage} `
        : ` ${pane.subtitle} `;
    const footerTrunc = truncatePlain(
      footerInfo,
      Math.max(0, innerW - 2 - bottomBtnReserve - hScrollReserve),
    );
    const leftDash = "─";
    const rightDashCount = Math.max(
      0,
      innerW -
        1 -
        footerTrunc.length -
        bottomBtnReserve -
        hScrollReserve,
    );

    const hScrollRendered =
      hScrollReserve > 0
        ? `${ANSI.brightYellow}${hScrollText}${ANSI.reset}${borderColor}─`
        : "";

    const bottomBtnRendered = showBottomBtn
      ? `${ANSI.bgCyan}${ANSI.black}${ANSI.bold}${bottomBtnText}${ANSI.reset}${borderColor}─`
      : "";

    buf.push(
      moveTo(rect.y + rect.height - 1, rect.x) +
        borderColor +
        "└" +
        leftDash +
        ANSI.dim +
        footerTrunc +
        ANSI.reset +
        borderColor +
        "─".repeat(rightDashCount) +
        hScrollRendered +
        bottomBtnRendered +
        "┘" +
        ANSI.reset,
    );

    return buf.join("");
  }

  private getWrappedEntryRows(
    entry: LogEntry,
    entryIdx: number,
    width: number,
  ): Array<{
    entryIdx: number;
    entry: LogEntry;
    text: string;
    suffix: string;
  }> {
    const rawSingle = entry.raw.replace(/\t/g, "  ");
    const stackSuffix =
      entry.continuation.length > 0
        ? ` [+${entry.continuation.length} lines]`
        : "";
    const wrapped = wrapLine(rawSingle, Math.max(1, width));
    const rows = wrapped.map((text) => ({
      entryIdx,
      entry,
      text,
      suffix: "",
    }));

    if (stackSuffix) {
      const last = rows[rows.length - 1];
      if (last && last.text.length + stackSuffix.length <= width) {
        last.suffix = stackSuffix;
      } else {
        rows.push({
          entryIdx,
          entry,
          text: "",
          suffix: truncatePlain(stackSuffix.trimStart(), width),
        });
      }
    }

    return rows;
  }

  private buildWrappedWindow(
    filtered: LogEntry[],
    pane: PaneState,
    bodyH: number,
    width: number,
  ): Array<{
    entryIdx: number;
    entry: LogEntry;
    text: string;
    suffix: string;
  }> {
    const total = filtered.length;
    if (total === 0) return [];

    const rowCache = new Map<
      number,
      Array<{
        entryIdx: number;
        entry: LogEntry;
        text: string;
        suffix: string;
      }>
    >();
    const getRows = (idx: number) => {
      let cached = rowCache.get(idx);
      if (!cached) {
        cached = this.getWrappedEntryRows(filtered[idx], idx, width);
        rowCache.set(idx, cached);
      }
      return cached;
    };
    const getRowCount = (idx: number) => getRows(idx).length;

    // Pin bottom of last entry when auto-following
    if (pane.autoFollow && !pane.paused) {
      const topPos = computeWrappedBottomTopPos(
        total,
        bodyH,
        getRowCount,
      );
      pane.scrollTop = topPos.entryIdx;
      pane.scrollRowOffset = topPos.rowOffset;
    } else {
      const next = ensureSelectedVisibleInWrappedWindow(
        {
          selectedIndex: pane.selectedIndex,
          scrollTop: pane.scrollTop,
          scrollRowOffset: pane.scrollRowOffset,
        },
        total,
        bodyH,
        getRowCount,
      );
      pane.selectedIndex = next.selectedIndex;
      pane.scrollTop = next.scrollTop;
      pane.scrollRowOffset = next.scrollRowOffset;
    }

    const out: Array<{
      entryIdx: number;
      entry: LogEntry;
      text: string;
      suffix: string;
    }> = [];
    for (
      let idx = pane.scrollTop;
      idx < total && out.length < bodyH;
      idx++
    ) {
      const entryRows = getRows(idx);
      const startRow =
        idx === pane.scrollTop ? pane.scrollRowOffset : 0;
      for (
        let r = startRow;
        r < entryRows.length && out.length < bodyH;
        r++
      ) {
        out.push(entryRows[r]);
      }
    }

    return out;
  }

  private formatUnwrappedRow(
    entry: LogEntry,
    width: number,
    isSelected: boolean,
    scrollLeft: number,
    selCols: { lo: number; hi: number } | null = null,
  ): { styled: string; plain: string } {
    const stackSuffix =
      entry.continuation.length > 0
        ? ` [+${entry.continuation.length} lines]`
        : "";
    const rawSingle = entry.raw.replace(/\t/g, "  ");

    if (scrollLeft <= 0) {
      const availForMain = Math.max(1, width - stackSuffix.length);
      const truncatedMain = truncatePlain(rawSingle, availForMain);
      return {
        plain: truncatedMain + stackSuffix,
        styled: this.formatStyledSegment(
          entry,
          truncatedMain,
          stackSuffix,
          width,
          isSelected,
          false,
          selCols,
        ),
      };
    }

    const combined = rawSingle + stackSuffix;
    const hasLeftOverflow = combined.length > 0;
    const contentWidth = Math.max(
      1,
      width - (hasLeftOverflow ? 1 : 0),
    );
    const sliced =
      scrollLeft < combined.length ? combined.slice(scrollLeft) : "";
    const truncated = truncatePlain(sliced, contentWidth);

    return {
      plain: (hasLeftOverflow ? "◀" : "") + truncated,
      styled: this.formatStyledSegment(
        entry,
        truncated,
        "",
        width,
        isSelected,
        hasLeftOverflow,
        selCols,
      ),
    };
  }

  private formatStyledSegment(
    entry: LogEntry,
    mainText: string,
    suffixText: string,
    width: number,
    isSelected: boolean,
    showLeftArrow: boolean,
    selCols: { lo: number; hi: number } | null = null,
  ): string {
    const leftPrefixLen = showLeftArrow ? 1 : 0;
    const padLen = Math.max(
      0,
      width - leftPrefixLen - mainText.length - suffixText.length,
    );

    const baseBg = isSelected ? ANSI.bgDarkActive : "";

    if (entry.isMarker) {
      const markerText = fitPlain(
        mainText,
        Math.max(1, width - leftPrefixLen),
      );
      return (
        (showLeftArrow ? baseBg + ANSI.dim + ANSI.cyan + "◀" : "") +
        baseBg +
        ANSI.brightMagenta +
        ANSI.bold +
        markerText +
        ANSI.reset
      );
    }

    const levelColor =
      entry.level === "error"
        ? ANSI.brightRed
        : entry.level === "warn"
          ? ANSI.brightYellow
          : entry.level === "info"
            ? ANSI.brightCyan
            : entry.level === "debug"
              ? ANSI.gray
              : ANSI.white;

    // When a character-level selection overlaps this row, render the exact selected slice in inverse cyan
    if (selCols) {
      const fullPlain = fitPlain(
        (showLeftArrow ? "◀" : "") + mainText + suffixText,
        width,
      );
      const lo = Math.max(0, Math.min(width, selCols.lo));
      const hi = Math.max(lo, Math.min(width, selCols.hi + 1));
      const before = fullPlain.slice(0, lo);
      const selected = fullPlain.slice(lo, hi);
      const after = fullPlain.slice(hi);
      return (
        baseBg +
        levelColor +
        before +
        ANSI.bgCyan +
        ANSI.black +
        ANSI.bold +
        selected +
        ANSI.reset +
        baseBg +
        levelColor +
        after +
        ANSI.reset
      );
    }

    const leftArrow = showLeftArrow
      ? baseBg + ANSI.dim + ANSI.cyan + "◀"
      : "";

    let renderedMain: string;
    if (this.searchQuery && mainText.length > 0) {
      renderedMain = highlightMatches(
        mainText,
        this.searchQuery,
        this.useRegex,
        baseBg + levelColor,
      );
    } else {
      renderedMain = baseBg + levelColor + mainText;
    }

    const renderedSuffix = suffixText
      ? baseBg + ANSI.dim + ANSI.magenta + suffixText
      : "";

    return (
      leftArrow +
      renderedMain +
      renderedSuffix +
      baseBg +
      " ".repeat(padLen) +
      ANSI.reset
    );
  }

  private renderMergedPane(rect: Rect): string {
    const borderColor = ANSI.brightMagenta;
    const innerW = Math.max(1, rect.width - 2);
    const bodyH = Math.max(1, rect.height - 2);

    const items = this.getMergedItems();
    const total = items.length;

    if (this.mergedAutoFollow && !this.mergedPaused) {
      if (!this.wrapLines) {
        this.mergedScrollTop = Math.max(0, total - bodyH);
        this.mergedScrollRowOffset = 0;
      }
      this.mergedSelectedIndex = Math.max(0, total - 1);
    } else {
      this.mergedSelectedIndex = Math.max(
        0,
        Math.min(Math.max(0, total - 1), this.mergedSelectedIndex),
      );
      if (!this.wrapLines) {
        this.mergedScrollTop = Math.max(
          0,
          Math.min(Math.max(0, total - bodyH), this.mergedScrollTop),
        );
        this.mergedScrollRowOffset = 0;
      }
    }

    const buf: string[] = [];

    const statusBadge = this.mergedPaused
      ? `${ANSI.brightYellow}⏸ PAUSED${this.mergedPausedNewCount > 0 ? ` +${this.mergedPausedNewCount}` : ""}${ANSI.reset}`
      : !this.mergedAutoFollow
        ? `${ANSI.yellow}↕ SCROLL${ANSI.reset}`
        : `${ANSI.brightGreen}● LIVE${ANSI.reset}`;

    const totalErrors = this.panes.reduce(
      (sum, p) => sum + p.errorCount,
      0,
    );
    const errBadge =
      totalErrors > 0
        ? ` ${ANSI.bgRed}${ANSI.brightWhite}${ANSI.bold} ! ${totalErrors} ${ANSI.reset}`
        : "";

    const countBadge =
      total > 0
        ? ` ${ANSI.gray}${this.mergedSelectedIndex + 1}/${total}${ANSI.reset}`
        : ` ${ANSI.gray}0${ANSI.reset}`;

    const title = `${ANSI.brightWhite}${ANSI.bold}Merged Timeline (${this.panes.length} sources)${ANSI.reset}`;
    const headerContent = ` ${title} ${statusBadge}${errBadge}${countBadge} `;
    const headerVisibleLen = visibleLength(headerContent);

    const topBar =
      headerVisibleLen <= innerW
        ? borderColor +
          "┌" +
          ANSI.reset +
          headerContent +
          borderColor +
          "─".repeat(innerW - headerVisibleLen) +
          "┐" +
          ANSI.reset
        : borderColor +
          "┌" +
          ANSI.bold +
          truncatePlain(" Merged Timeline ", innerW) +
          ANSI.reset +
          borderColor +
          "─".repeat(Math.max(0, innerW - Math.min(innerW, 17))) +
          "┐" +
          ANSI.reset;
    buf.push(moveTo(rect.y, rect.x) + topBar);

    this.mergedRenderedRowIndices = [];

    if (total === 0) {
      for (let row = 0; row < bodyH; row++) {
        const screenY = rect.y + 1 + row;
        const lineContent =
          row === 0
            ? ANSI.dim +
              fitPlain(
                "Waiting for logs across all sources…",
                innerW,
              ) +
              ANSI.reset
            : " ".repeat(innerW);
        buf.push(
          moveTo(screenY, rect.x) +
            borderColor +
            "│" +
            ANSI.reset +
            lineContent +
            borderColor +
            "│" +
            ANSI.reset,
        );
      }
    } else {
      // Build visual rows (supporting both wrapped and unwrapped modes)
      const visualRows: Array<{
        itemIdx: number;
        item: MergedItem;
        text: string;
        suffix: string;
        showPrefix: boolean;
      }> = [];

      const maxLabelLen = Math.min(
        22,
        Math.max(6, ...this.panes.map((p) => p.label.length)),
      );
      const prefixWidth = maxLabelLen + 3; // "[label] "

      if (this.wrapLines) {
        const textWidth = this.getMergedTextWidth(innerW);
        const rowCache = new Map<number, typeof visualRows>();
        const buildItemRows = (idx: number) => {
          let cached = rowCache.get(idx);
          if (cached) return cached;
          const item = items[idx];
          const rawSingle = item.entry.raw.replace(/\t/g, "  ");
          const suffix =
            item.entry.continuation.length > 0
              ? ` [+${item.entry.continuation.length} lines]`
              : "";
          const wrapped = wrapLine(rawSingle, textWidth);
          cached = wrapped.map((text, wi) => ({
            itemIdx: idx,
            item,
            text,
            suffix: wi === wrapped.length - 1 ? suffix : "",
            showPrefix: wi === 0,
          }));
          rowCache.set(idx, cached);
          return cached;
        };
        const getRowCount = (idx: number) =>
          buildItemRows(idx).length;

        if (this.mergedAutoFollow && !this.mergedPaused) {
          const topPos = computeWrappedBottomTopPos(
            total,
            bodyH,
            getRowCount,
          );
          this.mergedScrollTop = topPos.entryIdx;
          this.mergedScrollRowOffset = topPos.rowOffset;
          this.mergedSelectedIndex = total - 1;
        } else {
          const next = ensureSelectedVisibleInWrappedWindow(
            {
              selectedIndex: this.mergedSelectedIndex,
              scrollTop: this.mergedScrollTop,
              scrollRowOffset: this.mergedScrollRowOffset,
            },
            total,
            bodyH,
            getRowCount,
          );
          this.mergedSelectedIndex = next.selectedIndex;
          this.mergedScrollTop = next.scrollTop;
          this.mergedScrollRowOffset = next.scrollRowOffset;
        }

        for (
          let idx = this.mergedScrollTop;
          idx < total && visualRows.length < bodyH;
          idx++
        ) {
          const itemRows = buildItemRows(idx);
          const startRow =
            idx === this.mergedScrollTop
              ? this.mergedScrollRowOffset
              : 0;
          for (
            let r = startRow;
            r < itemRows.length && visualRows.length < bodyH;
            r++
          ) {
            visualRows.push(itemRows[r]);
          }
        }
      } else {
        for (let row = 0; row < bodyH; row++) {
          const idx = this.mergedScrollTop + row;
          if (idx >= total) break;
          const item = items[idx];
          const rawSingle = item.entry.raw.replace(/\t/g, "  ");
          const suffix =
            item.entry.continuation.length > 0
              ? ` [+${item.entry.continuation.length} lines]`
              : "";
          visualRows.push({
            itemIdx: idx,
            item,
            text: rawSingle,
            suffix,
            showPrefix: true,
          });
        }
      }

      for (let row = 0; row < bodyH; row++) {
        const screenY = rect.y + 1 + row;
        const vRow = visualRows[row];
        let lineContent: string;

        if (!vRow) {
          lineContent = " ".repeat(innerW);
        } else {
          this.mergedRenderedRowIndices.push(vRow.itemIdx);
          const isSelected =
            vRow.itemIdx === this.mergedSelectedIndex;
          const baseBg = isSelected ? ANSI.bgDarkActive : "";

          if (vRow.item.entry.isMarker) {
            lineContent =
              baseBg +
              ANSI.brightMagenta +
              ANSI.bold +
              fitPlain(vRow.text, innerW) +
              ANSI.reset;
          } else {
            const labelPadded = fitPlain(
              vRow.item.paneLabel,
              maxLabelLen,
            );
            const prefixStyled = vRow.showPrefix
              ? `${baseBg}${vRow.item.sourceColor}[${labelPadded}]${ANSI.reset}${baseBg} `
              : `${baseBg}${" ".repeat(prefixWidth)}`;

            const availW = Math.max(1, innerW - prefixWidth);
            let segment: string;
            if (!this.wrapLines && this.mergedScrollLeft > 0) {
              const combined = vRow.text + vRow.suffix;
              const contentW = Math.max(1, availW - 1);
              const sliced =
                this.mergedScrollLeft < combined.length
                  ? combined.slice(this.mergedScrollLeft)
                  : "";
              segment = this.formatStyledSegment(
                vRow.item.entry,
                truncatePlain(sliced, contentW),
                "",
                availW,
                isSelected,
                true,
              );
            } else {
              const mainTrunc = truncatePlain(
                vRow.text,
                Math.max(1, availW - vRow.suffix.length),
              );
              segment = this.formatStyledSegment(
                vRow.item.entry,
                mainTrunc,
                vRow.suffix,
                availW,
                isSelected,
                false,
              );
            }
            lineContent = prefixStyled + segment;
          }
        }

        buf.push(
          moveTo(screenY, rect.x) +
            borderColor +
            "│" +
            ANSI.reset +
            lineContent +
            borderColor +
            "│" +
            ANSI.reset,
        );
      }
    }

    // Bottom border
    const showBottomBtn =
      (!this.mergedAutoFollow || this.mergedPaused) && innerW >= 16;
    const bottomBtnText = " ↓ Bottom ";
    const bottomBtnReserve = showBottomBtn
      ? bottomBtnText.length + 1
      : 0;
    const showHScroll = !this.wrapLines && this.mergedScrollLeft > 0;
    const hScrollText = showHScroll
      ? ` ↔ +${this.mergedScrollLeft} `
      : "";
    const hScrollReserve =
      showHScroll &&
      innerW - bottomBtnReserve >= hScrollText.length + 6
        ? hScrollText.length + 1
        : 0;

    const footerInfo = " Press M or Esc to return to split panes ";
    const footerTrunc = truncatePlain(
      footerInfo,
      Math.max(0, innerW - 2 - bottomBtnReserve - hScrollReserve),
    );
    const rightDashCount = Math.max(
      0,
      innerW -
        1 -
        footerTrunc.length -
        bottomBtnReserve -
        hScrollReserve,
    );

    const hScrollRendered =
      hScrollReserve > 0
        ? `${ANSI.brightYellow}${hScrollText}${ANSI.reset}${borderColor}─`
        : "";
    const bottomBtnRendered = showBottomBtn
      ? `${ANSI.bgCyan}${ANSI.black}${ANSI.bold}${bottomBtnText}${ANSI.reset}${borderColor}─`
      : "";

    buf.push(
      moveTo(rect.y + rect.height - 1, rect.x) +
        borderColor +
        "└─" +
        ANSI.dim +
        footerTrunc +
        ANSI.reset +
        borderColor +
        "─".repeat(rightDashCount) +
        hScrollRendered +
        bottomBtnRendered +
        "┘" +
        ANSI.reset,
    );

    return buf.join("");
  }

  private renderBottomBar(cols: number, rows: number): string {
    if (this.toastMessage) {
      const msg = ` ✓ ${this.toastMessage} `;
      return (
        moveTo(rows, 1) +
        ANSI.bgCyan +
        ANSI.black +
        ANSI.bold +
        fitPlain(msg, cols) +
        ANSI.reset
      );
    }

    const hints = this.searchFocused
      ? " [SEARCH] Type to filter (!term excludes)  |  Ctrl+R: regex  |  Ctrl+U: clear  |  Enter/Esc: done"
      : this.inspector
        ? " [ENTRY VIEW] ← or Esc: back to logs  |  ↑↓/j/k:scroll  PgUp/PgDn  g/G:top/bottom  y:copy"
        : this.zoomedPaneIndex !== null
          ? " [FULL TAB] Esc or f: back to split  |  /:search  ↑↓←→:scroll  W:wrap  b:bottom  Space:pause  m:mark  s:export  Enter:inspect  ?:help  q:quit"
          : " /:search(!excl)  f:full-tab  ↑↓←→:scroll  W:wrap  b/B:bottom  Space:pause  m:mark  c/C:clear  M:merge  s/S:export  o:notify  ?:help  q:quit";

    return (
      moveTo(rows, 1) +
      ANSI.bgDark +
      ANSI.gray +
      fitPlain(hints, cols) +
      ANSI.reset
    );
  }

  private renderInspectorModal(cols: number, rows: number): string {
    if (!this.inspector) return "";
    const { startX, startY, modalW, modalH, innerW, bodyH } =
      this.getInspectorMetrics(cols, rows, this.inspector.fullView);
    this.syncInspectorLines(innerW);

    const lines = this.inspector.lines;
    const total = lines.length;
    const maxScroll = Math.max(0, total - bodyH);
    this.inspector.scrollTop = Math.max(
      0,
      Math.min(maxScroll, this.inspector.scrollTop),
    );

    const out: string[] = [];

    if (this.inspector.fullView) {
      const borderColor = ANSI.brightCyan;
      const paneInnerW = Math.max(1, modalW - 2);
      const extraTag =
        this.inspector.entry.continuation.length > 0
          ? ` (+${this.inspector.entry.continuation.length} lines)`
          : "";
      const titlePlain = ` ${this.inspector.paneLabel} [${this.inspector.entry.level.toUpperCase()}]${extraTag} `;
      const backBtnPlain = " ← Esc: Back ";
      const showBackBtn =
        titlePlain.length + backBtnPlain.length + 2 <= paneInnerW;
      const backBtnReserve = showBackBtn
        ? backBtnPlain.length + 1
        : 0;
      const titleTrunc = truncatePlain(
        titlePlain,
        Math.max(1, paneInnerW - backBtnReserve),
      );
      const backBtnRendered = showBackBtn
        ? `${ANSI.bgYellow}${ANSI.black}${ANSI.bold}${backBtnPlain}${ANSI.reset}${borderColor}─`
        : "";

      out.push(
        moveTo(startY, startX) +
          borderColor +
          "┌" +
          ANSI.bold +
          ANSI.brightWhite +
          titleTrunc +
          ANSI.reset +
          borderColor +
          "─".repeat(
            Math.max(
              0,
              paneInnerW - titleTrunc.length - backBtnReserve,
            ),
          ) +
          backBtnRendered +
          "┐" +
          ANSI.reset,
      );

      for (let r = 0; r < bodyH; r++) {
        const lineIdx = this.inspector.scrollTop + r;
        const text = lineIdx < total ? lines[lineIdx] : "";
        const color =
          this.inspector.entry.level === "error" &&
          r === 0 &&
          this.inspector.scrollTop === 0
            ? ANSI.brightRed
            : text.trimStart().startsWith("#") ||
                text.trimStart().startsWith("at ")
              ? ANSI.yellow
              : ANSI.white;

        out.push(
          moveTo(startY + 1 + r, startX) +
            borderColor +
            "│ " +
            color +
            fitPlain(text, innerW) +
            ANSI.reset +
            borderColor +
            " │" +
            ANSI.reset,
        );
      }

      const startLine = total > 0 ? this.inspector.scrollTop + 1 : 0;
      const endLine = Math.min(
        total,
        this.inspector.scrollTop + bodyH,
      );
      const posInfo = ` Lines ${startLine}-${endLine} of ${total}  |  ↑↓:scroll  y:copy  ←/Esc:back `;
      const posTrunc = truncatePlain(
        posInfo,
        Math.max(0, paneInnerW - 1),
      );
      out.push(
        moveTo(startY + modalH - 1, startX) +
          borderColor +
          "└─" +
          ANSI.gray +
          posTrunc +
          ANSI.reset +
          borderColor +
          "─".repeat(Math.max(0, paneInnerW - 1 - posTrunc.length)) +
          "┘" +
          ANSI.reset,
      );

      return out.join("");
    }

    const title = ` Inspect Entry #${this.inspector.entry.id} (${this.inspector.paneLabel}) [${this.inspector.entry.level.toUpperCase()}] `;
    const titleTrunc = truncatePlain(title, modalW - 4);

    out.push(
      moveTo(startY, startX) +
        ANSI.bgBlack +
        ANSI.brightCyan +
        "╔═" +
        ANSI.bold +
        titleTrunc +
        ANSI.reset +
        ANSI.bgBlack +
        ANSI.brightCyan +
        "═".repeat(Math.max(0, modalW - 3 - titleTrunc.length)) +
        "╗" +
        ANSI.reset,
    );

    for (let r = 0; r < bodyH; r++) {
      const lineIdx = this.inspector.scrollTop + r;
      const text = lineIdx < total ? lines[lineIdx] : "";
      const color =
        this.inspector.entry.level === "error" &&
        r === 0 &&
        this.inspector.scrollTop === 0
          ? ANSI.brightRed
          : text.trimStart().startsWith("#") ||
              text.trimStart().startsWith("at ")
            ? ANSI.yellow
            : ANSI.white;

      out.push(
        moveTo(startY + 1 + r, startX) +
          ANSI.bgBlack +
          ANSI.brightCyan +
          "║ " +
          color +
          fitPlain(text, innerW) +
          ANSI.brightCyan +
          " ║" +
          ANSI.reset,
      );
    }

    const posInfo = ` Lines ${this.inspector.scrollTop + 1}-${Math.min(total, this.inspector.scrollTop + bodyH)} of ${total}  |  ↑↓:scroll  y:copy  ←/Esc:close `;
    out.push(
      moveTo(startY + modalH - 2, startX) +
        ANSI.bgBlack +
        ANSI.brightCyan +
        "╟" +
        "─".repeat(modalW - 2) +
        "╢" +
        ANSI.reset,
    );
    out.push(
      moveTo(startY + modalH - 1, startX) +
        ANSI.bgBlack +
        ANSI.brightCyan +
        "╚" +
        ANSI.gray +
        fitPlain(posInfo, modalW - 2) +
        ANSI.brightCyan +
        "╝" +
        ANSI.reset,
    );

    return out.join("");
  }

  private renderHelpModal(cols: number, rows: number): string {
    const helpLines = [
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

    const modalW = Math.min(cols - 4, 76);
    const modalH = Math.min(rows - 2, helpLines.length + 4);
    const startX = Math.max(1, Math.floor((cols - modalW) / 2) + 1);
    const startY = Math.max(1, Math.floor((rows - modalH) / 2) + 1);
    const innerW = modalW - 4;

    const out: string[] = [];
    const title = " tail-logs Keyboard Shortcuts ";
    out.push(
      moveTo(startY, startX) +
        ANSI.bgBlack +
        ANSI.brightCyan +
        "╔═" +
        ANSI.bold +
        title +
        ANSI.reset +
        ANSI.bgBlack +
        ANSI.brightCyan +
        "═".repeat(Math.max(0, modalW - 3 - title.length)) +
        "╗" +
        ANSI.reset,
    );

    const bodyH = modalH - 3;
    for (let i = 0; i < bodyH; i++) {
      const line = helpLines[i] ?? "";
      const isHeader = line.length > 0 && !line.startsWith(" ");
      out.push(
        moveTo(startY + 1 + i, startX) +
          ANSI.bgBlack +
          ANSI.brightCyan +
          "║ " +
          (isHeader ? ANSI.brightYellow + ANSI.bold : ANSI.white) +
          fitPlain(line, innerW) +
          ANSI.reset +
          ANSI.bgBlack +
          ANSI.brightCyan +
          " ║" +
          ANSI.reset,
      );
    }

    const footer = " Press Esc, ?, or Enter to close ";
    out.push(
      moveTo(startY + modalH - 1, startX) +
        ANSI.bgBlack +
        ANSI.brightCyan +
        "╚" +
        ANSI.gray +
        fitPlain(footer, modalW - 2) +
        ANSI.brightCyan +
        "╝" +
        ANSI.reset,
    );

    return out.join("");
  }
}
