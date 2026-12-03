// Shared primitives for the ChronoLedger-X ingestion layer.
//
// Money is a signed 128-bit fixed-point integer (1 unit = 10^-8). There is no
// floating point anywhere in this library.
#pragma once

#include <bit>
#include <cstddef>
#include <cstdint>
#include <string>

namespace chronoledger {

// The wire format and the zero-copy readers assume a little-endian host.
static_assert(std::endian::native == std::endian::little,
              "ChronoLedger wire format requires a little-endian host");

// GCC/Clang 128-bit integers. __extension__ keeps -Wpedantic quiet.
__extension__ typedef __int128 i128;
__extension__ typedef unsigned __int128 u128;

inline constexpr std::size_t kCacheLine = 64;

inline constexpr i128 kI128Max = static_cast<i128>((static_cast<u128>(1) << 127) - 1);
inline constexpr i128 kI128Min = -kI128Max - 1;

enum class Side : std::uint8_t { Debit = 0, Credit = 1 };

// Decimal rendering of an i128 (used by tests and diagnostics, not hot paths).
inline std::string to_string(i128 v) {
  if (v == 0) {
    return "0";
  }
  const bool negative = v < 0;
  u128 magnitude = negative ? (~static_cast<u128>(v) + 1) : static_cast<u128>(v);
  std::string out;
  while (magnitude != 0) {
    out.push_back(static_cast<char>('0' + static_cast<int>(magnitude % 10)));
    magnitude /= 10;
  }
  if (negative) {
    out.push_back('-');
  }
  return std::string(out.rbegin(), out.rend());
}

}  // namespace chronoledger
