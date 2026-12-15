//! A durable, compacting ledger store in one directory.
//!
//! ```text
//! dir/
//!   checkpoint.bin              latest checkpoint (written atomically)
//!   wal-<base seq>.log          log segments, each starting at its base seq
//! ```
//!
//! The live segment is the one whose base sequence equals the checkpoint's.
//! Older segments are the archive: nothing is ever deleted, so the full
//! history, and with it queries about any earlier transaction time, can be
//! rebuilt with [`read_history`].
//!
//! Compaction order is what makes it crash safe:
//!
//! 1. write `checkpoint.tmp`, `fsync` it, `rename` it over `checkpoint.bin`,
//!    `fsync` the directory (the checkpoint is now durable and atomic);
//! 2. create the new segment `wal-<seq>.log` for entries after the checkpoint.
//!
//! A crash before step 1 completes leaves the old checkpoint and its still
//! complete segment. A crash between the steps leaves the new checkpoint and
//! no new segment, which [`Store::open`] simply creates. Either way recovery
//! reproduces exactly the committed history.
//!
//! After an error from [`Store::compact`] drop the store and reopen it; the
//! directory is always in one of the recoverable states above.

use std::error::Error;
use std::fmt;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};

use crate::compact::{Checkpoint, CheckpointError, Compacted};
use crate::ledger::{Ledger, Transaction, TransactionTime, ValidTime};
use crate::wal::{decode_all_from, replay_onto, CommitError, FileWal, WalError};

const CHECKPOINT: &str = "checkpoint.bin";
const CHECKPOINT_TMP: &str = "checkpoint.tmp";

/// Store failure.
#[derive(Debug)]
pub enum StoreError {
    /// Filesystem error.
    Io(io::Error),
    /// Log error (corruption, replay refusal).
    Wal(WalError),
    /// Checkpoint error.
    Checkpoint(CheckpointError),
    /// A commit failed or was rejected by the ledger.
    Commit(CommitError),
    /// The directory's contents contradict each other.
    Inconsistent(&'static str),
}

impl fmt::Display for StoreError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            StoreError::Io(e) => write!(f, "store i/o error: {e}"),
            StoreError::Wal(e) => write!(f, "{e}"),
            StoreError::Checkpoint(e) => write!(f, "{e}"),
            StoreError::Commit(e) => write!(f, "{e}"),
            StoreError::Inconsistent(why) => write!(f, "store inconsistent: {why}"),
        }
    }
}

impl Error for StoreError {}

impl From<io::Error> for StoreError {
    fn from(e: io::Error) -> Self {
        StoreError::Io(e)
    }
}

impl From<WalError> for StoreError {
    fn from(e: WalError) -> Self {
        StoreError::Wal(e)
    }
}

impl From<CheckpointError> for StoreError {
    fn from(e: CheckpointError) -> Self {
        StoreError::Checkpoint(e)
    }
}

fn segment_name(base: u64) -> String {
    format!("wal-{base:020}.log")
}

fn parse_segment(name: &str) -> Option<u64> {
    let digits = name.strip_prefix("wal-")?.strip_suffix(".log")?;
    if digits.len() != 20 || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    digits.parse().ok()
}

/// Log segments in the directory, ascending by base sequence.
fn list_segments(dir: &Path) -> io::Result<Vec<(u64, PathBuf)>> {
    let mut out = Vec::new();
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        if let Some(base) = entry.file_name().to_str().and_then(parse_segment) {
            out.push((base, entry.path()));
        }
    }
    out.sort();
    Ok(out)
}

#[cfg(unix)]
fn sync_dir(dir: &Path) -> io::Result<()> {
    File::open(dir)?.sync_all()
}

#[cfg(not(unix))]
fn sync_dir(_dir: &Path) -> io::Result<()> {
    Ok(())
}

/// A ledger persisted in a directory, with checkpointing and archiving.
#[derive(Debug)]
pub struct Store {
    dir: PathBuf,
    state: Compacted,
    wal: FileWal,
}

impl Store {
    /// Open (or create) the store in `dir`, recovering from any crash.
    pub fn open(dir: &Path) -> Result<Store, StoreError> {
        fs::create_dir_all(dir)?;

        // A temporary checkpoint was never renamed into place: discard it.
        let tmp = dir.join(CHECKPOINT_TMP);
        if tmp.exists() {
            fs::remove_file(&tmp)?;
        }

        let checkpoint_path = dir.join(CHECKPOINT);
        let checkpoint = if checkpoint_path.exists() {
            Checkpoint::decode(&fs::read(&checkpoint_path)?)?
        } else {
            Checkpoint::new()
        };

        if let Some((base, _)) = list_segments(dir)?.last() {
            if *base > checkpoint.seq {
                return Err(StoreError::Inconsistent(
                    "a log segment is newer than the checkpoint (checkpoint missing or stale)",
                ));
            }
        }

        let resumed = Ledger::from_checkpoint(checkpoint.seq, checkpoint.tt, checkpoint.gross.clone());
        let (wal, tail) = FileWal::open_with(&dir.join(segment_name(checkpoint.seq)), resumed)?;
        let state = Compacted::from_parts(checkpoint, tail)?;
        sync_dir(dir)?; // the live segment may have just been created
        Ok(Store {
            dir: dir.to_path_buf(),
            state,
            wal,
        })
    }

    /// The in-memory view: checkpoint plus live tail.
    pub fn state(&self) -> &Compacted {
        &self.state
    }

    /// The store's directory.
    pub fn dir(&self) -> &Path {
        &self.dir
    }

    /// Durably log and apply one transaction (write-ahead, `fdatasync`ed).
    pub fn commit(
        &mut self,
        vt: ValidTime,
        tt: TransactionTime,
        tx: Transaction,
    ) -> Result<(), StoreError> {
        self.wal
            .commit(self.state.tail_mut(), vt, tt, tx)
            .map_err(StoreError::Commit)
    }

    /// Checkpoint everything committed so far and start a new log segment.
    /// The old segment stays in the directory as archive. A no-op when
    /// nothing was committed since the last checkpoint.
    pub fn compact(&mut self) -> Result<(), StoreError> {
        let checkpoint = self.state.checkpoint()?;
        if checkpoint.seq == self.state.base().seq {
            return Ok(());
        }

        // 1. Publish the checkpoint atomically.
        let tmp = self.dir.join(CHECKPOINT_TMP);
        {
            let mut file = OpenOptions::new()
                .write(true)
                .create(true)
                .truncate(true)
                .open(&tmp)?;
            file.write_all(&checkpoint.encode())?;
            file.sync_all()?;
        }
        fs::rename(&tmp, self.dir.join(CHECKPOINT))?;
        sync_dir(&self.dir)?;

        // 2. Start the segment that continues from it.
        let resumed = Ledger::from_checkpoint(checkpoint.seq, checkpoint.tt, checkpoint.gross.clone());
        let (wal, tail) =
            FileWal::open_with(&self.dir.join(segment_name(checkpoint.seq)), resumed)?;
        sync_dir(&self.dir)?;

        self.state = Compacted::from_parts(checkpoint, tail)?;
        self.wal = wal;
        Ok(())
    }
}

/// Rebuild the complete ledger from every segment in `dir`, archived or live.
///
/// Segments must chain exactly: each starts where the previous one ended. A
/// damaged tail is tolerated only in the last segment (a crash mid-commit);
/// anywhere else it is an error.
pub fn read_history(dir: &Path) -> Result<Ledger, StoreError> {
    let segments = list_segments(dir)?;
    let count = segments.len();
    let mut ledger = Ledger::new();
    for (index, (base, path)) in segments.iter().enumerate() {
        if *base != ledger.next_seq() {
            return Err(StoreError::Inconsistent(
                "log segments leave a gap or overlap in the history",
            ));
        }
        let recovered = decode_all_from(&fs::read(path)?, *base)?;
        if recovered.torn_tail && index + 1 != count {
            return Err(StoreError::Inconsistent("an archived segment ends in a torn record"));
        }
        ledger = replay_onto(ledger, &recovered.records)?;
    }
    Ok(ledger)
}
