use anyhow::{Context, Result};
use std::fs::{self, File, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tracing_subscriber::fmt::MakeWriter;
use tracing_subscriber::{filter::Targets, prelude::*};

const MAX_LOG_BYTES: u64 = 2 * 1024 * 1024;
const LOG_BACKUPS: usize = 3;
const ROTATE_RETRY_BACKOFF: Duration = Duration::from_secs(60);

#[derive(Clone)]
struct RotatingMakeWriter {
    inner: Arc<Mutex<RotatingFile>>,
}

struct RotatingFile {
    directory: PathBuf,
    file: Option<File>,
    bytes: u64,
    next_rotate_retry: Option<Instant>,
}

struct RotatingWriter {
    inner: Arc<Mutex<RotatingFile>>,
}

pub fn initialize(data_dir: &Path) -> Result<()> {
    let directory = data_dir.join("logs");
    fs::create_dir_all(&directory)
        .with_context(|| format!("无法创建日志目录：{}", directory.display()))?;
    let path = directory.join("cpah-docs.log");
    let file = open_log(&path)?;
    let bytes = file
        .metadata()
        .map(|metadata| metadata.len())
        .unwrap_or_default();
    let writer = RotatingMakeWriter {
        inner: Arc::new(Mutex::new(RotatingFile {
            directory,
            file: Some(file),
            bytes,
            next_rotate_retry: None,
        })),
    };
    // Parser diagnostics may contain document text, worksheet names or URLs.
    // Keep application status logs without persisting third-party parser output.
    tracing_subscriber::registry()
        .with(
            tracing_subscriber::fmt::layer()
                .with_ansi(false)
                .with_target(true)
                .with_thread_ids(false)
                .with_writer(writer)
                .with_filter(
                    Targets::new()
                        .with_default(tracing::Level::INFO)
                        .with_target("anydoc", tracing_subscriber::filter::LevelFilter::OFF)
                        .with_target(
                            "pdf_inspector",
                            tracing_subscriber::filter::LevelFilter::OFF,
                        ),
                ),
        )
        .try_init()
        .map_err(|error| anyhow::anyhow!("无法初始化应用日志：{error}"))?;
    tracing::info!(version = env!("CARGO_PKG_VERSION"), "CPAH Docs started");
    Ok(())
}

impl<'a> MakeWriter<'a> for RotatingMakeWriter {
    type Writer = RotatingWriter;

    fn make_writer(&'a self) -> Self::Writer {
        RotatingWriter {
            inner: self.inner.clone(),
        }
    }
}

impl Write for RotatingWriter {
    fn write(&mut self, buffer: &[u8]) -> io::Result<usize> {
        let mut inner = self
            .inner
            .lock()
            .map_err(|_| io::Error::other("log lock poisoned"))?;
        if inner.bytes.saturating_add(buffer.len() as u64) > MAX_LOG_BYTES
            && inner
                .next_rotate_retry
                .is_none_or(|retry_at| Instant::now() >= retry_at)
            && inner.rotate().is_err()
        {
            // Back off before retrying rotation so transient AV/indexer locks
            // allow continuing to append to the reopened log file.
            inner.next_rotate_retry = Some(Instant::now() + ROTATE_RETRY_BACKOFF);
        }
        let written = inner
            .file
            .as_mut()
            .ok_or_else(|| io::Error::other("log file unavailable"))?
            .write(buffer)?;
        inner.bytes = inner.bytes.saturating_add(written as u64);
        Ok(written)
    }

    fn flush(&mut self) -> io::Result<()> {
        let mut inner = self
            .inner
            .lock()
            .map_err(|_| io::Error::other("log lock poisoned"))?;
        inner
            .file
            .as_mut()
            .ok_or_else(|| io::Error::other("log file unavailable"))?
            .flush()
    }
}

impl RotatingFile {
    fn rotate(&mut self) -> io::Result<()> {
        let log_path = self.directory.join("cpah-docs.log");
        self.file.take();
        let rotate_result = (|| -> io::Result<()> {
            for number in (1..=LOG_BACKUPS).rev() {
                let source = if number == 1 {
                    log_path.clone()
                } else {
                    self.directory.join(format!("cpah-docs.log.{}", number - 1))
                };
                let target = self.directory.join(format!("cpah-docs.log.{number}"));
                if number == LOG_BACKUPS && target.exists() {
                    fs::remove_file(&target)?;
                }
                if source.exists() {
                    fs::rename(source, target)?;
                }
            }
            Ok(())
        })();
        match rotate_result {
            Ok(()) => {
                self.file = Some(open_log(&log_path)?);
                self.bytes = 0;
                self.next_rotate_retry = None;
                Ok(())
            }
            Err(error) => {
                // Re-open the existing log file so transient Windows AV/indexer locks
                // never permanently silence logging for the rest of the process lifetime.
                if let Ok(reopened) = open_log(&log_path) {
                    self.bytes = reopened
                        .metadata()
                        .map(|metadata| metadata.len())
                        .unwrap_or(self.bytes);
                    self.file = Some(reopened);
                }
                Err(error)
            }
        }
    }
}

fn open_log(path: &Path) -> io::Result<File> {
    OpenOptions::new().create(true).append(true).open(path)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rotates_only_inside_the_configured_log_directory() {
        let temporary = tempfile::tempdir().unwrap();
        let directory = temporary.path().join("logs");
        fs::create_dir_all(&directory).unwrap();
        fs::write(directory.join("cpah-docs.log"), b"current").unwrap();
        let file = open_log(&directory.join("cpah-docs.log")).unwrap();
        let mut rotating = RotatingFile {
            directory: directory.clone(),
            file: Some(file),
            bytes: 7,
            next_rotate_retry: None,
        };
        rotating.rotate().unwrap();
        assert_eq!(
            fs::read(directory.join("cpah-docs.log.1")).unwrap(),
            b"current"
        );
        assert!(directory.join("cpah-docs.log").exists());
    }
}
