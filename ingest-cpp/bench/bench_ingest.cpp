// Micro-benchmarks. Informational only: CI does not assert on timings.
// All arithmetic is integral (nanosecond ticks), no floating point.
#include <chrono>
#include <cstdint>
#include <cstdio>
#include <thread>
#include <vector>

#include "chronoledger/ingest.hpp"

using namespace chronoledger;
using Clock = std::chrono::steady_clock;

namespace {

std::uint64_t elapsed_ns(Clock::time_point start) {
  return static_cast<std::uint64_t>(
      std::chrono::duration_cast<std::chrono::nanoseconds>(Clock::now() - start).count());
}

void report(const char* name, std::uint64_t ops, std::uint64_t ns) {
  const std::uint64_t per_op_ns = ns / ops;
  const std::uint64_t ops_per_sec = ns == 0 ? 0 : static_cast<std::uint64_t>((static_cast<u128>(ops) * 1000000000ULL) / ns);
  std::printf("%-34s %10llu ops  %6llu ns/op  %12llu ops/s\n", name,
              static_cast<unsigned long long>(ops), static_cast<unsigned long long>(per_op_ns),
              static_cast<unsigned long long>(ops_per_sec));
}

void bench_spsc() {
  constexpr std::uint64_t kItems = 5000000;
  SpscRing<std::uint64_t> ring(4096);
  const auto start = Clock::now();
  std::thread consumer([&] {
    std::uint64_t v = 0;
    for (std::uint64_t got = 0; got < kItems;) {
      if (ring.try_pop(v)) {
        ++got;
      }
    }
  });
  for (std::uint64_t i = 0; i < kItems;) {
    if (ring.try_push(i)) {
      ++i;
    }
  }
  consumer.join();
  report("SPSC ring (2 threads)", kItems, elapsed_ns(start));
}

void bench_parse_validate() {
  constexpr std::uint64_t kIters = 5000000;
  const std::vector<wire::Posting> postings = {{1, 1000, Side::Debit},
                                               {2, 400, Side::Credit},
                                               {3, 600, Side::Credit}};
  std::vector<std::byte> frame(wire::frame_size(3));
  wire::encode_frame(1, postings, frame);

  volatile std::uint64_t sink = 0;
  const auto start = Clock::now();
  for (std::uint64_t i = 0; i < kIters; ++i) {
    wire::FrameView view;
    if (wire::parse_frame(frame, view) == wire::ParseError::Ok && validate_frame(view) == TxStatus::Ok) {
      sink = sink + view.valid_time();
    }
  }
  report("parse + validate (3 postings)", kIters, elapsed_ns(start));
}

}  // namespace

int main() {
  bench_spsc();
  bench_parse_validate();
  return 0;
}
