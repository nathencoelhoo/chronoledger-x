// Proof that one account's liability is included in a published root.
//
// Public:  root_hash, root_sum (the committed total), account and value.
// Private: the leaf position and the sibling path.
use chrono_zk::mst::{leaf_node, Node, parent};

global DEPTH: u32 = 3;

fn main(
    root_hash: pub [u8; 32],
    root_sum: pub u128,
    account: pub u64,
    value: pub u128,
    index: u32,
    sibling_hashes: [[u8; 32]; DEPTH],
    sibling_sums: [u128; DEPTH],
) {
    assert((index >> (DEPTH as u8)) == 0, "index outside the tree");
    let mut node = leaf_node(account, value);
    for level in 0..DEPTH {
        let sibling = Node { hash: sibling_hashes[level], sum: sibling_sums[level] };
        let node_is_right = ((index >> (level as u8)) & 1) == 1;
        let left = if node_is_right { sibling } else { node };
        let right = if node_is_right { node } else { sibling };
        node = parent(left, right);
    }
    assert(node.hash == root_hash, "path does not lead to the published root");
    assert(node.sum == root_sum, "path sum does not match the published total");
}
