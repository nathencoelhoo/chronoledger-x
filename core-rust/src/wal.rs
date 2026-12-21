//! Append-only, CRC32-checksummed write-ahead log.
//!
//! File layout (all integers little-endian):
//!
//! ```text
//! header : "CLWAL\0\0\x01"                                   (8 bytes)
//! record : len u32 | crc32(len bytes) u32 | crc32(payload) u32 | payload
//! payload: seq u64 | valid u64 | recorded u64 | n u32 | n * transfer
//! transfer: debit u64 | credit u64 | amount i128             (32 bytes)
//! ```
//!
//! The length field has its own checksum so a corrupted length can never be
//! mistaken for a torn tail and silently discard committed records.
//!
//! Recovery policy ([`decode_all`]):
//! * a partial record header, or an intact header whose payload runs past the
//!   end of the file, is a torn tail and is dropped;
//! * a complete final record with a bad payload checksum is also a torn tail
//!   (partial sector write);
//! * anything else that fails verification is hard corruption and aborts
//!   recovery. A ledger must never guess.

use std::fmt;
use std::fs::{File, OpenOptions};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::path::Path;

use crate::crc32::crc32;
use crate::ledger::{
    AccountId, Entry, Ledger, LedgerError, Transaction, TransactionTime, Transfer, ValidTime,
};

/// File magic and format version.
pub const MAGIC: [u8; 8] = *b"CLWAL\x00\x00\x01";
/// Length of the file header.
pub const HEADER_LEN: usize = 8;
const REC_HEAD: usize = 12;
const PAYLOAD_FIXED: usize = 28;
const TRANSFER_LEN: usize = 32;

/// WAL failure.
#[derive(Debug)]
pub enum WalError {
    /// Underlying I/O failure.
    Io(io::Error),
    /// The file does not start with [`MAGIC`].
    BadMagic,
    /// Verified-bad data that is not a torn tail.
    Corrupt {
        /// Byte offset of the offending record.
        offset: usize,
        /// What failed.
        reason: &'static str,
    },
    /// A record decoded fine but the ledger rejected it on replay.
    Inconsistent {
        /// Sequence number of the record.
        seq: u64,
        /// The ledger's complaint.
        error: LedgerError,
    },
    /// The transaction does not fit the record format.
    RecordTooLarge,
}

impl fmt::Display for WalError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            WalError::Io(e) => write!(f, "wal i/o error: {e}"),
            WalError::BadMagic => f.write_str("wal has bad magic"),
            WalError::Corrupt { offset, reason } => {
                write!(f, "wal corrupt at byte {offset}: {reason}")
            }
            WalError::Inconsistent { seq, error } => {
                write!(f, "wal record {seq} rejected on replay: {error}")
            }
            WalError::RecordTooLarge => f.write_str("transaction too large for one wal record"),
        }
    }
}

impl std::error::Error for WalError {}

impl From<io::Error> for WalError {
    fn from(e: io::Error) -> Self {
        WalError::Io(e)
    }
}

/// One decoded log record.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Record {
    /// Sequence number (must equal the record's position).
    pub seq: u64,
    /// Valid time of the transaction.
    pub valid: ValidTime,
    /// Transaction time of the transaction.
    pub recorded: TransactionTime,
    /// The transaction.
    pub tx: Transaction,
}

/// Result of scanning a log.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Recovered {
    /// Every intact record, in order.
    pub records: Vec<Record>,
    /// Length of the trusted prefix. `0` means the header itself must be
    /// rewritten.
    pub valid_len: usize,
    /// True if bytes after `valid_len` were discarded as a torn write.
    pub torn_tail: bool,
}

/// Serialize one entry as a complete log record.
pub fn encode_record(entry: &Entry) -> Result<Vec<u8>, WalError> {
    let transfers = entry.tx.transfers();
    let n = u32::try_from(transfers.len()).map_err(|_| WalError::RecordTooLarge)?;
    let mut payload = Vec::with_capacity(PAYLOAD_FIXED + transfers.len() * TRANSFER_LEN);
    payload.extend_from_slice(&entry.seq.to_le_bytes());
    payload.extend_from_slice(&entry.valid.0.to_le_bytes());
    payload.extend_from_slice(&entry.recorded.0.to_le_bytes());
    payload.extend_from_slice(&n.to_le_bytes());
    for t in transfers {
        payload.extend_from_slice(&t.debit.0.to_le_bytes());
        payload.extend_from_slice(&t.credit.0.to_le_bytes());
        payload.extend_from_slice(&t.amount.to_le_bytes());
    }
    let len = u32::try_from(payload.len()).map_err(|_| WalError::RecordTooLarge)?;
    let len_le = len.to_le_bytes();
    let mut out = Vec::with_capacity(REC_HEAD + payload.len());
    out.extend_from_slice(&len_le);
    out.extend_from_slice(&crc32(&len_le).to_le_bytes());
    out.extend_from_slice(&crc32(&payload).to_le_bytes());
    out.extend_from_slice(&payload);
    Ok(out)
}

fn u32_at(b: &[u8], o: usize) -> u32 {
    u32::from_le_bytes([b[o], b[o + 1], b[o + 2], b[o + 3]])
}

fn u64_at(b: &[u8], o: usize) -> u64 {
    let mut a = [0u8; 8];
    a.copy_from_slice(&b[o..o + 8]);
    u64::from_le_bytes(a)
}

fn i128_at(b: &[u8], o: usize) -> i128 {
    let mut a = [0u8; 16];
    a.copy_from_slice(&b[o..o + 16]);
    i128::from_le_bytes(a)
}

fn decode_payload(payload: &[u8], offset: usize) -> Result<Record, WalError> {
    let corrupt = |reason| WalError::Corrupt { offset, reason };
    if payload.len() < PAYLOAD_FIXED {
        return Err(corrupt("payload shorter than fixed fields"));
    }
    let seq = u64_at(payload, 0);
    let valid = ValidTime(u64_at(payload, 8));
    let recorded = TransactionTime(u64_at(payload, 16));
    let n = u32_at(payload, 24) as usize;
    let expected = n
        .checked_mul(TRANSFER_LEN)
        .and_then(|x| x.checked_add(PAYLOAD_FIXED))
        .ok_or_else(|| corrupt("transfer count overflow"))?;
    if payload.len() != expected {
        return Err(corrupt("payload length does not match transfer count"));
    }
    let mut transfers = Vec::with_capacity(n);
    for i in 0..n {
        let o = PAYLOAD_FIXED + i * TRANSFER_LEN;
        transfers.push(Transfer {
            debit: AccountId(u64_at(payload, o)),
            credit: AccountId(u64_at(payload, o + 8)),
            amount: i128_at(payload, o + 16),
        });
    }
    let tx = Transaction::from_transfers(transfers)
        .map_err(|_| corrupt("record violates transaction invariants"))?;
    Ok(Record {
        seq,
        valid,
        recorded,
        tx,
    })
}

/// Decode exactly one record (no file header), for example one received over
/// a replication stream. The bytes must be precisely one record: a wrong
/// length, either checksum failing, or a malformed payload is an error. The
/// caller decides what the sequence number must be.
pub fn decode_record(bytes: &[u8]) -> Result<Record, WalError> {
    let corrupt = |reason| WalError::Corrupt { offset: 0, reason };
    if bytes.len() < REC_HEAD {
        return Err(corrupt("record shorter than its header"));
    }
    if crc32(&bytes[0..4]) != u32_at(bytes, 4) {
        return Err(corrupt("record header checksum mismatch"));
    }
    let len = u32_at(bytes, 0) as usize;
    if REC_HEAD.checked_add(len) != Some(bytes.len()) {
        return Err(corrupt("record length does not match the bytes received"));
    }
    let payload = &bytes[REC_HEAD..];
    if crc32(payload) != u32_at(bytes, 8) {
        return Err(corrupt("payload checksum mismatch"));
    }
    decode_payload(payload, 0)
}

/// Scan a complete log image that starts at sequence 0. Pure: no I/O.
pub fn decode_all(bytes: &[u8]) -> Result<Recovered, WalError> {
    decode_all_from(bytes, 0)
}

/// Scan a log segment whose first record has sequence number `base_seq`
/// (segments after a checkpoint do not start at 0). Pure: no I/O.
pub fn decode_all_from(bytes: &[u8], base_seq: u64) -> Result<Recovered, WalError> {
    if bytes.len() < HEADER_LEN {
        return if MAGIC.starts_with(bytes) {
            Ok(Recovered {
                records: Vec::new(),
                valid_len: 0,
                torn_tail: !bytes.is_empty(),
            })
        } else {
            Err(WalError::BadMagic)
        };
    }
    if bytes[..HEADER_LEN] != MAGIC {
        return Err(WalError::BadMagic);
    }

    let mut pos = HEADER_LEN;
    let mut records: Vec<Record> = Vec::new();
    let mut torn_tail = false;
    while pos < bytes.len() {
        let rest = &bytes[pos..];
        if rest.len() < REC_HEAD {
            torn_tail = true;
            break;
        }
        if crc32(&rest[0..4]) != u32_at(rest, 4) {
            return Err(WalError::Corrupt {
                offset: pos,
                reason: "record header checksum mismatch",
            });
        }
        let len = u32_at(rest, 0) as usize;
        let end = match REC_HEAD.checked_add(len) {
            Some(e) if e <= rest.len() => e,
            _ => {
                torn_tail = true;
                break;
            }
        };
        let payload = &rest[REC_HEAD..end];
        if crc32(payload) != u32_at(rest, 8) {
            if pos + end == bytes.len() {
                torn_tail = true;
                break;
            }
            return Err(WalError::Corrupt {
                offset: pos,
                reason: "payload checksum mismatch",
            });
        }
        let record = decode_payload(payload, pos)?;
        if record.seq != base_seq + records.len() as u64 {
            return Err(WalError::Corrupt {
                offset: pos,
                reason: "sequence gap or reorder",
            });
        }
        records.push(record);
        pos += end;
    }
    Ok(Recovered {
        records,
        valid_len: pos,
        torn_tail,
    })
}

/// Rebuild a ledger by re-applying records in order.
pub fn replay(records: &[Record]) -> Result<Ledger, WalError> {
    replay_onto(Ledger::new(), records)
}

/// Re-apply records on top of `ledger` (for example one resumed from a
/// checkpoint). The first record's sequence number must equal
/// `ledger.next_seq()`; `decode_all_from` guarantees that.
pub fn replay_onto(mut ledger: Ledger, records: &[Record]) -> Result<Ledger, WalError> {
    for r in records {
        ledger
            .append(r.valid, r.recorded, r.tx.clone())
            .map_err(|error| WalError::Inconsistent { seq: r.seq, error })?;
    }
    Ok(ledger)
}

/// Why a commit did not happen.
#[derive(Debug)]
pub enum CommitError {
    /// The ledger refused the transaction; nothing was logged.
    Rejected(LedgerError),
    /// Logging failed.
    Wal(WalError),
    /// An earlier I/O failure left the log in an unknown state; reopen it.
    Poisoned,
}

impl fmt::Display for CommitError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            CommitError::Rejected(e) => write!(f, "rejected: {e}"),
            CommitError::Wal(e) => write!(f, "{e}"),
            CommitError::Poisoned => f.write_str("wal poisoned by earlier i/o failure"),
        }
    }
}

impl std::error::Error for CommitError {}

/// A file-backed WAL. `commit` is write-ahead: validate, append and
/// `fdatasync` the record, and only then apply it to the in-memory ledger.
#[derive(Debug)]
pub struct FileWal {
    file: File,
    poisoned: bool,
}

impl FileWal {
    /// Open (or create) a log, discard any torn tail, and rebuild the ledger.
    ///
    /// Note: a production deployment should also `fsync` the containing
    /// directory after first creating the file.
    pub fn open(path: &Path) -> Result<(FileWal, Ledger), WalError> {
        Self::open_with(path, Ledger::new())
    }

    /// Like [`FileWal::open`], for a segment that continues `base` (an empty
    /// ledger, or one resumed from a checkpoint): the segment's first record
    /// must have sequence number `base.next_seq()`.
    pub fn open_with(path: &Path, base: Ledger) -> Result<(FileWal, Ledger), WalError> {
        let mut file = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(path)?;
        let mut bytes = Vec::new();
        file.read_to_end(&mut bytes)?;
        let recovered = decode_all_from(&bytes, base.next_seq())?;
        let ledger = replay_onto(base, &recovered.records)?;

        if recovered.valid_len == 0 {
            file.set_len(0)?;
            file.seek(SeekFrom::Start(0))?;
            file.write_all(&MAGIC)?;
        } else if recovered.valid_len < bytes.len() {
            file.set_len(recovered.valid_len as u64)?;
        }
        file.seek(SeekFrom::End(0))?;
        file.sync_all()?;
        Ok((
            FileWal {
                file,
                poisoned: false,
            },
            ledger,
        ))
    }

    /// Durably log and apply one transaction.
    pub fn commit(
        &mut self,
        ledger: &mut Ledger,
        vt: ValidTime,
        tt: TransactionTime,
        tx: Transaction,
    ) -> Result<(), CommitError> {
        if self.poisoned {
            return Err(CommitError::Poisoned);
        }
        ledger.validate(tt, &tx).map_err(CommitError::Rejected)?;
        let entry = Entry {
            seq: ledger.next_seq(),
            valid: vt,
            recorded: tt,
            tx,
        };
        let bytes = encode_record(&entry).map_err(CommitError::Wal)?;
        let written = self
            .file
            .write_all(&bytes)
            .and_then(|_| self.file.sync_data());
        if let Err(e) = written {
            self.poisoned = true;
            return Err(CommitError::Wal(WalError::Io(e)));
        }
        let Entry {
            valid,
            recorded,
            tx,
            ..
        } = entry;
        ledger
            .append(valid, recorded, tx)
            .map_err(CommitError::Rejected)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ledger::{RawPosting, Side};

    fn dr(a: u64, n: i128) -> RawPosting {
        RawPosting::new(a, Side::Debit, n)
    }
    fn cr(a: u64, n: i128) -> RawPosting {
        RawPosting::new(a, Side::Credit, n)
    }
    fn tx(p: &[RawPosting]) -> Transaction {
        Transaction::new(p).expect("fixture must be valid")
    }

    fn sample() -> Ledger {
        let mut l = Ledger::new();
        l.append(ValidTime(10), TransactionTime(1), tx(&[dr(1, 100), cr(2, 60), cr(3, 40)])).unwrap();
        l.append(ValidTime(3), TransactionTime(5), tx(&[dr(1, i128::MAX - 200), cr(4, i128::MAX - 200)])).unwrap();
        l.append(ValidTime(3), TransactionTime(5), tx(&[dr(2, 7), cr(1, 7)])).unwrap();
        l
    }

    fn image(l: &Ledger) -> (Vec<u8>, Vec<usize>) {
        let mut bytes = MAGIC.to_vec();
        let mut bounds = vec![bytes.len()];
        for e in l.entries() {
            bytes.extend(encode_record(e).unwrap());
            bounds.push(bytes.len());
        }
        (bytes, bounds)
    }

    #[test]
    fn roundtrip_rebuilds_identical_ledger() {
        let l = sample();
        let (bytes, _) = image(&l);
        let rec = decode_all(&bytes).unwrap();
        assert!(!rec.torn_tail);
        assert_eq!(rec.valid_len, bytes.len());
        assert_eq!(replay(&rec.records).unwrap(), l);
    }

    #[test]
    fn every_truncation_is_recovered_as_a_prefix() {
        let l = sample();
        let (bytes, bounds) = image(&l);
        for cut in 0..=bytes.len() {
            let rec = decode_all(&bytes[..cut]).unwrap_or_else(|e| panic!("cut {cut}: {e}"));
            let complete = bounds.iter().filter(|&&b| b <= cut).count().saturating_sub(1);
            let valid = if cut < HEADER_LEN {
                0
            } else {
                *bounds.iter().filter(|&&b| b <= cut).last().unwrap()
            };
            assert_eq!(rec.records.len(), complete, "cut {cut}");
            assert_eq!(rec.valid_len, valid, "cut {cut}");
            assert_eq!(rec.torn_tail, cut != valid, "cut {cut}");
        }
    }

    #[test]
    fn corruption_in_the_middle_is_fatal() {
        let l = sample();
        let (bytes, bounds) = image(&l);
        // Flip a payload byte of the first record (not the last).
        let mut bad = bytes.clone();
        bad[bounds[0] + REC_HEAD + 3] ^= 0x40;
        assert!(matches!(decode_all(&bad), Err(WalError::Corrupt { .. })));
        // Flip a bit in the first record's length field.
        let mut bad = bytes.clone();
        bad[bounds[0]] ^= 0x01;
        assert!(matches!(decode_all(&bad), Err(WalError::Corrupt { .. })));
        // Bad magic.
        let mut bad = bytes;
        bad[0] ^= 0xFF;
        assert!(matches!(decode_all(&bad), Err(WalError::BadMagic)));
    }

    #[test]
    fn damaged_final_record_is_a_torn_tail() {
        let l = sample();
        let (mut bytes, bounds) = image(&l);
        let last_start = bounds[bounds.len() - 2];
        let n = bytes.len();
        bytes[n - 5] ^= 0x01;
        let rec = decode_all(&bytes).unwrap();
        assert!(rec.torn_tail);
        assert_eq!(rec.valid_len, last_start);
        assert_eq!(rec.records.len(), l.len() - 1);
    }

    #[test]
    fn sequence_gap_is_fatal() {
        let l = sample();
        let mut bytes = MAGIC.to_vec();
        bytes.extend(encode_record(&l.entries()[0]).unwrap());
        bytes.extend(encode_record(&l.entries()[2]).unwrap());
        assert!(matches!(decode_all(&bytes), Err(WalError::Corrupt { .. })));
    }

    fn temp_path(name: &str) -> std::path::PathBuf {
        std::env::temp_dir().join(format!("chronoledger-{}-{name}.wal", std::process::id()))
    }

    #[test]
    fn file_wal_commit_reopen_and_torn_tail_repair() {
        let path = temp_path("filewal");
        let _ = std::fs::remove_file(&path);

        let (mut wal, mut ledger) = FileWal::open(&path).unwrap();
        assert!(ledger.is_empty());
        wal.commit(&mut ledger, ValidTime(1), TransactionTime(1), tx(&[dr(1, 5), cr(2, 5)])).unwrap();
        wal.commit(&mut ledger, ValidTime(0), TransactionTime(2), tx(&[dr(2, 3), cr(3, 3)])).unwrap();

        // A rejected transaction must not touch the log.
        let len_before = std::fs::metadata(&path).unwrap().len();
        let r = wal.commit(&mut ledger, ValidTime(0), TransactionTime(1), tx(&[dr(1, 1), cr(2, 1)]));
        assert!(matches!(r, Err(CommitError::Rejected(LedgerError::TxTimeRegression))));
        assert_eq!(std::fs::metadata(&path).unwrap().len(), len_before);
        drop(wal);

        let (_, reopened) = FileWal::open(&path).unwrap();
        assert_eq!(reopened, ledger);

        // Simulate a crash mid-append: half of a third record.
        let extra = Entry {
            seq: 2,
            valid: ValidTime(0),
            recorded: TransactionTime(3),
            tx: tx(&[dr(1, 9), cr(3, 9)]),
        };
        let rec = encode_record(&extra).unwrap();
        let mut f = OpenOptions::new().append(true).open(&path).unwrap();
        f.write_all(&rec[..rec.len() / 2]).unwrap();
        drop(f);

        let (mut wal, mut recovered) = FileWal::open(&path).unwrap();
        assert_eq!(recovered, ledger);
        assert_eq!(std::fs::metadata(&path).unwrap().len(), len_before);

        // The repaired log accepts new commits and survives another reopen.
        wal.commit(&mut recovered, ValidTime(0), TransactionTime(3), extra.tx.clone()).unwrap();
        drop(wal);
        let (_, final_ledger) = FileWal::open(&path).unwrap();
        assert_eq!(final_ledger, recovered);
        assert_eq!(final_ledger.len(), 3);

        let _ = std::fs::remove_file(&path);
    }
}
