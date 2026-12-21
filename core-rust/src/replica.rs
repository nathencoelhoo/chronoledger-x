//! Log shipping and replication.
//!
//! The ledger is a deterministic state machine, so replicas that apply the
//! same records in the same order end in the same state. This module supplies
//! the parts that make that safe to rely on:
//!
//! * a **hash chain** over the encoded records, so any two parties can
//!   compare one 32-byte head and know whether their histories are identical;
//! * a [`Leader`] that commits transactions and serves records by sequence
//!   number;
//! * a [`Follower`] that accepts records only strictly in order, tolerates
//!   harmless re-delivery, rejects corruption, gaps and conflicting
//!   re-deliveries, and never changes state on any error.
//!
//! Transport (sockets, retries, leader election) is deliberately out of scope:
//! records are opaque byte vectors, so any transport that delivers them works.
//! A follower starts from an empty ledger; bootstrapping one from a
//! checkpoint is not implemented.

use std::error::Error;
use std::fmt;

use crate::ledger::{Entry, Ledger, LedgerError, Transaction, TransactionTime, ValidTime};
use crate::mst::Hash;
use crate::sha256::sha256;
use crate::wal::{decode_record, encode_record, WalError};

/// Head of the chain before any record: `SHA256("clb-chain-v1")`.
pub fn genesis() -> Hash {
    sha256(b"clb-chain-v1")
}

/// Next chain head: `SHA256(head || record)`, where `record` is the exact
/// encoded record bytes (header, checksums and payload).
pub fn extend(head: &Hash, record: &[u8]) -> Hash {
    let mut buf = Vec::with_capacity(32 + record.len());
    buf.extend_from_slice(head);
    buf.extend_from_slice(record);
    sha256(&buf)
}

/// Why a commit or a delivery was refused.
#[derive(Debug)]
pub enum ReplicationError {
    /// The ledger's rules refused the transaction.
    Rejected(LedgerError),
    /// The record bytes are malformed or fail their checksums.
    Wal(WalError),
    /// The record is ahead of the follower: earlier records are missing.
    Gap {
        /// The sequence number the follower needs next.
        expected: u64,
        /// The sequence number that arrived.
        got: u64,
    },
    /// A record for an already-applied sequence number, but different bytes
    /// from what was applied: the sender's history conflicts with ours.
    Conflict {
        /// The conflicting sequence number.
        seq: u64,
    },
}

impl fmt::Display for ReplicationError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ReplicationError::Rejected(e) => write!(f, "rejected: {e}"),
            ReplicationError::Wal(e) => write!(f, "{e}"),
            ReplicationError::Gap { expected, got } => {
                write!(f, "gap: expected record {expected}, received {got}")
            }
            ReplicationError::Conflict { seq } => {
                write!(f, "record {seq} conflicts with the history already applied")
            }
        }
    }
}

impl Error for ReplicationError {}

/// What a successful delivery did.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Applied {
    /// The record was new and has been applied.
    New,
    /// The identical record had already been applied; nothing changed.
    Duplicate,
}

/// How a follower relates to a leader.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SyncStatus {
    /// Identical history.
    InSync,
    /// The follower's history is a prefix of the leader's, this many records short.
    Behind(u64),
    /// The histories differ (or the follower is ahead of the leader).
    Diverged,
}

/// Commits transactions and serves the resulting records.
#[derive(Clone, Debug)]
pub struct Leader {
    ledger: Ledger,
    records: Vec<Vec<u8>>,
    /// `heads[i]` is the chain head after `i` records; never empty.
    heads: Vec<Hash>,
}

impl Default for Leader {
    fn default() -> Self {
        Leader::new()
    }
}

impl Leader {
    /// An empty leader.
    pub fn new() -> Leader {
        Leader {
            ledger: Ledger::new(),
            records: Vec::new(),
            heads: vec![genesis()],
        }
    }

    /// Apply a transaction and append its record to the shipped log. On error
    /// nothing changes.
    pub fn commit(
        &mut self,
        vt: ValidTime,
        tt: TransactionTime,
        tx: Transaction,
    ) -> Result<(), ReplicationError> {
        self.ledger.validate(tt, &tx).map_err(ReplicationError::Rejected)?;
        let entry = Entry {
            seq: self.ledger.next_seq(),
            valid: vt,
            recorded: tt,
            tx,
        };
        let bytes = encode_record(&entry).map_err(ReplicationError::Wal)?;
        let Entry {
            valid,
            recorded,
            tx,
            ..
        } = entry;
        self.ledger
            .append(valid, recorded, tx)
            .map_err(ReplicationError::Rejected)?;
        let head = extend(&self.head(), &bytes);
        self.records.push(bytes);
        self.heads.push(head);
        Ok(())
    }

    /// The leader's ledger.
    pub fn ledger(&self) -> &Ledger {
        &self.ledger
    }

    /// Number of records committed (the next sequence number).
    pub fn next_seq(&self) -> u64 {
        self.ledger.next_seq()
    }

    /// Current chain head.
    pub fn head(&self) -> Hash {
        self.heads[self.heads.len() - 1]
    }

    /// Chain head after `seq` records, if the leader has that many.
    pub fn head_at(&self, seq: u64) -> Option<Hash> {
        usize::try_from(seq)
            .ok()
            .and_then(|i| self.heads.get(i).copied())
    }

    /// Up to `max` consecutive records starting at `from_seq` (empty past the end).
    pub fn fetch(&self, from_seq: u64, max: usize) -> &[Vec<u8>] {
        let len = self.records.len();
        let start = usize::try_from(from_seq).unwrap_or(usize::MAX).min(len);
        let end = start.saturating_add(max).min(len);
        &self.records[start..end]
    }
}

/// Applies shipped records strictly in order.
#[derive(Clone, Debug)]
pub struct Follower {
    ledger: Ledger,
    /// `heads[i]` is the chain head after `i` applied records; never empty.
    heads: Vec<Hash>,
}

impl Default for Follower {
    fn default() -> Self {
        Follower::new()
    }
}

impl Follower {
    /// An empty follower.
    pub fn new() -> Follower {
        Follower {
            ledger: Ledger::new(),
            heads: vec![genesis()],
        }
    }

    /// The follower's ledger.
    pub fn ledger(&self) -> &Ledger {
        &self.ledger
    }

    /// The sequence number the follower needs next.
    pub fn next_seq(&self) -> u64 {
        self.ledger.next_seq()
    }

    /// Current chain head.
    pub fn head(&self) -> Hash {
        self.heads[self.heads.len() - 1]
    }

    /// Apply one record. On any error the follower is unchanged.
    pub fn apply(&mut self, record: &[u8]) -> Result<Applied, ReplicationError> {
        let decoded = decode_record(record).map_err(ReplicationError::Wal)?;
        let next = self.ledger.next_seq();

        if decoded.seq < next {
            // Already applied: harmless only if it is byte-for-byte the same record.
            let index = decoded.seq as usize;
            return if extend(&self.heads[index], record) == self.heads[index + 1] {
                Ok(Applied::Duplicate)
            } else {
                Err(ReplicationError::Conflict { seq: decoded.seq })
            };
        }
        if decoded.seq > next {
            return Err(ReplicationError::Gap {
                expected: next,
                got: decoded.seq,
            });
        }

        self.ledger
            .append(decoded.valid, decoded.recorded, decoded.tx)
            .map_err(ReplicationError::Rejected)?;
        let head = extend(&self.head(), record);
        self.heads.push(head);
        Ok(Applied::New)
    }

    /// Apply records in order, skipping identical re-deliveries. Returns how
    /// many were new. Stops at the first error, leaving earlier records applied.
    pub fn apply_batch(&mut self, records: &[Vec<u8>]) -> Result<u64, ReplicationError> {
        let mut applied = 0;
        for record in records {
            if self.apply(record)? == Applied::New {
                applied += 1;
            }
        }
        Ok(applied)
    }

    /// Compare this follower's history with a leader's using the chain.
    pub fn status(&self, leader: &Leader) -> SyncStatus {
        let ours = self.next_seq();
        match leader.head_at(ours) {
            None => SyncStatus::Diverged, // we have more records than the leader
            Some(head) if head != self.head() => SyncStatus::Diverged,
            Some(_) => match leader.next_seq() - ours {
                0 => SyncStatus::InSync,
                behind => SyncStatus::Behind(behind),
            },
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ledger::{RawPosting, Side};

    fn hex(bytes: &[u8]) -> String {
        bytes.iter().map(|b| format!("{b:02x}")).collect()
    }

    // Produced by an independent Python implementation of the record format
    // (struct + zlib.crc32) and of the chain (hashlib.sha256).
    const GENESIS: &str = "6a1c8a1ad3ca6f633cfa424745483204dd618cf0515ade0f4a5b750da6438904";
    const RECORD_0: &str = "3c0000000598b99b2267556b000000000000000005000000000000000100000000000000010000000100000000000000020000000000000064000000000000000000000000000000";
    const HEAD_1: &str = "0fe9f404c1b1cafe38061d3a2839db723a13c854411358af3ac38bf2f46f2176";
    const RECORD_1: &str = "5c000000066f9fa0e30e25080100000000000000030000000000000004000000000000000200000002000000000000000300000000000000070000000000000000000000000000000100000000000000030000000000000000000000000000000000000010000000";
    const HEAD_2: &str = "a987a4d4b77ebf9eb49662e6f7b5143420d249c2d406dcf78579d4b962d8e626";

    fn dr(a: u64, n: i128) -> RawPosting {
        RawPosting::new(a, Side::Debit, n)
    }
    fn cr(a: u64, n: i128) -> RawPosting {
        RawPosting::new(a, Side::Credit, n)
    }

    #[test]
    fn records_and_chain_match_the_independent_reference() {
        let mut leader = Leader::new();
        assert_eq!(hex(&leader.head()), GENESIS);

        let t0 = Transaction::new(&[dr(1, 100), cr(2, 100)]).unwrap();
        leader.commit(ValidTime(5), TransactionTime(1), t0).unwrap();
        assert_eq!(hex(&leader.fetch(0, 1)[0]), RECORD_0);
        assert_eq!(hex(&leader.head()), HEAD_1);

        let t1 = Transaction::new(&[dr(2, 7), dr(1, 1i128 << 100), cr(3, 7 + (1i128 << 100))]).unwrap();
        leader.commit(ValidTime(3), TransactionTime(4), t1).unwrap();
        assert_eq!(hex(&leader.fetch(1, 1)[0]), RECORD_1);
        assert_eq!(hex(&leader.head()), HEAD_2);
        assert_eq!(leader.head_at(1).map(|h| hex(&h)), Some(HEAD_1.to_string()));
        assert_eq!(leader.head_at(3), None);
    }

    #[test]
    fn fetch_windows() {
        let mut leader = Leader::new();
        for i in 0..5u64 {
            let t = Transaction::new(&[dr(1, 10), cr(2, 10)]).unwrap();
            leader.commit(ValidTime(i), TransactionTime(i + 1), t).unwrap();
        }
        assert_eq!(leader.fetch(0, 2).len(), 2);
        assert_eq!(leader.fetch(3, 10).len(), 2);
        assert_eq!(leader.fetch(5, 10).len(), 0);
        assert_eq!(leader.fetch(u64::MAX, 10).len(), 0);
        assert_eq!(leader.fetch(1, usize::MAX).len(), 4);
    }
}
