// Stateless, allocation-free transaction validation.
//
// This is the C++ twin of `Transaction::new` in the Rust core and
// `mkTransaction` in the Haskell spec: same checks, same order, same codes.
// Stateful rules (transaction-time monotonicity, per-account gross volume)
// belong to the ledger, not to ingestion.
#pragma once

#include <array>
#include <cstddef>
#include <cstdint>
#include <optional>
#include <string_view>

#include "chronoledger/common.hpp"
#include "chronoledger/wire.hpp"

namespace chronoledger {

enum class TxStatus : std::uint8_t {
  Ok = 0,
  TooFewPostings,
  NonPositiveAmount,
  AmountOutOfRange,
  Unbalanced,
};

inline constexpr std::size_t kTxStatusCount = 5;

// "ok" or "err:<code>", identical to the `expect` strings in the vectors.
constexpr std::string_view expect_string(TxStatus s) noexcept {
  switch (s) {
    case TxStatus::Ok: return "ok";
    case TxStatus::TooFewPostings: return "err:too_few_postings";
    case TxStatus::NonPositiveAmount: return "err:non_positive_amount";
    case TxStatus::AmountOutOfRange: return "err:amount_out_of_range";
    case TxStatus::Unbalanced: return "err:unbalanced";
  }
  return "err:unknown";
}

// An untrusted amount. Decimal text beyond the i128 range is kept as
// Above/Below so validation reports exactly what the spec reports.
struct RawAmount {
  enum class Kind : std::uint8_t { Value, Above, Below };
  Kind kind = Kind::Value;
  i128 value = 0;

  static constexpr RawAmount of(i128 v) noexcept { return RawAmount{Kind::Value, v}; }
};

struct RawPosting {
  std::uint64_t account = 0;
  Side side = Side::Debit;
  RawAmount amount;
};

// Parse -?[0-9]+ . Returns nullopt for anything else.
inline std::optional<RawAmount> parse_decimal(std::string_view s) noexcept {
  bool negative = false;
  if (!s.empty() && s.front() == '-') {
    negative = true;
    s.remove_prefix(1);
  }
  if (s.empty()) {
    return std::nullopt;
  }
  constexpr u128 kU128Max = ~static_cast<u128>(0);
  u128 magnitude = 0;
  bool overflow = false;
  for (const char c : s) {
    if (c < '0' || c > '9') {
      return std::nullopt;
    }
    const auto digit = static_cast<u128>(c - '0');
    if (!overflow) {
      if (magnitude > (kU128Max - digit) / 10) {
        overflow = true;
      } else {
        magnitude = magnitude * 10 + digit;
      }
    }
  }
  constexpr u128 kLimit = static_cast<u128>(1) << 127;  // 2^127
  if (negative) {
    if (overflow || magnitude > kLimit) {
      return RawAmount{RawAmount::Kind::Below, 0};
    }
    const i128 v = magnitude == kLimit ? kI128Min : -static_cast<i128>(magnitude);
    return RawAmount::of(v);
  }
  if (overflow || magnitude >= kLimit) {
    return RawAmount{RawAmount::Kind::Above, 0};
  }
  return RawAmount::of(static_cast<i128>(magnitude));
}

namespace detail {

// 192-bit unsigned accumulator: enough for 2^32 postings of 2^127 each.
struct WideSum {
  u128 lo = 0;
  std::uint64_t hi = 0;

  void add(u128 v) noexcept {
    lo += v;
    if (lo < v) {
      ++hi;
    }
  }
  bool operator==(const WideSum& other) const noexcept { return lo == other.lo && hi == other.hi; }
};

}  // namespace detail

// Validate `n` postings produced by `get(i) -> RawPosting`.
//
// Order of checks matches the spec: at least two postings; every amount
// positive (across all postings, before any range check); every amount in
// range; total debits equal total credits. Balance is decided by exact wide
// sums, so no input can overflow it.
template <class Get>
TxStatus validate(std::size_t n, Get&& get) {
  if (n < 2) {
    return TxStatus::TooFewPostings;
  }
  bool any_above = false;
  detail::WideSum debits;
  detail::WideSum credits;
  for (std::size_t i = 0; i < n; ++i) {
    const RawPosting p = get(i);
    switch (p.amount.kind) {
      case RawAmount::Kind::Below:
        return TxStatus::NonPositiveAmount;
      case RawAmount::Kind::Above:
        any_above = true;
        break;
      case RawAmount::Kind::Value:
        if (p.amount.value <= 0) {
          return TxStatus::NonPositiveAmount;
        }
        (p.side == Side::Debit ? debits : credits).add(static_cast<u128>(p.amount.value));
        break;
    }
  }
  if (any_above) {
    return TxStatus::AmountOutOfRange;
  }
  return debits == credits ? TxStatus::Ok : TxStatus::Unbalanced;
}

inline TxStatus validate(std::span<const RawPosting> postings) {
  return validate(postings.size(), [&](std::size_t i) { return postings[i]; });
}

// Validate a parsed frame in place, reading postings straight from the buffer.
inline TxStatus validate_frame(const wire::FrameView& frame) {
  return validate(frame.size(), [&](std::size_t i) {
    const wire::Posting p = frame.posting(i);
    return RawPosting{p.account, p.side, RawAmount::of(p.amount)};
  });
}

}  // namespace chronoledger
