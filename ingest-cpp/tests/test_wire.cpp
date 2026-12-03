#include <array>
#include <cstdint>
#include <cstdio>
#include <cstring>
#include <string_view>
#include <vector>

#include "check.hpp"
#include "chronoledger/crc32.hpp"
#include "chronoledger/validate.hpp"
#include "chronoledger/wire.hpp"

using namespace chronoledger;
using wire::FrameView;
using wire::ParseError;
using wire::Posting;

namespace {

std::span<const std::byte> as_bytes(std::string_view s) {
  return {reinterpret_cast<const std::byte*>(s.data()), s.size()};
}

std::vector<std::byte> make_frame(std::uint64_t valid_time, const std::vector<Posting>& postings) {
  std::vector<std::byte> buf(wire::frame_size(static_cast<std::uint32_t>(postings.size())));
  const std::size_t n = wire::encode_frame(valid_time, postings, buf);
  CHECK(n == buf.size());
  return buf;
}

// Recompute the checksum after deliberately editing a frame, to reach the
// structural checks that sit behind it.
void refresh_crc(std::vector<std::byte>& frame) {
  const std::uint32_t n = wire::detail::load_u32(frame.data() + 16);
  wire::detail::store_u32(frame.data() + 20, wire::detail::frame_crc(frame.data(), n));
}

std::vector<Posting> sample_postings() {
  return {Posting{1, 100, Side::Debit},
          Posting{2, 60, Side::Credit},
          Posting{3, kI128Max - 100, Side::Credit},
          Posting{4, -7, Side::Debit}};
}

void crc_known_values() {
  CHECK(crc32(as_bytes("123456789")) == 0xCBF43926U);
  CHECK(crc32(as_bytes("")) == 0U);
  std::uint32_t state = crc32_init();
  state = crc32_update(state, as_bytes("1234"));
  state = crc32_update(state, as_bytes("56789"));
  CHECK(crc32_finish(state) == 0xCBF43926U);
  static_assert(crc32(std::span<const std::byte>{}) == 0U);
}

void roundtrip() {
  for (std::size_t n = 0; n <= 40; ++n) {
    std::vector<Posting> postings;
    for (std::size_t i = 0; i < n; ++i) {
      const auto sign = (i % 3 == 0) ? static_cast<i128>(-1) : static_cast<i128>(1);
      postings.push_back(Posting{i * 1000 + 7, sign * static_cast<i128>(i * 31 + 1) * (static_cast<i128>(1) << 70),
                                 (i % 2 == 0) ? Side::Debit : Side::Credit});
    }
    const std::vector<std::byte> buf = make_frame(0xDEADBEEF12345678ULL, postings);
    FrameView view;
    CHECK(wire::parse_frame(buf, view) == ParseError::Ok);
    CHECK(view.valid_time() == 0xDEADBEEF12345678ULL);
    CHECK(view.size() == n);
    CHECK(view.wire_size() == buf.size());
    CHECK(view.data() == buf.data());  // zero copy: points into the caller's buffer
    for (std::size_t i = 0; i < n; ++i) {
      const Posting got = view.posting(i);
      CHECK(got.account == postings[i].account);
      CHECK(got.amount == postings[i].amount);
      CHECK(got.side == postings[i].side);
    }
  }
}

void misaligned_buffer_and_trailing_bytes() {
  const std::vector<std::byte> frame = make_frame(42, sample_postings());
  for (std::size_t offset = 0; offset < 8; ++offset) {
    std::vector<std::byte> buf(offset + frame.size() + 5, std::byte{0xAA});
    std::memcpy(buf.data() + offset, frame.data(), frame.size());
    FrameView view;
    CHECK(wire::parse_frame(std::span<const std::byte>(buf).subspan(offset), view) == ParseError::Ok);
    CHECK(view.size() == 4);
    CHECK(view.wire_size() == frame.size());  // trailing bytes ignored
    CHECK(view.posting(2).amount == kI128Max - 100);
  }
}

void every_truncation_is_detected() {
  const std::vector<std::byte> frame = make_frame(42, sample_postings());
  for (std::size_t len = 0; len < frame.size(); ++len) {
    FrameView view;
    const ParseError e = wire::parse_frame(std::span<const std::byte>(frame.data(), len), view);
    CHECK(e == ParseError::Truncated);
  }
}

void every_single_bit_flip_is_detected() {
  const std::vector<std::byte> frame = make_frame(42, sample_postings());
  for (std::size_t byte = 0; byte < frame.size(); ++byte) {
    for (int bit = 0; bit < 8; ++bit) {
      std::vector<std::byte> bad = frame;
      bad[byte] ^= static_cast<std::byte>(1U << bit);
      FrameView view;
      const ParseError e = wire::parse_frame(bad, view);
      CHECK_MSG(e != ParseError::Ok, "a flipped bit went undetected");
    }
  }
}

void structural_errors_behind_a_valid_checksum() {
  const std::vector<std::byte> good = make_frame(42, sample_postings());
  FrameView view;

  std::vector<std::byte> f = good;
  f[wire::kHeaderSize + 24] = std::byte{2};  // side
  refresh_crc(f);
  CHECK(wire::parse_frame(f, view) == ParseError::BadSide);

  f = good;
  f[wire::kHeaderSize + wire::kPostingSize + 30] = std::byte{1};  // reserved
  refresh_crc(f);
  CHECK(wire::parse_frame(f, view) == ParseError::BadReserved);

  f = good;
  wire::detail::store_u32(f.data(), 0x12345678U);
  CHECK(wire::parse_frame(f, view) == ParseError::BadMagic);

  f = good;
  wire::detail::store_u16(f.data() + 4, 2);
  CHECK(wire::parse_frame(f, view) == ParseError::BadVersion);

  f = good;
  wire::detail::store_u16(f.data() + 6, 1);
  CHECK(wire::parse_frame(f, view) == ParseError::BadFlags);

  // A huge posting count must be rejected without overflow or over-read.
  f = good;
  wire::detail::store_u32(f.data() + 16, 0xFFFFFFFFU);
  CHECK(wire::parse_frame(f, view) == ParseError::TooManyPostings);
  wire::detail::store_u32(f.data() + 16, wire::kMaxPostings + 1);
  CHECK(wire::parse_frame(f, view) == ParseError::TooManyPostings);
  wire::detail::store_u32(f.data() + 16, wire::kMaxPostings);  // legal count, short buffer
  CHECK(wire::parse_frame(f, view) == ParseError::Truncated);
}

void encode_limits() {
  std::vector<Posting> many(wire::kMaxPostings + 1);
  std::vector<std::byte> big(wire::frame_size(wire::kMaxPostings + 1));
  CHECK(wire::encode_frame(0, many, big) == 0);
  std::vector<std::byte> small(10);
  CHECK(wire::encode_frame(0, sample_postings(), small) == 0);
  many.resize(wire::kMaxPostings);
  CHECK(wire::encode_frame(0, many, big) == wire::frame_size(wire::kMaxPostings));
}

RawPosting dr(std::uint64_t a, i128 n) { return {a, Side::Debit, RawAmount::of(n)}; }
RawPosting cr(std::uint64_t a, i128 n) { return {a, Side::Credit, RawAmount::of(n)}; }

TxStatus run(const std::vector<RawPosting>& p) { return validate(std::span<const RawPosting>(p)); }

void validation_matches_the_spec() {
  CHECK(run({}) == TxStatus::TooFewPostings);
  CHECK(run({dr(1, 5)}) == TxStatus::TooFewPostings);
  CHECK(run({dr(1, 0), cr(2, 0)}) == TxStatus::NonPositiveAmount);
  CHECK(run({dr(1, -5), cr(2, -5)}) == TxStatus::NonPositiveAmount);
  CHECK(run({dr(1, 10), cr(2, 9)}) == TxStatus::Unbalanced);
  CHECK(run({dr(1, 10), dr(2, 10)}) == TxStatus::Unbalanced);
  CHECK(run({dr(1, kI128Max), cr(2, kI128Max)}) == TxStatus::Ok);
  CHECK(run({dr(1, 10), cr(1, 4), cr(2, 6)}) == TxStatus::Ok);

  const RawPosting above{1, Side::Debit, {RawAmount::Kind::Above, 0}};
  const RawPosting below{1, Side::Debit, {RawAmount::Kind::Below, 0}};
  CHECK(run({above, cr(2, 1)}) == TxStatus::AmountOutOfRange);
  CHECK(run({below, cr(2, 1)}) == TxStatus::NonPositiveAmount);
  // Precedence: a non-positive amount anywhere beats an out-of-range one.
  CHECK(run({above, dr(3, 0), cr(2, 1)}) == TxStatus::NonPositiveAmount);

  // Wide sums: six near-max postings must not overflow the balance check.
  CHECK(run({dr(1, kI128Max), dr(2, kI128Max), dr(3, kI128Max), cr(4, kI128Max), cr(5, kI128Max),
             cr(6, kI128Max)}) == TxStatus::Ok);
  CHECK(run({dr(1, kI128Max), dr(2, kI128Max), dr(3, kI128Max), cr(4, kI128Max), cr(5, kI128Max),
             cr(6, kI128Max - 1)}) == TxStatus::Unbalanced);
}

void frame_validation_matches_slice_validation() {
  const std::vector<Posting> balanced = {{1, 10, Side::Debit}, {2, 4, Side::Credit}, {3, 6, Side::Credit}};
  const std::vector<std::byte> a = make_frame(1, balanced);
  FrameView view;
  CHECK(wire::parse_frame(a, view) == ParseError::Ok);
  CHECK(validate_frame(view) == TxStatus::Ok);

  const std::vector<Posting> unbalanced = {{1, 10, Side::Debit}, {2, 4, Side::Credit}};
  const std::vector<std::byte> b = make_frame(1, unbalanced);
  CHECK(wire::parse_frame(b, view) == ParseError::Ok);
  CHECK(validate_frame(view) == TxStatus::Unbalanced);

  const std::vector<Posting> single = {{1, 10, Side::Debit}};
  const std::vector<std::byte> c = make_frame(1, single);
  CHECK(wire::parse_frame(c, view) == ParseError::Ok);
  CHECK(validate_frame(view) == TxStatus::TooFewPostings);
}

void decimal_parsing() {
  const auto v = [](std::string_view s) { return parse_decimal(s); };
  CHECK(v("42") && v("42")->kind == RawAmount::Kind::Value && v("42")->value == 42);
  CHECK(v("-7") && v("-7")->value == -7);
  CHECK(v("170141183460469231731687303715884105727")->value == kI128Max);
  CHECK(v("170141183460469231731687303715884105728")->kind == RawAmount::Kind::Above);
  CHECK(v("-170141183460469231731687303715884105728")->kind == RawAmount::Kind::Value);
  CHECK(v("-170141183460469231731687303715884105728")->value == kI128Min);
  CHECK(v("-170141183460469231731687303715884105729")->kind == RawAmount::Kind::Below);
  CHECK(v("99999999999999999999999999999999999999999999999999")->kind == RawAmount::Kind::Above);
  CHECK(v("-99999999999999999999999999999999999999999999999999")->kind == RawAmount::Kind::Below);
  CHECK(!v(""));
  CHECK(!v("-"));
  CHECK(!v("+1"));
  CHECK(!v("1.5"));
  CHECK(!v("12a"));
  CHECK(to_string(kI128Max) == "170141183460469231731687303715884105727");
  CHECK(to_string(kI128Min) == "-170141183460469231731687303715884105728");
  CHECK(to_string(0) == "0");
  CHECK(to_string(-42) == "-42");
}

}  // namespace

int main() {
  crc_known_values();
  roundtrip();
  misaligned_buffer_and_trailing_bytes();
  every_truncation_is_detected();
  every_single_bit_flip_is_detected();
  structural_errors_behind_a_valid_checksum();
  encode_limits();
  validation_matches_the_spec();
  frame_validation_matches_slice_validation();
  decimal_parsing();
  std::puts("test_wire: ok");
  return 0;
}
