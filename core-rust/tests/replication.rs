//! Replication must converge, refuse damage and disorder without changing
//! state, and expose divergent histories through the hash chain.

use chronoledger_core::ledger::{
    Ledger, LedgerError, RawPosting, Side, Transaction, TransactionTime, ValidTime,
};
use chronoledger_core::replica::{
    genesis, Applied, Follower, Leader, ReplicationError, SyncStatus,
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

fn dr(a: u64, n: i128) -> RawPosting {
    RawPosting::new(a, Side::Debit, n)
}

fn cr(a: u64, n: i128) -> RawPosting {
    RawPosting::new(a, Side::Credit, n)
}

fn tx(a: u64, b: u64, n: i128) -> Transaction {
    Transaction::new(&[dr(a, n), cr(b, n)]).unwrap()
}

struct Op {
    vt: u64,
    tt: u64,
    tx: Transaction,
}

fn random_ops(rng: &mut XorShift, n: usize) -> Vec<Op> {
    (0..n)
        .map(|i| {
            let mut raw = Vec::new();
            for _ in 0..(1 + rng.next() % 3) {
                let amount = 1 + i128::from((rng.next() % 1000) as u32);
                raw.push(dr(1 + rng.next() % 6, amount));
                raw.push(cr(1 + rng.next() % 6, amount));
            }
            Op {
                vt: rng.next() % 50,
                tt: if rng.next() % 12 == 0 { 1 } else { i as u64 + 1 },
                tx: Transaction::new(&raw).unwrap(),
            }
        })
        .collect()
}

/// A leader with `n` valid commits (strictly increasing transaction times).
fn simple_leader(n: u64) -> Leader {
    let mut leader = Leader::new();
    for i in 0..n {
        let t = Transaction::new(&[
            dr(1 + i % 3, 10 + i as i128),
            dr(4, 5),
            cr(5 + i % 2, 15 + i as i128),
        ])
        .unwrap();
        leader.commit(ValidTime(i), TransactionTime(i + 1), t).unwrap();
    }
    leader
}

#[test]
fn followers_converge_with_the_leader_under_any_batching() {
    for seed in 1..=60u64 {
        let mut rng = XorShift(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1);
        let ops = random_ops(&mut rng, 40);

        let mut leader = Leader::new();
        let mut plain = Ledger::new();
        for (i, op) in ops.iter().enumerate() {
            let expected = plain.append(ValidTime(op.vt), TransactionTime(op.tt), op.tx.clone());
            let got = leader.commit(ValidTime(op.vt), TransactionTime(op.tt), op.tx.clone());
            match (expected, got) {
                (Ok(()), Ok(())) => {}
                (Err(e), Err(ReplicationError::Rejected(g))) => assert_eq!(e, g, "seed {seed} op {i}"),
                (e, g) => panic!("seed {seed} op {i}: plain {e:?} but leader {g:?}"),
            }
        }
        assert_eq!(leader.ledger(), &plain, "seed {seed}");

        let mut follower = Follower::new();
        let mut twin = Follower::new();
        loop {
            assert!(
                matches!(follower.status(&leader), SyncStatus::InSync | SyncStatus::Behind(_)),
                "seed {seed}"
            );
            // Fetch a window that sometimes overlaps what was already applied.
            let from = follower.next_seq().saturating_sub(rng.next() % 3);
            let window = leader.fetch(from, 1 + (rng.next() % 7) as usize);
            if follower.next_seq() == leader.next_seq() {
                break;
            }
            follower.apply_batch(window).unwrap();
        }
        // A second follower fed everything in one go must end identically.
        twin.apply_batch(leader.fetch(0, usize::MAX)).unwrap();

        assert_eq!(follower.ledger(), leader.ledger(), "seed {seed}");
        assert_eq!(follower.head(), leader.head(), "seed {seed}");
        assert_eq!(follower.status(&leader), SyncStatus::InSync, "seed {seed}");
        assert_eq!(twin.ledger(), follower.ledger(), "seed {seed}");
        assert_eq!(twin.head(), follower.head(), "seed {seed}");
    }
}

#[test]
fn disorder_is_refused_and_duplicates_are_harmless() {
    let leader = simple_leader(5);
    let records: Vec<Vec<u8>> = leader.fetch(0, 5).to_vec();
    let mut f = Follower::new();

    assert!(matches!(
        f.apply(&records[2]),
        Err(ReplicationError::Gap { expected: 0, got: 2 })
    ));
    assert_eq!(f.next_seq(), 0);
    assert_eq!(f.head(), genesis());

    assert!(matches!(f.apply(&records[0]), Ok(Applied::New)));
    assert!(matches!(f.apply(&records[0]), Ok(Applied::Duplicate)));
    assert!(matches!(f.apply(&records[1]), Ok(Applied::New)));
    assert!(matches!(
        f.apply(&records[3]),
        Err(ReplicationError::Gap { expected: 2, got: 3 })
    ));
    assert_eq!(f.next_seq(), 2);

    // Re-delivering an overlapping window applies only what is new.
    assert_eq!(f.apply_batch(&records[0..4]).unwrap(), 2);
    assert_eq!(f.next_seq(), 4);

    // A *different* record claiming an already-applied sequence number conflicts.
    let mut other = Leader::new();
    other
        .commit(ValidTime(0), TransactionTime(1), tx(1, 2, 999))
        .unwrap();
    let forged = other.fetch(0, 1)[0].clone();
    assert!(matches!(
        f.apply(&forged),
        Err(ReplicationError::Conflict { seq: 0 })
    ));
    assert_eq!(f.next_seq(), 4);
}

#[test]
fn damaged_records_are_refused_and_change_nothing() {
    let leader = simple_leader(3);
    let mut f = Follower::new();
    f.apply(&leader.fetch(0, 1)[0]).unwrap();
    f.apply(&leader.fetch(1, 1)[0]).unwrap();
    let before_ledger = f.ledger().clone();
    let before_head = f.head();

    let record = leader.fetch(2, 1)[0].clone();
    // Every single-bit flip.
    for byte in 0..record.len() {
        for bit in 0..8 {
            let mut bad = record.clone();
            bad[byte] ^= 1 << bit;
            assert!(f.apply(&bad).is_err(), "flip at byte {byte} bit {bit} was applied");
            assert_eq!(f.ledger(), &before_ledger);
            assert_eq!(f.head(), before_head);
        }
    }
    // Every truncation, and trailing junk.
    for len in 0..record.len() {
        assert!(f.apply(&record[..len]).is_err(), "truncation to {len}");
    }
    let mut padded = record.clone();
    padded.push(0);
    assert!(f.apply(&padded).is_err());
    assert_eq!(f.ledger(), &before_ledger);

    // The intact record still applies afterwards.
    assert!(matches!(f.apply(&record), Ok(Applied::New)));
    assert_eq!(f.head(), leader.head());
}

#[test]
fn a_record_the_follower_ledger_refuses_is_reported_and_not_applied() {
    // A record that is well formed but breaks the follower's ledger rules:
    // its transaction time goes backwards relative to what the follower has.
    let mut a = Leader::new();
    a.commit(ValidTime(0), TransactionTime(10), tx(1, 2, 5)).unwrap();
    let mut b = Leader::new();
    b.commit(ValidTime(0), TransactionTime(3), tx(1, 2, 5)).unwrap();
    b.commit(ValidTime(0), TransactionTime(4), tx(1, 2, 5)).unwrap();

    let mut f = Follower::new();
    f.apply(&a.fetch(0, 1)[0]).unwrap();
    // b's record 1 (tt 4) cannot follow a's record 0 (tt 10).
    assert!(matches!(
        f.apply(&b.fetch(1, 1)[0]),
        Err(ReplicationError::Rejected(LedgerError::TxTimeRegression))
    ));
    assert_eq!(f.next_seq(), 1);
    assert_eq!(f.head(), a.head());
}

#[test]
fn the_chain_exposes_divergent_histories() {
    let mut a = Leader::new();
    let mut b = Leader::new();
    a.commit(ValidTime(0), TransactionTime(1), tx(1, 2, 10)).unwrap();
    b.commit(ValidTime(0), TransactionTime(1), tx(1, 2, 10)).unwrap();
    a.commit(ValidTime(0), TransactionTime(2), tx(1, 2, 5)).unwrap();
    b.commit(ValidTime(0), TransactionTime(2), tx(1, 2, 6)).unwrap(); // same length, different content

    let mut f = Follower::new();
    f.apply_batch(a.fetch(0, 10)).unwrap();
    assert_eq!(f.status(&a), SyncStatus::InSync);
    assert_eq!(f.status(&b), SyncStatus::Diverged);

    // A follower that is ahead of a leader has, by definition, diverged from it.
    let mut c = Leader::new();
    c.commit(ValidTime(0), TransactionTime(1), tx(1, 2, 10)).unwrap();
    assert_eq!(f.status(&c), SyncStatus::Diverged);

    // An honest leader that moves ahead is simply "behind by one".
    a.commit(ValidTime(0), TransactionTime(3), tx(2, 3, 1)).unwrap();
    assert_eq!(f.status(&a), SyncStatus::Behind(1));

    // A valid-looking record from the wrong history is accepted by the
    // follower's own checks, but the chain still gives it away.
    let mut g = Follower::new();
    g.apply(&a.fetch(0, 1)[0]).unwrap();
    assert_eq!(g.apply(&b.fetch(1, 1)[0]).unwrap(), Applied::New);
    assert_eq!(g.status(&a), SyncStatus::Diverged);
    assert_eq!(g.status(&b), SyncStatus::InSync);
}
