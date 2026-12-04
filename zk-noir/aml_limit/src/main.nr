// Private AML limit check over a committed transaction window.
//
// Public:  commitment (published by the exchange), window_limit, per_tx_limit.
// Private: account, the eight window amounts, and the commitment salt.
//
// Proves that the committed amounts respect both the per-transaction cap and
// the aggregate window cap, without revealing any amount or the account.
use chrono_zk::aml::{aml_commitment, AML_SLOTS};

fn main(
    commitment: pub [u8; 32],
    window_limit: pub u128,
    per_tx_limit: pub u128,
    account: u64,
    amounts: [u128; AML_SLOTS],
    salt: [u8; 32],
) {
    assert(aml_commitment(salt, account, amounts) == commitment, "amounts do not match the commitment");
    let mut total: u128 = 0;
    for i in 0..AML_SLOTS {
        assert(amounts[i] <= per_tx_limit, "single transaction exceeds the per-transaction limit");
        total += amounts[i]; // aborts on u128 overflow
    }
    assert(total <= window_limit, "window total exceeds the aggregate limit");
}
