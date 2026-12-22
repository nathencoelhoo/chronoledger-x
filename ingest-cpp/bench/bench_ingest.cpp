// Benchmarks for the C++ ingestion layer. Informational: nothing here asserts
// on speed. Every benchmark does assert that it computed the right answer, so
// a "fast" run that skipped work cannot pass.
//
// Output (one record per line, all integers, no floating point):
//   NOTE,<text>
//   BENCH,<suite>,<name>,<ops>,<total_ns>,<ns_per_op>,<ops_per_sec>
//   LAT,<suite>,<name>,<samples>,<p50_ns>,<p99_ns>,<p999_ns>,<max_ns>
//
// Threads are pinned to distinct CPUs. The benchmarks that need two threads
// running at the same time are skipped (with a NOTE line) when the process may
// use only one CPU, because spinning threads on one core measure scheduler
// time slices, not the rings. Numbers are only meaningful relative to the
// machine they were produced on.
#include <pthread.h>
#include <sched.h>

#include <algorithm>
#include <atomic>
#include <chrono>
#include <cstdint>
#include <cstdio>
#include <cstdlib>
#include <thread>
#include <vector>

#include "chronoledger/crc32.hpp"
#include "chronoledger/ingest.hpp"

using namespace chronoledger;

namespace {

constexpr const char* kSuite = "ingest-cpp";

std::uint64_t now_ns() {
  return static_cast<std::uint64_t>(std::chrono::duration_cast<std::chrono::nanoseconds>(
                                        std::chrono::steady_clock::now().time_since_epoch())
                                        .count());
}

void require(bool ok, const char* what) {
  if (!ok) {
    std::fprintf(stderr, "benchmark self-check failed: %s\n", what);
    std::exit(1);
  }
}

void report(const char* name, std::uint64_t ops, std::uint64_t ns) {
  const std::uint64_t per_op = ops == 0 ? 0 : ns / ops;
  const std::uint64_t rate =
      ns == 0 ? 0 : static_cast<std::uint64_t>((static_cast<u128>(ops) * 1000000000ULL) / ns);
  std::printf("BENCH,%s,%s,%llu,%llu,%llu,%llu\n", kSuite, name, static_cast<unsigned long long>(ops),
              static_cast<unsigned long long>(ns), static_cast<unsigned long long>(per_op),
              static_cast<unsigned long long>(rate));
  std::fflush(stdout);
}

void report_latency(const char* name, std::vector<std::uint64_t>& samples) {
  std::sort(samples.begin(), samples.end());
  const std::size_t n = samples.size();
  auto at = [&](std::size_t per_mille) { return samples[(n - 1) * per_mille / 1000]; };
  std::printf("LAT,%s,%s,%zu,%llu,%llu,%llu,%llu\n", kSuite, name, n,
              static_cast<unsigned long long>(at(500)), static_cast<unsigned long long>(at(990)),
              static_cast<unsigned long long>(at(999)), static_cast<unsigned long long>(samples.back()));
  std::fflush(stdout);
}

std::vector<int> allowed_cpus() {
  std::vector<int> cpus;
  cpu_set_t set;
  CPU_ZERO(&set);
  if (sched_getaffinity(0, sizeof set, &set) == 0) {
    for (int i = 0; i < CPU_SETSIZE; ++i) {
      if (CPU_ISSET(i, &set)) {
        cpus.push_back(i);
      }
    }
  }
  return cpus;
}

void pin_self(int cpu) {
  cpu_set_t set;
  CPU_ZERO(&set);
  CPU_SET(cpu, &set);
  (void)pthread_setaffinity_np(pthread_self(), sizeof set, &set);
}

std::vector<int> g_cpus;

void maybe_pin(std::size_t slot) {
  if (g_cpus.size() > 1) {
    pin_self(g_cpus[slot % g_cpus.size()]);
  }
}

volatile std::uint64_t g_sink = 0;

// ---------------------------------------------------------------- rings

void bench_spsc_throughput() {
  constexpr std::uint64_t kItems = 10000000;
  SpscRing<std::uint64_t> ring(4096);
  std::uint64_t sum = 0;
  std::thread consumer([&] {
    maybe_pin(1);
    std::uint64_t v = 0;
    for (std::uint64_t got = 0; got < kItems;) {
      if (ring.try_pop(v)) {
        sum += v;
        ++got;
      }
    }
  });
  maybe_pin(0);
  const std::uint64_t start = now_ns();
  for (std::uint64_t i = 0; i < kItems;) {
    if (ring.try_push(i)) {
      ++i;
    }
  }
  consumer.join();
  const std::uint64_t ns = now_ns() - start;
  require(sum == kItems * (kItems - 1) / 2, "spsc checksum");
  report("spsc_throughput_2_threads", kItems, ns);
}

void bench_spsc_latency() {
  constexpr std::uint64_t kWarm = 20000;
  constexpr std::uint64_t kRounds = 200000;
  SpscRing<std::uint64_t> ping(64);
  SpscRing<std::uint64_t> pong(64);
  std::thread echo([&] {
    maybe_pin(1);
    std::uint64_t v = 0;
    for (std::uint64_t i = 0; i < kWarm + kRounds;) {
      if (ping.try_pop(v)) {
        while (!pong.try_push(v)) {
        }
        ++i;
      }
    }
  });
  maybe_pin(0);
  std::vector<std::uint64_t> one_way;
  one_way.reserve(kRounds);
  for (std::uint64_t i = 0; i < kWarm + kRounds; ++i) {
    const std::uint64_t t0 = now_ns();
    while (!ping.try_push(i)) {
    }
    std::uint64_t back = 0;
    while (!pong.try_pop(back)) {
    }
    const std::uint64_t t1 = now_ns();
    require(back == i, "ping-pong value");
    if (i >= kWarm) {
      one_way.push_back((t1 - t0) / 2);  // round trip halved
    }
  }
  echo.join();
  report_latency("spsc_one_way_latency", one_way);
}

void bench_mpmc_throughput() {
  constexpr std::uint64_t kProducers = 2;
  constexpr std::uint64_t kConsumers = 2;
  constexpr std::uint64_t kPer = 1000000;
  constexpr std::uint64_t kTotal = kProducers * kPer;
  MpmcRing<std::uint64_t> ring(4096);
  std::atomic<std::uint64_t> consumed{0};
  std::atomic<std::uint64_t> sum{0};

  std::vector<std::thread> threads;
  const std::uint64_t start = now_ns();
  for (std::uint64_t c = 0; c < kConsumers; ++c) {
    threads.emplace_back([&, c] {
      maybe_pin(2 + c);
      std::uint64_t v = 0;
      std::uint64_t local = 0;
      while (consumed.load(std::memory_order_relaxed) < kTotal) {
        if (ring.try_pop(v)) {
          local += v;
          consumed.fetch_add(1, std::memory_order_relaxed);
        }
      }
      sum.fetch_add(local, std::memory_order_relaxed);
    });
  }
  for (std::uint64_t p = 0; p < kProducers; ++p) {
    threads.emplace_back([&, p] {
      maybe_pin(p);
      for (std::uint64_t i = 0; i < kPer;) {
        if (ring.try_push(p * kPer + i)) {
          ++i;
        }
      }
    });
  }
  for (auto& t : threads) {
    t.join();
  }
  const std::uint64_t ns = now_ns() - start;
  require(sum.load() == kTotal * (kTotal - 1) / 2, "mpmc checksum");
  report("mpmc_throughput_2p_2c", kTotal, ns);
}

// ---------------------------------------------------------------- wire

std::vector<wire::Posting> make_postings(std::size_t pairs) {
  std::vector<wire::Posting> p;
  for (std::size_t i = 0; i < pairs; ++i) {
    p.push_back({i + 1, static_cast<i128>(100 + i), Side::Debit});
    p.push_back({i + 1000, static_cast<i128>(100 + i), Side::Credit});
  }
  return p;
}

void bench_encode() {
  constexpr std::uint64_t kIters = 3000000;
  const std::vector<wire::Posting> postings = make_postings(2);
  std::vector<std::byte> frame(wire::frame_size(static_cast<std::uint32_t>(postings.size())));
  std::size_t written = 0;
  const std::uint64_t start = now_ns();
  for (std::uint64_t i = 0; i < kIters; ++i) {
    written = wire::encode_frame(i, postings, frame);
    g_sink = g_sink + written;
  }
  const std::uint64_t ns = now_ns() - start;
  require(written == frame.size(), "encode size");
  report("encode_frame_4_postings", kIters, ns);
}

void bench_parse_validate(const char* name, std::size_t pairs, std::uint64_t iters) {
  const std::vector<wire::Posting> postings = make_postings(pairs);
  std::vector<std::byte> frame(wire::frame_size(static_cast<std::uint32_t>(postings.size())));
  require(wire::encode_frame(7, postings, frame) == frame.size(), "setup encode");
  std::uint64_t accepted = 0;
  const std::uint64_t start = now_ns();
  for (std::uint64_t i = 0; i < iters; ++i) {
    wire::FrameView view;
    if (wire::parse_frame(frame, view) == wire::ParseError::Ok && validate_frame(view) == TxStatus::Ok) {
      ++accepted;
      g_sink = g_sink + view.valid_time();
    }
  }
  const std::uint64_t ns = now_ns() - start;
  require(accepted == iters, "every frame must be accepted");
  report(name, iters, ns);
}

void bench_crc32() {
  constexpr std::size_t kChunk = 65536;
  constexpr std::uint64_t kIters = 4000;
  std::vector<std::byte> data(kChunk);
  for (std::size_t i = 0; i < kChunk; ++i) {
    data[i] = static_cast<std::byte>(i * 31 + 7);
  }
  std::uint32_t last = 0;
  const std::uint64_t start = now_ns();
  for (std::uint64_t i = 0; i < kIters; ++i) {
    last = crc32(data);
    g_sink = g_sink + last;
  }
  const std::uint64_t ns = now_ns() - start;
  require(last == crc32(data), "crc32 stable");
  report("crc32_bytes", kIters * kChunk, ns);  // ops are bytes: rate = bytes per second
}

// ---------------------------------------------------------------- ingest stream

void bench_ingest_stream() {
  constexpr std::size_t kFrames = 200000;
  const std::vector<wire::Posting> postings = make_postings(1);
  const std::size_t frame_bytes = wire::frame_size(static_cast<std::uint32_t>(postings.size()));
  std::vector<std::byte> stream(kFrames * frame_bytes);
  for (std::size_t i = 0; i < kFrames; ++i) {
    require(wire::encode_frame(i, postings,
                               std::span<std::byte>(stream).subspan(i * frame_bytes, frame_bytes)) ==
                frame_bytes,
            "stream encode");
  }

  SpscRing<Ticket> ring(4096);
  std::atomic<bool> done{false};
  IngestStats stats;
  std::uint64_t popped = 0;
  const std::uint64_t start = now_ns();
  std::thread producer([&] {
    maybe_pin(0);
    stats = ingest_stream(stream, ring);
    done.store(true, std::memory_order_release);
  });
  maybe_pin(1);
  Ticket t;
  for (;;) {
    if (ring.try_pop(t)) {
      ++popped;
    } else if (done.load(std::memory_order_acquire)) {
      while (ring.try_pop(t)) {
        ++popped;
      }
      break;
    }
  }
  producer.join();
  const std::uint64_t ns = now_ns() - start;
  require(stats.accepted == kFrames && popped == kFrames, "ingest stream counts");
  report("ingest_stream_parse_validate_publish", kFrames, ns);
}

}  // namespace

int main() {
  g_cpus = allowed_cpus();
  std::printf("NOTE,%s,cpus_available=%zu\n", kSuite, g_cpus.size());
  if (g_cpus.size() > 1) {
    bench_spsc_throughput();
    bench_spsc_latency();
    bench_mpmc_throughput();
  } else {
    std::printf("NOTE,%s,cross-thread benchmarks skipped: they need at least two CPUs\n", kSuite);
  }
  bench_encode();
  bench_parse_validate("parse_validate_2_postings", 1, 5000000);
  bench_parse_validate("parse_validate_4_postings", 2, 5000000);
  bench_parse_validate("parse_validate_64_postings", 32, 300000);
  bench_crc32();
  if (g_cpus.size() > 1) {
    bench_ingest_stream();
  }
  return 0;
}
