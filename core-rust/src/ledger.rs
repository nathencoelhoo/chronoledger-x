//! Bi-temporal double-entry ledger state machine.
//!
//! This is the systems-level twin of `ChronoLedger.Spec` (Haskell). Semantics
//! are identical:
//!
//! * A [`Transaction`] is a non-empty list of [`Transfer`]s, each debiting one
//!   account and crediting another by the same strictly positive `i128`
//!   amount, so postings always sum to zero. The fields are private and the
//!   only constructors validate, so an unbalanced transaction cannot exist.
//! * The [`Ledger`] is append-only. Transaction time must be non-decreasing;
//!   valid time may be arbitrarily backdated.
//! * Per-account gross volume (sum of posting magnitudes) must stay within
//!   `i128::MAX`. This guarantees every point-in-time balance fits in `i128`.

use std::collections::BTreeMap;
use std::error::Error;
use std::fmt;

/// Fixed-point scale: 1 unit = 10^-8 of the currency.
pub const SCALE_DIGITS: u32 = 8;

/// Decimal text of the largest representable amount (`i128::MAX`).
pub const AMOUNT_MAX_STR: &str = "170141183460469231731687303715884105727";
/// Decimal text of the smallest representable amount (`i128::MIN`).
pub const AMOUNT_MIN_STR: &str = "-170141183460469231731687303715884105728";

const BOUND: &str = "gross-volume invariant guarantees balances fit in i128";

/// Account identifier.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct AccountId(pub u64);

/// Real-world effective time. May be backdated.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct ValidTime(pub u64);

/// Ledger recording time. Non-decreasing.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct TransactionTime(pub u64);

/// Posting side. Debits increase an account's balance, credits decrease it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Side {
    /// Increases the balance.
    Debit,
    /// Decreases the balance.
    Credit,
}

impl Side {
    /// The opposite side.
    pub fn flip(self) -> Side {
        match self {
            Side::Debit => Side::Credit,
            Side::Credit => Side::Debit,
        }
    }
}

/// An untrusted wire amount. Decimal strings beyond the `i128` range are kept
/// as `Above`/`Below` so validation reports the same error as the spec.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RawAmount {
    /// Fits in `i128`.
    Value(i128),
    /// Greater than `i128::MAX`.
    Above,
    /// Less than `i128::MIN`.
    Below,
}

impl RawAmount {
    /// Parse an optionally negative decimal integer. Returns `None` for
    /// anything that is not `-?[0-9]+`.
    pub fn parse_decimal(s: &str) -> Option<RawAmount> {
        let (negative, digits) = match s.strip_prefix('-') {
            Some(rest) => (true, rest),
            None => (false, s),
        };
        if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        Some(match s.parse::<i128>() {
            Ok(v) => RawAmount::Value(v),
            Err(_) if negative => RawAmount::Below,
            Err(_) => RawAmount::Above,
        })
    }
}

/// An untrusted posting as received from the wire.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RawPosting {
    /// Target account.
    pub account: AccountId,
    /// Debit or credit.
    pub side: Side,
    /// Unvalidated amount.
    pub amount: RawAmount,
}

impl RawPosting {
    /// Convenience constructor for in-range amounts.
    pub fn new(account: u64, side: Side, amount: i128) -> Self {
        RawPosting {
            account: AccountId(account),
            side,
            amount: RawAmount::Value(amount),
        }
    }
}

/// Why untrusted postings were refused. Codes match the test vectors.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TxError {
    /// Fewer than two postings.
    TooFewPostings,
    /// An amount was zero or negative.
    NonPositiveAmount,
    /// An amount exceeded `i128::MAX`.
    AmountOutOfRange,
    /// Total debits differ from total credits.
    Unbalanced,
}

impl TxError {
    /// Stable machine-readable code shared with the Haskell oracle.
    pub fn code(self) -> &'static str {
        match self {
            TxError::TooFewPostings => "too_few_postings",
            TxError::NonPositiveAmount => "non_positive_amount",
            TxError::AmountOutOfRange => "amount_out_of_range",
            TxError::Unbalanced => "unbalanced",
        }
    }
}

impl fmt::Display for TxError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.code())
    }
}

impl Error for TxError {}

/// Atomic unit of double entry.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Transfer {
    /// Account debited.
    pub debit: AccountId,
    /// Account credited.
    pub credit: AccountId,
    /// Strictly positive magnitude.
    pub amount: i128,
}

/// A balanced, non-empty transaction.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Transaction {
    transfers: Vec<Transfer>,
}

impl Transaction {
    /// Validate untrusted postings and decompose them into transfers.
    ///
    /// Check order matches the spec: at least two postings; every amount
    /// positive; every amount within range; debits equal credits. Debits and
    /// credits are paired greedily in input order. Balance is decided by the
    /// pairing exhausting both sides together, so no sum can overflow.
    pub fn new(raw: &[RawPosting]) -> Result<Transaction, TxError> {
        if raw.len() < 2 {
            return Err(TxError::TooFewPostings);
        }
        let non_positive = |p: &RawPosting| match p.amount {
            RawAmount::Below => true,
            RawAmount::Value(v) => v <= 0,
            RawAmount::Above => false,
        };
        if raw.iter().any(non_positive) {
            return Err(TxError::NonPositiveAmount);
        }
        if raw.iter().any(|p| p.amount == RawAmount::Above) {
            return Err(TxError::AmountOutOfRange);
        }

        let mut debits: Vec<(AccountId, i128)> = Vec::new();
        let mut credits: Vec<(AccountId, i128)> = Vec::new();
        for p in raw {
            if let RawAmount::Value(v) = p.amount {
                match p.side {
                    Side::Debit => debits.push((p.account, v)),
                    Side::Credit => credits.push((p.account, v)),
                }
            }
        }

        let mut transfers = Vec::new();
        let mut di = debits.into_iter();
        let mut ci = credits.into_iter();
        let mut d = di.next();
        let mut c = ci.next();
        loop {
            match (d, c) {
                (None, None) => break,
                (Some(_), None) | (None, Some(_)) => return Err(TxError::Unbalanced),
                (Some((da, dn)), Some((ca, cn))) => {
                    let m = dn.min(cn);
                    transfers.push(Transfer {
                        debit: da,
                        credit: ca,
                        amount: m,
                    });
                    d = if dn == m { di.next() } else { Some((da, dn - m)) };
                    c = if cn == m { ci.next() } else { Some((ca, cn - m)) };
                }
            }
        }
        Ok(Transaction { transfers })
    }

    /// Build from already-paired transfers (used when replaying the WAL).
    pub fn from_transfers(transfers: Vec<Transfer>) -> Result<Transaction, TxError> {
        if transfers.is_empty() {
            return Err(TxError::TooFewPostings);
        }
        if transfers.iter().any(|t| t.amount <= 0) {
            return Err(TxError::NonPositiveAmount);
        }
        Ok(Transaction { transfers })
    }

    /// The transfers making up this transaction.
    pub fn transfers(&self) -> &[Transfer] {
        &self.transfers
    }

    /// All postings as `(account, side, magnitude)`, debit then credit per
    /// transfer.
    pub fn postings(&self) -> impl Iterator<Item = (AccountId, Side, i128)> + '_ {
        self.transfers.iter().flat_map(|t| {
            [
                (t.debit, Side::Debit, t.amount),
                (t.credit, Side::Credit, t.amount),
            ]
        })
    }
}

fn signed(side: Side, magnitude: i128) -> i128 {
    match side {
        Side::Debit => magnitude,
        Side::Credit => -magnitude,
    }
}

/// An immutable ledger record.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Entry {
    /// Position in the ledger, starting at 0 with no gaps.
    pub seq: u64,
    /// When the transaction is effective in the real world.
    pub valid: ValidTime,
    /// When the ledger recorded it.
    pub recorded: TransactionTime,
    /// The transaction.
    pub tx: Transaction,
}

/// Why an append was refused. Codes match the test vectors.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LedgerError {
    /// Transaction time went backwards.
    TxTimeRegression,
    /// The lowest-numbered account whose gross volume would exceed `i128::MAX`.
    GrossOverflow(AccountId),
}

impl LedgerError {
    /// Stable machine-readable code shared with the Haskell oracle.
    pub fn code(self) -> &'static str {
        match self {
            LedgerError::TxTimeRegression => "tx_time_regression",
            LedgerError::GrossOverflow(_) => "gross_overflow",
        }
    }
}

impl fmt::Display for LedgerError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            LedgerError::TxTimeRegression => f.write_str("transaction time regression"),
            LedgerError::GrossOverflow(a) => write!(f, "gross volume overflow on account {}", a.0),
        }
    }
}

impl Error for LedgerError {}

/// Append-only bi-temporal ledger.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Ledger {
    entries: Vec<Entry>,
    gross: BTreeMap<AccountId, i128>,
    // A ledger resumed from a checkpoint holds only the entries after it.
    // `base_seq` entries (and everything up to `base_tt`) were summarised.
    base_seq: u64,
    base_tt: Option<TransactionTime>,
}

impl Ledger {
    /// An empty ledger.
    pub fn new() -> Ledger {
        Ledger::default()
    }

    /// A ledger that continues from a checkpoint: `base_seq` entries have
    /// already been summarised, the last of them recorded at `base_tt`, and
    /// every account's gross volume so far is `gross`. Only entries appended
    /// from here on are held, so queries on this ledger alone cover just
    /// those; see `compact::Compacted` for the combined view.
    pub fn from_checkpoint(
        base_seq: u64,
        base_tt: Option<TransactionTime>,
        gross: BTreeMap<AccountId, i128>,
    ) -> Ledger {
        Ledger {
            entries: Vec::new(),
            gross,
            base_seq,
            base_tt,
        }
    }

    /// Sequence number the next appended entry will get.
    pub fn next_seq(&self) -> u64 {
        self.base_seq + self.entries.len() as u64
    }

    /// Number of entries summarised by the checkpoint this ledger resumed from.
    pub fn base_seq(&self) -> u64 {
        self.base_seq
    }

    /// Recorded time of the last summarised entry, if resumed from a checkpoint.
    pub fn base_tt(&self) -> Option<TransactionTime> {
        self.base_tt
    }

    /// Per-account gross volumes (including any summarised history).
    pub fn gross_volumes(&self) -> &BTreeMap<AccountId, i128> {
        &self.gross
    }

    /// Number of accepted entries held in memory.
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// True if nothing has been appended.
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// All entries in append order.
    pub fn entries(&self) -> &[Entry] {
        &self.entries
    }

    /// Every account ever posted to, ascending.
    pub fn accounts(&self) -> impl Iterator<Item = AccountId> + '_ {
        self.gross.keys().copied()
    }

    /// Sum of posting magnitudes for an account over the whole ledger.
    pub fn gross_volume(&self, account: AccountId) -> i128 {
        self.gross.get(&account).copied().unwrap_or(0)
    }

    fn plan(
        &self,
        tt: TransactionTime,
        tx: &Transaction,
    ) -> Result<BTreeMap<AccountId, i128>, LedgerError> {
        let last = self.entries.last().map(|e| e.recorded).or(self.base_tt);
        if let Some(last) = last {
            if tt < last {
                return Err(LedgerError::TxTimeRegression);
            }
        }
        let mut delta: BTreeMap<AccountId, u128> = BTreeMap::new();
        for (account, _, magnitude) in tx.postings() {
            let slot = delta.entry(account).or_insert(0);
            *slot = slot.saturating_add(magnitude as u128);
        }
        let mut updated = BTreeMap::new();
        // Ascending order: the lowest offending account is reported.
        for (account, d) in delta {
            let current = self.gross.get(&account).copied().unwrap_or(0) as u128;
            let total = current.saturating_add(d);
            if total > i128::MAX as u128 {
                return Err(LedgerError::GrossOverflow(account));
            }
            updated.insert(account, total as i128);
        }
        Ok(updated)
    }

    /// Check whether an append at `tt` would be accepted, without mutating.
    pub fn validate(&self, tt: TransactionTime, tx: &Transaction) -> Result<(), LedgerError> {
        self.plan(tt, tx).map(|_| ())
    }

    /// Append a transaction effective at `vt`, recorded at `tt`. On error the
    /// ledger is unchanged.
    pub fn append(
        &mut self,
        vt: ValidTime,
        tt: TransactionTime,
        tx: Transaction,
    ) -> Result<(), LedgerError> {
        let updated = self.plan(tt, &tx)?;
        for (account, gross) in updated {
            self.gross.insert(account, gross);
        }
        let seq = self.next_seq();
        self.entries.push(Entry {
            seq,
            valid: vt,
            recorded: tt,
            tx,
        });
        Ok(())
    }

    fn visible(
        &self,
        vt: ValidTime,
        tt: TransactionTime,
    ) -> impl Iterator<Item = &Entry> + '_ {
        self.entries
            .iter()
            .filter(move |e| e.valid <= vt && e.recorded <= tt)
    }

    /// Balance of one account as the ledger knew it at `tt` about the world
    /// as of `vt`.
    pub fn balance_at(&self, account: AccountId, vt: ValidTime, tt: TransactionTime) -> i128 {
        let mut sum: i128 = 0;
        for entry in self.visible(vt, tt) {
            for (a, side, magnitude) in entry.tx.postings() {
                if a == account {
                    sum = sum.checked_add(signed(side, magnitude)).expect(BOUND);
                }
            }
        }
        sum
    }

    /// Balances of every account ever posted to (zero where nothing is
    /// visible), ascending by account.
    pub fn trial_balance(
        &self,
        vt: ValidTime,
        tt: TransactionTime,
    ) -> BTreeMap<AccountId, i128> {
        let mut tb: BTreeMap<AccountId, i128> = self.gross.keys().map(|&a| (a, 0)).collect();
        for entry in self.visible(vt, tt) {
            for (a, side, magnitude) in entry.tx.postings() {
                let slot = tb.entry(a).or_insert(0);
                *slot = slot.checked_add(signed(side, magnitude)).expect(BOUND);
            }
        }
        tb
    }

    /// Sum of all balances at a cut. Conservation of money says this is
    /// `Some(0)`. `None` means the running sum itself left the `i128` range,
    /// which can only happen with extreme balances across many accounts.
    pub fn total_at(&self, vt: ValidTime, tt: TransactionTime) -> Option<i128> {
        self.trial_balance(vt, tt)
            .values()
            .try_fold(0i128, |acc, &b| acc.checked_add(b))
    }

    /// Accounts holding a net credit balance, as non-negative magnitudes,
    /// ascending by account. These are the leaves of the liabilities tree.
    pub fn liabilities_at(&self, vt: ValidTime, tt: TransactionTime) -> Vec<(AccountId, u128)> {
        self.trial_balance(vt, tt)
            .into_iter()
            .filter(|&(_, b)| b < 0)
            .map(|(a, b)| (a, b.unsigned_abs()))
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dr(a: u64, n: i128) -> RawPosting {
        RawPosting::new(a, Side::Debit, n)
    }
    fn cr(a: u64, n: i128) -> RawPosting {
        RawPosting::new(a, Side::Credit, n)
    }
    fn tx(p: &[RawPosting]) -> Transaction {
        Transaction::new(p).expect("fixture must be valid")
    }
    fn bal(l: &Ledger, a: u64, vt: u64, tt: u64) -> i128 {
        l.balance_at(AccountId(a), ValidTime(vt), TransactionTime(tt))
    }

    #[test]
    fn validation_edge_cases() {
        assert_eq!(Transaction::new(&[]), Err(TxError::TooFewPostings));
        assert_eq!(Transaction::new(&[dr(1, 5)]), Err(TxError::TooFewPostings));
        assert_eq!(Transaction::new(&[dr(1, 0), cr(2, 0)]), Err(TxError::NonPositiveAmount));
        assert_eq!(Transaction::new(&[dr(1, -5), cr(2, -5)]), Err(TxError::NonPositiveAmount));
        let above = RawPosting {
            account: AccountId(1),
            side: Side::Debit,
            amount: RawAmount::Above,
        };
        assert_eq!(Transaction::new(&[above, cr(2, 1)]), Err(TxError::AmountOutOfRange));
        assert_eq!(Transaction::new(&[dr(1, 10), cr(2, 9)]), Err(TxError::Unbalanced));
        assert_eq!(Transaction::new(&[dr(1, 10), dr(2, 10)]), Err(TxError::Unbalanced));
        assert!(Transaction::new(&[dr(1, i128::MAX), cr(2, i128::MAX)]).is_ok());
        assert!(Transaction::new(&[dr(1, 10), cr(1, 4), cr(2, 6)]).is_ok());
        // Many near-max postings must not overflow the balance check.
        let many = [
            dr(1, i128::MAX),
            dr(2, i128::MAX),
            dr(3, i128::MAX),
            cr(4, i128::MAX),
            cr(5, i128::MAX),
            cr(6, i128::MAX),
        ];
        assert!(Transaction::new(&many).is_ok());
    }

    #[test]
    fn decimal_parsing() {
        assert_eq!(RawAmount::parse_decimal("42"), Some(RawAmount::Value(42)));
        assert_eq!(RawAmount::parse_decimal("-7"), Some(RawAmount::Value(-7)));
        assert_eq!(
            RawAmount::parse_decimal("170141183460469231731687303715884105727"),
            Some(RawAmount::Value(i128::MAX))
        );
        assert_eq!(
            RawAmount::parse_decimal("170141183460469231731687303715884105728"),
            Some(RawAmount::Above)
        );
        assert_eq!(
            RawAmount::parse_decimal("-170141183460469231731687303715884105729"),
            Some(RawAmount::Below)
        );
        assert_eq!(RawAmount::parse_decimal(""), None);
        assert_eq!(RawAmount::parse_decimal("-"), None);
        assert_eq!(RawAmount::parse_decimal("+1"), None);
        assert_eq!(RawAmount::parse_decimal("1.5"), None);
    }

    #[test]
    fn decomposition_preserves_per_account_totals() {
        let t = tx(&[dr(1, 10), cr(2, 4), cr(3, 6)]);
        let mut net: BTreeMap<u64, i128> = BTreeMap::new();
        for (a, side, n) in t.postings() {
            *net.entry(a.0).or_insert(0) += signed(side, n);
        }
        assert_eq!(net.get(&1), Some(&10));
        assert_eq!(net.get(&2), Some(&-4));
        assert_eq!(net.get(&3), Some(&-6));
    }

    #[test]
    fn bitemporal_worked_example() {
        let mut l = Ledger::new();
        l.append(ValidTime(10), TransactionTime(1), tx(&[dr(1, 100), cr(2, 100)])).unwrap();
        l.append(ValidTime(3), TransactionTime(5), tx(&[dr(1, 50), cr(3, 50)])).unwrap();
        assert_eq!(bal(&l, 1, 5, 4), 0);
        assert_eq!(bal(&l, 1, 5, 5), 50);
        assert_eq!(bal(&l, 1, 10, 4), 100);
        assert_eq!(bal(&l, 1, 10, 5), 150);
        assert_eq!(bal(&l, 1, 2, 9), 0);
    }

    #[test]
    fn tx_time_regression_rejected_and_state_unchanged() {
        let mut l = Ledger::new();
        l.append(ValidTime(1), TransactionTime(10), tx(&[dr(1, 5), cr(2, 5)])).unwrap();
        let before = l.clone();
        let r = l.append(ValidTime(2), TransactionTime(9), tx(&[dr(1, 5), cr(2, 5)]));
        assert_eq!(r, Err(LedgerError::TxTimeRegression));
        assert_eq!(l, before);
        assert!(l.append(ValidTime(3), TransactionTime(10), tx(&[dr(1, 7), cr(2, 7)])).is_ok());
    }

    #[test]
    fn gross_overflow_rejected_atomically() {
        let mut l = Ledger::new();
        l.append(ValidTime(1), TransactionTime(1), tx(&[dr(1, i128::MAX), cr(2, i128::MAX)])).unwrap();
        let before = l.clone();
        let r = l.append(ValidTime(2), TransactionTime(2), tx(&[dr(1, 1), cr(3, 1)]));
        assert_eq!(r, Err(LedgerError::GrossOverflow(AccountId(1))));
        assert_eq!(l, before);
        assert_eq!(bal(&l, 1, 9, 9), i128::MAX);
        assert_eq!(bal(&l, 2, 9, 9), -i128::MAX);
        assert_eq!(l.gross_volume(AccountId(3)), 0);
    }

    struct XorShift(u64);
    impl XorShift {
        fn next(&mut self) -> u64 {
            let mut x = self.0;
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            self.0 = x;
            x
        }
    }

    #[test]
    fn conservation_under_out_of_order_backdating() {
        for seed in 1..=200u64 {
            let mut rng = XorShift(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1);
            let mut l = Ledger::new();
            for i in 0..30u64 {
                let n = 1 + rng.next() % 3;
                let mut raw = Vec::new();
                for _ in 0..n {
                    let d = 1 + rng.next() % 6;
                    let c = 1 + rng.next() % 6;
                    let a = 1 + (rng.next() % 1000) as i128;
                    raw.push(dr(d, a));
                    raw.push(cr(c, a));
                }
                let t = tx(&raw);
                l.append(ValidTime(rng.next() % 50), TransactionTime(i + 1), t).unwrap();
            }
            for _ in 0..10 {
                let vt = ValidTime(rng.next() % 60);
                let tt = TransactionTime(rng.next() % 40);
                assert_eq!(l.total_at(vt, tt), Some(0), "seed {seed}");
                let tb = l.trial_balance(vt, tt);
                for (a, b) in &tb {
                    assert_eq!(l.balance_at(*a, vt, tt), *b);
                }
            }
        }
    }

    #[test]
    fn reversal_is_neutral_at_every_valid_time() {
        let mut l = Ledger::new();
        l.append(ValidTime(7), TransactionTime(1), tx(&[dr(1, 40), cr(2, 25), cr(3, 15)])).unwrap();
        l.append(ValidTime(7), TransactionTime(2), tx(&[cr(1, 40), dr(2, 25), dr(3, 15)])).unwrap();
        for vt in 0..12 {
            for a in 1..=3 {
                assert_eq!(bal(&l, a, vt, 2), 0);
            }
        }
        assert_eq!(bal(&l, 1, 7, 1), 40);
    }

    #[test]
    fn liabilities_are_credit_balances() {
        let mut l = Ledger::new();
        l.append(ValidTime(1), TransactionTime(1), tx(&[dr(1, 100), cr(2, 60), cr(3, 40)])).unwrap();
        let liabs = l.liabilities_at(ValidTime(9), TransactionTime(9));
        assert_eq!(liabs, vec![(AccountId(2), 60), (AccountId(3), 40)]);
    }
}
