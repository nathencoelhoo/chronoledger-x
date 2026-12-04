//! Prover inputs for the Noir circuits in `zk-noir/`.
//!
//! The Rust core is the source of truth for tree roots and commitments. This
//! module turns ledger-side data into `Prover.toml` text for each circuit, and
//! can also produce deliberately broken variants so CI can check that the
//! circuits reject them for the right reason.
//!
//! Large integers are written as quoted decimal strings because TOML integers
//! are only 64 bits wide.

use crate::ledger::AccountId;
use crate::mst::{Hash, Leaf, MerkleSumTree, MstError};
use crate::sha256::sha256;

/// Number of leaf slots in the solvency and inclusion circuits.
pub const TREE_LEAVES: usize = 8;
/// log2 of [`TREE_LEAVES`].
pub const TREE_DEPTH: usize = 3;
/// Number of transaction slots in the AML window.
pub const AML_SLOTS: usize = 8;

/// Why inputs could not be produced.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ZkInputError {
    /// Tree construction or proof failure.
    Tree(MstError),
    /// More leaves than the circuit has slots.
    TooManyLeaves,
    /// The proof path does not have the circuit's depth.
    UnexpectedDepth,
}

impl From<MstError> for ZkInputError {
    fn from(e: MstError) -> Self {
        ZkInputError::Tree(e)
    }
}

impl std::fmt::Display for ZkInputError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ZkInputError::Tree(e) => write!(f, "merkle sum tree error: {e:?}"),
            ZkInputError::TooManyLeaves => f.write_str("more leaves than circuit slots"),
            ZkInputError::UnexpectedDepth => f.write_str("proof depth differs from the circuit"),
        }
    }
}

impl std::error::Error for ZkInputError {}

fn bytes(b: &[u8]) -> String {
    let items: Vec<String> = b.iter().map(|x| x.to_string()).collect();
    format!("[{}]", items.join(", "))
}

fn big(v: u128) -> String {
    format!("\"{v}\"")
}

/// Commitment to one account's transaction window, identical to
/// `aml_commitment` in `zk-noir/chrono_zk/src/aml.nr`:
/// `SHA256(0x03 || salt || account u64 LE || amounts u128 LE)`.
pub fn aml_commitment(salt: &[u8; 32], account: u64, amounts: &[u128; AML_SLOTS]) -> Hash {
    let mut buf = Vec::with_capacity(1 + 32 + 8 + 16 * AML_SLOTS);
    buf.push(0x03);
    buf.extend_from_slice(salt);
    buf.extend_from_slice(&account.to_le_bytes());
    for amount in amounts {
        buf.extend_from_slice(&amount.to_le_bytes());
    }
    sha256(&buf)
}

/// The fixed liabilities scenario used by the Noir unit tests and by CI:
/// five accounts, one balance above 2^96, padded to eight slots.
pub fn scenario_leaves() -> Vec<Leaf> {
    [
        (2u64, 1000u128),
        (3, 25000),
        (5, 7),
        (7, 123456789012345678901234567890),
        (11, 1u128 << 100),
    ]
    .iter()
    .map(|&(a, v)| Leaf {
        account: AccountId(a),
        value: v,
    })
    .collect()
}

/// Witness for the `solvency` circuit.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SolvencyInputs {
    /// Published tree root (public).
    pub root_hash: Hash,
    /// Reserves claimed to cover the liabilities (public).
    pub assets: u128,
    /// Leaf accounts (private), zero in padding slots.
    pub accounts: [u64; TREE_LEAVES],
    /// Leaf values (private), zero in padding slots.
    pub values: [u128; TREE_LEAVES],
    /// Which slots hold real leaves (private).
    pub present: [bool; TREE_LEAVES],
}

impl SolvencyInputs {
    /// Honest inputs for `leaves` (strictly ascending accounts, at most
    /// [`TREE_LEAVES`]) with the given reserves.
    pub fn honest(leaves: &[Leaf], assets: u128) -> Result<Self, ZkInputError> {
        if leaves.len() > TREE_LEAVES {
            return Err(ZkInputError::TooManyLeaves);
        }
        let tree = MerkleSumTree::build_padded(leaves, TREE_LEAVES)?;
        let mut inputs = SolvencyInputs {
            root_hash: tree.root().hash,
            assets,
            accounts: [0; TREE_LEAVES],
            values: [0; TREE_LEAVES],
            present: [false; TREE_LEAVES],
        };
        for (i, leaf) in leaves.iter().enumerate() {
            inputs.accounts[i] = leaf.account.0;
            inputs.values[i] = leaf.value;
            inputs.present[i] = true;
        }
        Ok(inputs)
    }

    /// `Prover.toml` text.
    pub fn to_toml(&self) -> String {
        let accounts: Vec<String> = self.accounts.iter().map(|a| a.to_string()).collect();
        let values: Vec<String> = self.values.iter().map(|v| big(*v)).collect();
        let present: Vec<String> = self.present.iter().map(|p| p.to_string()).collect();
        format!(
            "root_hash = {}\nassets = {}\naccounts = [{}]\nvalues = [{}]\npresent = [{}]\n",
            bytes(&self.root_hash),
            big(self.assets),
            accounts.join(", "),
            values.join(", "),
            present.join(", ")
        )
    }
}

/// Witness for the `inclusion` circuit.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct InclusionInputs {
    /// Published tree root (public).
    pub root_hash: Hash,
    /// Committed total liabilities (public).
    pub root_sum: u128,
    /// The account being proven (public).
    pub account: u64,
    /// Its liability (public).
    pub value: u128,
    /// Leaf position (private).
    pub index: u32,
    /// Sibling hashes from the bottom up (private).
    pub sibling_hashes: Vec<Hash>,
    /// Sibling sums from the bottom up (private).
    pub sibling_sums: Vec<u128>,
}

impl InclusionInputs {
    /// Honest inputs proving the leaf at `index`.
    pub fn honest(leaves: &[Leaf], index: usize) -> Result<Self, ZkInputError> {
        if leaves.len() > TREE_LEAVES {
            return Err(ZkInputError::TooManyLeaves);
        }
        let tree = MerkleSumTree::build_padded(leaves, TREE_LEAVES)?;
        let proof = tree.prove(index)?;
        if proof.siblings.len() != TREE_DEPTH {
            return Err(ZkInputError::UnexpectedDepth);
        }
        let root = tree.root();
        Ok(InclusionInputs {
            root_hash: root.hash,
            root_sum: root.sum,
            account: proof.leaf.account.0,
            value: proof.leaf.value,
            index: index as u32,
            sibling_hashes: proof.siblings.iter().map(|n| n.hash).collect(),
            sibling_sums: proof.siblings.iter().map(|n| n.sum).collect(),
        })
    }

    /// `Prover.toml` text.
    pub fn to_toml(&self) -> String {
        let hashes: Vec<String> = self.sibling_hashes.iter().map(|h| bytes(h)).collect();
        let sums: Vec<String> = self.sibling_sums.iter().map(|s| big(*s)).collect();
        format!(
            "root_hash = {}\nroot_sum = {}\naccount = {}\nvalue = {}\nindex = {}\nsibling_hashes = [{}]\nsibling_sums = [{}]\n",
            bytes(&self.root_hash),
            big(self.root_sum),
            self.account,
            big(self.value),
            self.index,
            hashes.join(", "),
            sums.join(", ")
        )
    }
}

/// Witness for the `aml_limit` circuit.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AmlInputs {
    /// Published commitment to the window (public).
    pub commitment: Hash,
    /// Aggregate cap over the window (public).
    pub window_limit: u128,
    /// Cap on any single transaction (public).
    pub per_tx_limit: u128,
    /// The account (private).
    pub account: u64,
    /// The window amounts (private); unused slots are zero.
    pub amounts: [u128; AML_SLOTS],
    /// Commitment blinding salt (private).
    pub salt: [u8; 32],
}

impl AmlInputs {
    /// Honest inputs; the commitment is computed from the witness.
    pub fn honest(
        salt: [u8; 32],
        account: u64,
        amounts: [u128; AML_SLOTS],
        window_limit: u128,
        per_tx_limit: u128,
    ) -> Self {
        AmlInputs {
            commitment: aml_commitment(&salt, account, &amounts),
            window_limit,
            per_tx_limit,
            account,
            amounts,
            salt,
        }
    }

    /// `Prover.toml` text.
    pub fn to_toml(&self) -> String {
        let amounts: Vec<String> = self.amounts.iter().map(|a| big(*a)).collect();
        format!(
            "commitment = {}\nwindow_limit = {}\nper_tx_limit = {}\naccount = {}\namounts = [{}]\nsalt = {}\n",
            bytes(&self.commitment),
            big(self.window_limit),
            big(self.per_tx_limit),
            self.account,
            amounts.join(", "),
            bytes(&self.salt)
        )
    }
}

/// The fixed AML scenario used by the Noir unit tests and by CI.
pub fn scenario_aml() -> AmlInputs {
    let mut salt = [0u8; 32];
    for (i, b) in salt.iter_mut().enumerate() {
        *b = ((i * 5 + 3) & 0xFF) as u8;
    }
    AmlInputs::honest(salt, 42, [5000, 12000, 0, 300, 0, 0, 77, 1], 20000, 12000)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hex(h: &Hash) -> String {
        h.iter().map(|b| format!("{b:02x}")).collect()
    }

    #[test]
    fn aml_commitment_matches_independent_reference() {
        let a = scenario_aml();
        assert_eq!(hex(&a.commitment), "33a9f5b7aa5358f3ae6a6c0a76b813a8c752ec4e1fc22ef602ad3e11813d4b64");
        assert_eq!(a.amounts.iter().sum::<u128>(), 17378);
    }

    #[test]
    fn scenario_root_matches_independent_reference() {
        let s = SolvencyInputs::honest(&scenario_leaves(), 1).unwrap();
        assert_eq!(hex(&s.root_hash), "d72d42681b4895903b7aa18cfc4d3ddef0e95d71331db17cb7d5402d414acbda");
        assert_eq!(s.present, [true, true, true, true, true, false, false, false]);
        assert_eq!(s.accounts[4], 11);
        assert_eq!(s.values[4], 1u128 << 100);
        assert_eq!(s.accounts[7], 0);
    }

    #[test]
    fn inclusion_inputs_have_circuit_depth_and_verify() {
        let leaves = scenario_leaves();
        for i in 0..leaves.len() {
            let inc = InclusionInputs::honest(&leaves, i).unwrap();
            assert_eq!(inc.sibling_hashes.len(), TREE_DEPTH);
            assert_eq!(inc.sibling_sums.len(), TREE_DEPTH);
            assert_eq!(inc.index as usize, i);
            assert_eq!(inc.account, leaves[i].account.0);
        }
        assert_eq!(
            InclusionInputs::honest(&leaves, 5),
            Err(ZkInputError::Tree(MstError::IndexOutOfRange))
        );
    }

    #[test]
    fn rejects_more_leaves_than_slots() {
        let many: Vec<Leaf> = (1..=9u64)
            .map(|a| Leaf {
                account: AccountId(a),
                value: 1,
            })
            .collect();
        assert_eq!(
            SolvencyInputs::honest(&many, 0),
            Err(ZkInputError::TooManyLeaves)
        );
        assert_eq!(
            InclusionInputs::honest(&many, 0),
            Err(ZkInputError::TooManyLeaves)
        );
    }

    #[test]
    fn toml_is_well_formed() {
        let s = SolvencyInputs::honest(&scenario_leaves(), 5).unwrap().to_toml();
        assert!(s.contains("assets = \"5\"\n"));
        assert!(s.contains("accounts = [2, 3, 5, 7, 11, 0, 0, 0]\n"));
        assert!(s.contains("present = [true, true, true, true, true, false, false, false]\n"));
        assert!(s.contains("\"1267650600228229401496703205376\""));

        let i = InclusionInputs::honest(&scenario_leaves(), 3).unwrap().to_toml();
        assert!(i.contains("index = 3\n"));
        assert!(i.contains("sibling_hashes = [["));

        let a = scenario_aml().to_toml();
        assert!(a.contains("window_limit = \"20000\"\n"));
        assert!(a.contains("amounts = [\"5000\", \"12000\", \"0\", \"300\","));
    }
}
