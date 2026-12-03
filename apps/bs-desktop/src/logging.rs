//! Desktop logging: `stderr` plus a persistent, size-capped log file (review-3 OPS-PANIC).
//!
//! An app started with `open` (Finder, Dock, Login Items) has no terminal, so `stderr`
//! output is lost. Every event is also written to `~/.bot-swarm/logs/desktop.log`. When the
//! file would grow past [`MAX_LOG_BYTES`] it is rotated to `desktop.log.1` (older files shift
//! up to `desktop.log.<KEEP_ROTATED>`; the oldest is dropped). The directory is `0700` and
//! the files `0600`, like the rest of the home.

use std::fs::{File, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use tracing_subscriber::fmt::MakeWriter;
use tracing_subscriber::layer::SubscriberExt;
use tracing_subscriber::util::SubscriberInitExt;
use tracing_subscriber::EnvFilter;

/// File name of the active desktop log.
pub const DESKTOP_LOG_FILE: &str = "desktop.log";
/// Size at which the active log is rotated.
pub const MAX_LOG_BYTES: u64 = 5 * 1024 * 1024;
/// Number of rotated files kept beside the active one.
pub const KEEP_ROTATED: usize = 3;

/// Initializes `tracing` for the desktop app: `stderr` always, and the rotating log file in
/// `log_dir` when it can be opened. Returns the log file path when file logging is active.
/// Safe to call more than once (later calls are no-ops).
pub fn init_desktop_logging(log_dir: Option<&Path>) -> Option<PathBuf> {
    let filter = || EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info"));
    let stderr_layer = tracing_subscriber::fmt::layer().with_writer(io::stderr);

    let file = log_dir.map(|dir| (dir, RotatingFile::open(dir, DESKTOP_LOG_FILE)));
    match file {
        Some((_, Ok(file))) => {
            let path = file.path();
            let file_layer = tracing_subscriber::fmt::layer()
                .with_ansi(false)
                .with_writer(file);
            let _ = tracing_subscriber::registry()
                .with(filter())
                .with(stderr_layer)
                .with(file_layer)
                .try_init();
            Some(path)
        }
        other => {
            let _ = tracing_subscriber::registry()
                .with(filter())
                .with(stderr_layer)
                .try_init();
            if let Some((dir, Err(err))) = other {
                tracing::warn!(error = %err, dir = %dir.display(), "could not open the desktop log file; logging to stderr only");
            }
            None
        }
    }
}

/// A log file that rotates by size. Cloning shares the same file.
#[derive(Clone)]
pub struct RotatingFile {
    inner: Arc<Mutex<RotatingState>>,
}

struct RotatingState {
    path: PathBuf,
    file: File,
    written: u64,
    max_bytes: u64,
    keep: usize,
}

impl RotatingFile {
    /// Opens (appending to) `dir/name` with the default size cap and rotation count.
    pub fn open(dir: &Path, name: &str) -> io::Result<Self> {
        Self::with_limits(dir, name, MAX_LOG_BYTES, KEEP_ROTATED)
    }

    /// Opens (appending to) `dir/name`, rotating past `max_bytes` and keeping `keep` old files.
    pub fn with_limits(dir: &Path, name: &str, max_bytes: u64, keep: usize) -> io::Result<Self> {
        bs_storage::fs_perms::create_private_dir_all(dir).map_err(io::Error::other)?;
        let path = dir.join(name);
        let file = open_private_append(&path)?;
        let written = file.metadata()?.len();
        Ok(Self {
            inner: Arc::new(Mutex::new(RotatingState {
                path,
                file,
                written,
                max_bytes,
                keep,
            })),
        })
    }

    /// Path of the active log file.
    pub fn path(&self) -> PathBuf {
        match self.inner.lock() {
            Ok(state) => state.path.clone(),
            Err(poisoned) => poisoned.into_inner().path.clone(),
        }
    }
}

fn open_private_append(path: &Path) -> io::Result<File> {
    let mut options = OpenOptions::new();
    options.create(true).append(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(bs_storage::fs_perms::PRIVATE_FILE_MODE);
    }
    let file = options.open(path)?;
    bs_storage::fs_perms::restrict_file(path).map_err(io::Error::other)?;
    Ok(file)
}

fn rotated_path(path: &Path, n: usize) -> PathBuf {
    let mut name = path.as_os_str().to_owned();
    name.push(format!(".{n}"));
    PathBuf::from(name)
}

impl RotatingState {
    fn rotate(&mut self) -> io::Result<()> {
        self.file.flush()?;
        if self.keep == 0 {
            std::fs::remove_file(&self.path)?;
        } else {
            for n in (1..self.keep).rev() {
                let from = rotated_path(&self.path, n);
                if from.exists() {
                    std::fs::rename(&from, rotated_path(&self.path, n + 1))?;
                }
            }
            std::fs::rename(&self.path, rotated_path(&self.path, 1))?;
        }
        self.file = open_private_append(&self.path)?;
        self.written = 0;
        Ok(())
    }

    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        // The fmt layer writes one whole event per call, so rotation happens between events.
        if self.written > 0 && self.written + buf.len() as u64 > self.max_bytes {
            self.rotate()?;
        }
        self.file.write_all(buf)?;
        self.written += buf.len() as u64;
        Ok(buf.len())
    }
}

/// Writer handed out per event by [`RotatingFile`].
pub struct RotatingWriter<'a> {
    file: &'a RotatingFile,
}

impl Write for RotatingWriter<'_> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        let mut state = self
            .file
            .inner
            .lock()
            .map_err(|_| io::Error::other("log file lock poisoned"))?;
        state.write(buf)
    }

    fn flush(&mut self) -> io::Result<()> {
        let mut state = self
            .file
            .inner
            .lock()
            .map_err(|_| io::Error::other("log file lock poisoned"))?;
        state.file.flush()
    }
}

impl<'a> MakeWriter<'a> for RotatingFile {
    type Writer = RotatingWriter<'a>;

    fn make_writer(&'a self) -> Self::Writer {
        RotatingWriter { file: self }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write_line(file: &RotatingFile, line: &str) {
        file.make_writer()
            .write_all(line.as_bytes())
            .expect("write");
    }

    #[test]
    fn appends_to_an_existing_log() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let dir = tmp.path().join("logs");
        let first = RotatingFile::with_limits(&dir, "d.log", 1024, 2).expect("open");
        write_line(&first, "one\n");
        drop(first);
        let second = RotatingFile::with_limits(&dir, "d.log", 1024, 2).expect("reopen");
        write_line(&second, "two\n");
        let text = std::fs::read_to_string(dir.join("d.log")).expect("read");
        assert_eq!(text, "one\ntwo\n");
    }

    #[test]
    fn rotates_by_size_and_keeps_a_bounded_number_of_files() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let dir = tmp.path().join("logs");
        let file = RotatingFile::with_limits(&dir, "d.log", 10, 2).expect("open");
        for line in ["aaaaaaaa\n", "bbbbbbbb\n", "cccccccc\n", "dddddddd\n"] {
            write_line(&file, line);
        }
        let read = |name: &str| std::fs::read_to_string(dir.join(name)).expect(name);
        assert_eq!(read("d.log"), "dddddddd\n");
        assert_eq!(read("d.log.1"), "cccccccc\n");
        assert_eq!(read("d.log.2"), "bbbbbbbb\n");
        assert!(!dir.join("d.log.3").exists(), "only `keep` rotated files");
    }

    #[cfg(unix)]
    #[test]
    fn log_dir_and_file_are_owner_only() {
        use std::os::unix::fs::PermissionsExt;
        let tmp = tempfile::tempdir().expect("tempdir");
        let dir = tmp.path().join("logs");
        let file = RotatingFile::open(&dir, DESKTOP_LOG_FILE).expect("open");
        write_line(&file, "x\n");
        let mode = |p: &Path| std::fs::metadata(p).expect("meta").permissions().mode() & 0o777;
        assert_eq!(mode(&dir), 0o700);
        assert_eq!(mode(&file.path()), 0o600);
    }
}
