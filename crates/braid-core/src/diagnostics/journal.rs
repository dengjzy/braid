use super::{cutoff, Entry, LogConfig, WriteHealth, HISTORY};
use crate::update::open_no_follow;
use anyhow::{ensure, Context, Result};
use std::collections::VecDeque;
use std::fs::{self, File, OpenOptions};
use std::io::{ErrorKind, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::{atomic::Ordering::Relaxed, mpsc, Arc};
use std::thread;
use std::time::{Duration, Instant};
use tempfile::NamedTempFile;

const MAX_LINE: usize = 1024;
const MAX_FILE: u64 = 16 * 1024 * 1024;
const SWEEP_INTERVAL: Duration = Duration::from_secs(3600);

fn directory(base: &Path, create: bool) -> Result<PathBuf> {
    let mut dir = base.to_owned();
    for part in ["state", "logs"] {
        dir.push(part);
        if create {
            let mut builder = fs::DirBuilder::new();
            #[cfg(unix)]
            {
                use std::os::unix::fs::DirBuilderExt;
                builder.mode(0o700);
            }
            if let Err(error) = builder.create(&dir) {
                if error.kind() != ErrorKind::AlreadyExists {
                    return Err(error.into());
                }
            }
        }
        match dir.symlink_metadata() {
            Ok(meta) => ensure!(meta.is_dir(), "invalid diagnostics directory"),
            Err(e) if !create && e.kind() == ErrorKind::NotFound => {}
            Err(e) => return Err(e.into()),
        }
    }
    Ok(dir)
}

fn path(dir: &Path, i: usize) -> PathBuf {
    if i == 0 {
        dir.join("events.jsonl")
    } else {
        dir.join(format!("events.jsonl.{i}"))
    }
}

fn regular(path: &Path) -> Result<bool> {
    match path.symlink_metadata() {
        Ok(meta) => {
            ensure!(meta.is_file(), "not a regular log file");
            #[cfg(unix)]
            {
                use std::os::unix::fs::MetadataExt;
                ensure!(meta.nlink() == 1, "unexpected link to log file");
            }
            Ok(true)
        }
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(false),
        Err(e) => Err(e.into()),
    }
}

fn append(path: &Path) -> Result<File> {
    regular(path)?;
    let mut options = OpenOptions::new();
    options.append(true).create(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let file = open_no_follow(path, &mut options)?;
    let metadata = file.metadata()?;
    ensure!(metadata.is_file(), "invalid log file");
    #[cfg(unix)]
    {
        use std::os::unix::fs::{MetadataExt, PermissionsExt};
        ensure!(metadata.nlink() == 1, "unexpected link to log file");
        file.set_permissions(fs::Permissions::from_mode(0o600))?;
    }
    Ok(file)
}

/// Only parse our typed schema, including when a previous run ended mid-write.
pub(super) fn read(base: &Path, config: &LogConfig) -> Result<VecDeque<Entry>> {
    let dir = directory(base, false)?;
    let oldest = cutoff(config.retention_days);
    let mut history = VecDeque::with_capacity(HISTORY);
    for i in 0..config.files {
        let name = path(&dir, i);
        if !regular(&name)? {
            continue;
        }
        let mut file = open_no_follow(&name, OpenOptions::new().read(true))?;
        let size = file.metadata()?.len();
        let cap = (HISTORY * MAX_LINE) as u64;
        file.seek(SeekFrom::Start(size.saturating_sub(cap)))?;
        let mut bytes = Vec::new();
        file.take(cap).read_to_end(&mut bytes)?;
        for line in bytes
            .rsplit(|b| *b == b'\n')
            .filter(|line| !line.is_empty() && line.len() <= MAX_LINE)
        {
            if let Ok(entry) = serde_json::from_slice::<Entry>(line) {
                // Keep dates representable by the WebUI even after disk damage.
                if !(oldest..=8_640_000_000_000_000).contains(&entry.timestamp_ms) {
                    continue;
                }
                history.push_front(entry);
                if history.len() == HISTORY {
                    return Ok(history);
                }
            }
        }
    }
    Ok(history)
}

// Run on the writer thread under the existing journal lock. Filtering reads
// separately makes expiry immediate even if the node was stopped for weeks.
fn purge_expired(dir: &Path, oldest: u64) -> Result<()> {
    // An older binary running after rollback can expire a newer record by
    // timestamp without treating a newly added field as grounds to erase it.
    #[derive(serde::Deserialize)]
    struct Timestamp {
        timestamp_ms: u64,
    }
    for i in 0..10 {
        let name = path(dir, i);
        if !regular(&name)? {
            continue;
        }
        let mut bytes = Vec::new();
        open_no_follow(&name, OpenOptions::new().read(true))?
            .take(MAX_FILE + 1)
            .read_to_end(&mut bytes)?;
        ensure!(bytes.len() as u64 <= MAX_FILE, "oversized log file");
        let mut retained = 0;
        let mut start = 0;
        // Compact in place. Only read() may expose the typed event schema.
        while start < bytes.len() {
            let Some(len) = bytes[start..].iter().position(|b| *b == b'\n') else {
                break;
            };
            let end = start + len + 1;
            if len <= MAX_LINE
                && serde_json::from_slice::<Timestamp>(&bytes[start..end])
                    .is_ok_and(|entry| entry.timestamp_ms >= oldest)
            {
                if start != retained {
                    bytes.copy_within(start..end, retained);
                }
                retained += end - start;
            }
            start = end;
        }
        if retained != bytes.len() {
            let mut replacement = NamedTempFile::new_in(dir)?;
            replacement.write_all(&bytes[..retained])?;
            replacement.as_file().sync_all()?;
            replacement.persist(&name)?;
        }
    }
    Ok(())
}

#[derive(Debug)]
pub(super) struct Writer {
    tx: Option<mpsc::SyncSender<Entry>>,
    thread: Option<thread::JoinHandle<()>>,
}

impl Writer {
    pub fn start(
        base: &Path,
        config: &LogConfig,
        health: Arc<WriteHealth>,
        history: &mut VecDeque<Entry>,
    ) -> Result<Self> {
        config.validate()?;
        let dir = directory(base, true)?;
        let lock = append(&dir.join(".writer.lock"))?;
        lock.try_lock()
            .context("diagnostic journal already in use")?;
        *history = read(base, config)?;
        let current = path(&dir, 0);
        let mut file = append(&current)?;
        let mut length = file.metadata()?.len();
        if length > 0 {
            let mut reader = open_no_follow(&current, OpenOptions::new().read(true))?;
            reader.seek(SeekFrom::End(-1))?;
            let mut tail = [0];
            reader.read_exact(&mut tail)?;
            if tail != [b'\n'] {
                file.write_all(b"\n")?;
                length += 1;
            }
        }
        let max = config.file_kib * 1024;
        let files = config.files;
        let days = config.retention_days;
        let (tx, rx) = mpsc::sync_channel::<Entry>(HISTORY);
        let thread = thread::Builder::new()
            .name("braid-events".into())
            .spawn(move || {
                let _lock = lock;
                let mut output = Some(file);
                let mut sweep = Instant::now();
                loop {
                    if Instant::now() >= sweep {
                        drop(output.take());
                        let failed = purge_expired(&dir, cutoff(days)).is_err();
                        if !health.cleanup_failed.swap(failed, Relaxed) && failed {
                            tracing::warn!("could not expire old diagnostic events");
                        }
                        sweep = Instant::now() + SWEEP_INTERVAL;
                    }
                    let entry =
                        match rx.recv_timeout(sweep.saturating_duration_since(Instant::now())) {
                            Ok(entry) => entry,
                            Err(mpsc::RecvTimeoutError::Timeout) => continue,
                            Err(mpsc::RecvTimeoutError::Disconnected) => break,
                        };
                    let result = (|| -> Result<()> {
                        let mut bytes = serde_json::to_vec(&entry)?;
                        bytes.push(b'\n');
                        ensure!(bytes.len() <= MAX_LINE, "oversized event");
                        if output.is_none() {
                            let next = append(&current)?;
                            length = next.metadata()?.len();
                            output = Some(next);
                        }
                        if length + bytes.len() as u64 > max {
                            drop(output.take());
                            rotate(&dir, files)?;
                            length = 0;
                            output = Some(append(&current)?);
                        }
                        output.as_mut().unwrap().write_all(&bytes)?;
                        length += bytes.len() as u64;
                        Ok(())
                    })();
                    if result.is_err() {
                        drop(output.take());
                        health.dropped.fetch_add(1, Relaxed);
                        if !health.failed.swap(true, Relaxed) {
                            tracing::warn!("failed to persist diagnostic events");
                        }
                    } else {
                        health.failed.store(false, Relaxed);
                    }
                }
                if let Some(file) = output {
                    let _ = file.sync_data();
                }
            })?;
        Ok(Self {
            tx: Some(tx),
            thread: Some(thread),
        })
    }

    pub fn enqueue(&self, entry: Entry) -> bool {
        self.tx
            .as_ref()
            .is_some_and(|tx| tx.try_send(entry).is_ok())
    }
}

impl Drop for Writer {
    fn drop(&mut self) {
        drop(self.tx.take());
        if let Some(worker) = self.thread.take() {
            let _ = worker.join();
        }
    }
}

fn rotate(dir: &Path, files: usize) -> Result<()> {
    let oldest = path(dir, files - 1);
    if regular(&oldest)? {
        fs::remove_file(oldest)?;
    }
    for i in (1..files).rev() {
        let old = path(dir, i - 1);
        if regular(&old)? {
            fs::rename(old, path(dir, i))?;
        }
    }
    Ok(())
}
