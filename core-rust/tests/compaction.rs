//! Compaction must be invisible: a ledger that is checkpointed at arbitrary
//! points answers every query at or after the checkpoint exactly like the
//! ledger that kept all its history, and applies the same acceptance rules.

use chronoledger_core::compact::{Checkpoint, CheckpointError, Compacted, QueryError};
use chronoledger_core::ledger::{
    AccountId, Ledger, LedgerError, RawPosting, Side, Transaction, TransactionTime, ValidTime,
};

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

struct Op {
    vt: u64,
    tt: u64,
    tx: Transaction,
}

/// Random balanced transactions. Valid times are arbitrary (heavily
/// backdated); transaction times mostly increase but occasionally go
/// backwards, and with `huge` some amounts are large enough to trip the
/// gross-volume rule, so rejections are exercised on both sides.
fn gen_ops(rng: &mut XorShift, n: usize, huge: bool) -> Vec<Op> {
    (0..n)
        .map(|i| {
            let legs = 1 + rng.next() % 3;
            let mut raw = Vec::new();
            for _ in 0..legs {
                let d = 1 + rng.next() % 6;
                let c = 1 + rng.next() % 6;
                let amount: i128 = if huge && rng.next() % 6 == 0 {
                    (i128::MAX / 4) + i128::from((rng.next() % 1000) as u32)
                } else {
                    1 + i128::from((rng.next() % 1000) as u32)
                };
                raw.push(RawPosting::new(d, Side::Debit, amount));
                raw.push(RawPosting::new(c, Side::Credit, amount));
            }
            let tt = if rng.next() % 12 == 0 { 1 } else { i as u64 + 1 };
            Op {
                vt: rng.next() % 50,
                tt,
                tx: Transaction::new(&raw).expect("generated postings are balanced"),
            }
        })
        .collect()
}

#[test]
fn compaction_preserves_every_answer_and_every_decision() {
    for seed in 1..=150u64 {
        let mut rng = XorShift(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1);
        let ops = gen_ops(&mut rng, 40, seed % 3 == 0);
        let mut points = [rng.next() % 41, rng.next() % 41];
        points.sort_unstable();

        let mut full = Ledger::new();
        let mut compacted = Compacted::new();
        for (i, op) in ops.iter().enumerate() {
            if points.contains(&(i as u64)) {
                compacted.compact().expect("compaction of a valid ledger");
            }
            let a = full.append(ValidTime(op.vt), TransactionTime(op.tt), op.tx.clone());
            let b = compacted.append(ValidTime(op.vt), TransactionTime(op.tt), op.tx.clone());
            assert_eq!(a, b, "seed {seed}: op {i} was decided differently");
        }
        assert_eq!(compacted.next_seq(), full.next_seq(), "seed {seed}");

        let horizon = compacted.base().tt.map_or(0, |t| t.0);
        for k in 0..60u64 {
            let account = AccountId(1 + rng.next() % 6);
            let vt = ValidTime(rng.next() % 60);
            // Half the queries at or after the checkpoint, half anywhere.
            let tt = if k % 2 == 0 {
                TransactionTime(horizon + rng.next() % 10)
            } else {
                TransactionTime(rng.next() % 50)
            };
            match compacted.balance_at(account, vt, tt) {
                Ok(got) => assert_eq!(got, full.balance_at(account, vt, tt), "seed {seed} {k}"),
                Err(QueryError::HistoryArchived) => assert!(tt.0 < horizon, "seed {seed} {k}"),
                Err(e) => panic!("seed {seed}: unexpected {e}"),
            }
            match compacted.trial_balance(vt, tt) {
                Ok(got) => assert_eq!(got, full.trial_balance(vt, tt), "seed {seed} {k}"),
                Err(QueryError::HistoryArchived) => assert!(tt.0 < horizon, "seed {seed} {k}"),
                Err(e) => panic!("seed {seed}: unexpected {e}"),
            }
        }
    }
}

#[test]
fn a_transaction_and_its_reversal_leave_no_trace() {
    let mut c = Compacted::new();
    for i in 0..50u64 {
        let amount = 1000 + i as i128;
        let forward = Transaction::new(&[
            RawPosting::new(1, Side::Debit, amount),
            RawPosting::new(2, Side::Credit, amount),
        ])
        .unwrap();
        let reverse = Transaction::new(&[
            RawPosting::new(1, Side::Credit, amount),
            RawPosting::new(2, Side::Debit, amount),
        ])
        .unwrap();
        c.append(ValidTime(7), TransactionTime(2 * i + 1), forward).unwrap();
        c.append(ValidTime(7), TransactionTime(2 * i + 2), reverse).unwrap();
    }
    c.compact().unwrap();
    assert_eq!(c.base().seq, 100);
    assert!(c.base().cells.is_empty(), "100 entries should collapse to nothing");
    assert_eq!(c.balance_at(AccountId(1), ValidTime(7), TransactionTime(100)), Ok(0));
    // The gross volumes survive: the overflow rule still sees the history.
    assert!(c.base().gross[&AccountId(1)] > 100_000);
}

#[test]
fn acceptance_rules_hold_across_the_checkpoint_boundary() {
    let big = Transaction::new(&[
        RawPosting::new(1, Side::Debit, i128::MAX),
        RawPosting::new(2, Side::Credit, i128::MAX),
    ])
    .unwrap();
    let one = Transaction::new(&[
        RawPosting::new(1, Side::Debit, 1),
        RawPosting::new(3, Side::Credit, 1),
    ])
    .unwrap();

    let mut c = Compacted::new();
    c.append(ValidTime(1), TransactionTime(10), big).unwrap();
    c.compact().unwrap();

    // Gross volume of account 1 is already at the limit.
    assert_eq!(
        c.append(ValidTime(2), TransactionTime(11), one.clone()),
        Err(LedgerError::GrossOverflow(AccountId(1)))
    );
    // Transaction time may not precede the checkpoint's last entry.
    let small = Transaction::new(&[
        RawPosting::new(4, Side::Debit, 5),
        RawPosting::new(5, Side::Credit, 5),
    ])
    .unwrap();
    assert_eq!(
        c.append(ValidTime(2), TransactionTime(9), small.clone()),
        Err(LedgerError::TxTimeRegression)
    );
    c.append(ValidTime(2), TransactionTime(10), small).unwrap();
    assert_eq!(c.balance_at(AccountId(1), ValidTime(9), TransactionTime(10)), Ok(i128::MAX));
}

#[test]
fn repeated_compaction_and_serialization_round_trip() {
    let mut rng = XorShift(0xC0FFEE);
    let ops = gen_ops(&mut rng, 60, false);
    let mut staged = Compacted::new();
    let mut resumed = Compacted::new();
    for (i, op) in ops.iter().enumerate() {
        staged.append(ValidTime(op.vt), TransactionTime(op.tt), op.tx.clone()).ok();
        resumed.append(ValidTime(op.vt), TransactionTime(op.tt), op.tx.clone()).ok();
        if i % 15 == 14 {
            staged.compact().unwrap();
            // Round-trip the checkpoint through its byte form and resume from it.
            let bytes = resumed.checkpoint().unwrap().encode();
            let cp = Checkpoint::decode(&bytes).expect("valid checkpoint decodes");
            assert_eq!(cp, resumed.checkpoint().unwrap());
            resumed = Compacted::from_checkpoint(cp);
        }
    }
    assert_eq!(staged.checkpoint().unwrap(), resumed.checkpoint().unwrap());
    assert_eq!(
        staged.checkpoint().unwrap().encode(),
        resumed.checkpoint().unwrap().encode(),
        "encoding is canonical"
    );
}

#[test]
fn damaged_checkpoint_bytes_never_decode() {
    let mut rng = XorShift(7);
    let mut c = Compacted::new();
    for (i, op) in gen_ops(&mut rng, 30, false).iter().enumerate() {
        c.append(ValidTime(op.vt), TransactionTime(op.tt.max(i as u64 + 1)), op.tx.clone()).ok();
    }
    c.compact().unwrap();
    let bytes = c.base().encode();
    assert!(bytes.len() > 200, "the sweep should cover a realistic checkpoint");
    assert_eq!(Checkpoint::decode(&bytes).as_ref(), Ok(c.base()));
    for len in 0..bytes.len() {
        assert!(Checkpoint::decode(&bytes[..len]).is_err(), "truncated to {len}");
    }
    for byte in 0..bytes.len() {
        let mut bad = bytes.clone();
        bad[byte] ^= 1 << (byte % 8);
        assert!(
            matches!(
                Checkpoint::decode(&bad),
                Err(CheckpointError::BadMagic
                    | CheckpointError::BadChecksum
                    | CheckpointError::Truncated
                    | CheckpointError::Corrupt(_))
            ),
            "flip in byte {byte} decoded"
        );
    }
}
