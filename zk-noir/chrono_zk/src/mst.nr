// Merkle Sum Tree, byte-for-byte identical to `core-rust/src/mst.rs`.
//
//   leaf  = SHA256(0x00 || account u64 LE || value u128 LE),     sum = value
//   empty = SHA256(0x02),                                        sum = 0
//   node  = SHA256(0x01 || left.hash || left.sum u128 LE
//                       || right.hash || right.sum u128 LE),     sum = left.sum + right.sum
//
// Sums are u128 with overflow checks, so a prover cannot wrap a subtree sum
// to understate liabilities: an overflowing witness has no valid proof.
use crate::sha256::digest;

pub struct Node {
    pub hash: [u8; 32],
    pub sum: u128,
}

pub fn leaf_node(account: u64, value: u128) -> Node {
    let mut buf = [0 as u8; 25];
    buf[0] = 0x00;
    let a = (account as Field).to_le_bytes::<8>();
    let v = (value as Field).to_le_bytes::<16>();
    for i in 0..8 {
        buf[1 + i] = a[i];
    }
    for i in 0..16 {
        buf[9 + i] = v[i];
    }
    Node { hash: digest::<25, 64>(buf), sum: value }
}

pub fn empty_node() -> Node {
    Node { hash: digest::<1, 64>([0x02]), sum: 0 }
}

pub fn parent(left: Node, right: Node) -> Node {
    let mut buf = [0 as u8; 97];
    buf[0] = 0x01;
    let ls = (left.sum as Field).to_le_bytes::<16>();
    let rs = (right.sum as Field).to_le_bytes::<16>();
    for i in 0..32 {
        buf[1 + i] = left.hash[i];
        buf[49 + i] = right.hash[i];
    }
    for i in 0..16 {
        buf[33 + i] = ls[i];
        buf[81 + i] = rs[i];
    }
    // u128 addition aborts on overflow.
    Node { hash: digest::<97, 128>(buf), sum: left.sum + right.sum }
}

/// Recompute the root of a tree with `LEAVES = 2^DEPTH` slots.
///
/// Slot i holds a real leaf when `present[i]`, otherwise the padding node.
/// To match the canonical tree built by the Rust core, real leaves must come
/// first with strictly ascending account ids; anything else is rejected.
pub fn root<let LEAVES: u32, let DEPTH: u32>(
    accounts: [u64; LEAVES],
    values: [u128; LEAVES],
    present: [bool; LEAVES],
) -> Node {
    static_assert(LEAVES == 1 << (DEPTH as u8), "LEAVES must equal 2^DEPTH");
    for i in 1..LEAVES {
        if present[i] {
            assert(present[i - 1], "padding slots must be trailing");
            assert(accounts[i - 1] < accounts[i], "accounts must be strictly ascending");
        }
    }

    let mut nodes = [empty_node(); LEAVES];
    for i in 0..LEAVES {
        if present[i] {
            nodes[i] = leaf_node(accounts[i], values[i]);
        }
    }
    // Fold level by level, in place: parent i reads children 2i and 2i+1,
    // both at or above i, so nothing still needed is overwritten.
    for level in 0..DEPTH {
        let parents = LEAVES >> ((level + 1) as u8);
        for i in 0..LEAVES / 2 {
            if i < parents {
                nodes[i] = parent(nodes[2 * i], nodes[2 * i + 1]);
            }
        }
    }
    nodes[0]
}

#[test]
fn empty_node_matches_rust() {
    assert_eq(empty_node().hash, [0xdb, 0xc1, 0xb4, 0xc9, 0x00, 0xff, 0xe4, 0x8d, 0x57, 0x5b, 0x5d, 0xa5, 0xc6, 0x38, 0x04, 0x01, 0x25, 0xf6, 0x5d, 0xb0, 0xfe, 0x3e, 0x24, 0x49, 0x4b, 0x76, 0xea, 0x98, 0x64, 0x57, 0xd9, 0x86]);
    assert_eq(empty_node().sum, 0);
}

#[test]
fn leaf_matches_rust() {
    let n = leaf_node(7, 42);
    assert_eq(n.hash, [0x38, 0x56, 0x2c, 0x85, 0x73, 0x18, 0x5b, 0x1b, 0xad, 0x72, 0xc1, 0x1a, 0x89, 0xc4, 0x74, 0xc9, 0x09, 0x89, 0x20, 0x04, 0x68, 0x27, 0x14, 0x59, 0x58, 0x97, 0xde, 0x23, 0x1b, 0x19, 0x66, 0xc5]);
    assert_eq(n.sum, 42);
}

#[test]
fn parent_matches_rust() {
    let n = parent(leaf_node(1, 10), leaf_node(2, 20));
    assert_eq(n.hash, [0x44, 0x1c, 0x4d, 0xab, 0xf7, 0x7b, 0xd3, 0xee, 0xdf, 0x49, 0x7c, 0x13, 0xf2, 0xaf, 0xea, 0x33, 0x30, 0x45, 0x19, 0x30, 0x7e, 0x5e, 0x32, 0xa5, 0x88, 0x9d, 0x9b, 0xf6, 0xcf, 0xd1, 0x48, 0x1a]);
    assert_eq(n.sum, 30);
}

#[test]
fn scenario_root_matches_rust() {
    // Five liabilities (one above 2^96) padded to eight slots.
    let accounts: [u64; 8] = [2, 3, 5, 7, 11, 0, 0, 0];
    let values: [u128; 8] = [1000, 25000, 7, 123456789012345678901234567890, 1267650600228229401496703205376, 0, 0, 0];
    let present = [true, true, true, true, true, false, false, false];
    let r = root::<8, 3>(accounts, values, present);
    assert_eq(r.hash, [0xd7, 0x2d, 0x42, 0x68, 0x1b, 0x48, 0x95, 0x90, 0x3b, 0x7a, 0xa1, 0x8c, 0xfc, 0x4d, 0x3d, 0xde, 0xf0, 0xe9, 0x5d, 0x71, 0x33, 0x1d, 0xb1, 0x7c, 0xb7, 0xd5, 0x40, 0x2d, 0x41, 0x4a, 0xcb, 0xda]);
    assert_eq(r.sum, 1391107389240575080397937799273);
}

#[test]
fn empty_tree_root_is_the_padding_fold() {
    let accounts: [u64; 4] = [0; 4];
    let values: [u128; 4] = [0; 4];
    let present = [false; 4];
    let r = root::<4, 2>(accounts, values, present);
    assert_eq(r.sum, 0);
}

#[test(should_fail)]
fn rejects_unsorted_accounts() {
    let accounts: [u64; 4] = [5, 3, 0, 0];
    let values: [u128; 4] = [1, 1, 0, 0];
    let present = [true, true, false, false];
    let _ = root::<4, 2>(accounts, values, present);
}

#[test(should_fail)]
fn rejects_duplicate_accounts() {
    let accounts: [u64; 4] = [3, 3, 0, 0];
    let values: [u128; 4] = [1, 1, 0, 0];
    let present = [true, true, false, false];
    let _ = root::<4, 2>(accounts, values, present);
}

#[test(should_fail)]
fn rejects_padding_before_real_leaves() {
    let accounts: [u64; 4] = [0, 3, 4, 0];
    let values: [u128; 4] = [0, 1, 1, 0];
    let present = [false, true, true, false];
    let _ = root::<4, 2>(accounts, values, present);
}

#[test(should_fail)]
fn subtree_sum_overflow_has_no_valid_witness() {
    let max: u128 = 340282366920938463463374607431768211455;
    let _ = parent(leaf_node(1, max), leaf_node(2, 1));
}
