//! Differential test: replay the Haskell oracle's vectors through the Rust
//! engine and require bit-for-bit agreement on every outcome and balance.

mod common;

use std::collections::BTreeMap;
use std::fs;

use chronoledger_core::ledger::{
    AccountId, Ledger, RawAmount, RawPosting, Side, Transaction, TransactionTime, ValidTime,
    AMOUNT_MAX_STR, AMOUNT_MIN_STR, SCALE_DIGITS,
};
use chronoledger_core::mst::{verify, Leaf, MerkleSumTree, MstError};
use chronoledger_core::wal::{decode_all, encode_record, replay, HEADER_LEN, MAGIC};
use common::{parse, Json};

const VECTORS: &str = concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../test-vectors/ledger_vectors.json"
);

fn load() -> Json {
    let text = fs::read_to_string(VECTORS).unwrap_or_else(|e| {
        panic!("cannot read {VECTORS}: {e}. Run `make spec-test` to generate it.")
    });
    parse(&text).unwrap_or_else(|e| panic!("vector file is not valid JSON: {e}"))
}

fn raw_postings(j: &Json) -> Vec<RawPosting> {
    j.arr()
        .iter()
        .map(|p| RawPosting {
            account: AccountId(p.get("account").u64()),
            side: match p.get("side").str() {
                "debit" => Side::Debit,
                "credit" => Side::Credit,
                other => panic!("unknown side {other:?}"),
            },
            amount: RawAmount::parse_decimal(p.get("amount").str())
                .unwrap_or_else(|| panic!("bad amount {:?}", p.get("amount").str())),
        })
        .collect()
}

fn run_op(ledger: &mut Ledger, op: &Json) -> String {
    let vt = ValidTime(op.get("valid_time").u64());
    let tt = TransactionTime(op.get("tx_time").u64());
    match Transaction::new(&raw_postings(op.get("postings"))) {
        Err(e) => format!("err:{}", e.code()),
        Ok(tx) => match ledger.append(vt, tt, tx) {
            Ok(()) => "ok".to_string(),
            Err(e) => format!("err:{}", e.code()),
        },
    }
}

#[test]
fn header_matches_engine_constants() {
    let v = load();
    assert_eq!(v.get("schema_version").u64(), 1);
    assert_eq!(u64::from(SCALE_DIGITS), v.get("scale_digits").u64());
    assert_eq!(v.get("amount_max").str(), AMOUNT_MAX_STR);
    assert_eq!(v.get("amount_min").str(), AMOUNT_MIN_STR);
    assert_eq!(AMOUNT_MAX_STR, i128::MAX.to_string());
    assert_eq!(AMOUNT_MIN_STR, i128::MIN.to_string());
}

#[test]
fn transaction_validation_matches_oracle() {
    let v = load();
    let cases = v.get("tx_validation").arr();
    assert!(!cases.is_empty());
    for case in cases {
        let name = case.get("name").str();
        let got = match Transaction::new(&raw_postings(case.get("postings"))) {
            Ok(_) => "ok".to_string(),
            Err(e) => format!("err:{}", e.code()),
        };
        assert_eq!(got, case.get("expect").str(), "validation case {name}");
    }
}

#[test]
fn ledger_cases_match_oracle() {
    let v = load();
    let far = v.get("far_future").u64();
    let cases = v.get("cases").arr();
    assert!(cases.len() >= 64, "expected the full vector set");

    for case in cases {
        let name = case.get("name").str();
        let mut ledger = Ledger::new();

        for (i, op) in case.get("ops").arr().iter().enumerate() {
            let got = run_op(&mut ledger, op);
            assert_eq!(got, op.get("expect").str(), "{name}: op {i}");
        }

        assert_eq!(
            ledger.len() as u64,
            case.get("accepted_entries").u64(),
            "{name}: accepted_entries"
        );

        for (i, q) in case.get("queries").arr().iter().enumerate() {
            let got = ledger.balance_at(
                AccountId(q.get("account").u64()),
                ValidTime(q.get("valid_time").u64()),
                TransactionTime(q.get("tx_time").u64()),
            );
            assert_eq!(got.to_string(), q.get("balance").str(), "{name}: query {i}");
        }

        let expected: BTreeMap<u64, String> = case
            .get("final_trial_balance")
            .arr()
            .iter()
            .map(|r| (r.get("account").u64(), r.get("balance").str().to_string()))
            .collect();
        let got: BTreeMap<u64, String> = ledger
            .trial_balance(ValidTime(far), TransactionTime(far))
            .into_iter()
            .map(|(a, b)| (a.0, b.to_string()))
            .collect();
        assert_eq!(got, expected, "{name}: final trial balance");
    }
}

#[test]
fn wal_and_merkle_sum_tree_over_every_vector_case() {
    let v = load();
    let far = v.get("far_future").u64();

    for case in v.get("cases").arr() {
        let name = case.get("name").str();
        let mut ledger = Ledger::new();
        for op in case.get("ops").arr() {
            run_op(&mut ledger, op);
        }

        // WAL: encode -> decode -> replay reproduces the ledger exactly.
        let mut image = MAGIC.to_vec();
        let mut last_start = image.len();
        for e in ledger.entries() {
            last_start = image.len();
            image.extend(encode_record(e).expect("encode"));
        }
        let rec = decode_all(&image).unwrap_or_else(|e| panic!("{name}: {e}"));
        assert!(!rec.torn_tail, "{name}");
        assert_eq!(replay(&rec.records).expect("replay"), ledger, "{name}: wal replay");

        // A write torn one byte short loses exactly the last record.
        if !ledger.is_empty() {
            let torn = decode_all(&image[..image.len() - 1]).expect("torn tail recovers");
            assert!(torn.torn_tail, "{name}");
            assert_eq!(torn.valid_len, last_start, "{name}");
            assert_eq!(torn.records.len(), ledger.len() - 1, "{name}");
        } else {
            assert_eq!(image.len(), HEADER_LEN);
        }

        // Merkle Sum Tree over the liabilities at the far-future cut.
        let leaves: Vec<Leaf> = ledger
            .liabilities_at(ValidTime(far), TransactionTime(far))
            .into_iter()
            .map(|(account, value)| Leaf { account, value })
            .collect();
        let expected_total = leaves.iter().try_fold(0u128, |s, l| s.checked_add(l.value));
        match MerkleSumTree::build(&leaves) {
            Ok(tree) => {
                assert_eq!(Some(tree.root().sum), expected_total, "{name}: root sum");
                for i in 0..leaves.len() {
                    let proof = tree.prove(i).expect("proof");
                    assert!(verify(&tree.root(), &proof), "{name}: proof {i}");
                }
            }
            Err(MstError::SumOverflow) => {
                assert_eq!(expected_total, None, "{name}: spurious overflow")
            }
            Err(e) => panic!("{name}: unexpected tree error {e:?}"),
        }
    }
}
