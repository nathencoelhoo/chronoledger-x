//! C ABI over the ChronoLedger core.
//!
//! This is the only Rust crate in the monorepo that contains `unsafe` code
//! (the core itself is `#![forbid(unsafe_code)]`). Every unsafe block is a raw
//! pointer dereference at the boundary; all ledger logic lives in
//! [`commit_frame`] and the core crate, which are safe and tested without
//! pointers.
//!
//! Handles are opaque `void*`. Ownership: `clb_ledger_new` allocates, the
//! caller must release with `clb_ledger_free`. A ledger handle must not be
//! used from two threads at once.
//!
//! Status codes (shared with the C++ end-to-end test):
//!
//! | code | meaning |
//! |---|---|
//! | 0 | ok |
//! | 1..=4 | transaction invalid: too few postings, non-positive amount, amount out of range, unbalanced |
//! | 10, 11 | ledger refused: transaction-time regression, gross-volume overflow |
//! | 20..=27 | frame malformed: truncated, magic, version, flags, too many postings, checksum, side, reserved |
//! | -1 | null argument |

#![deny(unsafe_op_in_unsafe_fn)]

use std::ffi::c_void;

use chronoledger_core::frame::{self, FrameError};
use chronoledger_core::ledger::{
    AccountId, Ledger, LedgerError, Transaction, TransactionTime, TxError, ValidTime,
};

/// Success.
pub const CLB_OK: i32 = 0;
/// A required pointer argument was null.
pub const CLB_NULL_ARGUMENT: i32 = -1;

fn tx_code(e: TxError) -> i32 {
    match e {
        TxError::TooFewPostings => 1,
        TxError::NonPositiveAmount => 2,
        TxError::AmountOutOfRange => 3,
        TxError::Unbalanced => 4,
    }
}

fn ledger_code(e: LedgerError) -> i32 {
    match e {
        LedgerError::TxTimeRegression => 10,
        LedgerError::GrossOverflow(_) => 11,
    }
}

fn frame_code(e: FrameError) -> i32 {
    match e {
        FrameError::Truncated => 20,
        FrameError::BadMagic => 21,
        FrameError::BadVersion => 22,
        FrameError::BadFlags => 23,
        FrameError::TooManyPostings => 24,
        FrameError::BadChecksum => 25,
        FrameError::BadSide => 26,
        FrameError::BadReserved => 27,
    }
}

/// Decode, validate and append one wire frame. Safe core of
/// `clb_ledger_commit_frame`. On any error the ledger is unchanged.
pub fn commit_frame(ledger: &mut Ledger, bytes: &[u8], tx_time: u64) -> i32 {
    let frame = match frame::decode(bytes) {
        Ok(f) => f,
        Err(e) => return frame_code(e),
    };
    let tx = match Transaction::new(&frame.postings) {
        Ok(t) => t,
        Err(e) => return tx_code(e),
    };
    match ledger.append(ValidTime(frame.valid_time), TransactionTime(tx_time), tx) {
        Ok(()) => CLB_OK,
        Err(e) => ledger_code(e),
    }
}

/// Create an empty ledger. Never returns null.
#[no_mangle]
pub extern "C" fn clb_ledger_new() -> *mut c_void {
    Box::into_raw(Box::new(Ledger::new())).cast::<c_void>()
}

/// Release a ledger created by `clb_ledger_new`. Null is ignored.
///
/// # Safety
/// `ledger` must be null or a pointer returned by `clb_ledger_new` that has
/// not been freed, and must not be used afterwards.
#[no_mangle]
pub unsafe extern "C" fn clb_ledger_free(ledger: *mut c_void) {
    if !ledger.is_null() {
        // SAFETY: per the contract above this came from Box::into_raw.
        drop(unsafe { Box::from_raw(ledger.cast::<Ledger>()) });
    }
}

/// Commit one wire frame stamped with `tx_time`. Returns a status code (see
/// the crate docs). The signature matches the bridge's commit callback, so
/// this function can be passed to it directly.
///
/// # Safety
/// `ledger` must be a live handle from `clb_ledger_new`. `frame` must be null
/// (only with `len == 0`) or point to `len` readable bytes.
#[no_mangle]
pub unsafe extern "C" fn clb_ledger_commit_frame(
    ledger: *mut c_void,
    frame: *const u8,
    len: usize,
    tx_time: u64,
) -> i32 {
    if ledger.is_null() || (frame.is_null() && len != 0) {
        return CLB_NULL_ARGUMENT;
    }
    // SAFETY: non-null, and the caller guarantees a live, exclusive handle.
    let ledger = unsafe { &mut *ledger.cast::<Ledger>() };
    let bytes: &[u8] = if len == 0 {
        &[]
    } else {
        // SAFETY: non-null and the caller guarantees `len` readable bytes.
        unsafe { std::slice::from_raw_parts(frame, len) }
    };
    commit_frame(ledger, bytes, tx_time)
}

/// Balance of `account` as known at `tx_time` about the world as of
/// `valid_time`. The signed 128-bit result is written as two's-complement
/// halves to `out_lo` and `out_hi`.
///
/// # Safety
/// `ledger` must be a live handle; `out_lo` and `out_hi` must be writable.
#[no_mangle]
pub unsafe extern "C" fn clb_ledger_balance(
    ledger: *const c_void,
    account: u64,
    valid_time: u64,
    tx_time: u64,
    out_lo: *mut u64,
    out_hi: *mut u64,
) -> i32 {
    if ledger.is_null() || out_lo.is_null() || out_hi.is_null() {
        return CLB_NULL_ARGUMENT;
    }
    // SAFETY: non-null, live handle per the contract.
    let ledger = unsafe { &*ledger.cast::<Ledger>() };
    let balance = ledger.balance_at(
        AccountId(account),
        ValidTime(valid_time),
        TransactionTime(tx_time),
    );
    let bits = balance as u128;
    // SAFETY: both pointers are non-null and writable per the contract.
    unsafe {
        *out_lo = bits as u64;
        *out_hi = (bits >> 64) as u64;
    }
    CLB_OK
}

/// Number of accepted entries, or `u64::MAX` if `ledger` is null.
///
/// # Safety
/// `ledger` must be null or a live handle.
#[no_mangle]
pub unsafe extern "C" fn clb_ledger_len(ledger: *const c_void) -> u64 {
    if ledger.is_null() {
        return u64::MAX;
    }
    // SAFETY: non-null, live handle per the contract.
    let ledger = unsafe { &*ledger.cast::<Ledger>() };
    ledger.len() as u64
}

#[cfg(test)]
mod tests {
    use super::*;
    use chronoledger_core::ledger::Side;

    fn frame_of(vt: u64, p: &[(u64, Side, i128)]) -> Vec<u8> {
        frame::encode(vt, p).unwrap()
    }

    fn two_leg(a: u64, b: u64, n: i128) -> Vec<(u64, Side, i128)> {
        vec![(a, Side::Debit, n), (b, Side::Credit, n)]
    }

    #[test]
    fn commit_frame_status_codes() {
        let mut l = Ledger::new();
        assert_eq!(commit_frame(&mut l, &frame_of(5, &two_leg(1, 2, 10)), 1), 0);

        // transaction-level errors
        assert_eq!(commit_frame(&mut l, &frame_of(5, &[(1, Side::Debit, 5)]), 2), 1);
        assert_eq!(commit_frame(&mut l, &frame_of(5, &two_leg(1, 2, 0)), 2), 2);
        assert_eq!(
            commit_frame(
                &mut l,
                &frame_of(5, &[(1, Side::Debit, 10), (2, Side::Credit, 9)]),
                2
            ),
            4
        );

        // ledger-level errors
        assert_eq!(commit_frame(&mut l, &frame_of(5, &two_leg(1, 2, 10)), 0), 10);
        assert_eq!(
            commit_frame(&mut l, &frame_of(5, &two_leg(3, 4, i128::MAX)), 3),
            0
        );
        assert_eq!(commit_frame(&mut l, &frame_of(5, &two_leg(3, 5, 1)), 4), 11);

        // frame-level errors
        let mut bad = frame_of(5, &two_leg(1, 2, 10));
        bad[40] ^= 1;
        assert_eq!(commit_frame(&mut l, &bad, 9), 25);
        assert_eq!(commit_frame(&mut l, &bad[..10], 9), 20);

        // rejected commits left no trace
        assert_eq!(l.len(), 2);
    }

    #[test]
    fn pointer_api_end_to_end() {
        let handle = clb_ledger_new();
        assert!(!handle.is_null());
        let f1 = frame_of(10, &two_leg(1, 2, 100));
        let f2 = frame_of(3, &two_leg(1, 3, 50));
        // SAFETY: handle is live and the slices are valid for their lengths.
        unsafe {
            assert_eq!(clb_ledger_commit_frame(handle, f1.as_ptr(), f1.len(), 1), 0);
            assert_eq!(clb_ledger_commit_frame(handle, f2.as_ptr(), f2.len(), 5), 0);
            assert_eq!(clb_ledger_len(handle), 2);

            let (mut lo, mut hi) = (0u64, 0u64);
            assert_eq!(clb_ledger_balance(handle, 1, 10, 5, &mut lo, &mut hi), 0);
            assert_eq!((lo, hi), (150, 0));
            // The credit side is negative: two's-complement halves.
            assert_eq!(clb_ledger_balance(handle, 2, 10, 5, &mut lo, &mut hi), 0);
            assert_eq!(lo, (-100i128) as u128 as u64);
            assert_eq!(hi, ((-100i128) as u128 >> 64) as u64);
            // Time travel: the backdated entry is invisible before tx time 5.
            assert_eq!(clb_ledger_balance(handle, 1, 10, 4, &mut lo, &mut hi), 0);
            assert_eq!((lo, hi), (100, 0));
            clb_ledger_free(handle);
        }
    }

    #[test]
    fn null_arguments_are_reported_not_dereferenced() {
        let handle = clb_ledger_new();
        let (mut lo, mut hi) = (0u64, 0u64);
        // SAFETY: only null-handling paths and a live handle are exercised.
        unsafe {
            assert_eq!(
                clb_ledger_commit_frame(std::ptr::null_mut(), std::ptr::null(), 0, 0),
                CLB_NULL_ARGUMENT
            );
            assert_eq!(
                clb_ledger_commit_frame(handle, std::ptr::null(), 5, 0),
                CLB_NULL_ARGUMENT
            );
            // len == 0 with a null pointer is an empty (truncated) frame.
            assert_eq!(clb_ledger_commit_frame(handle, std::ptr::null(), 0, 0), 20);
            assert_eq!(
                clb_ledger_balance(std::ptr::null(), 1, 1, 1, &mut lo, &mut hi),
                CLB_NULL_ARGUMENT
            );
            assert_eq!(
                clb_ledger_balance(handle, 1, 1, 1, std::ptr::null_mut(), &mut hi),
                CLB_NULL_ARGUMENT
            );
            assert_eq!(clb_ledger_len(std::ptr::null()), u64::MAX);
            clb_ledger_free(std::ptr::null_mut());
            clb_ledger_free(handle);
        }
    }

    #[test]
    fn extreme_balances_survive_the_two_halves() {
        let handle = clb_ledger_new();
        let f = frame_of(1, &two_leg(1, 2, i128::MAX));
        let (mut lo, mut hi) = (0u64, 0u64);
        // SAFETY: live handle, valid slice, writable out pointers.
        unsafe {
            assert_eq!(clb_ledger_commit_frame(handle, f.as_ptr(), f.len(), 1), 0);
            assert_eq!(clb_ledger_balance(handle, 1, 9, 9, &mut lo, &mut hi), 0);
            let v = ((hi as u128) << 64) | lo as u128;
            assert_eq!(v as i128, i128::MAX);
            assert_eq!(clb_ledger_balance(handle, 2, 9, 9, &mut lo, &mut hi), 0);
            let v = ((hi as u128) << 64) | lo as u128;
            assert_eq!(v as i128, -i128::MAX);
            clb_ledger_free(handle);
        }
    }
}
