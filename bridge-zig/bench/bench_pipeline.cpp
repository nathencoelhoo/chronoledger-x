// End-to-end throughput of the real path: C++ frames -> (optional ingestion
// ring) -> Zig staging arena -> Rust ledger. Informational: nothing asserts on
// speed, but every run checks that all frames were committed.
//
//   BENCH,pipeline,<name>,<ops>,<total_ns>,<ns_per_op>,<ops_per_sec>
//
// "raw_*" feeds the bridge directly from one thread. "ring_*" adds the C++
// ingestion layer: a producer thread parses, checksums and validates every
// frame and publishes tickets through the lock-free ring to the consuming
// thread; it needs two CPUs and is skipped (with a NOTE) on one.
#include <sched.h>

#include <atomic>
#include <chrono>
#include <cstdint>
#include <cstdio>
#include <cstdlib>
#include <thread>
#include <vector>

#include "chronoledger/ingest.hpp"

extern "C" {
using ClbCommitFn = std::int32_t (*)(void* ctx, const std::uint8_t* frame, std::size_t len,
                                     std::uint64_t tx_time);
struct ClbStats {
  std::uint64_t submitted;
  std::uint64_t committed;
  std::uint64_t rejected;
  std::uint64_t arena_full;
  std::uint64_t flushes;
  std::uint32_t staged_frames;
  std::int32_t last_status;
  std::uint64_t staged_bytes;
};
void* clb_bridge_init(void* mem, std::size_t mem_len, ClbCommitFn commit_fn, void* commit_ctx);
std::int32_t clb_bridge_submit(void* handle, const std::uint8_t* frame, std::size_t len,
                               std::uint64_t tx_time);
std::int32_t clb_bridge_flush(void* handle, std::int32_t* results, std::size_t results_cap);
std::int32_t clb_bridge_stats(void* handle, ClbStats* out);
void* clb_ledger_new(void);
void clb_ledger_free(void* ledger);
std::int32_t clb_ledger_commit_frame(void* ledger, const std::uint8_t* frame, std::size_t len,
                                     std::uint64_t tx_time);
std::uint64_t clb_ledger_len(const void* ledger);
}

static_assert(sizeof(ClbStats) == 56, "ClbStats must mirror bridge.zig Stats");

using namespace chronoledger;

namespace {

constexpr std::size_t kFrames = 200000;
constexpr std::size_t kBlockBytes = 1U << 20;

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
  std::printf("BENCH,pipeline,%s,%llu,%llu,%llu,%llu\n", name, static_cast<unsigned long long>(ops),
              static_cast<unsigned long long>(ns), static_cast<unsigned long long>(per_op),
              static_cast<unsigned long long>(rate));
  std::fflush(stdout);
}

int cpu_count() {
  cpu_set_t set;
  CPU_ZERO(&set);
  return sched_getaffinity(0, sizeof set, &set) == 0 ? CPU_COUNT(&set) : 1;
}

struct Block {
  void* p;
  explicit Block(std::size_t bytes) : p(std::aligned_alloc(64, bytes)) {
    require(p != nullptr, "aligned_alloc");
  }
  ~Block() { std::free(p); }
  Block(const Block&) = delete;
  Block& operator=(const Block&) = delete;
};

struct Stream {
  std::vector<std::byte> bytes;
  std::size_t frame_bytes = 0;
};

// kFrames identical-shape, always valid two-leg transactions over 2000 accounts.
Stream build_stream() {
  Stream s;
  s.frame_bytes = wire::frame_size(2);
  s.bytes.resize(kFrames * s.frame_bytes);
  for (std::size_t i = 0; i < kFrames; ++i) {
    const auto amount = static_cast<i128>(1 + i % 100);
    const wire::Posting postings[2] = {{1 + i % 1000, amount, Side::Debit},
                                       {1001 + (i * 7) % 1000, amount, Side::Credit}};
    require(wire::encode_frame(i % 500, postings,
                               std::span<std::byte>(s.bytes).subspan(i * s.frame_bytes, s.frame_bytes)) ==
                s.frame_bytes,
            "encode");
  }
  return s;
}

// Common back end: stage frames, flush every `batch`, check everything committed.
struct Backend {
  void* ledger;
  Block block;
  void* bridge;
  std::size_t batch;
  std::size_t pending = 0;

  explicit Backend(std::size_t batch_size)
      : ledger(clb_ledger_new()), block(kBlockBytes), bridge(nullptr), batch(batch_size) {
    bridge = clb_bridge_init(block.p, kBlockBytes, &clb_ledger_commit_frame, ledger);
    require(bridge != nullptr, "bridge init");
  }
  ~Backend() { clb_ledger_free(ledger); }

  void flush() {
    if (pending != 0) {
      require(clb_bridge_flush(bridge, nullptr, 0) == static_cast<std::int32_t>(pending), "flush count");
      pending = 0;
    }
  }

  void submit(const std::byte* frame, std::size_t len, std::uint64_t tx_time) {
    const auto* bytes = reinterpret_cast<const std::uint8_t*>(frame);
    std::int32_t rc = clb_bridge_submit(bridge, bytes, len, tx_time);
    if (rc == 1) {
      flush();
      rc = clb_bridge_submit(bridge, bytes, len, tx_time);
    }
    require(rc == 0, "submit");
    if (++pending >= batch) {
      flush();
    }
  }

  void finish() {
    flush();
    ClbStats stats{};
    require(clb_bridge_stats(bridge, &stats) == 0, "stats");
    require(stats.committed == kFrames && stats.rejected == 0, "every frame must commit");
    require(clb_ledger_len(ledger) == kFrames, "ledger length");
  }
};

void bench_raw(const Stream& s, std::size_t batch, const char* name) {
  Backend backend(batch);
  const std::uint64_t start = now_ns();
  for (std::size_t i = 0; i < kFrames; ++i) {
    backend.submit(s.bytes.data() + i * s.frame_bytes, s.frame_bytes, i + 1);
  }
  backend.finish();
  report(name, kFrames, now_ns() - start);
}

void bench_ring(const Stream& s, std::size_t batch, const char* name) {
  Backend backend(batch);
  SpscRing<Ticket> ring(4096);
  std::atomic<bool> done{false};
  IngestStats ingest;
  const std::uint64_t start = now_ns();
  std::thread producer([&] {
    ingest = ingest_stream(s.bytes, ring);
    done.store(true, std::memory_order_release);
  });
  std::uint64_t tx_time = 0;
  Ticket t;
  auto take = [&](const Ticket& ticket) {
    backend.submit(s.bytes.data() + ticket.offset, ticket.length, ++tx_time);
  };
  for (;;) {
    if (ring.try_pop(t)) {
      take(t);
    } else if (done.load(std::memory_order_acquire)) {
      while (ring.try_pop(t)) {
        take(t);
      }
      break;
    }
  }
  producer.join();
  backend.finish();
  require(ingest.accepted == kFrames, "ingest accepted");
  report(name, kFrames, now_ns() - start);
}

}  // namespace

int main() {
  const int cpus = cpu_count();
  std::printf("NOTE,pipeline,cpus_available=%d\n", cpus);

  const std::uint64_t t0 = now_ns();
  const Stream stream = build_stream();
  report("encode_frames_in_cpp", kFrames, now_ns() - t0);

  bench_raw(stream, 64, "raw_cpp_zig_rust_batch64");
  bench_raw(stream, 1024, "raw_cpp_zig_rust_batch1024");
  if (cpus > 1) {
    bench_ring(stream, 64, "ring_cpp_zig_rust_batch64");
    bench_ring(stream, 1024, "ring_cpp_zig_rust_batch1024");
  } else {
    std::printf("NOTE,pipeline,ring benchmarks skipped: they need at least two CPUs\n");
  }
  return 0;
}
