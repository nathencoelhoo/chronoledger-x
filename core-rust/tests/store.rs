//! The durable store must behave exactly like a plain in-memory ledger, no
//! matter when it is compacted, restarted or crashed.

use std::fs;
use std::path::{Path, PathBuf};

use chronoledger_core::compact::QueryError;
use chronoledger_core::ledger::{
    AccountId, Ledger, RawPosting, Side, Transaction, TransactionTime, ValidTime,
};
use chronoledger_core::store::{read_history, Store, StoreError};
use chronoledger_core::wal::CommitError;

fn fresh_dir(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("chronoledger-store-{}-{name}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    dir
}

fn segment(dir: &Path, base: u64) -> PathBuf {
    dir.join(format!("wal-{base:020}.log"))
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

struct Op {
    vt: u64,
    tt: u64,
    tx: Transaction,
}

/// Backdated, occasionally time-regressing transactions (the regressions
/// must be refused identically by the plain ledger and by the store).
fn random_ops(rng: &mut XorShift, n: usize) -> Vec<Op> {
    (0..n)
        .map(|i| {
            let mut raw = Vec::new();
            for _ in 0..(1 + rng.next() % 3) {
                let d = 1 + rng.next() % 6;
                let c = 1 + rng.next() % 6;
                let amount = 1 + i128::from((rng.next() % 1000) as u32);
                raw.push(RawPosting::new(d, Side::Debit, amount));
                raw.push(RawPosting::new(c, Side::Credit, amount));
            }
            Op {
                vt: rng.next() % 50,
                tt: if rng.next() % 12 == 0 { 1 } else { i as u64 + 1 },
                tx: Transaction::new(&raw).unwrap(),
            }
        })
        .collect()
}

/// Always-valid transactions with strictly increasing transaction times.
fn simple_ops(n: usize) -> Vec<Op> {
    (0..n)
        .map(|i| {
            let amount = (i as i128 + 1) * 10;
            let raw = [
                RawPosting::new(1 + (i as u64 % 3), Side::Debit, amount),
                RawPosting::new(4 + (i as u64 % 2), Side::Credit, amount),
            ];
            Op {
                vt: (i as u64 * 7) % 13,
                tt: i as u64 + 1,
                tx: Transaction::new(&raw).unwrap(),
            }
        })
        .collect()
}

fn commit_all(store: &mut Store, plain: &mut Ledger, ops: &[Op]) {
    for op in ops {
        plain
            .append(ValidTime(op.vt), TransactionTime(op.tt), op.tx.clone())
            .unwrap();
        store
            .commit(ValidTime(op.vt), TransactionTime(op.tt), op.tx.clone())
            .unwrap();
    }
}

/// History and every answerable query must match the plain ledger.
fn check_equivalent(store: &Store, plain: &Ledger, dir: &Path, rng: &mut XorShift, label: &str) {
    assert_eq!(
        &read_history(dir).unwrap(),
        plain,
        "{label}: archived history differs from the plain ledger"
    );
    assert_eq!(store.state().next_seq(), plain.next_seq(), "{label}");

    let horizon = store.state().base().tt.map_or(0, |t| t.0);
    for k in 0..40u64 {
        let account = AccountId(1 + rng.next() % 6);
        let vt = ValidTime(rng.next() % 60);
        let tt = if k % 2 == 0 {
            TransactionTime(horizon + rng.next() % 10)
        } else {
            TransactionTime(rng.next() % 50)
        };
        match store.state().balance_at(account, vt, tt) {
            Ok(got) => assert_eq!(got, plain.balance_at(account, vt, tt), "{label} query {k}"),
            Err(QueryError::HistoryArchived) => assert!(tt.0 < horizon, "{label} query {k}"),
            Err(e) => panic!("{label}: unexpected {e}"),
        }
    }
}

#[test]
fn store_tracks_a_plain_ledger_through_restarts_and_compactions() {
    for seed in 1..=25u64 {
        let label = format!("seed {seed}");
        let dir = fresh_dir(&format!("track-{seed}"));
        let mut rng = XorShift(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1);
        let ops = random_ops(&mut rng, 40);

        let mut plain = Ledger::new();
        let mut store = Store::open(&dir).unwrap();
        for (i, op) in ops.iter().enumerate() {
            match rng.next() % 8 {
                0 => store.compact().unwrap(),
                1 => {
                    drop(store);
                    store = Store::open(&dir).unwrap();
                    check_equivalent(&store, &plain, &dir, &mut rng, &format!("{label} restart {i}"));
                }
                _ => {}
            }
            let expected = plain.append(ValidTime(op.vt), TransactionTime(op.tt), op.tx.clone());
            let got = store.commit(ValidTime(op.vt), TransactionTime(op.tt), op.tx.clone());
            match (expected, got) {
                (Ok(()), Ok(())) => {}
                (Err(e), Err(StoreError::Commit(CommitError::Rejected(g)))) => {
                    assert_eq!(e, g, "{label} op {i}")
                }
                (e, g) => panic!("{label} op {i}: plain {e:?} but store {g:?}"),
            }
        }
        check_equivalent(&store, &plain, &dir, &mut rng, &label);

        // A final restart changes nothing.
        drop(store);
        let store = Store::open(&dir).unwrap();
        check_equivalent(&store, &plain, &dir, &mut rng, &format!("{label} final"));
        let _ = fs::remove_dir_all(&dir);
    }
}

#[test]
fn queries_before_the_checkpoint_come_from_the_archive() {
    let dir = fresh_dir("archive");
    let ops = simple_ops(12);
    let mut plain = Ledger::new();
    let mut store = Store::open(&dir).unwrap();
    commit_all(&mut store, &mut plain, &ops[..8]);
    store.compact().unwrap();
    commit_all(&mut store, &mut plain, &ops[8..]);

    // The live store refuses to answer about the time before its checkpoint...
    let early = TransactionTime(3);
    assert_eq!(
        store.state().balance_at(AccountId(1), ValidTime(99), early),
        Err(QueryError::HistoryArchived)
    );
    // ...and the archive answers it, identically to a ledger that never compacted.
    let history = read_history(&dir).unwrap();
    for account in 1..=5 {
        for tt in 0..=13 {
            assert_eq!(
                history.balance_at(AccountId(account), ValidTime(99), TransactionTime(tt)),
                plain.balance_at(AccountId(account), ValidTime(99), TransactionTime(tt))
            );
        }
    }
    // Compacting with nothing new is a no-op.
    store.compact().unwrap();
    store.compact().unwrap();
    assert_eq!(store.state().base().seq, 8 + 4);
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn crash_after_the_checkpoint_is_published_but_before_the_new_segment() {
    let dir = fresh_dir("window-a");
    let ops = simple_ops(10);
    let mut plain = Ledger::new();
    let mut store = Store::open(&dir).unwrap();
    commit_all(&mut store, &mut plain, &ops[..6]);

    // Perform step 1 of compaction by hand, then "crash".
    let checkpoint = store.state().checkpoint().unwrap();
    drop(store);
    fs::write(dir.join("checkpoint.bin"), checkpoint.encode()).unwrap();
    assert!(!segment(&dir, checkpoint.seq).exists());

    let mut store = Store::open(&dir).unwrap();
    assert_eq!(store.state().base(), &checkpoint);
    assert!(store.state().tail().is_empty());
    assert!(segment(&dir, checkpoint.seq).exists(), "recovery creates the missing segment");

    commit_all(&mut store, &mut plain, &ops[6..]);
    drop(store);
    let store = Store::open(&dir).unwrap();
    let mut rng = XorShift(99);
    check_equivalent(&store, &plain, &dir, &mut rng, "window a");
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn a_leftover_temporary_checkpoint_is_discarded() {
    let dir = fresh_dir("window-tmp");
    let ops = simple_ops(5);
    let mut plain = Ledger::new();
    let mut store = Store::open(&dir).unwrap();
    commit_all(&mut store, &mut plain, &ops);
    drop(store);

    fs::write(dir.join("checkpoint.tmp"), b"half-written garbage").unwrap();
    let store = Store::open(&dir).unwrap();
    assert!(!dir.join("checkpoint.tmp").exists());
    assert!(!dir.join("checkpoint.bin").exists());
    let mut rng = XorShift(5);
    check_equivalent(&store, &plain, &dir, &mut rng, "tmp checkpoint");
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn a_damaged_checkpoint_is_an_error_not_a_silent_fallback() {
    let dir = fresh_dir("bad-checkpoint");
    let mut plain = Ledger::new();
    let mut store = Store::open(&dir).unwrap();
    commit_all(&mut store, &mut plain, &simple_ops(6));
    store.compact().unwrap();
    drop(store);

    let path = dir.join("checkpoint.bin");
    let mut bytes = fs::read(&path).unwrap();
    let middle = bytes.len() / 2;
    bytes[middle] ^= 0x01;
    fs::write(&path, bytes).unwrap();
    match Store::open(&dir) {
        Err(StoreError::Checkpoint(_)) => {}
        other => panic!("expected a checkpoint error, got {other:?}"),
    }
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn a_missing_checkpoint_with_newer_segments_is_an_error() {
    let dir = fresh_dir("missing-checkpoint");
    let mut plain = Ledger::new();
    let mut store = Store::open(&dir).unwrap();
    commit_all(&mut store, &mut plain, &simple_ops(6));
    store.compact().unwrap();
    drop(store);

    fs::remove_file(dir.join("checkpoint.bin")).unwrap();
    match Store::open(&dir) {
        Err(StoreError::Inconsistent(_)) => {}
        other => panic!("expected an inconsistency error, got {other:?}"),
    }
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn crash_at_every_byte_of_the_live_segment_after_a_compaction() {
    let ops = simple_ops(11);
    let src = fresh_dir("sweep-src");
    let mut plain = Ledger::new();
    let mut states = vec![plain.clone()]; // ledger after k commits overall
    let mut store = Store::open(&src).unwrap();
    for op in &ops[..6] {
        commit_all(&mut store, &mut plain, std::slice::from_ref(op));
        states.push(plain.clone());
    }
    store.compact().unwrap();
    let live = segment(&src, 6);
    let mut lens = vec![fs::metadata(&live).unwrap().len() as usize]; // header only
    for op in &ops[6..] {
        commit_all(&mut store, &mut plain, std::slice::from_ref(op));
        states.push(plain.clone());
        lens.push(fs::metadata(&live).unwrap().len() as usize);
    }
    drop(store);

    let image = fs::read(&live).unwrap();
    let checkpoint = fs::read(src.join("checkpoint.bin")).unwrap();
    let archive = fs::read(segment(&src, 0)).unwrap();
    assert_eq!(*lens.last().unwrap(), image.len());

    let work = fresh_dir("sweep-work");
    for cut in 0..=image.len() {
        fs::remove_dir_all(&work).unwrap();
        fs::create_dir_all(&work).unwrap();
        fs::write(work.join("checkpoint.bin"), &checkpoint).unwrap();
        fs::write(segment(&work, 0), &archive).unwrap();
        fs::write(segment(&work, 6), &image[..cut]).unwrap();

        let whole = lens.iter().rposition(|&l| l <= cut).unwrap_or(0);
        let store = Store::open(&work).unwrap_or_else(|e| panic!("cut {cut}: {e}"));
        assert_eq!(store.state().next_seq(), 6 + whole as u64, "cut {cut}");
        assert_eq!(
            read_history(&work).unwrap(),
            states[6 + whole],
            "cut {cut}: wrong recovered history"
        );
    }
    let _ = fs::remove_dir_all(&work);
    let _ = fs::remove_dir_all(&src);
}
