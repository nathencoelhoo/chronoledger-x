//! Merkle Sum Tree: a binary hash tree in which every node commits to the
//! sum of the values beneath it. The root `(hash, sum)` is a compact,
//! verifiable commitment to total liabilities; each account can check its own
//! inclusion with a logarithmic proof, and no proof can hide a larger total.
//!
//! Layout (domain-separated, SHA-256):
//!
//! ```text
//! leaf  = H(0x00 || account u64 LE || value u128 LE),      sum = value
//! empty = H(0x02),                                         sum = 0
//! node  = H(0x01 || left.hash || left.sum u128 LE
//!                 || right.hash || right.sum u128 LE),     sum = left.sum + right.sum
//! ```
//!
//! Leaves are sorted by strictly ascending account id and the bottom level is
//! padded with `empty` nodes to a power of two. Sums use checked `u128`
//! arithmetic; overflow is an error, never a wrap.
//!
//! Privacy note: leaves here are unsalted. The zero-knowledge phase replaces
//! this with blinded commitments proven inside Noir circuits.

use crate::ledger::AccountId;
use crate::sha256::sha256;

/// 32-byte digest.
pub type Hash = [u8; 32];

/// A tree node: digest plus the sum of everything beneath it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Node {
    /// Digest committing to the subtree.
    pub hash: Hash,
    /// Sum of leaf values in the subtree.
    pub sum: u128,
}

/// A liability leaf.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Leaf {
    /// Owning account.
    pub account: AccountId,
    /// Non-negative magnitude owed.
    pub value: u128,
}

/// Tree construction or proof failure.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MstError {
    /// Leaves must be strictly ascending by account id.
    NotStrictlyAscending,
    /// A subtree sum exceeded `u128::MAX`.
    SumOverflow,
    /// No leaf at that index.
    IndexOutOfRange,
}

fn leaf_node(leaf: &Leaf) -> Node {
    let mut buf = [0u8; 25];
    buf[0] = 0x00;
    buf[1..9].copy_from_slice(&leaf.account.0.to_le_bytes());
    buf[9..25].copy_from_slice(&leaf.value.to_le_bytes());
    Node {
        hash: sha256(&buf),
        sum: leaf.value,
    }
}

fn empty_node() -> Node {
    Node {
        hash: sha256(&[0x02]),
        sum: 0,
    }
}

fn parent(left: &Node, right: &Node) -> Result<Node, MstError> {
    let sum = left
        .sum
        .checked_add(right.sum)
        .ok_or(MstError::SumOverflow)?;
    let mut buf = [0u8; 97];
    buf[0] = 0x01;
    buf[1..33].copy_from_slice(&left.hash);
    buf[33..49].copy_from_slice(&left.sum.to_le_bytes());
    buf[49..81].copy_from_slice(&right.hash);
    buf[81..97].copy_from_slice(&right.sum.to_le_bytes());
    Ok(Node {
        hash: sha256(&buf),
        sum,
    })
}

/// Inclusion proof for one leaf.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct InclusionProof {
    /// The leaf being proven.
    pub leaf: Leaf,
    /// Its index in the sorted leaf list.
    pub index: usize,
    /// Sibling nodes from the bottom level up to just below the root.
    pub siblings: Vec<Node>,
}

/// A built tree.
#[derive(Clone, Debug)]
pub struct MerkleSumTree {
    leaves: Vec<Leaf>,
    levels: Vec<Vec<Node>>,
}

impl MerkleSumTree {
    /// Build a tree from leaves sorted by strictly ascending account id.
    pub fn build(leaves: &[Leaf]) -> Result<MerkleSumTree, MstError> {
        if leaves.windows(2).any(|w| w[0].account >= w[1].account) {
            return Err(MstError::NotStrictlyAscending);
        }
        let width = leaves.len().next_power_of_two();
        let mut current: Vec<Node> = leaves.iter().map(leaf_node).collect();
        current.resize(width, empty_node());

        let mut levels = Vec::new();
        while current.len() > 1 {
            let next = current
                .chunks_exact(2)
                .map(|pair| parent(&pair[0], &pair[1]))
                .collect::<Result<Vec<_>, _>>()?;
            levels.push(current);
            current = next;
        }
        levels.push(current);
        Ok(MerkleSumTree {
            leaves: leaves.to_vec(),
            levels,
        })
    }

    /// The root commitment. An empty tree commits to the empty node.
    pub fn root(&self) -> Node {
        self.levels
            .last()
            .and_then(|level| level.first())
            .copied()
            .unwrap_or_else(empty_node)
    }

    /// Number of real (non-padding) leaves.
    pub fn len(&self) -> usize {
        self.leaves.len()
    }

    /// True if the tree has no leaves.
    pub fn is_empty(&self) -> bool {
        self.leaves.is_empty()
    }

    /// Produce an inclusion proof for the leaf at `index`.
    pub fn prove(&self, index: usize) -> Result<InclusionProof, MstError> {
        let leaf = *self.leaves.get(index).ok_or(MstError::IndexOutOfRange)?;
        let mut siblings = Vec::with_capacity(self.levels.len().saturating_sub(1));
        let mut i = index;
        for level in &self.levels[..self.levels.len() - 1] {
            siblings.push(level[i ^ 1]);
            i >>= 1;
        }
        Ok(InclusionProof {
            leaf,
            index,
            siblings,
        })
    }
}

/// Verify an inclusion proof against a root.
pub fn verify(root: &Node, proof: &InclusionProof) -> bool {
    let mut node = leaf_node(&proof.leaf);
    let mut i = proof.index;
    for sibling in &proof.siblings {
        let combined = if i & 1 == 0 {
            parent(&node, sibling)
        } else {
            parent(sibling, &node)
        };
        node = match combined {
            Ok(n) => n,
            Err(_) => return false,
        };
        i >>= 1;
    }
    i == 0 && node == *root
}

/// Solvency predicate over a committed root: reserves cover liabilities.
pub fn is_solvent(root: &Node, assets: u128) -> bool {
    assets >= root.sum
}

#[cfg(test)]
mod tests {
    use super::*;

    fn leaves(vals: &[(u64, u128)]) -> Vec<Leaf> {
        vals.iter()
            .map(|&(a, v)| Leaf {
                account: AccountId(a),
                value: v,
            })
            .collect()
    }

    #[test]
    fn empty_and_single() {
        let t = MerkleSumTree::build(&[]).unwrap();
        assert_eq!(t.root(), empty_node());
        let one = leaves(&[(7, 42)]);
        let t = MerkleSumTree::build(&one).unwrap();
        assert_eq!(t.root().sum, 42);
        assert!(verify(&t.root(), &t.prove(0).unwrap()));
    }

    #[test]
    fn all_proofs_verify_for_many_sizes() {
        for n in 1..=20u64 {
            let ls = leaves(&(1..=n).map(|i| (i * 3, u128::from(i) * 1000)).collect::<Vec<_>>());
            let t = MerkleSumTree::build(&ls).unwrap();
            let total: u128 = ls.iter().map(|l| l.value).sum();
            assert_eq!(t.root().sum, total);
            for i in 0..ls.len() {
                assert!(verify(&t.root(), &t.prove(i).unwrap()), "n={n} i={i}");
            }
            assert_eq!(t.prove(ls.len()), Err(MstError::IndexOutOfRange));
        }
    }

    #[test]
    fn tampering_is_detected() {
        let ls = leaves(&[(1, 10), (2, 20), (3, 30), (4, 40), (5, 50)]);
        let t = MerkleSumTree::build(&ls).unwrap();
        let root = t.root();
        let good = t.prove(2).unwrap();
        assert!(verify(&root, &good));

        let mut p = good.clone();
        p.leaf.value -= 1;
        assert!(!verify(&root, &p), "understated liability");

        let mut p = good.clone();
        p.siblings[0].sum += 1;
        assert!(!verify(&root, &p), "inflated sibling sum");

        let mut p = good.clone();
        p.index ^= 1;
        assert!(!verify(&root, &p), "wrong position");

        let mut p = good;
        p.siblings.pop();
        assert!(!verify(&root, &p), "truncated path");
    }

    #[test]
    fn rejects_unsorted_and_overflowing_input() {
        assert_eq!(
            MerkleSumTree::build(&leaves(&[(2, 1), (1, 1)])).unwrap_err(),
            MstError::NotStrictlyAscending
        );
        assert_eq!(
            MerkleSumTree::build(&leaves(&[(1, 1), (1, 1)])).unwrap_err(),
            MstError::NotStrictlyAscending
        );
        assert_eq!(
            MerkleSumTree::build(&leaves(&[(1, u128::MAX), (2, 1)])).unwrap_err(),
            MstError::SumOverflow
        );
    }

    #[test]
    fn solvency_predicate() {
        let t = MerkleSumTree::build(&leaves(&[(1, 60), (2, 40)])).unwrap();
        assert!(is_solvent(&t.root(), 100));
        assert!(!is_solvent(&t.root(), 99));
    }
}
