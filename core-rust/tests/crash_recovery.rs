//! Crash-recovery sweep on real files.
//!
//! A log of eight commits is cut at *every* byte length, simulating a crash
//! at that instant, and then reopened. Recovery must yield exactly the ledger
//! after the last whole commit, repair the file, and keep working: a new
//! commit after recovery must survive another reopen. Separately, a bit flip
//! in every byte must be either fatal (damage before the final record) or
//! confined to a torn final record, never silently accepted.

use std::fs;
use std::path::PathBuf;

use chronoledger_core::ledger::{
    Ledger, RawPosting, Side, Transaction, TransactionTime, ValidTime,
};
use chronoledger_core::wal::{FileWal, WalError, HEADER_LEN};

fn temp(name: &str) -> PathBuf {
    std::env::temp_dir().join(format!("chronoledger-crash-{}-{name}", std::process::id()))
}

fn dr(a: u64, n: i128) -> RawPosting {
    RawPosting::new(a, Side::Debit, n)
}

fn cr(a: u64, n: i128) -> RawPosting {
    RawPosting::new(a, Side::Credit, n)
}

/// (valid time, transaction time, postings): backdated, multi-leg, equal
/// transaction times, and amounts beyond 64 bits.
fn script() -> Vec<(u64, u64, Vec<RawPosting>)> {
    vec![
        (10, 1, vec![dr(1, 100), cr(2, 100)]),
        (3, 2, vec![dr(1, 50), cr(3, 20), cr(2, 30)]),
        (7, 2, vec![dr(4, 1i128 << 100), cr(1, 1i128 << 100)]),
        (0, 3, vec![dr(2, 5), cr(3, 5)]),
        (99, 4, vec![dr(5, 7), dr(6, 8), cr(1, 15)]),
        (3, 4, vec![dr(3, 1), cr(2, 1)]),
        (50, 6, vec![dr(1, 123_456_789_012_345_678_901_234_567), cr(5, 123_456_789_012_345_678_901_234_567)]),
        (1, 9, vec![dr(6, 2), cr(4, 2)]),
    ]
}

struct Master {
    image: Vec<u8>,
    /// File length after k commits (index 0 = header only).
    lens: Vec<usize>,
    /// Ledger after k commits.
    states: Vec<Ledger>,
}

/// `tag` keeps each test's master file separate: tests run in parallel and
/// must not delete each other's files.
fn build_master(tag: &str) -> Master {
    let path = temp(&format!("master-{tag}.wal"));
    let _ = fs::remove_file(&path);
    let (mut wal, mut ledger) = FileWal::open(&path).expect("open new log");
    let mut lens = vec![fs::metadata(&path).unwrap().len() as usize];
    let mut states = vec![ledger.clone()];
    for (vt, tt, raw) in script() {
        let tx = Transaction::new(&raw).expect("script postings are valid");
        wal.commit(&mut ledger, ValidTime(vt), TransactionTime(tt), tx)
            .expect("commit");
        lens.push(fs::metadata(&path).unwrap().len() as usize);
        states.push(ledger.clone());
    }
    drop(wal);
    let image = fs::read(&path).unwrap();
    fs::remove_file(&path).unwrap();
    assert_eq!(lens[0], HEADER_LEN);
    assert_eq!(*lens.last().unwrap(), image.len());
    Master { image, lens, states }
}

fn extra_tx() -> Transaction {
    Transaction::new(&[dr(1, 7), cr(2, 7)]).unwrap()
}

#[test]
fn recovery_after_a_crash_at_every_byte() {
    let m = build_master("cut");
    let path = temp("cut.wal");
    for cut in 0..=m.image.len() {
        fs::write(&path, &m.image[..cut]).unwrap();
        let (mut wal, recovered) =
            FileWal::open(&path).unwrap_or_else(|e| panic!("cut {cut}: recovery failed: {e}"));

        // Exactly the whole commits that fit before the cut survive.
        let k = m.lens.iter().rposition(|&l| l <= cut).unwrap_or(0);
        assert_eq!(recovered, m.states[k], "cut {cut}: wrong recovered state");
        assert_eq!(
            fs::metadata(&path).unwrap().len() as usize,
            m.lens[k],
            "cut {cut}: file not repaired to the last whole commit"
        );

        // The repaired log keeps working and the new commit is durable.
        let mut live = recovered.clone();
        wal.commit(&mut live, ValidTime(5), TransactionTime(100), extra_tx())
            .unwrap_or_else(|e| panic!("cut {cut}: commit after recovery failed: {e}"));
        drop(wal);

        let mut expected = m.states[k].clone();
        expected
            .append(ValidTime(5), TransactionTime(100), extra_tx())
            .unwrap();
        let (_, reopened) = FileWal::open(&path).unwrap();
        assert_eq!(reopened, expected, "cut {cut}: commit after recovery lost");

        // Recovery is idempotent.
        let (_, again) = FileWal::open(&path).unwrap();
        assert_eq!(again, expected, "cut {cut}: second reopen differs");
    }
    let _ = fs::remove_file(&path);
}

#[test]
fn a_flipped_bit_is_fatal_or_confined_to_the_final_record() {
    let m = build_master("flip");
    let commits = m.states.len() - 1;
    let final_record_start = m.lens[commits - 1];
    let path = temp("flip.wal");

    for byte in 0..m.image.len() {
        let mut bad = m.image.clone();
        bad[byte] ^= 1 << (byte % 8);
        fs::write(&path, &bad).unwrap();
        match FileWal::open(&path) {
            Ok((_, ledger)) => {
                assert!(
                    byte >= final_record_start,
                    "flip in byte {byte} (before the final record) was accepted"
                );
                assert_eq!(
                    ledger,
                    m.states[commits - 1],
                    "flip in byte {byte}: recovered something other than the last whole commit"
                );
            }
            Err(e) => {
                assert!(
                    matches!(
                        e,
                        WalError::BadMagic | WalError::Corrupt { .. } | WalError::Inconsistent { .. }
                    ),
                    "flip in byte {byte}: unexpected error kind {e}"
                );
            }
        }
        if byte < final_record_start {
            assert!(
                FileWal::open(&path).is_err(),
                "flip in byte {byte} before the final record must be fatal"
            );
        }
    }
    let _ = fs::remove_file(&path);
}
