#include <atomic>
#include <cstdint>
#include <cstdio>
#include <thread>
#include <vector>

#include "check.hpp"
#include "chronoledger/ingest.hpp"

using namespace chronoledger;
using wire::FrameView;
using wire::ParseError;
using wire::Posting;

namespace {

struct Built {
  std::vector<std::byte> bytes;
  std::vector<std::uint64_t> accepted_valid_times;  // expected ticket order
  std::vector<std::size_t> frame_offsets;
  std::uint64_t rejected = 0;
};

// Frame i: every 7th is unbalanced, every 11th has a single posting, the rest
// are valid. All are well framed.
Built build_stream(std::size_t frames) {
  Built out;
  for (std::size_t i = 0; i < frames; ++i) {
    std::vector<Posting> postings;
    const auto amount = static_cast<i128>(i + 1) * 1000;
    const bool single = (i % 11 == 0);
    const bool unbalanced = !single && (i % 7 == 0);
    postings.push_back({i % 50, amount, Side::Debit});
    if (!single) {
      postings.push_back({(i % 50) + 1, unbalanced ? amount - 1 : amount, Side::Credit});
    }
    const std::uint64_t valid_time = 1000 + i * 3;
    std::vector<std::byte> frame(wire::frame_size(static_cast<std::uint32_t>(postings.size())));
    CHECK(wire::encode_frame(valid_time, postings, frame) == frame.size());
    out.frame_offsets.push_back(out.bytes.size());
    out.bytes.insert(out.bytes.end(), frame.begin(), frame.end());
    if (single || unbalanced) {
      ++out.rejected;
    } else {
      out.accepted_valid_times.push_back(valid_time);
    }
  }
  return out;
}

void threaded_pipeline() {
  constexpr std::size_t kFrames = 20000;
  Built built = build_stream(kFrames);
  const std::size_t clean_end = built.bytes.size();

  // Append half of one more valid frame: an incomplete tail.
  std::vector<Posting> tail_postings = {{1, 5, Side::Debit}, {2, 5, Side::Credit}};
  std::vector<std::byte> tail(wire::frame_size(2));
  CHECK(wire::encode_frame(1, tail_postings, tail) == tail.size());
  built.bytes.insert(built.bytes.end(), tail.begin(), tail.begin() + 40);

  SpscRing<Ticket> ring(256);
  std::atomic<bool> done{false};
  IngestStats stats;

  std::thread producer([&] {
    stats = ingest_stream(built.bytes, ring);
    done.store(true, std::memory_order_release);
  });

  std::vector<Ticket> tickets;
  Ticket t;
  for (;;) {
    if (ring.try_pop(t)) {
      tickets.push_back(t);
    } else if (done.load(std::memory_order_acquire)) {
      while (ring.try_pop(t)) {
        tickets.push_back(t);
      }
      break;
    }
  }
  producer.join();

  CHECK(stats.accepted == built.accepted_valid_times.size());
  CHECK(stats.rejected == built.rejected);
  CHECK(stats.bytes_consumed == clean_end);
  CHECK(stats.stop_error == ParseError::Truncated);
  CHECK(stats.stop_offset == clean_end);
  CHECK(stats.by_status[static_cast<std::size_t>(TxStatus::Ok)] == stats.accepted);
  CHECK(stats.by_status[static_cast<std::size_t>(TxStatus::TooFewPostings)] > 0);
  CHECK(stats.by_status[static_cast<std::size_t>(TxStatus::Unbalanced)] > 0);

  CHECK(tickets.size() == built.accepted_valid_times.size());
  for (std::size_t i = 0; i < tickets.size(); ++i) {
    CHECK(tickets[i].valid_time == built.accepted_valid_times[i]);  // order preserved
    // A ticket points at a real, fully valid frame in the original buffer.
    FrameView view;
    const auto window = std::span<const std::byte>(built.bytes).subspan(tickets[i].offset, tickets[i].length);
    CHECK(wire::parse_frame(window, view) == ParseError::Ok);
    CHECK(view.valid_time() == tickets[i].valid_time);
    CHECK(view.size() == tickets[i].n_postings);
    CHECK(view.wire_size() == tickets[i].length);
    CHECK(validate_frame(view) == TxStatus::Ok);
  }
}

void corruption_stops_the_scan() {
  Built built = build_stream(100);
  const std::size_t victim = 40;
  built.bytes[built.frame_offsets[victim] + wire::kHeaderSize + 3] ^= std::byte{0x10};

  SpscRing<Ticket> ring(1024);
  const IngestStats stats = ingest_stream(built.bytes, ring);
  CHECK(stats.stop_error == ParseError::BadChecksum);
  CHECK(stats.stop_offset == built.frame_offsets[victim]);
  CHECK(stats.bytes_consumed == built.frame_offsets[victim]);

  std::uint64_t popped = 0;
  Ticket t;
  while (ring.try_pop(t)) {
    ++popped;
  }
  CHECK(popped == stats.accepted);
}

void empty_input() {
  SpscRing<Ticket> ring(4);
  const IngestStats stats = ingest_stream(std::span<const std::byte>{}, ring);
  CHECK(stats.accepted == 0 && stats.rejected == 0);
  CHECK(stats.stop_error == ParseError::Ok);
}

}  // namespace

int main() {
  threaded_pipeline();
  corruption_stops_the_scan();
  empty_input();
  std::puts("test_ingest: ok");
  return 0;
}
