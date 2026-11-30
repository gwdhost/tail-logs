export type LogSourceType = "file" | "docker" | "docker-logs";

export interface FileLogSource {
  type: "file";
  path: string;
  name?: string;
  tailLines?: number;
}

export interface DockerFileLogSource {
  type: "docker";
  container: string;
  path?: string;
  name?: string;
  tailLines?: number;
}

export interface DockerLogsSource {
  type: "docker-logs";
  container: string;
  name?: string;
  tailLines?: number;
}

export type LogSourceConfig =
  | FileLogSource
  | DockerFileLogSource
  | DockerLogsSource;

export type LogLevel =
  | "error"
  | "warn"
  | "info"
  | "debug"
  | "unknown";

export type StreamStatus =
  | "connecting"
  | "live"
  | "reconnecting"
  | "stopped"
  | "error";

export type LayoutMode = "vertical" | "horizontal" | "grid";

export interface LogEntry {
  id: number;
  raw: string;
  /** Continuation lines (e.g. stack trace lines) attached to this entry */
  continuation: string[];
  level: LogLevel;
  timestamp?: string;
  receivedAt: number;
  /** Synthetic request marker divider inserted by user */
  isMarker?: boolean;
}

export interface DockerContainerInfo {
  name: string;
  image: string;
  status: string;
  state: string;
  running: boolean;
}

export interface DirEntry {
  name: string;
  isDir: boolean;
  fullPath: string;
}
