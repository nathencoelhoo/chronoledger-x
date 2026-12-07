//! Binary wire frame shared with the C++ ingestion layer
//! (`ingest-cpp/include/chronoledger/wire.hpp`).
//!
//! One frame carries one transaction, all integers little-endian:
//!
//! ```text
//! header (24 bytes)
//!   0  u32  magic "CLX1" (bytes 43 4C 58 31)
//!   4  u16  version = 1
//!   6  u16  flags, must be 0
//!   8  u64  valid_time
//!   16 u32  n_postings (<= 4096)
//!   20 u32  crc32 over header[0..20) followed by every posting byte
//! postings (n * 32 bytes)
//!   0  u64  account
//!   8  i128 amount (two's complement)
//!   24 u8   side (0 = debit, 1 = credit)
//!   25 [7]  reserved, must be 0
//! ```
//!
//! Transaction time is not part of the frame: the caller stamps it on commit.
//! Checks run in the same order as the C++ parser so both reject the same
//! inputs with the same reason.

use crate::crc32::Crc32;
use crate::ledger::{AccountId, RawAmount, RawPosting, Side};

/// Frame magic, "CLX1" read as a little-endian u32.
pub const MAGIC: u32 = 0x3158_4C43;
/// Wire format version.
pub const VERSION: u16 = 1;
/// Header size in bytes.
pub const HEADER_LEN: usize = 24;
/// Size of one posting in bytes.
pub const POSTING_LEN: usize = 32;
/// Largest number of postings in one frame.
pub const MAX_POSTINGS: u32 = 4096;

/// Why a frame was refused.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FrameError {
    /// Fewer bytes than the header or the declared postings need.
    Truncated,
    /// Wrong magic.
    BadMagic,
    /// Unsupported version.
    BadVersion,
    /// Reserved flags set.
    BadFlags,
    /// More than [`MAX_POSTINGS`] postings.
    TooManyPostings,
    /// Checksum mismatch.
    BadChecksum,
    /// Side byte other than 0 or 1.
    BadSide,
    /// Reserved bytes not zero.
    BadReserved,
}

impl FrameError {
    /// Stable lowercase name, identical to the C++ `to_string(ParseError)`.
    pub fn code(self) -> &'static str {
        match self {
            FrameError::Truncated => "truncated",
            FrameError::BadMagic => "bad_magic",
            FrameError::BadVersion => "bad_version",
            FrameError::BadFlags => "bad_flags",
            FrameError::TooManyPostings => "too_many_postings",
            FrameError::BadChecksum => "bad_checksum",
            FrameError::BadSide => "bad_side",
            FrameError::BadReserved => "bad_reserved",
        }
    }
}

/// A decoded frame. Postings are still untrusted: validate them with
/// `Transaction::new`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Frame {
    /// Real-world effective time of the transaction.
    pub valid_time: u64,
    /// The postings, in wire order.
    pub postings: Vec<RawPosting>,
}

/// Size in bytes of a frame with `n` postings.
pub fn frame_len(n: u32) -> usize {
    HEADER_LEN + n as usize * POSTING_LEN
}

fn u16_at(b: &[u8], o: usize) -> u16 {
    u16::from_le_bytes([b[o], b[o + 1]])
}

fn u32_at(b: &[u8], o: usize) -> u32 {
    u32::from_le_bytes([b[o], b[o + 1], b[o + 2], b[o + 3]])
}

fn u64_at(b: &[u8], o: usize) -> u64 {
    let mut a = [0u8; 8];
    a.copy_from_slice(&b[o..o + 8]);
    u64::from_le_bytes(a)
}

fn i128_at(b: &[u8], o: usize) -> i128 {
    let mut a = [0u8; 16];
    a.copy_from_slice(&b[o..o + 16]);
    i128::from_le_bytes(a)
}

fn checksum(frame: &[u8], n: usize) -> u32 {
    let mut h = Crc32::new();
    h.update(&frame[..20]);
    h.update(&frame[HEADER_LEN..HEADER_LEN + n * POSTING_LEN]);
    h.finalize()
}

/// Decode and fully verify the frame at the start of `bytes`. Trailing bytes
/// are ignored; use [`frame_len`] to advance through a stream.
pub fn decode(bytes: &[u8]) -> Result<Frame, FrameError> {
    if bytes.len() < HEADER_LEN {
        return Err(FrameError::Truncated);
    }
    if u32_at(bytes, 0) != MAGIC {
        return Err(FrameError::BadMagic);
    }
    if u16_at(bytes, 4) != VERSION {
        return Err(FrameError::BadVersion);
    }
    if u16_at(bytes, 6) != 0 {
        return Err(FrameError::BadFlags);
    }
    let valid_time = u64_at(bytes, 8);
    let n = u32_at(bytes, 16);
    if n > MAX_POSTINGS {
        return Err(FrameError::TooManyPostings);
    }
    if bytes.len() < frame_len(n) {
        return Err(FrameError::Truncated);
    }
    if checksum(bytes, n as usize) != u32_at(bytes, 20) {
        return Err(FrameError::BadChecksum);
    }
    let mut postings = Vec::with_capacity(n as usize);
    for i in 0..n as usize {
        let o = HEADER_LEN + i * POSTING_LEN;
        let side = match bytes[o + 24] {
            0 => Side::Debit,
            1 => Side::Credit,
            _ => return Err(FrameError::BadSide),
        };
        if bytes[o + 25..o + POSTING_LEN].iter().any(|&b| b != 0) {
            return Err(FrameError::BadReserved);
        }
        postings.push(RawPosting {
            account: AccountId(u64_at(bytes, o)),
            side,
            amount: RawAmount::Value(i128_at(bytes, o + 8)),
        });
    }
    Ok(Frame {
        valid_time,
        postings,
    })
}

/// Serialize a frame. Mainly for tests and Rust-side producers.
pub fn encode(valid_time: u64, postings: &[(u64, Side, i128)]) -> Result<Vec<u8>, FrameError> {
    if postings.len() > MAX_POSTINGS as usize {
        return Err(FrameError::TooManyPostings);
    }
    let n = postings.len() as u32;
    let mut out = vec![0u8; frame_len(n)];
    out[0..4].copy_from_slice(&MAGIC.to_le_bytes());
    out[4..6].copy_from_slice(&VERSION.to_le_bytes());
    out[8..16].copy_from_slice(&valid_time.to_le_bytes());
    out[16..20].copy_from_slice(&n.to_le_bytes());
    for (i, (account, side, amount)) in postings.iter().enumerate() {
        let o = HEADER_LEN + i * POSTING_LEN;
        out[o..o + 8].copy_from_slice(&account.to_le_bytes());
        out[o + 8..o + 24].copy_from_slice(&amount.to_le_bytes());
        out[o + 24] = match side {
            Side::Debit => 0,
            Side::Credit => 1,
        };
    }
    let crc = checksum(&out, n as usize);
    out[20..24].copy_from_slice(&crc.to_le_bytes());
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn from_hex(s: &str) -> Vec<u8> {
        (0..s.len() / 2)
            .map(|i| u8::from_str_radix(&s[2 * i..2 * i + 2], 16).unwrap())
            .collect()
    }

    // Produced by an independent Python implementation of the wire format
    // (struct + zlib.crc32), not by this crate or the C++ encoder.
    const KAT_BALANCED: &str = "434c5831010000002a0000000000000003000000f702fe5d010000000000000064000000000000000000000000000000000000000000000002000000000000003c00000000000000000000000000000001000000000000000300000000000000280000000000000000000000000000000100000000000000";
    const KAT_EXTREME: &str = "434c5831010000000700000000000000020000006bbfb81b0900000000000000fbffffffffffffffffffffffffffffff00000000000000000800000000000000ffffffffffffffffffffffffffffff7f0100000000000000";

    #[test]
    fn decodes_independent_reference_frames() {
        let f = decode(&from_hex(KAT_BALANCED)).unwrap();
        assert_eq!(f.valid_time, 42);
        assert_eq!(
            f.postings,
            vec![
                RawPosting::new(1, Side::Debit, 100),
                RawPosting::new(2, Side::Credit, 60),
                RawPosting::new(3, Side::Credit, 40),
            ]
        );
        let g = decode(&from_hex(KAT_EXTREME)).unwrap();
        assert_eq!(g.valid_time, 7);
        assert_eq!(g.postings[0], RawPosting::new(9, Side::Debit, -5));
        assert_eq!(g.postings[1], RawPosting::new(8, Side::Credit, i128::MAX));
    }

    #[test]
    fn encoder_reproduces_reference_bytes() {
        let bytes = encode(
            42,
            &[(1, Side::Debit, 100), (2, Side::Credit, 60), (3, Side::Credit, 40)],
        )
        .unwrap();
        assert_eq!(bytes, from_hex(KAT_BALANCED));
        let bytes = encode(7, &[(9, Side::Debit, -5), (8, Side::Credit, i128::MAX)]).unwrap();
        assert_eq!(bytes, from_hex(KAT_EXTREME));
    }

    #[test]
    fn roundtrip_many_sizes() {
        for n in 0..=40usize {
            let postings: Vec<(u64, Side, i128)> = (0..n)
                .map(|i| {
                    let side = if i % 2 == 0 { Side::Debit } else { Side::Credit };
                    (i as u64 * 1000 + 7, side, (i as i128 + 1) * (1i128 << 70))
                })
                .collect();
            let bytes = encode(0xDEAD_BEEF_1234_5678, &postings).unwrap();
            assert_eq!(bytes.len(), frame_len(n as u32));
            let f = decode(&bytes).unwrap();
            assert_eq!(f.valid_time, 0xDEAD_BEEF_1234_5678);
            assert_eq!(f.postings.len(), n);
            for (p, (a, s, v)) in f.postings.iter().zip(&postings) {
                assert_eq!(p.account, AccountId(*a));
                assert_eq!(p.side, *s);
                assert_eq!(p.amount, RawAmount::Value(*v));
            }
        }
    }

    #[test]
    fn every_truncation_is_detected() {
        let bytes = from_hex(KAT_BALANCED);
        for len in 0..bytes.len() {
            assert_eq!(decode(&bytes[..len]), Err(FrameError::Truncated), "len {len}");
        }
    }

    #[test]
    fn every_single_bit_flip_is_detected() {
        let bytes = from_hex(KAT_BALANCED);
        for byte in 0..bytes.len() {
            for bit in 0..8 {
                let mut bad = bytes.clone();
                bad[byte] ^= 1 << bit;
                assert!(decode(&bad).is_err(), "undetected flip at byte {byte} bit {bit}");
            }
        }
    }

    fn refresh_crc(frame: &mut [u8]) {
        let n = u32_at(frame, 16) as usize;
        let crc = checksum(frame, n);
        frame[20..24].copy_from_slice(&crc.to_le_bytes());
    }

    #[test]
    fn structural_errors_behind_a_valid_checksum() {
        let good = from_hex(KAT_BALANCED);

        let mut f = good.clone();
        f[HEADER_LEN + 24] = 2;
        refresh_crc(&mut f);
        assert_eq!(decode(&f), Err(FrameError::BadSide));

        let mut f = good.clone();
        f[HEADER_LEN + POSTING_LEN + 30] = 1;
        refresh_crc(&mut f);
        assert_eq!(decode(&f), Err(FrameError::BadReserved));

        let mut f = good.clone();
        f[0] ^= 0xFF;
        assert_eq!(decode(&f), Err(FrameError::BadMagic));

        let mut f = good.clone();
        f[4] = 2;
        assert_eq!(decode(&f), Err(FrameError::BadVersion));

        let mut f = good.clone();
        f[6] = 1;
        assert_eq!(decode(&f), Err(FrameError::BadFlags));

        let mut f = good.clone();
        f[16..20].copy_from_slice(&u32::MAX.to_le_bytes());
        assert_eq!(decode(&f), Err(FrameError::TooManyPostings));
        f[16..20].copy_from_slice(&MAX_POSTINGS.to_le_bytes());
        assert_eq!(decode(&f), Err(FrameError::Truncated));
    }

    #[test]
    fn trailing_bytes_are_ignored() {
        let mut bytes = from_hex(KAT_BALANCED);
        bytes.extend_from_slice(&[0xAA; 9]);
        assert_eq!(decode(&bytes).unwrap().postings.len(), 3);
    }

    #[test]
    fn encode_limits() {
        let many = vec![(1u64, Side::Debit, 1i128); MAX_POSTINGS as usize + 1];
        assert_eq!(encode(0, &many), Err(FrameError::TooManyPostings));
        assert!(encode(0, &many[..MAX_POSTINGS as usize]).is_ok());
    }
}
