// Proof of solvency.
//
// Public:  root_hash (the published Merkle Sum Tree root) and assets.
// Private: every liability leaf.
//
// Proves that the committed liabilities tree has the published root and that
// its total liabilities do not exceed `assets`. The total itself, and every
// individual balance, stays private; only the verdict is revealed.
//
// Soundness notes:
//  * every value is a u128, so a "negative liability" cannot be encoded;
//  * subtree sums are overflow-checked u128 additions, so they cannot wrap;
//  * the root hash binds all leaves and, through each node's hashed sum, every
//    partial sum. Omitting customers is not detectable from the proof alone;
//    that is what per-account inclusion proofs are for.
use chrono_zk::mst::root;

global LEAVES: u32 = 8;
global DEPTH: u32 = 3;

fn main(
    root_hash: pub [u8; 32],
    assets: pub u128,
    accounts: [u64; LEAVES],
    values: [u128; LEAVES],
    present: [bool; LEAVES],
) {
    let r = root::<LEAVES, DEPTH>(accounts, values, present);
    assert(r.hash == root_hash, "liabilities do not match the published root");
    assert(r.sum <= assets, "insolvent: liabilities exceed assets");
}
