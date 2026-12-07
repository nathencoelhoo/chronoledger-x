// End-to-end test across all five languages.
//
//   Haskell oracle  -> JSON vectors
//   C++             -> encodes frames, ingests them through the lock-free ring
//   Zig             -> stages frames in a deterministic arena, flushes in order
//   Rust            -> decodes, validates and commits to the ledger
//
// Every operation in every vector case is replayed through the real
// C++ -> Zig -> Rust path, and the outcomes, final entry count, balance
// queries and trial balances must equal what the Haskell oracle says. Each
// case is run in several configurations: through the C++ ingestion filter
// ("pipeline") and straight into the bridge ("raw", so Rust itself must reject
// bad frames), with different flush batch sizes, and with an arena small
// enough to force back-pressure.
#include <atomic>
#include <cstdint>
#include <cstdio>
#include <cstdlib>
#include <fstream>
#include <iterator>
#include <map>
#include <set>
#include <string>
#include <thread>
#include <vector>

#include "check.hpp"
#include "chronoledger/ingest.hpp"
#include "json.hpp"

extern "C" {
// ---- Zig bridge (bridge-zig/src/bridge.zig)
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

std::size_t clb_bridge_header_bytes(void);
void* clb_bridge_init(void* mem, std::size_t mem_len, ClbCommitFn commit_fn, void* commit_ctx);
std::int32_t clb_bridge_submit(void* handle, const std::uint8_t* frame, std::size_t len,
                               std::uint64_t tx_time);
std::int32_t clb_bridge_flush(void* handle, std::int32_t* results, std::size_t results_cap);
std::int32_t clb_bridge_stats(void* handle, ClbStats* out);

// ---- Rust ledger (core-rust/ffi/src/lib.rs)
void* clb_ledger_new(void);
void clb_ledger_free(void* ledger);
std::int32_t clb_ledger_commit_frame(void* ledger, const std::uint8_t* frame, std::size_t len,
                                     std::uint64_t tx_time);
std::int32_t clb_ledger_balance(const void* ledger, std::uint64_t account, std::uint64_t valid_time,
                                std::uint64_t tx_time, std::uint64_t* out_lo, std::uint64_t* out_hi);
std::uint64_t clb_ledger_len(const void* ledger);
}

static_assert(sizeof(ClbStats) == 56, "ClbStats must mirror bridge.zig Stats");

using namespace chronoledger;

namespace {

// ------------------------------------------------------------- helpers

std::string status_string(std::int32_t s) {
  switch (s) {
    case 0: return "ok";
    case 1: return "err:too_few_postings";
    case 2: return "err:non_positive_amount";
    case 3: return "err:amount_out_of_range";
    case 4: return "err:unbalanced";
    case 10: return "err:tx_time_regression";
    case 11: return "err:gross_overflow";
    default: return "err:ffi_status_" + std::to_string(s);
  }
}

struct Block {
  void* p;
  std::size_t n;
  explicit Block(std::size_t bytes) : p(std::aligned_alloc(64, bytes)), n(bytes) {
    CHECK_MSG(p != nullptr, "aligned_alloc failed");
  }
  ~Block() { std::free(p); }
  Block(const Block&) = delete;
  Block& operator=(const Block&) = delete;
};

struct Op {
  std::uint64_t valid_time = 0;
  std::uint64_t tx_time = 0;
  TxStatus stateless = TxStatus::Ok;
  bool encodable = false;  // false when an amount does not fit the wire's i128
  std::vector<std::byte> frame;
  std::string expect;  // oracle outcome
};

std::vector<RawPosting> raw_postings(const json::Value& postings) {
  std::vector<RawPosting> out;
  for (const json::Value& p : postings.arr()) {
    const std::string& side = p.at("side").str();
    CHECK(side == "debit" || side == "credit");
    const auto amount = parse_decimal(p.at("amount").str());
    CHECK_MSG(amount.has_value(), "unparseable amount in vectors");
    out.push_back(RawPosting{p.at("account").u64(), side == "debit" ? Side::Debit : Side::Credit, *amount});
  }
  return out;
}

std::vector<Op> load_ops(const json::Value& c) {
  std::vector<Op> ops;
  for (const json::Value& j : c.at("ops").arr()) {
    Op op;
    op.valid_time = j.at("valid_time").u64();
    op.tx_time = j.at("tx_time").u64();
    op.expect = j.at("expect").str();
    const std::vector<RawPosting> raw = raw_postings(j.at("postings"));
    op.stateless = validate(std::span<const RawPosting>(raw));

    std::vector<wire::Posting> postings;
    op.encodable = true;
    for (const RawPosting& p : raw) {
      if (p.amount.kind != RawAmount::Kind::Value) {
        op.encodable = false;
        break;
      }
      postings.push_back(wire::Posting{p.account, p.amount.value, p.side});
    }
    if (op.encodable) {
      op.frame.resize(wire::frame_size(static_cast<std::uint32_t>(postings.size())));
      CHECK(wire::encode_frame(op.valid_time, postings, op.frame) == op.frame.size());
    } else {
      CHECK(op.stateless != TxStatus::Ok);  // inexpressible amounts are always invalid
    }
    ops.push_back(std::move(op));
  }
  return ops;
}

std::string balance_of(const void* ledger, std::uint64_t account, std::uint64_t vt, std::uint64_t tt) {
  std::uint64_t lo = 0;
  std::uint64_t hi = 0;
  CHECK(clb_ledger_balance(ledger, account, vt, tt, &lo, &hi) == 0);
  const u128 bits = (static_cast<u128>(hi) << 64) | static_cast<u128>(lo);
  return to_string(static_cast<i128>(bits));
}

// ------------------------------------------------------------- one run

enum class Mode { Pipeline, Raw };

struct Run {
  std::vector<std::string> per_op;
  void* ledger = nullptr;
  ClbStats stats{};
};

Run run_case(const std::vector<Op>& ops, Mode mode, std::size_t batch, std::size_t block_bytes) {
  Run run;
  run.per_op.assign(ops.size(), std::string());
  run.ledger = clb_ledger_new();
  CHECK(run.ledger != nullptr);

  Block block(block_bytes);
  void* bridge = clb_bridge_init(block.p, block.n, &clb_ledger_commit_frame, run.ledger);
  CHECK_MSG(bridge != nullptr, "bridge init failed");

  std::vector<std::size_t> pending;  // op indices currently staged in the bridge
  auto flush = [&]() {
    if (pending.empty()) {
      return;
    }
    std::vector<std::int32_t> results(pending.size(), -99);
    const std::int32_t n = clb_bridge_flush(bridge, results.data(), results.size());
    CHECK(n == static_cast<std::int32_t>(pending.size()));
    for (std::size_t k = 0; k < pending.size(); ++k) {
      run.per_op[pending[k]] = status_string(results[k]);
    }
    pending.clear();
  };
  auto submit = [&](std::size_t idx, const std::byte* frame, std::size_t len) {
    const auto* bytes = reinterpret_cast<const std::uint8_t*>(frame);
    std::int32_t rc = clb_bridge_submit(bridge, bytes, len, ops[idx].tx_time);
    if (rc == 1) {  // arena full: back-pressure, drain and retry
      flush();
      rc = clb_bridge_submit(bridge, bytes, len, ops[idx].tx_time);
    }
    CHECK_MSG(rc == 0, "bridge refused a frame that fits an empty arena");
    pending.push_back(idx);
    if (pending.size() >= batch) {
      flush();
    }
  };

  if (mode == Mode::Raw) {
    for (std::size_t i = 0; i < ops.size(); ++i) {
      if (ops[i].encodable) {
        submit(i, ops[i].frame.data(), ops[i].frame.size());
      } else {
        run.per_op[i] = std::string(expect_string(ops[i].stateless));
      }
    }
  } else {
    // Pipeline: concatenate the frames into one stream and let the C++
    // ingestion layer parse, checksum and validate them on a producer thread.
    std::vector<std::byte> stream;
    std::map<std::uint64_t, std::size_t> op_at_offset;
    std::size_t expected_tickets = 0;
    for (std::size_t i = 0; i < ops.size(); ++i) {
      if (!ops[i].encodable) {
        run.per_op[i] = std::string(expect_string(ops[i].stateless));
        continue;
      }
      op_at_offset[stream.size()] = i;
      stream.insert(stream.end(), ops[i].frame.begin(), ops[i].frame.end());
      if (ops[i].stateless == TxStatus::Ok) {
        ++expected_tickets;
      } else {
        run.per_op[i] = std::string(expect_string(ops[i].stateless));  // filtered by C++
      }
    }

    SpscRing<Ticket> ring(64);
    std::atomic<bool> done{false};
    IngestStats ingest;
    std::thread producer([&] {
      ingest = ingest_stream(stream, ring);
      done.store(true, std::memory_order_release);
    });

    std::set<std::size_t> ticketed;
    Ticket t;
    auto take = [&](const Ticket& ticket) {
      const std::size_t idx = op_at_offset.at(ticket.offset);
      CHECK(ticketed.insert(idx).second);
      CHECK(ticket.length == ops[idx].frame.size());
      submit(idx, stream.data() + ticket.offset, ticket.length);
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

    CHECK(ingest.stop_error == wire::ParseError::Ok);
    CHECK(ingest.accepted == expected_tickets);
    CHECK(ticketed.size() == expected_tickets);
  }

  flush();
  CHECK(clb_bridge_stats(bridge, &run.stats) == 0);
  CHECK(run.stats.staged_frames == 0);
  CHECK(run.stats.submitted == run.stats.committed + run.stats.rejected);
  return run;
}

// ------------------------------------------------------------- checking

void verify(const json::Value& c, const std::vector<Op>& ops, const Run& run, std::uint64_t far,
            const char* label) {
  const std::string& name = c.at("name").str();
  for (std::size_t i = 0; i < ops.size(); ++i) {
    if (run.per_op[i] != ops[i].expect) {
      std::fprintf(stderr, "case %s [%s] op %zu: got %s, oracle says %s\n", name.c_str(), label, i,
                   run.per_op[i].c_str(), ops[i].expect.c_str());
      std::exit(1);
    }
  }
  CHECK_MSG(clb_ledger_len(run.ledger) == c.at("accepted_entries").u64(), "accepted entry count differs");

  for (const json::Value& q : c.at("queries").arr()) {
    const std::string got = balance_of(run.ledger, q.at("account").u64(), q.at("valid_time").u64(),
                                       q.at("tx_time").u64());
    if (got != q.at("balance").str()) {
      std::fprintf(stderr, "case %s [%s]: balance of account %llu differs: got %s, oracle says %s\n",
                   name.c_str(), label, static_cast<unsigned long long>(q.at("account").u64()),
                   got.c_str(), q.at("balance").str().c_str());
      std::exit(1);
    }
  }

  std::set<std::uint64_t> listed;
  for (const json::Value& row : c.at("final_trial_balance").arr()) {
    const std::uint64_t account = row.at("account").u64();
    listed.insert(account);
    CHECK_MSG(balance_of(run.ledger, account, far, far) == row.at("balance").str(),
              "final trial balance differs");
  }
  for (std::uint64_t account = 1; account <= 6; ++account) {
    if (listed.count(account) == 0) {
      CHECK_MSG(balance_of(run.ledger, account, far, far) == "0", "untouched account has a balance");
    }
  }
}

struct Config {
  const char* label;
  Mode mode;
  std::size_t batch;
  bool small_arena;
};

}  // namespace

int main(int argc, char** argv) {
  const std::string path = argc > 1 ? argv[1] : "../test-vectors/ledger_vectors.json";
  std::ifstream file(path, std::ios::binary);
  if (!file) {
    std::fprintf(stderr, "cannot read %s (run `make spec-test` to generate it)\n", path.c_str());
    return 1;
  }
  const std::string text((std::istreambuf_iterator<char>(file)), std::istreambuf_iterator<char>());
  json::Value root;
  if (!json::Parser(text).parse(root)) {
    std::fprintf(stderr, "vector file is not valid JSON\n");
    return 1;
  }
  CHECK(root.at("schema_version").u64() == 1);
  const std::uint64_t far = root.at("far_future").u64();

  const std::size_t big_block = 1U << 20;
  const std::size_t header = clb_bridge_header_bytes();
  CHECK(header % 64 == 0);
  const std::size_t small_block = ((header + 640 + 63) / 64) * 64;  // room for ~2 frames

  const Config configs[] = {
      {"pipeline/batch=1", Mode::Pipeline, 1, false},
      {"pipeline/batch=4", Mode::Pipeline, 4, false},
      {"pipeline/flush-at-end", Mode::Pipeline, 1000000, false},
      {"raw/batch=1", Mode::Raw, 1, false},
      {"raw/flush-at-end", Mode::Raw, 1000000, false},
      {"pipeline/small-arena", Mode::Pipeline, 1000000, true},
      {"raw/small-arena", Mode::Raw, 1000000, true},
  };

  std::size_t cases = 0;
  std::size_t runs = 0;
  std::size_t ops_total = 0;
  std::uint64_t committed = 0;
  std::uint64_t rejected_by_rust = 0;
  std::uint64_t backpressure_events = 0;

  for (const json::Value& c : root.at("cases").arr()) {
    const std::vector<Op> ops = load_ops(c);
    for (const Config& cfg : configs) {
      Run run = run_case(ops, cfg.mode, cfg.batch, cfg.small_arena ? small_block : big_block);
      verify(c, ops, run, far, cfg.label);
      committed += run.stats.committed;
      rejected_by_rust += run.stats.rejected;
      backpressure_events += run.stats.arena_full;
      ++runs;
      clb_ledger_free(run.ledger);
    }
    ops_total += ops.size();
    ++cases;
  }

  CHECK(cases >= 64);
  CHECK_MSG(committed > 0, "nothing was committed");
  CHECK_MSG(rejected_by_rust > 0, "Rust never rejected anything: raw mode is not exercising it");
  CHECK_MSG(backpressure_events > 0, "the small arena never filled: back-pressure is untested");

  std::printf("e2e: ok (%zu cases, %zu ops, %zu runs; %llu committed, %llu rejected by Rust, %llu back-pressure events)\n",
              cases, ops_total, runs, static_cast<unsigned long long>(committed),
              static_cast<unsigned long long>(rejected_by_rust),
              static_cast<unsigned long long>(backpressure_events));
  return 0;
}
