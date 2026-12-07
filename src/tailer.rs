use std::fs::File;
use std::io::{self, Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

use tokio::io::AsyncReadExt;
use tokio::sync::mpsc;
use tokio::task::JoinHandle;

use crate::config::LogSourceConfig;
use crate::docker::resolve_container;
use crate::parser::{detect_log_level, extract_timestamp, is_continuation_line};
use crate::types::{LogEntry, StreamStatus};
use crate::util::{now_ms, resolve_path, shell_quote};

pub const DEFAULT_TAIL_LINES: u64 = 200;
const MAX_RECONNECT_DELAY_MS: f64 = 10_000.0;
const FILE_POLL_INTERVAL: Duration = Duration::from_millis(200);
const MAX_READ_PER_POLL: u64 = 4 * 1024 * 1024;

#[derive(Debug, Clone, PartialEq)]
pub enum StreamEvent {
    /// A new log record
    Entry(LogEntry),
    /// A stack trace / indented continuation line for the previous record of this stream
    Continuation(String),
    Status(StreamStatus, Option<String>),
}

pub type StreamSender = mpsc::UnboundedSender<(u64, StreamEvent)>;

/// Splits a byte stream into complete lines (UTF-8 safe across chunk boundaries).
#[derive(Default)]
pub struct LineSplitter {
    buf: Vec<u8>,
}

impl LineSplitter {
    pub fn push(&mut self, data: &[u8]) -> Vec<String> {
        self.buf.extend_from_slice(data);
        let mut lines = Vec::new();
        let mut start = 0;
        while let Some(rel) = self.buf[start..].iter().position(|b| *b == b'\n') {
            let end = start + rel;
            let mut line = &self.buf[start..end];
            if line.last() == Some(&b'\r') {
                line = &line[..line.len() - 1];
            }
            lines.push(String::from_utf8_lossy(line).into_owned());
            start = end + 1;
        }
        self.buf.drain(..start);
        lines
    }
}

/// Groups raw lines into log records, attaching stack-trace continuation lines.
#[derive(Default)]
pub struct EntryBuilder {
    next_id: i64,
    has_last: bool,
}

impl EntryBuilder {
    pub fn new() -> Self {
        EntryBuilder {
            next_id: 1,
            has_last: false,
        }
    }

    pub fn process_line(&mut self, line: String) -> Option<StreamEvent> {
        if line.is_empty() {
            return None;
        }
        if self.has_last && is_continuation_line(&line) {
            return Some(StreamEvent::Continuation(line));
        }
        let entry = LogEntry {
            id: self.next_id,
            level: detect_log_level(&line),
            timestamp: extract_timestamp(&line),
            raw: line,
            continuation: Vec::new(),
            received_at: now_ms(),
            is_marker: false,
        };
        self.next_id += 1;
        self.has_last = true;
        Some(StreamEvent::Entry(entry))
    }
}

/// Read the last `n` lines of a file. Returns the bytes of those lines and the file length read up to.
pub fn read_last_lines(file: &mut File, n: u64) -> io::Result<(Vec<u8>, u64)> {
    const CHUNK: u64 = 64 * 1024;
    let len = file.metadata()?.len();
    if n == 0 || len == 0 {
        return Ok((Vec::new(), len));
    }

    let mut pos = len;
    let mut data: Vec<u8> = Vec::new();
    let mut newlines: u64 = 0;
    while pos > 0 {
        let read = CHUNK.min(pos);
        pos -= read;
        file.seek(SeekFrom::Start(pos))?;
        let mut chunk = vec![0u8; read as usize];
        file.read_exact(&mut chunk)?;
        newlines += chunk.iter().filter(|b| **b == b'\n').count() as u64;
        chunk.extend_from_slice(&data);
        data = chunk;
        if newlines > n {
            break;
        }
    }

    let ends_with_newline = data.last() == Some(&b'\n');
    let mut lines: Vec<&[u8]> = data.split(|b| *b == b'\n').collect();
    if ends_with_newline {
        lines.pop();
    }
    if pos > 0 && !lines.is_empty() {
        // First piece is a partial line from the middle of the file
        lines.remove(0);
    }
    let keep = lines.len().saturating_sub(n as usize);
    let mut out = lines[keep..].join(&b'\n');
    if ends_with_newline && !out.is_empty() {
        out.push(b'\n');
    }
    Ok((out, len))
}

/// Read the last `n` lines of a local file as text (`tail -n N file`).
pub fn tail_file_text(path: &Path, n: u64) -> io::Result<String> {
    let mut file = File::open(path)?;
    let (bytes, _) = read_last_lines(&mut file, n)?;
    Ok(String::from_utf8_lossy(&bytes).into_owned())
}

/// Identifies the underlying file (like dev + inode) so rotation can be detected.
#[cfg(unix)]
fn file_identity(file: &File) -> io::Result<(u64, u64)> {
    use std::os::unix::fs::MetadataExt;
    let meta = file.metadata()?;
    Ok((meta.dev(), meta.ino()))
}

#[cfg(unix)]
fn path_identity(path: &Path) -> io::Result<(u64, u64)> {
    use std::os::unix::fs::MetadataExt;
    let meta = std::fs::metadata(path)?;
    Ok((meta.dev(), meta.ino()))
}

/// Volume serial + file index. Creation time can't be used: NTFS "tunneling" gives a file
/// re-created under a just-renamed name the old file's creation time.
#[cfg(windows)]
fn file_identity(file: &File) -> io::Result<(u64, u64)> {
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::Storage::FileSystem::{
        BY_HANDLE_FILE_INFORMATION, GetFileInformationByHandle,
    };
    // SAFETY: the handle is valid for the lifetime of `file`, and `info` is a plain C struct.
    let mut info: BY_HANDLE_FILE_INFORMATION = unsafe { std::mem::zeroed() };
    if unsafe { GetFileInformationByHandle(file.as_raw_handle(), &mut info) } == 0 {
        return Err(io::Error::last_os_error());
    }
    let index = (u64::from(info.nFileIndexHigh) << 32) | u64::from(info.nFileIndexLow);
    Ok((u64::from(info.dwVolumeSerialNumber), index))
}

#[cfg(windows)]
fn path_identity(path: &Path) -> io::Result<(u64, u64)> {
    // std opens with FILE_SHARE_DELETE, so this never blocks the writer from rotating the file.
    file_identity(&File::open(path)?)
}

pub fn docker_exec_tail_script(path: &str, tail_lines: u64) -> String {
    let quoted = shell_quote(path);
    let escaped = path.replace('\'', "'\\''");
    // Try `tail -F` first, fall back to `tail -f` (some minimal BusyBox builds lack -F)
    format!(
        "if [ ! -e {quoted} ]; then echo \"File not found: {escaped}\" >&2; exit 2; fi; tail -n {tail_lines} -F {quoted} 2>/dev/null || tail -n {tail_lines} -f {quoted}"
    )
}

struct Emitter {
    id: u64,
    tx: StreamSender,
    builder: EntryBuilder,
    reconnect_attempt: u32,
}

impl Emitter {
    fn status(&self, status: StreamStatus, message: Option<String>) {
        let _ = self
            .tx
            .send((self.id, StreamEvent::Status(status, message)));
    }

    fn mark_live(&mut self, got_data: &mut bool) {
        if !*got_data {
            *got_data = true;
            self.reconnect_attempt = 0;
            self.status(StreamStatus::Live, None);
        }
    }

    fn lines(&mut self, lines: Vec<String>) {
        for line in lines {
            if let Some(ev) = self.builder.process_line(line) {
                let _ = self.tx.send((self.id, ev));
            }
        }
    }
}

/// Tails a single log source (local file, file inside a Docker container, or Docker stdout/stderr)
/// with automatic reconnect on container restarts / missing files and log rotation support.
pub struct LogSourceStream {
    id: u64,
    tx: StreamSender,
    handle: Option<JoinHandle<()>>,
}

impl LogSourceStream {
    /// Spawn the tail task. Must be called from within a Tokio runtime.
    pub fn start(id: u64, config: LogSourceConfig, cwd: PathBuf, tx: StreamSender) -> Self {
        let emitter = Emitter {
            id,
            tx: tx.clone(),
            builder: EntryBuilder::new(),
            reconnect_attempt: 0,
        };
        let handle = tokio::spawn(stream_task(config, cwd, emitter));
        LogSourceStream {
            id,
            tx,
            handle: Some(handle),
        }
    }

    pub fn stop(&mut self) {
        if let Some(handle) = self.handle.take() {
            handle.abort();
            let _ = self
                .tx
                .send((self.id, StreamEvent::Status(StreamStatus::Stopped, None)));
        }
    }
}

impl Drop for LogSourceStream {
    fn drop(&mut self) {
        if let Some(handle) = self.handle.take() {
            handle.abort();
        }
    }
}

async fn stream_task(config: LogSourceConfig, cwd: PathBuf, mut em: Emitter) {
    let tail_lines = config.tail_lines().unwrap_or(DEFAULT_TAIL_LINES);
    loop {
        em.status(
            if em.reconnect_attempt > 0 {
                StreamStatus::Reconnecting
            } else {
                StreamStatus::Connecting
            },
            None,
        );

        let reason = match &config {
            LogSourceConfig::File { path, .. } => {
                run_file(&resolve_path(&cwd, path), path, tail_lines, &mut em).await
            }
            LogSourceConfig::DockerLogs { .. } | LogSourceConfig::Docker { path: None, .. } => {
                let candidates = config.containers();
                match resolve_container(&candidates).await {
                    Ok(container) => {
                        let args = vec![
                            "logs".to_string(),
                            "--tail".to_string(),
                            tail_lines.to_string(),
                            "-f".to_string(),
                            container,
                        ];
                        run_process("docker", &args, true, &mut em).await
                    }
                    Err(err) => err,
                }
            }
            LogSourceConfig::Docker {
                path: Some(path), ..
            } => {
                let candidates = config.containers();
                match resolve_container(&candidates).await {
                    Ok(container) => {
                        let args = vec![
                            "exec".to_string(),
                            container,
                            "sh".to_string(),
                            "-c".to_string(),
                            docker_exec_tail_script(path, tail_lines),
                        ];
                        run_process("docker", &args, false, &mut em).await
                    }
                    Err(err) => err,
                }
            }
        };

        em.reconnect_attempt += 1;
        let delay =
            (1000.0 * 1.5f64.powi(em.reconnect_attempt as i32 - 1)).min(MAX_RECONNECT_DELAY_MS);
        em.status(StreamStatus::Reconnecting, Some(reason));
        tokio::time::sleep(Duration::from_millis(delay as u64)).await;
    }
}

/// Follow a local file natively (like `tail -n N -F`): handles appends, truncation, and rotation.
async fn run_file(
    abs_path: &Path,
    display_path: &str,
    tail_lines: u64,
    em: &mut Emitter,
) -> String {
    if !abs_path.exists() {
        return format!("Waiting for file: {display_path}");
    }
    let mut file = match File::open(abs_path) {
        Ok(f) => f,
        Err(e) => return format!("{display_path}: {e}"),
    };
    let (initial, mut pos) = match read_last_lines(&mut file, tail_lines) {
        Ok(v) => v,
        Err(e) => return format!("{display_path}: {e}"),
    };
    let mut identity = match file_identity(&file) {
        Ok(id) => id,
        Err(e) => return format!("{display_path}: {e}"),
    };

    let mut splitter = LineSplitter::default();
    let mut got_data = false;
    em.mark_live(&mut got_data);
    let lines = splitter.push(&initial);
    em.lines(lines);

    loop {
        tokio::time::sleep(FILE_POLL_INTERVAL).await;
        let Ok(current) = path_identity(abs_path) else {
            // File was removed (e.g. during rotation): keep waiting for it to reappear
            continue;
        };
        if current != identity {
            // Rotated / replaced: follow the new file from the beginning
            match File::open(abs_path) {
                Ok(f) => {
                    file = f;
                    pos = 0;
                    identity = file_identity(&file).unwrap_or(current);
                    splitter = LineSplitter::default();
                }
                Err(_) => continue,
            }
        }
        let len = match file.metadata() {
            Ok(m) => m.len(),
            Err(e) => return format!("{display_path}: {e}"),
        };
        if len < pos {
            // Truncated
            pos = 0;
            splitter = LineSplitter::default();
        }
        if len > pos {
            let to_read = (len - pos).min(MAX_READ_PER_POLL);
            let mut buf = vec![0u8; to_read as usize];
            let read_res = file
                .seek(SeekFrom::Start(pos))
                .and_then(|_| file.read(&mut buf));
            match read_res {
                Ok(n) => {
                    pos += n as u64;
                    let lines = splitter.push(&buf[..n]);
                    em.lines(lines);
                }
                Err(e) => return format!("{display_path}: {e}"),
            }
        }
    }
}

async fn run_process(cmd: &str, args: &[String], stderr_is_log: bool, em: &mut Emitter) -> String {
    let mut child = match tokio::process::Command::new(cmd)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
    {
        Ok(c) => c,
        Err(e) => {
            return if e.kind() == io::ErrorKind::NotFound {
                format!("spawn {cmd} ENOENT")
            } else {
                format!("spawn {cmd}: {e}")
            };
        }
    };

    let mut stdout = child.stdout.take();
    let mut stderr = child.stderr.take();
    let mut out_split = LineSplitter::default();
    let mut err_split = LineSplitter::default();
    let mut stderr_text = String::new();
    let mut got_data = false;
    let mut out_buf = vec![0u8; 16 * 1024];
    let mut err_buf = vec![0u8; 16 * 1024];

    // If the process stays alive for 500ms without exiting, mark it live even if the source is quiet
    let live_timer = tokio::time::sleep(Duration::from_millis(500));
    tokio::pin!(live_timer);
    let mut live_timer_done = false;

    while stdout.is_some() || stderr.is_some() {
        tokio::select! {
            res = async { stdout.as_mut().unwrap().read(&mut out_buf).await }, if stdout.is_some() => {
                match res {
                    Ok(0) | Err(_) => stdout = None,
                    Ok(n) => {
                        em.mark_live(&mut got_data);
                        let lines = out_split.push(&out_buf[..n]);
                        em.lines(lines);
                    }
                }
            }
            res = async { stderr.as_mut().unwrap().read(&mut err_buf).await }, if stderr.is_some() => {
                match res {
                    Ok(0) | Err(_) => stderr = None,
                    Ok(n) => {
                        if stderr_is_log {
                            // For docker logs, stderr is normal application log output
                            em.mark_live(&mut got_data);
                            let lines = err_split.push(&err_buf[..n]);
                            em.lines(lines);
                        } else {
                            stderr_text.push_str(&String::from_utf8_lossy(&err_buf[..n]));
                        }
                    }
                }
            }
            _ = &mut live_timer, if !live_timer_done => {
                live_timer_done = true;
                em.mark_live(&mut got_data);
            }
        }
    }

    let code = child
        .wait()
        .await
        .ok()
        .and_then(|s| s.code())
        .map(|c| c.to_string())
        .unwrap_or_else(|| "unknown".to_string());
    stderr_text
        .trim()
        .lines()
        .last()
        .map(str::to_string)
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| format!("Stream exited (code {code})"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::io::Write;

    #[test]
    fn splits_lines_across_chunks_and_strips_cr() {
        let mut s = LineSplitter::default();
        assert!(s.push(b"hel").is_empty());
        assert_eq!(s.push(b"lo\r\nwor"), vec!["hello".to_string()]);
        assert_eq!(s.push(b"ld\n\n"), vec!["world".to_string(), String::new()]);
        // Multi-byte UTF-8 split across chunk boundary
        let bytes = "é\n".as_bytes();
        assert!(s.push(&bytes[..1]).is_empty());
        assert_eq!(s.push(&bytes[1..]), vec!["é".to_string()]);
    }

    #[test]
    fn groups_continuations_with_previous_entry() {
        let mut b = EntryBuilder::new();
        assert!(matches!(
            b.process_line("#0 orphan".into()),
            Some(StreamEvent::Entry(_))
        ));
        assert!(matches!(
            b.process_line("[2026-11-30 07:55:00] local.ERROR: boom".into()),
            Some(StreamEvent::Entry(e)) if e.id == 2 && e.timestamp.as_deref() == Some("2026-11-30 07:55:00")
        ));
        assert_eq!(
            b.process_line("#0 /app/x.php(1)".into()),
            Some(StreamEvent::Continuation("#0 /app/x.php(1)".into()))
        );
        assert_eq!(b.process_line(String::new()), None);
    }

    #[test]
    fn reads_last_n_lines_like_tail() {
        let tmp = tempfile::tempdir().unwrap();
        let p = tmp.path().join("a.log");
        let mut f = File::create(&p).unwrap();
        for i in 1..=5000 {
            writeln!(f, "line {i}").unwrap();
        }
        drop(f);
        assert_eq!(
            tail_file_text(&p, 3).unwrap(),
            "line 4998\nline 4999\nline 5000\n"
        );
        assert_eq!(tail_file_text(&p, 0).unwrap(), "");
        let all = tail_file_text(&p, 10_000).unwrap();
        assert_eq!(all.lines().count(), 5000);

        fs::write(&p, "a\nb\nc").unwrap();
        assert_eq!(tail_file_text(&p, 2).unwrap(), "b\nc");
    }

    #[tokio::test]
    async fn follows_appends_truncation_and_rotation() {
        let tmp = tempfile::tempdir().unwrap();
        let p = tmp.path().join("app.log");
        fs::write(&p, "[2026-11-30 07:00:00] local.INFO: old\n").unwrap();

        let (tx, mut rx) = mpsc::unbounded_channel();
        let mut stream = LogSourceStream::start(
            7,
            LogSourceConfig::File {
                path: "./app.log".into(),
                name: None,
                tail_lines: Some(10),
            },
            tmp.path().to_path_buf(),
            tx,
        );

        async fn next_entry(rx: &mut mpsc::UnboundedReceiver<(u64, StreamEvent)>) -> String {
            loop {
                let (id, ev) = tokio::time::timeout(Duration::from_secs(5), rx.recv())
                    .await
                    .expect("timed out waiting for entry")
                    .unwrap();
                assert_eq!(id, 7);
                if let StreamEvent::Entry(e) = ev {
                    return e.raw;
                }
            }
        }

        assert!(next_entry(&mut rx).await.ends_with("old"));

        let mut f = fs::OpenOptions::new().append(true).open(&p).unwrap();
        writeln!(f, "[2026-11-30 07:00:01] local.ERROR: appended").unwrap();
        drop(f);
        assert!(next_entry(&mut rx).await.ends_with("appended"));

        // Truncate and write fresh content
        fs::write(&p, "fresh\n").unwrap();
        assert_eq!(next_entry(&mut rx).await, "fresh");

        // Rotate: move away and create a new file at the same path
        fs::rename(&p, tmp.path().join("app.log.1")).unwrap();
        fs::write(&p, "rotated\n").unwrap();
        assert_eq!(next_entry(&mut rx).await, "rotated");

        stream.stop();
    }

    #[tokio::test]
    async fn reports_waiting_for_missing_file() {
        let tmp = tempfile::tempdir().unwrap();
        let (tx, mut rx) = mpsc::unbounded_channel();
        let mut stream = LogSourceStream::start(
            1,
            LogSourceConfig::file("missing.log"),
            tmp.path().to_path_buf(),
            tx,
        );
        loop {
            let (_, ev) = tokio::time::timeout(Duration::from_secs(5), rx.recv())
                .await
                .unwrap()
                .unwrap();
            if let StreamEvent::Status(StreamStatus::Reconnecting, Some(msg)) = ev {
                assert_eq!(msg, "Waiting for file: missing.log");
                break;
            }
        }
        stream.stop();
    }
}
