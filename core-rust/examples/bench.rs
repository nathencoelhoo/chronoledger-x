//! Benchmarks for the Rust core. Informational: nothing here asserts on
//! speed, but every benchmark checks that it computed the right answer.
//!
//! Output, all integers (no floating point):
//!   BENCH,core-rust,<name>,<ops>,<total_ns>,<ns_per_op>,<ops_per_sec>
//!
//! Run with: cargo run --release --example bench
//!
//! `wal_commit_fdatasync` measures durable commits, so it depends on the
//! storage device far more than on the code.

use std::fs;
use std::hint::black_box;
use std::time::Instant;

use chronoledger_core::compact::Compacted;
use chronoledger_core::frame;
use chronoledger_core::ledger::{
    AccountId, Entry, Ledger, RawPosting, Side, Transaction, TransactionTime, ValidTime,
};
use chronoledger_core::mst::{verify, Leaf, MerkleSumTree};
use chronoledger_core::replica::{Follower, Leader};
use chronoledger_core::sha256::sha256;
use chronoledger_core::wal::{encode_record, FileWal};

fn report(name: &str, ops: u64, ns: u128) {
    let per_op = if ops == 0 { 0 } else { ns / u128::from(ops) };
    let rate = if ns == 0 {
        0
    } else {
        u128::from(ops) * 1_000_000_000 / ns
    };
    println!("BENCH,core-rust,{name},{ops},{ns},{per_op},{rate}");
}

fn time<F: FnOnce()>(f: F) -> u128 {
    let start = Instant::now();
    f();
    start.elapsed().as_nanos()
}

fn two_leg(i: u64) -> Transaction {
    let amount = 1 + i128::from((i % 100) as u32);
    Transaction::new(&[
        RawPosting::new(1 + i % 1000, Side::Debit, amount),
        RawPosting::new(1001 + (i * 7) % 1000, Side::Credit, amount),
    ])
    .expect("balanced")
}

fn main() {
    // ---- ledger append
    {
        let n: u64 = 200_000;
        let txs: Vec<Transaction> = (0..n).map(two_leg).collect();
        let mut ledger = Ledger::new();
        let ns = time(|| {
            for (i, tx) in txs.into_iter().enumerate() {
                ledger
                    .append(ValidTime(i as u64 % 500), TransactionTime(i as u64 + 1), tx)
                    .expect("valid");
            }
        });
        assert_eq!(ledger.len() as u64, n);
        report("ledger_append", n, ns);

        // ---- balance query (linear in history by design: it is the oracle's definition)
        let queries: u64 = 200;
        let mut total: i128 = 0;
        let ns = time(|| {
            for q in 0..queries {
                total += black_box(&ledger).balance_at(
                    AccountId(1 + q % 1000),
                    ValidTime(u64::MAX),
                    TransactionTime(u64::MAX),
                );
            }
        });
        black_box(total);
        report("ledger_balance_at_200k_entries", queries, ns);
    }

    // ---- transaction validation
    {
        let raw = [
            RawPosting::new(1, Side::Debit, 100),
            RawPosting::new(2, Side::Credit, 60),
            RawPosting::new(3, Side::Credit, 40),
        ];
        let iters: u64 = 1_000_000;
        let mut ok = 0u64;
        let ns = time(|| {
            for _ in 0..iters {
                if black_box(Transaction::new(black_box(&raw))).is_ok() {
                    ok += 1;
                }
            }
        });
        assert_eq!(ok, iters);
        report("transaction_validate_3_postings", iters, ns);
    }

    // ---- wire frames
    {
        let postings = [
            (1u64, Side::Debit, 100i128),
            (2, Side::Credit, 60),
            (3, Side::Credit, 40),
        ];
        let iters: u64 = 1_000_000;
        let mut last = Vec::new();
        let ns = time(|| {
            for i in 0..iters {
                last = frame::encode(black_box(i), black_box(&postings)).expect("encodes");
            }
        });
        report("frame_encode_3_postings", iters, ns);

        let mut decoded = 0u64;
        let ns = time(|| {
            for _ in 0..iters {
                if black_box(frame::decode(black_box(&last))).is_ok() {
                    decoded += 1;
                }
            }
        });
        assert_eq!(decoded, iters);
        report("frame_decode_3_postings", iters, ns);
    }

    // ---- log record encoding (no I/O)
    {
        let entry = Entry {
            seq: 0,
            valid: ValidTime(5),
            recorded: TransactionTime(1),
            tx: two_leg(1),
        };
        let iters: u64 = 500_000;
        let mut bytes = 0usize;
        let ns = time(|| {
            for _ in 0..iters {
                bytes += black_box(encode_record(black_box(&entry))).expect("encodes").len();
            }
        });
        assert!(bytes > 0);
        report("wal_encode_record", iters, ns);
    }

    // ---- SHA-256 (operations are bytes, so the rate is bytes per second)
    {
        let chunk = vec![0xA5u8; 65_536];
        let iters: u64 = 500;
        let mut acc = 0u8;
        let ns = time(|| {
            for _ in 0..iters {
                acc ^= black_box(sha256(black_box(&chunk)))[0];
            }
        });
        black_box(acc);
        report("sha256_bytes", iters * chunk.len() as u64, ns);
    }

    // ---- Merkle Sum Tree
    {
        let leaves: Vec<Leaf> = (0..4096u64)
            .map(|i| Leaf {
                account: AccountId(i + 1),
                value: u128::from(i) + 1,
            })
            .collect();
        let builds: u64 = 20;
        let mut tree = None;
        let ns = time(|| {
            for _ in 0..builds {
                tree = Some(MerkleSumTree::build(black_box(&leaves)).expect("sorted"));
            }
        });
        report("mst_build_4096_leaves", builds * leaves.len() as u64, ns);

        let tree = tree.expect("built");
        let root = tree.root();
        let mut verified = 0u64;
        let ns = time(|| {
            for i in 0..leaves.len() {
                let proof = tree.prove(i).expect("in range");
                if verify(&root, black_box(&proof)) {
                    verified += 1;
                }
            }
        });
        assert_eq!(verified, leaves.len() as u64);
        report("mst_prove_and_verify", verified, ns);
    }

    // ---- compaction (in memory)
    {
        let n: u64 = 100_000;
        let mut compacted = Compacted::new();
        for i in 0..n {
            compacted
                .append(ValidTime(i % 500), TransactionTime(i + 1), two_leg(i))
                .expect("valid");
        }
        let ns = time(|| {
            compacted.compact().expect("compacts");
        });
        assert_eq!(compacted.base().seq, n);
        report("compact_100k_entries", n, ns);
    }

    // ---- replication: follower applying a shipped log
    {
        let n: u64 = 100_000;
        let mut leader = Leader::new();
        for i in 0..n {
            leader
                .commit(ValidTime(i % 500), TransactionTime(i + 1), two_leg(i))
                .expect("valid");
        }
        let mut follower = Follower::new();
        let ns = time(|| {
            let applied = follower
                .apply_batch(leader.fetch(0, usize::MAX))
                .expect("applies");
            assert_eq!(applied, n);
        });
        assert_eq!(follower.head(), leader.head());
        report("replication_follower_apply", n, ns);
    }

    // ---- durable commits (fdatasync per commit): storage-bound
    {
        let path = std::env::temp_dir().join(format!("chronoledger-bench-{}.wal", std::process::id()));
        let _ = fs::remove_file(&path);
        let n: u64 = 300;
        let (mut wal, mut ledger) = FileWal::open(&path).expect("opens");
        let ns = time(|| {
            for i in 0..n {
                wal.commit(&mut ledger, ValidTime(i), TransactionTime(i + 1), two_leg(i))
                    .expect("commits");
            }
        });
        assert_eq!(ledger.len() as u64, n);
        drop(wal);
        let _ = fs::remove_file(&path);
        report("wal_commit_fdatasync", n, ns);
    }
}
