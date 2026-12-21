//! ChronoLedger-X core: a deterministic, bi-temporal, double-entry ledger
//! state machine with a checksummed write-ahead log and Merkle Sum Tree
//! state commitments.
//!
//! Every behaviour here is differentially tested against the Haskell
//! specification in `spec-haskell/` via `test-vectors/ledger_vectors.json`.
//!
//! Design rules: no floating point, no `unsafe`, no external dependencies,
//! all money is `i128` fixed-point (1 unit = 10^-8) or `u128` magnitudes.

#![forbid(unsafe_code)]

pub mod compact;
pub mod crc32;
pub mod frame;
pub mod ledger;
pub mod mst;
pub mod replica;
pub mod sha256;
pub mod store;
pub mod wal;
pub mod zk;
