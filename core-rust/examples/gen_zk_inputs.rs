//! Writes Prover.toml files (honest) and Bad_*.toml files (deliberately
//! broken) for every Noir circuit.
//!
//! Usage: cargo run --example gen_zk_inputs -- <path-to-zk-noir>

use std::env;
use std::fs;
use std::path::{Path, PathBuf};

use chronoledger_core::zk::{
    scenario_aml, scenario_leaves, InclusionInputs, SolvencyInputs, AML_SLOTS,
};

fn write(dir: &Path, package: &str, name: &str, text: &str) -> std::io::Result<()> {
    let folder = dir.join(package);
    fs::create_dir_all(&folder)?;
    let path = folder.join(format!("{name}.toml"));
    fs::write(&path, text)?;
    println!("wrote {}", path.display());
    Ok(())
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let out: PathBuf = env::args()
        .nth(1)
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("../zk-noir"));

    let leaves = scenario_leaves();
    let total: u128 = leaves.iter().map(|l| l.value).sum();

    // ---- solvency
    let honest = SolvencyInputs::honest(&leaves, total + 1)?;
    write(&out, "solvency", "Prover", &honest.to_toml())?;

    let mut insolvent = honest.clone();
    insolvent.assets = total - 1;
    write(&out, "solvency", "Bad_insolvent", &insolvent.to_toml())?;

    // A prover hides a 25000 liability to look solvent, but still claims the
    // real published root.
    let mut hidden = honest.clone();
    hidden.values[1] = 0;
    hidden.assets = total - 25000;
    write(&out, "solvency", "Bad_hidden_liability", &hidden.to_toml())?;

    // ---- inclusion (account 7, the large balance, at index 3)
    let inc = InclusionInputs::honest(&leaves, 3)?;
    write(&out, "inclusion", "Prover", &inc.to_toml())?;

    let mut wrong_value = inc.clone();
    wrong_value.value += 1;
    write(&out, "inclusion", "Bad_value", &wrong_value.to_toml())?;

    let mut wrong_sum = inc.clone();
    wrong_sum.root_sum += 1;
    write(&out, "inclusion", "Bad_root_sum", &wrong_sum.to_toml())?;

    let mut wrong_index = inc.clone();
    wrong_index.index ^= 1;
    write(&out, "inclusion", "Bad_index", &wrong_index.to_toml())?;

    // ---- aml_limit
    let aml = scenario_aml();
    write(&out, "aml_limit", "Prover", &aml.to_toml())?;

    let total_amounts: u128 = aml.amounts.iter().sum();
    let mut over_window = aml.clone();
    over_window.window_limit = total_amounts - 1;
    write(&out, "aml_limit", "Bad_over_window", &over_window.to_toml())?;

    let mut over_tx = aml.clone();
    over_tx.per_tx_limit = 11999;
    write(&out, "aml_limit", "Bad_over_per_tx", &over_tx.to_toml())?;

    let mut bad_commitment = aml.clone();
    bad_commitment.commitment[0] ^= 1;
    write(&out, "aml_limit", "Bad_commitment", &bad_commitment.to_toml())?;

    let mut bad_salt = aml.clone();
    bad_salt.salt[0] ^= 1;
    write(&out, "aml_limit", "Bad_salt", &bad_salt.to_toml())?;

    assert_eq!(aml.amounts.len(), AML_SLOTS);
    Ok(())
}
