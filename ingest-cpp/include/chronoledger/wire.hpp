// Binary wire format and zero-copy frame parser.
//
// One frame carries one transaction (all integers little-endian):
//
//   header (24 bytes)
//     0  u32  magic    "CLX1" (bytes 43 4C 58 31)
//     4  u16  version  1
//     6  u16  flags    must be 0
//     8  u64  valid_time
//     16 u32  n_postings (<= kMaxPostings)
//     20 u32  crc32 over header[0..20) followed by every posting byte
//   postings (n * 32 bytes)
//     0  u64  account
//     8  i128 amount (two's complement, 16 bytes)
//     24 u8   side (0 = debit, 1 = credit)
//     25 [7]  reserved, must be 0
//
// Transaction time is deliberately absent: the ledger stamps it on commit.
//
// Parsing never allocates and never copies postings: a FrameView only points
// into the caller's buffer and decodes scalar fields on demand with memcpy
// (alignment-safe).
#pragma once

#include <cstddef>
#include <cstdint>
#include <cstring>
#include <span>

#include "chronoledger/common.hpp"
#include "chronoledger/crc32.hpp"

namespace chronoledger::wire {

inline constexpr std::uint32_t kMagic = 0x31584C43U;
inline constexpr std::uint16_t kVersion = 1;
inline constexpr std::size_t kHeaderSize = 24;
inline constexpr std::size_t kPostingSize = 32;
inline constexpr std::uint32_t kMaxPostings = 4096;

enum class ParseError : std::uint8_t {
  Ok = 0,
  Truncated,
  BadMagic,
  BadVersion,
  BadFlags,
  TooManyPostings,
  BadChecksum,
  BadSide,
  BadReserved,
};

constexpr const char* to_string(ParseError e) noexcept {
  switch (e) {
    case ParseError::Ok: return "ok";
    case ParseError::Truncated: return "truncated";
    case ParseError::BadMagic: return "bad_magic";
    case ParseError::BadVersion: return "bad_version";
    case ParseError::BadFlags: return "bad_flags";
    case ParseError::TooManyPostings: return "too_many_postings";
    case ParseError::BadChecksum: return "bad_checksum";
    case ParseError::BadSide: return "bad_side";
    case ParseError::BadReserved: return "bad_reserved";
  }
  return "unknown";
}

struct Posting {
  std::uint64_t account = 0;
  i128 amount = 0;
  Side side = Side::Debit;
};

constexpr std::size_t frame_size(std::uint32_t n_postings) noexcept {
  return kHeaderSize + static_cast<std::size_t>(n_postings) * kPostingSize;
}

namespace detail {

inline std::uint16_t load_u16(const std::byte* p) noexcept {
  std::uint16_t v;
  std::memcpy(&v, p, sizeof v);
  return v;
}
inline std::uint32_t load_u32(const std::byte* p) noexcept {
  std::uint32_t v;
  std::memcpy(&v, p, sizeof v);
  return v;
}
inline std::uint64_t load_u64(const std::byte* p) noexcept {
  std::uint64_t v;
  std::memcpy(&v, p, sizeof v);
  return v;
}
inline void store_u16(std::byte* p, std::uint16_t v) noexcept { std::memcpy(p, &v, sizeof v); }
inline void store_u32(std::byte* p, std::uint32_t v) noexcept { std::memcpy(p, &v, sizeof v); }
inline void store_u64(std::byte* p, std::uint64_t v) noexcept { std::memcpy(p, &v, sizeof v); }

// CRC over header[0..20) then the posting bytes.
inline std::uint32_t frame_crc(const std::byte* frame, std::uint32_t n) noexcept {
  std::uint32_t state = crc32_init();
  state = crc32_update(state, std::span<const std::byte>(frame, 20));
  state = crc32_update(
      state, std::span<const std::byte>(frame + kHeaderSize,
                                        static_cast<std::size_t>(n) * kPostingSize));
  return crc32_finish(state);
}

}  // namespace detail

// A validated, non-owning window onto one frame in the caller's buffer.
class FrameView {
 public:
  FrameView() = default;

  std::uint64_t valid_time() const noexcept { return valid_time_; }
  std::uint32_t size() const noexcept { return n_; }
  std::size_t wire_size() const noexcept { return frame_size(n_); }

  // Decode posting i (i < size()). Reads straight from the source buffer.
  Posting posting(std::size_t i) const noexcept {
    const std::byte* p = base_ + kHeaderSize + i * kPostingSize;
    Posting out;
    out.account = detail::load_u64(p);
    std::memcpy(&out.amount, p + 8, sizeof out.amount);
    out.side = static_cast<Side>(static_cast<std::uint8_t>(p[24]));
    return out;
  }

  // Address of the first byte of the frame inside the caller's buffer.
  const std::byte* data() const noexcept { return base_; }

 private:
  friend ParseError parse_frame(std::span<const std::byte>, FrameView&) noexcept;

  const std::byte* base_ = nullptr;
  std::uint64_t valid_time_ = 0;
  std::uint32_t n_ = 0;
};

// Parse and fully verify the frame at the start of `bytes`. Trailing bytes are
// ignored (use out.wire_size() to advance through a stream). On any error
// `out` is left untouched.
inline ParseError parse_frame(std::span<const std::byte> bytes, FrameView& out) noexcept {
  if (bytes.size() < kHeaderSize) {
    return ParseError::Truncated;
  }
  const std::byte* p = bytes.data();
  if (detail::load_u32(p) != kMagic) {
    return ParseError::BadMagic;
  }
  if (detail::load_u16(p + 4) != kVersion) {
    return ParseError::BadVersion;
  }
  if (detail::load_u16(p + 6) != 0) {
    return ParseError::BadFlags;
  }
  const std::uint64_t valid_time = detail::load_u64(p + 8);
  const std::uint32_t n = detail::load_u32(p + 16);
  if (n > kMaxPostings) {
    return ParseError::TooManyPostings;
  }
  if (bytes.size() < frame_size(n)) {
    return ParseError::Truncated;
  }
  if (detail::frame_crc(p, n) != detail::load_u32(p + 20)) {
    return ParseError::BadChecksum;
  }
  for (std::uint32_t i = 0; i < n; ++i) {
    const std::byte* posting = p + kHeaderSize + static_cast<std::size_t>(i) * kPostingSize;
    if (static_cast<std::uint8_t>(posting[24]) > 1) {
      return ParseError::BadSide;
    }
    for (std::size_t k = 25; k < kPostingSize; ++k) {
      if (posting[k] != std::byte{0}) {
        return ParseError::BadReserved;
      }
    }
  }
  out.base_ = p;
  out.valid_time_ = valid_time;
  out.n_ = n;
  return ParseError::Ok;
}

// Serialize one frame into `out`. Returns the number of bytes written, or 0 if
// there are too many postings or `out` is too small. Never allocates.
inline std::size_t encode_frame(std::uint64_t valid_time, std::span<const Posting> postings,
                                std::span<std::byte> out) noexcept {
  if (postings.size() > kMaxPostings) {
    return 0;
  }
  const auto n = static_cast<std::uint32_t>(postings.size());
  const std::size_t total = frame_size(n);
  if (out.size() < total) {
    return 0;
  }
  std::byte* p = out.data();
  detail::store_u32(p, kMagic);
  detail::store_u16(p + 4, kVersion);
  detail::store_u16(p + 6, 0);
  detail::store_u64(p + 8, valid_time);
  detail::store_u32(p + 16, n);
  for (std::uint32_t i = 0; i < n; ++i) {
    std::byte* q = p + kHeaderSize + static_cast<std::size_t>(i) * kPostingSize;
    const Posting& src = postings[i];
    detail::store_u64(q, src.account);
    std::memcpy(q + 8, &src.amount, sizeof src.amount);
    q[24] = static_cast<std::byte>(static_cast<std::uint8_t>(src.side));
    std::memset(q + 25, 0, kPostingSize - 25);
  }
  detail::store_u32(p + 20, detail::frame_crc(p, n));
  return total;
}

}  // namespace chronoledger::wire
