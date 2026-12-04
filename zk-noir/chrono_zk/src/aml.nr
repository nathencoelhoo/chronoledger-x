// Binding, hiding commitment to one account's transaction window, used by the
// private AML limit circuit. The exchange publishes the commitment; the
// circuit proves limits over the committed amounts without revealing them.
//
//   commitment = SHA256(0x03 || salt[32] || account u64 LE
//                       || amounts[0..8] each u128 LE)        (169 bytes)
//
// The salt must be 32 random bytes kept private, otherwise small amounts could
// be brute-forced from the commitment.
use crate::sha256::digest;

pub global AML_SLOTS: u32 = 8;

pub fn aml_commitment(salt: [u8; 32], account: u64, amounts: [u128; AML_SLOTS]) -> [u8; 32] {
    let mut buf = [0 as u8; 169];
    buf[0] = 0x03;
    for i in 0..32 {
        buf[1 + i] = salt[i];
    }
    let a = (account as Field).to_le_bytes::<8>();
    for i in 0..8 {
        buf[33 + i] = a[i];
    }
    for s in 0..AML_SLOTS {
        let b = (amounts[s] as Field).to_le_bytes::<16>();
        for k in 0..16 {
            buf[41 + s * 16 + k] = b[k];
        }
    }
    digest::<169, 192>(buf)
}

#[test]
fn commitment_matches_rust() {
    let salt: [u8; 32] = [0x03, 0x08, 0x0d, 0x12, 0x17, 0x1c, 0x21, 0x26, 0x2b, 0x30, 0x35, 0x3a, 0x3f, 0x44, 0x49, 0x4e, 0x53, 0x58, 0x5d, 0x62, 0x67, 0x6c, 0x71, 0x76, 0x7b, 0x80, 0x85, 0x8a, 0x8f, 0x94, 0x99, 0x9e];
    let amounts: [u128; 8] = [5000, 12000, 0, 300, 0, 0, 77, 1];
    assert_eq(aml_commitment(salt, 42, amounts), [0x33, 0xa9, 0xf5, 0xb7, 0xaa, 0x53, 0x58, 0xf3, 0xae, 0x6a, 0x6c, 0x0a, 0x76, 0xb8, 0x13, 0xa8, 0xc7, 0x52, 0xec, 0x4e, 0x1f, 0xc2, 0x2e, 0xf6, 0x02, 0xad, 0x3e, 0x11, 0x81, 0x3d, 0x4b, 0x64]);
}

#[test]
fn commitment_binds_every_input() {
    let salt: [u8; 32] = [0x03, 0x08, 0x0d, 0x12, 0x17, 0x1c, 0x21, 0x26, 0x2b, 0x30, 0x35, 0x3a, 0x3f, 0x44, 0x49, 0x4e, 0x53, 0x58, 0x5d, 0x62, 0x67, 0x6c, 0x71, 0x76, 0x7b, 0x80, 0x85, 0x8a, 0x8f, 0x94, 0x99, 0x9e];
    let amounts: [u128; 8] = [5000, 12000, 0, 300, 0, 0, 77, 1];
    let base = aml_commitment(salt, 42, amounts);
    let mut other = amounts;
    other[7] = 2;
    assert(aml_commitment(salt, 42, other) != base);
    assert(aml_commitment(salt, 43, amounts) != base);
    let mut salt2 = salt;
    salt2[0] = salt2[0] + 1;
    assert(aml_commitment(salt2, 42, amounts) != base);
}
