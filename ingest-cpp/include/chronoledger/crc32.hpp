// CRC-32 (IEEE 802.3, reflected, polynomial 0xEDB88320). Identical to the
// checksum used by the Rust WAL.
#pragma once

#include <array>
#include <cstddef>
#include <cstdint>
#include <span>

namespace chronoledger {

namespace detail {

constexpr std::array<std::uint32_t, 256> make_crc_table() noexcept {
  std::array<std::uint32_t, 256> table{};
  for (std::uint32_t i = 0; i < 256; ++i) {
    std::uint32_t c = i;
    for (int k = 0; k < 8; ++k) {
      c = (c & 1U) != 0 ? (0xEDB88320U ^ (c >> 1)) : (c >> 1);
    }
    table[i] = c;
  }
  return table;
}

inline constexpr std::array<std::uint32_t, 256> kCrcTable = make_crc_table();

}  // namespace detail

inline constexpr std::uint32_t crc32_init() noexcept { return 0xFFFFFFFFU; }

constexpr std::uint32_t crc32_update(std::uint32_t state,
                                     std::span<const std::byte> data) noexcept {
  for (const std::byte b : data) {
    state = detail::kCrcTable[(state ^ static_cast<std::uint32_t>(b)) & 0xFFU] ^ (state >> 8);
  }
  return state;
}

inline constexpr std::uint32_t crc32_finish(std::uint32_t state) noexcept { return ~state; }

constexpr std::uint32_t crc32(std::span<const std::byte> data) noexcept {
  return crc32_finish(crc32_update(crc32_init(), data));
}

}  // namespace chronoledger
