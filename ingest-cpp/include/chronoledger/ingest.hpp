// Stream ingestion: split a contiguous byte buffer into frames, verify and
// validate each one in place, and publish accepted frames to a ring as small
// POD tickets. The payload itself is never copied: a ticket is just an offset
// and length into the original buffer.
#pragma once

#include <array>
#include <cstddef>
#include <cstdint>
#include <span>

#include "chronoledger/ring.hpp"
#include "chronoledger/validate.hpp"
#include "chronoledger/wire.hpp"

namespace chronoledger {

// Reference to one accepted frame in the source buffer.
struct Ticket {
  std::uint64_t offset = 0;      // byte offset of the frame in the stream
  std::uint64_t valid_time = 0;  // copied from the header for cheap routing
  std::uint32_t length = 0;      // frame size in bytes
  std::uint32_t n_postings = 0;
};

static_assert(sizeof(Ticket) == 24);

struct IngestStats {
  std::uint64_t accepted = 0;        // framed, checksummed and valid: ticketed
  std::uint64_t rejected = 0;        // well framed but semantically invalid
  std::uint64_t bytes_consumed = 0;  // bytes of frames fully processed
  std::array<std::uint64_t, kTxStatusCount> by_status{};
  // Why scanning stopped before the end of input (Ok = clean end of stream).
  // Truncated at the tail means "incomplete frame, wait for more bytes";
  // anything else means the stream is corrupt at stop_offset.
  wire::ParseError stop_error = wire::ParseError::Ok;
  std::uint64_t stop_offset = 0;
};

// Scan `buffer`, publishing a Ticket per accepted frame. Spins (with a CPU
// relax hint) if the ring is full, so the consumer must keep draining.
// `Ring` is any type with `bool try_push(const Ticket&)`.
template <class Ring>
IngestStats ingest_stream(std::span<const std::byte> buffer, Ring& ring) {
  IngestStats stats;
  std::size_t pos = 0;
  while (pos < buffer.size()) {
    wire::FrameView view;
    const wire::ParseError err = wire::parse_frame(buffer.subspan(pos), view);
    if (err != wire::ParseError::Ok) {
      stats.stop_error = err;
      stats.stop_offset = pos;
      return stats;
    }
    const TxStatus status = validate_frame(view);
    ++stats.by_status[static_cast<std::size_t>(status)];
    if (status == TxStatus::Ok) {
      const Ticket ticket{pos, view.valid_time(), static_cast<std::uint32_t>(view.wire_size()),
                          view.size()};
      while (!ring.try_push(ticket)) {
        detail::cpu_relax();
      }
      ++stats.accepted;
    } else {
      ++stats.rejected;
    }
    pos += view.wire_size();
    stats.bytes_consumed = pos;
  }
  return stats;
}

}  // namespace chronoledger
