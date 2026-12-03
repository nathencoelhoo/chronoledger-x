#include <atomic>
#include <cstdint>
#include <cstdio>
#include <thread>
#include <vector>

#include "check.hpp"
#include "chronoledger/ring.hpp"

using chronoledger::MpmcRing;
using chronoledger::SpscRing;

namespace {

void spsc_basic() {
  SpscRing<std::uint64_t> ring(8);
  CHECK(ring.capacity() == 8);
  std::uint64_t out = 0;
  CHECK(!ring.try_pop(out));
  for (std::uint64_t i = 0; i < 8; ++i) {
    CHECK(ring.try_push(i));
  }
  CHECK(!ring.try_push(99));  // full
  CHECK(ring.size_approx() == 8);
  for (std::uint64_t i = 0; i < 8; ++i) {
    CHECK(ring.try_pop(out));
    CHECK(out == i);
  }
  CHECK(!ring.try_pop(out));
  // Wrap the indices many times.
  for (std::uint64_t round = 0; round < 1000; ++round) {
    for (std::uint64_t i = 0; i < 5; ++i) {
      CHECK(ring.try_push(round * 5 + i));
    }
    for (std::uint64_t i = 0; i < 5; ++i) {
      CHECK(ring.try_pop(out));
      CHECK(out == round * 5 + i);
    }
  }
  CHECK(ring.size_approx() == 0);

  bool threw = false;
  try {
    SpscRing<std::uint64_t> bad(6);
  } catch (const std::invalid_argument&) {
    threw = true;
  }
  CHECK(threw);
}

void spsc_threads() {
  constexpr std::uint64_t kItems = 500000;
  SpscRing<std::uint64_t> ring(1024);
  std::uint64_t consumed_sum = 0;

  std::thread consumer([&] {
    std::uint64_t expected = 0;
    std::uint64_t value = 0;
    while (expected < kItems) {
      if (ring.try_pop(value)) {
        CHECK(value == expected);  // strict FIFO
        consumed_sum += value;
        ++expected;
      }
    }
  });
  std::thread producer([&] {
    for (std::uint64_t i = 0; i < kItems;) {
      if (ring.try_push(i)) {
        ++i;
      }
    }
  });
  producer.join();
  consumer.join();
  CHECK(consumed_sum == kItems * (kItems - 1) / 2);
  CHECK(ring.size_approx() == 0);
}

void mpmc_basic() {
  MpmcRing<std::uint32_t> ring(4);
  std::uint32_t out = 0;
  CHECK(!ring.try_pop(out));
  for (std::uint32_t i = 0; i < 4; ++i) {
    CHECK(ring.try_push(i));
  }
  CHECK(!ring.try_push(7));
  for (std::uint32_t i = 0; i < 4; ++i) {
    CHECK(ring.try_pop(out));
    CHECK(out == i);
  }
  CHECK(!ring.try_pop(out));
  for (std::uint32_t round = 0; round < 1000; ++round) {
    CHECK(ring.try_push(round));
    CHECK(ring.try_pop(out));
    CHECK(out == round);
  }
}

void mpmc_threads() {
  constexpr std::uint64_t kProducers = 4;
  constexpr std::uint64_t kConsumers = 4;
  constexpr std::uint64_t kPerProducer = 50000;
  constexpr std::uint64_t kTotal = kProducers * kPerProducer;

  MpmcRing<std::uint64_t> ring(256);
  std::atomic<std::uint64_t> consumed{0};
  std::vector<std::vector<std::uint64_t>> received(kConsumers);

  std::vector<std::thread> threads;
  for (std::uint64_t c = 0; c < kConsumers; ++c) {
    threads.emplace_back([&, c] {
      std::uint64_t value = 0;
      while (consumed.load(std::memory_order_relaxed) < kTotal) {
        if (ring.try_pop(value)) {
          received[c].push_back(value);
          consumed.fetch_add(1, std::memory_order_relaxed);
        }
      }
    });
  }
  for (std::uint64_t p = 0; p < kProducers; ++p) {
    threads.emplace_back([&, p] {
      for (std::uint64_t i = 0; i < kPerProducer;) {
        if (ring.try_push((p << 32) | i)) {
          ++i;
        }
      }
    });
  }
  for (auto& t : threads) {
    t.join();
  }

  // Every item delivered exactly once.
  std::vector<std::uint8_t> seen(kTotal, 0);
  std::uint64_t count = 0;
  for (const auto& per_consumer : received) {
    std::vector<std::int64_t> last(kProducers, -1);
    for (const std::uint64_t v : per_consumer) {
      const std::uint64_t p = v >> 32;
      const std::uint64_t i = v & 0xFFFFFFFFULL;
      CHECK(p < kProducers && i < kPerProducer);
      CHECK(seen[p * kPerProducer + i] == 0);
      seen[p * kPerProducer + i] = 1;
      // One consumer sees each producer's items in that producer's order.
      CHECK(static_cast<std::int64_t>(i) > last[p]);
      last[p] = static_cast<std::int64_t>(i);
      ++count;
    }
  }
  CHECK(count == kTotal);
}

}  // namespace

int main() {
  spsc_basic();
  spsc_threads();
  mpmc_basic();
  mpmc_threads();
  std::puts("test_ring: ok");
  return 0;
}
