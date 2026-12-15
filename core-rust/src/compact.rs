//! Checkpoints and compaction.
//!
//! A bi-temporal ledger can never forget its history: a query "as known at
//! transaction time T about the world at valid time V" needs every entry
//! recorded by T. But for any query whose transaction time is *at or after*
//! the last entry of a prefix, that whole prefix is visible, so only the prefix's
//! net effect per `(account, valid time)` matters. A [`Checkpoint`] stores
//! exactly that: one signed cell per `(account, valid time)` with a non-zero
//! net (so a transaction and its reversal vanish entirely), plus the per-account
//! gross volumes and last recorded time the ledger still needs to enforce its
//! overflow and time-monotonicity rules.
//!
//! [`Compacted`] pairs a checkpoint with a live [`Ledger`] tail. It answers
//! every query at or after the checkpoint's transaction time exactly as the
//! full ledger would, and refuses (rather than guessing) queries about earlier
//! transaction times, whose answers live in the archived log.

use std::collections::BTreeMap;
use std::error::Error;
use std::fmt;

use crate::crc32::crc32;
use crate::ledger::{AccountId, Ledger, LedgerError, Side, Transaction, TransactionTime, ValidTime};

/// Checkpoint file magic and version.
pub const MAGIC: [u8; 8] = *b"CLCKPT\x00\x01";

const FIXED_LEN: usize = 8 + 8 + 1 + 8 + 8 + 8; // magic, seq, has_tt, tt, n_cells, n_gross
const CELL_LEN: usize = 32;
const GROSS_LEN: usize = 24;

/// Why a checkpoint could not be built or decoded.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CheckpointError {
    /// Fewer bytes than the format requires.
    Truncated,
    /// Wrong magic or version.
    BadMagic,
    /// Checksum mismatch.
    BadChecksum,
    /// Well-formed bytes that violate a structural rule.
    Corrupt(&'static str),
    /// The tail ledger does not continue this checkpoint.
    Mismatch,
    /// A per-cell sum left the i128 range (cannot happen for a valid ledger).
    Overflow,
}

impl fmt::Display for CheckpointError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            CheckpointError::Truncated => f.write_str("checkpoint truncated"),
            CheckpointError::BadMagic => f.write_str("checkpoint has bad magic"),
            CheckpointError::BadChecksum => f.write_str("checkpoint checksum mismatch"),
            CheckpointError::Corrupt(why) => write!(f, "checkpoint corrupt: {why}"),
            CheckpointError::Mismatch => f.write_str("tail ledger does not continue the checkpoint"),
            CheckpointError::Overflow => f.write_str("checkpoint arithmetic overflow"),
        }
    }
}

impl Error for CheckpointError {}

/// Why a query on a compacted ledger was refused.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum QueryError {
    /// The query's transaction time precedes the checkpoint; the answer is in
    /// the archived log, not in memory.
    HistoryArchived,
    /// A sum left the i128 range (cannot happen for a valid ledger).
    Overflow,
}

impl fmt::Display for QueryError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            QueryError::HistoryArchived => {
                f.write_str("transaction time precedes the checkpoint; history is archived")
            }
            QueryError::Overflow => f.write_str("query arithmetic overflow"),
        }
    }
}

impl Error for QueryError {}

/// The net effect of a ledger prefix, sufficient for every query at or after
/// its last transaction time.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Checkpoint {
    /// Number of entries summarised.
    pub seq: u64,
    /// Recorded time of the last summarised entry (`None` only when empty).
    pub tt: Option<TransactionTime>,
    /// Non-zero net balance change per `(account, valid time)`.
    pub cells: BTreeMap<(AccountId, ValidTime), i128>,
    /// Gross volume per account, as the ledger's overflow rule needs it.
    pub gross: BTreeMap<AccountId, i128>,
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

impl Checkpoint {
    /// The empty checkpoint (no history summarised).
    pub fn new() -> Checkpoint {
        Checkpoint::default()
    }

    /// Fold the entries of `tail` (a ledger that resumed from this checkpoint)
    /// into a new, larger checkpoint.
    pub fn absorb(&self, tail: &Ledger) -> Result<Checkpoint, CheckpointError> {
        if tail.base_seq() != self.seq || tail.base_tt() != self.tt {
            return Err(CheckpointError::Mismatch);
        }
        let mut cells = self.cells.clone();
        for entry in tail.entries() {
            for (account, side, magnitude) in entry.tx.postings() {
                let delta = match side {
                    Side::Debit => magnitude,
                    Side::Credit => -magnitude,
                };
                let slot = cells.entry((account, entry.valid)).or_insert(0);
                *slot = slot.checked_add(delta).ok_or(CheckpointError::Overflow)?;
            }
        }
        cells.retain(|_, net| *net != 0);
        Ok(Checkpoint {
            seq: tail.next_seq(),
            tt: tail.entries().last().map(|e| e.recorded).or(self.tt),
            cells,
            gross: tail.gross_volumes().clone(),
        })
    }

    /// Net balance of `account` from the summarised history at valid time `vt`.
    fn cell_balance(&self, account: AccountId, vt: ValidTime) -> Result<i128, QueryError> {
        let mut sum: i128 = 0;
        for (_, net) in self.cells.range((account, ValidTime(0))..=(account, vt)) {
            sum = sum.checked_add(*net).ok_or(QueryError::Overflow)?;
        }
        Ok(sum)
    }

    /// Canonical serialization:
    ///
    /// ```text
    /// magic[8] | seq u64 | has_tt u8 | tt u64 | n_cells u64 | n_gross u64
    /// | n_cells * (account u64, valid u64, net i128)
    /// | n_gross * (account u64, gross i128) | crc32 of everything before it
    /// ```
    pub fn encode(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(
            FIXED_LEN + self.cells.len() * CELL_LEN + self.gross.len() * GROSS_LEN + 4,
        );
        out.extend_from_slice(&MAGIC);
        out.extend_from_slice(&self.seq.to_le_bytes());
        match self.tt {
            Some(t) => {
                out.push(1);
                out.extend_from_slice(&t.0.to_le_bytes());
            }
            None => {
                out.push(0);
                out.extend_from_slice(&0u64.to_le_bytes());
            }
        }
        out.extend_from_slice(&(self.cells.len() as u64).to_le_bytes());
        out.extend_from_slice(&(self.gross.len() as u64).to_le_bytes());
        for ((account, valid), net) in &self.cells {
            out.extend_from_slice(&account.0.to_le_bytes());
            out.extend_from_slice(&valid.0.to_le_bytes());
            out.extend_from_slice(&net.to_le_bytes());
        }
        for (account, gross) in &self.gross {
            out.extend_from_slice(&account.0.to_le_bytes());
            out.extend_from_slice(&gross.to_le_bytes());
        }
        let crc = crc32(&out);
        out.extend_from_slice(&crc.to_le_bytes());
        out
    }

    /// Decode and fully validate a checkpoint. Beyond the checksum this checks
    /// canonical ordering, non-zero cells, positive gross volumes, that every
    /// cell's account has a gross volume, and that no account's cells could
    /// exceed its gross volume.
    pub fn decode(bytes: &[u8]) -> Result<Checkpoint, CheckpointError> {
        if bytes.len() < FIXED_LEN + 4 {
            return Err(CheckpointError::Truncated);
        }
        if bytes[..8] != MAGIC {
            return Err(CheckpointError::BadMagic);
        }
        let body = &bytes[..bytes.len() - 4];
        if crc32(body) != u32_at(bytes, bytes.len() - 4) {
            return Err(CheckpointError::BadChecksum);
        }

        let seq = u64_at(bytes, 8);
        let has_tt = bytes[16];
        let tt_raw = u64_at(bytes, 17);
        let n_cells = u64_at(bytes, 25);
        let n_gross = u64_at(bytes, 33);
        let payload = (body.len() - FIXED_LEN) as u128;
        let declared = u128::from(n_cells) * CELL_LEN as u128 + u128::from(n_gross) * GROSS_LEN as u128;
        if declared != payload {
            return Err(CheckpointError::Corrupt("section sizes do not match the payload"));
        }

        let tt = match has_tt {
            0 => {
                if tt_raw != 0 || seq != 0 || n_cells != 0 || n_gross != 0 {
                    return Err(CheckpointError::Corrupt("empty checkpoint carries data"));
                }
                None
            }
            1 => {
                if seq == 0 {
                    return Err(CheckpointError::Corrupt("time recorded for an empty history"));
                }
                Some(TransactionTime(tt_raw))
            }
            _ => return Err(CheckpointError::Corrupt("bad has_tt flag")),
        };

        let mut pos = FIXED_LEN;
        let mut cells: BTreeMap<(AccountId, ValidTime), i128> = BTreeMap::new();
        let mut previous: Option<(AccountId, ValidTime)> = None;
        for _ in 0..n_cells {
            let key = (AccountId(u64_at(bytes, pos)), ValidTime(u64_at(bytes, pos + 8)));
            let net = i128_at(bytes, pos + 16);
            pos += CELL_LEN;
            if previous.map_or(false, |p| key <= p) {
                return Err(CheckpointError::Corrupt("cells not strictly ascending"));
            }
            if net == 0 {
                return Err(CheckpointError::Corrupt("zero cell"));
            }
            previous = Some(key);
            cells.insert(key, net);
        }

        let mut gross: BTreeMap<AccountId, i128> = BTreeMap::new();
        let mut previous_account: Option<AccountId> = None;
        for _ in 0..n_gross {
            let account = AccountId(u64_at(bytes, pos));
            let volume = i128_at(bytes, pos + 8);
            pos += GROSS_LEN;
            if previous_account.map_or(false, |p| account <= p) {
                return Err(CheckpointError::Corrupt("gross volumes not strictly ascending"));
            }
            if volume <= 0 {
                return Err(CheckpointError::Corrupt("non-positive gross volume"));
            }
            previous_account = Some(account);
            gross.insert(account, volume);
        }

        let mut magnitude: BTreeMap<AccountId, u128> = BTreeMap::new();
        for ((account, _), net) in &cells {
            let slot = magnitude.entry(*account).or_insert(0);
            *slot = slot.saturating_add(net.unsigned_abs());
        }
        for (account, total) in &magnitude {
            match gross.get(account) {
                None => return Err(CheckpointError::Corrupt("cell for an account with no gross volume")),
                Some(volume) if *total > *volume as u128 => {
                    return Err(CheckpointError::Corrupt("cells exceed the account's gross volume"))
                }
                Some(_) => {}
            }
        }

        Ok(Checkpoint {
            seq,
            tt,
            cells,
            gross,
        })
    }
}

/// A checkpoint plus the live ledger that continues it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Compacted {
    base: Checkpoint,
    tail: Ledger,
}

impl Compacted {
    /// An empty compacted ledger.
    pub fn new() -> Compacted {
        Compacted::default()
    }

    /// Resume from a checkpoint with an empty tail.
    pub fn from_checkpoint(base: Checkpoint) -> Compacted {
        let tail = Ledger::from_checkpoint(base.seq, base.tt, base.gross.clone());
        Compacted { base, tail }
    }

    /// Reassemble from a checkpoint and a tail that continues it (for example
    /// one recovered from a log segment).
    pub fn from_parts(base: Checkpoint, tail: Ledger) -> Result<Compacted, CheckpointError> {
        if tail.base_seq() != base.seq || tail.base_tt() != base.tt {
            return Err(CheckpointError::Mismatch);
        }
        Ok(Compacted { base, tail })
    }

    /// Mutable access to the live tail, for durable appends through a log.
    /// The tail enforces every ledger rule itself.
    pub fn tail_mut(&mut self) -> &mut Ledger {
        &mut self.tail
    }

    /// The summarised history.
    pub fn base(&self) -> &Checkpoint {
        &self.base
    }

    /// The live entries after the checkpoint.
    pub fn tail(&self) -> &Ledger {
        &self.tail
    }

    /// Sequence number the next appended entry will get.
    pub fn next_seq(&self) -> u64 {
        self.tail.next_seq()
    }

    /// Append with exactly the rules of [`Ledger::append`], including the
    /// transaction-time and gross-volume rules across the checkpoint boundary.
    pub fn append(
        &mut self,
        vt: ValidTime,
        tt: TransactionTime,
        tx: Transaction,
    ) -> Result<(), LedgerError> {
        self.tail.append(vt, tt, tx)
    }

    /// The checkpoint that summarises everything so far.
    pub fn checkpoint(&self) -> Result<Checkpoint, CheckpointError> {
        self.base.absorb(&self.tail)
    }

    /// Fold the live tail into the checkpoint, leaving an empty tail.
    pub fn compact(&mut self) -> Result<(), CheckpointError> {
        let checkpoint = self.checkpoint()?;
        *self = Compacted::from_checkpoint(checkpoint);
        Ok(())
    }

    fn check_horizon(&self, tt: TransactionTime) -> Result<(), QueryError> {
        match self.base.tt {
            Some(horizon) if tt < horizon => Err(QueryError::HistoryArchived),
            _ => Ok(()),
        }
    }

    /// Balance as known at `tt` about the world at `vt`. Identical to the full
    /// ledger's answer whenever `tt` is not earlier than the checkpoint.
    pub fn balance_at(
        &self,
        account: AccountId,
        vt: ValidTime,
        tt: TransactionTime,
    ) -> Result<i128, QueryError> {
        self.check_horizon(tt)?;
        let summarised = self.base.cell_balance(account, vt)?;
        summarised
            .checked_add(self.tail.balance_at(account, vt, tt))
            .ok_or(QueryError::Overflow)
    }

    /// Balances of every account ever posted to, as in [`Ledger::trial_balance`].
    pub fn trial_balance(
        &self,
        vt: ValidTime,
        tt: TransactionTime,
    ) -> Result<BTreeMap<AccountId, i128>, QueryError> {
        self.check_horizon(tt)?;
        let mut out = self.tail.trial_balance(vt, tt);
        for (account, balance) in out.iter_mut() {
            let summarised = self.base.cell_balance(*account, vt)?;
            *balance = balance.checked_add(summarised).ok_or(QueryError::Overflow)?;
        }
        Ok(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ledger::RawPosting;

    fn tx(a: u64, b: u64, n: i128) -> Transaction {
        Transaction::new(&[
            RawPosting::new(a, Side::Debit, n),
            RawPosting::new(b, Side::Credit, n),
        ])
        .unwrap()
    }

    fn sample() -> Compacted {
        let mut c = Compacted::new();
        c.append(ValidTime(10), TransactionTime(1), tx(1, 2, 100)).unwrap();
        c.append(ValidTime(3), TransactionTime(5), tx(1, 3, 50)).unwrap();
        c.append(ValidTime(10), TransactionTime(6), tx(2, 1, 40)).unwrap();
        c.compact().unwrap();
        c
    }

    #[test]
    fn cells_net_per_account_and_valid_time() {
        let c = sample();
        let cp = c.base();
        assert_eq!(cp.seq, 3);
        assert_eq!(cp.tt, Some(TransactionTime(6)));
        // account 1 at vt 10: +100 - 40; at vt 3: +50
        assert_eq!(cp.cells.get(&(AccountId(1), ValidTime(10))), Some(&60));
        assert_eq!(cp.cells.get(&(AccountId(1), ValidTime(3))), Some(&50));
        assert_eq!(cp.cells.get(&(AccountId(2), ValidTime(10))), Some(&-60));
        assert_eq!(cp.gross.get(&AccountId(1)), Some(&190));
        assert!(c.tail().is_empty());
        assert_eq!(c.next_seq(), 3);
    }

    #[test]
    fn roundtrip_truncation_and_bit_flips() {
        let cp = sample().base().clone();
        let bytes = cp.encode();
        assert_eq!(Checkpoint::decode(&bytes), Ok(cp.clone()));
        assert_eq!(Checkpoint::decode(&Checkpoint::new().encode()), Ok(Checkpoint::new()));
        for len in 0..bytes.len() {
            assert!(Checkpoint::decode(&bytes[..len]).is_err(), "len {len}");
        }
        for byte in 0..bytes.len() {
            for bit in 0..8 {
                let mut bad = bytes.clone();
                bad[byte] ^= 1 << bit;
                assert!(Checkpoint::decode(&bad).is_err(), "flip {byte}:{bit}");
            }
        }
    }

    #[test]
    fn structurally_invalid_checkpoints_are_rejected() {
        let good = sample().base().clone();

        let mut c = good.clone();
        c.cells.insert((AccountId(9), ValidTime(1)), 5); // no gross volume for 9
        assert!(matches!(
            Checkpoint::decode(&c.encode()),
            Err(CheckpointError::Corrupt(_))
        ));

        let mut c = good.clone();
        c.cells.insert((AccountId(1), ValidTime(99)), 0);
        assert!(matches!(
            Checkpoint::decode(&c.encode()),
            Err(CheckpointError::Corrupt(_))
        ));

        let mut c = good.clone();
        c.cells.insert((AccountId(1), ValidTime(99)), 1_000_000); // exceeds gross 190
        assert!(matches!(
            Checkpoint::decode(&c.encode()),
            Err(CheckpointError::Corrupt(_))
        ));

        let mut c = good.clone();
        c.gross.insert(AccountId(7), 0);
        assert!(matches!(
            Checkpoint::decode(&c.encode()),
            Err(CheckpointError::Corrupt(_))
        ));

        let mut c = good;
        c.tt = None; // time missing although history is non-empty
        assert!(matches!(
            Checkpoint::decode(&c.encode()),
            Err(CheckpointError::Corrupt(_))
        ));
    }

    #[test]
    fn queries_before_the_checkpoint_are_refused() {
        let c = sample();
        let q = |vt, tt| c.balance_at(AccountId(1), ValidTime(vt), TransactionTime(tt));
        assert_eq!(q(10, 5), Err(QueryError::HistoryArchived));
        assert_eq!(q(10, 6), Ok(110));
        assert_eq!(q(3, 6), Ok(50));
        assert_eq!(q(9, 100), Ok(50));
        assert_eq!(
            c.trial_balance(ValidTime(10), TransactionTime(0)),
            Err(QueryError::HistoryArchived)
        );
    }

    #[test]
    fn absorb_rejects_a_tail_that_does_not_continue_the_checkpoint() {
        let c = sample();
        let unrelated = Ledger::new();
        assert_eq!(c.base().absorb(&unrelated), Err(CheckpointError::Mismatch));
    }
}
