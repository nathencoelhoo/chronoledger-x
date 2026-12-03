// Lock-free bounded ring buffers.
//
//  * SpscRing: single-producer / single-consumer. Producer and consumer
//    indices live on separate cache lines and each side keeps a private cached
//    copy of the other's index, so the steady state touches no shared line.
//  * MpmcRing: multi-producer / multi-consumer bounded queue (Vyukov). Each
//    cell carries a sequence number; cells are cache-line aligned.
//
// Both require trivially copyable elements, never allocate after
// construction, and never block: try_push/try_pop return false when full or
// empty.
#pragma once

#include <atomic>
#include <cstddef>
#include <memory>
#include <stdexcept>
#include <type_traits>

#include "chronoledger/common.hpp"

namespace chronoledger {

namespace detail {

constexpr bool is_power_of_two(std::size_t n) noexcept { return n >= 2 && (n & (n - 1)) == 0; }

inline void cpu_relax() noexcept {
#if defined(__x86_64__) || defined(__i386__)
  __builtin_ia32_pause();
#elif defined(__aarch64__)
  __asm__ __volatile__("yield");
#else
  // No portable hint; the caller's loop re-checks immediately.
#endif
}

}  // namespace detail

template <class T>
class SpscRing {
  static_assert(std::is_trivially_copyable_v<T>, "SpscRing requires trivially copyable T");
  static_assert(std::is_default_constructible_v<T>, "SpscRing requires default constructible T");

 public:
  explicit SpscRing(std::size_t capacity)
      : mask_(capacity - 1), buf_(std::make_unique<T[]>(capacity)) {
    if (!detail::is_power_of_two(capacity)) {
      throw std::invalid_argument("SpscRing capacity must be a power of two >= 2");
    }
  }

  SpscRing(const SpscRing&) = delete;
  SpscRing& operator=(const SpscRing&) = delete;

  std::size_t capacity() const noexcept { return mask_ + 1; }

  // Producer thread only.
  bool try_push(const T& value) noexcept {
    const std::size_t tail = tail_.load(std::memory_order_relaxed);
    if (tail - cached_head_ > mask_) {
      cached_head_ = head_.load(std::memory_order_acquire);
      if (tail - cached_head_ > mask_) {
        return false;
      }
    }
    buf_[tail & mask_] = value;
    tail_.store(tail + 1, std::memory_order_release);
    return true;
  }

  // Consumer thread only.
  bool try_pop(T& out) noexcept {
    const std::size_t head = head_.load(std::memory_order_relaxed);
    if (head == cached_tail_) {
      cached_tail_ = tail_.load(std::memory_order_acquire);
      if (head == cached_tail_) {
        return false;
      }
    }
    out = buf_[head & mask_];
    head_.store(head + 1, std::memory_order_release);
    return true;
  }

  // Any thread; a snapshot that may be stale by the time it is used.
  std::size_t size_approx() const noexcept {
    const std::size_t head = head_.load(std::memory_order_acquire);
    const std::size_t tail = tail_.load(std::memory_order_acquire);
    return tail - head;
  }

 private:
  // Read-only after construction.
  const std::size_t mask_;
  std::unique_ptr<T[]> buf_;

  // Consumer-written line.
  alignas(kCacheLine) std::atomic<std::size_t> head_{0};
  // Consumer-private cache of tail_.
  alignas(kCacheLine) std::size_t cached_tail_{0};
  // Producer-written line.
  alignas(kCacheLine) std::atomic<std::size_t> tail_{0};
  // Producer-private cache of head_.
  alignas(kCacheLine) std::size_t cached_head_{0};
};

template <class T>
class MpmcRing {
  static_assert(std::is_trivially_copyable_v<T>, "MpmcRing requires trivially copyable T");
  static_assert(std::is_default_constructible_v<T>, "MpmcRing requires default constructible T");

 public:
  explicit MpmcRing(std::size_t capacity)
      : mask_(capacity - 1), cells_(std::make_unique<Cell[]>(capacity)) {
    if (!detail::is_power_of_two(capacity)) {
      throw std::invalid_argument("MpmcRing capacity must be a power of two >= 2");
    }
    for (std::size_t i = 0; i < capacity; ++i) {
      cells_[i].seq.store(i, std::memory_order_relaxed);
    }
  }

  MpmcRing(const MpmcRing&) = delete;
  MpmcRing& operator=(const MpmcRing&) = delete;

  std::size_t capacity() const noexcept { return mask_ + 1; }

  bool try_push(const T& value) noexcept {
    Cell* cell = nullptr;
    std::size_t pos = enqueue_pos_.load(std::memory_order_relaxed);
    for (;;) {
      cell = &cells_[pos & mask_];
      const std::size_t seq = cell->seq.load(std::memory_order_acquire);
      const auto dif = static_cast<std::ptrdiff_t>(seq - pos);
      if (dif == 0) {
        if (enqueue_pos_.compare_exchange_weak(pos, pos + 1, std::memory_order_relaxed)) {
          break;
        }
      } else if (dif < 0) {
        return false;  // full
      } else {
        pos = enqueue_pos_.load(std::memory_order_relaxed);
      }
    }
    cell->data = value;
    cell->seq.store(pos + 1, std::memory_order_release);
    return true;
  }

  bool try_pop(T& out) noexcept {
    Cell* cell = nullptr;
    std::size_t pos = dequeue_pos_.load(std::memory_order_relaxed);
    for (;;) {
      cell = &cells_[pos & mask_];
      const std::size_t seq = cell->seq.load(std::memory_order_acquire);
      const auto dif = static_cast<std::ptrdiff_t>(seq - (pos + 1));
      if (dif == 0) {
        if (dequeue_pos_.compare_exchange_weak(pos, pos + 1, std::memory_order_relaxed)) {
          break;
        }
      } else if (dif < 0) {
        return false;  // empty
      } else {
        pos = dequeue_pos_.load(std::memory_order_relaxed);
      }
    }
    out = cell->data;
    cell->seq.store(pos + mask_ + 1, std::memory_order_release);
    return true;
  }

 private:
  struct alignas(kCacheLine) Cell {
    std::atomic<std::size_t> seq;
    T data;
  };

  const std::size_t mask_;
  std::unique_ptr<Cell[]> cells_;
  alignas(kCacheLine) std::atomic<std::size_t> enqueue_pos_{0};
  alignas(kCacheLine) std::atomic<std::size_t> dequeue_pos_{0};
};

}  // namespace chronoledger
