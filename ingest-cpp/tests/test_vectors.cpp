// Differential test: the C++ ingestion layer must agree with the Haskell
// oracle on every transaction-level outcome, and every transaction the oracle
// can express must survive a trip through the binary wire format intact.
#include <cstdint>
#include <cstdio>
#include <fstream>
#include <iterator>
#include <sstream>
#include <string>
#include <string_view>
#include <vector>

#include "check.hpp"
#include "chronoledger/validate.hpp"
#include "chronoledger/wire.hpp"
#include "json.hpp"

using namespace chronoledger;

namespace {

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

// What the stateless layer is expected to say about an oracle outcome:
// transaction-level errors must match exactly; ledger-level outcomes (ok,
// gross_overflow, tx_time_regression) all mean "this transaction is valid".
std::string stateless_expectation(const std::string& oracle) {
  if (oracle == "err:too_few_postings" || oracle == "err:non_positive_amount" ||
      oracle == "err:amount_out_of_range" || oracle == "err:unbalanced") {
    return oracle;
  }
  CHECK_MSG(oracle == "ok" || oracle == "err:gross_overflow" || oracle == "err:tx_time_regression",
            "unknown outcome in vectors");
  return "ok";
}

// Encode -> parse -> compare, then validate the parsed frame in place.
// Returns false if some amount does not fit the wire's i128 field.
bool wire_roundtrip(const std::vector<RawPosting>& raw, std::uint64_t valid_time, TxStatus expected) {
  std::vector<wire::Posting> postings;
  for (const RawPosting& p : raw) {
    if (p.amount.kind != RawAmount::Kind::Value) {
      return false;
    }
    postings.push_back(wire::Posting{p.account, p.amount.value, p.side});
  }
  std::vector<std::byte> buf(wire::frame_size(static_cast<std::uint32_t>(postings.size())));
  CHECK(wire::encode_frame(valid_time, postings, buf) == buf.size());
  wire::FrameView view;
  CHECK(wire::parse_frame(buf, view) == wire::ParseError::Ok);
  CHECK(view.valid_time() == valid_time);
  CHECK(view.size() == postings.size());
  for (std::size_t i = 0; i < postings.size(); ++i) {
    const wire::Posting got = view.posting(i);
    CHECK(got.account == postings[i].account);
    CHECK(got.amount == postings[i].amount);
    CHECK(got.side == postings[i].side);
  }
  CHECK(validate_frame(view) == expected);
  return true;
}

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
  CHECK(root.at("scale_digits").u64() == 8);
  CHECK(root.at("amount_max").str() == to_string(kI128Max));
  CHECK(root.at("amount_min").str() == to_string(kI128Min));

  std::size_t validation_cases = 0;
  std::size_t wire_checked = 0;
  for (const json::Value& c : root.at("tx_validation").arr()) {
    const std::vector<RawPosting> raw = raw_postings(c.at("postings"));
    const std::string& expect = c.at("expect").str();
    const TxStatus status = validate(std::span<const RawPosting>(raw));
    if (std::string(expect_string(status)) != expect) {
      std::fprintf(stderr, "validation case %s: got %s, oracle says %s\n", c.at("name").str().c_str(),
                   std::string(expect_string(status)).c_str(), expect.c_str());
      return 1;
    }
    wire_checked += wire_roundtrip(raw, 7, status) ? 1 : 0;
    ++validation_cases;
  }
  CHECK(validation_cases > 0);

  std::size_t ops = 0;
  std::size_t rejected_by_tx_rules = 0;
  for (const json::Value& c : root.at("cases").arr()) {
    std::size_t index = 0;
    for (const json::Value& op : c.at("ops").arr()) {
      const std::vector<RawPosting> raw = raw_postings(op.at("postings"));
      const std::string expect = stateless_expectation(op.at("expect").str());
      const TxStatus status = validate(std::span<const RawPosting>(raw));
      if (std::string(expect_string(status)) != expect) {
        std::fprintf(stderr, "case %s op %zu: got %s, oracle implies %s\n", c.at("name").str().c_str(),
                     index, std::string(expect_string(status)).c_str(), expect.c_str());
        return 1;
      }
      wire_checked += wire_roundtrip(raw, op.at("valid_time").u64(), status) ? 1 : 0;
      rejected_by_tx_rules += status == TxStatus::Ok ? 0 : 1;
      ++ops;
      ++index;
    }
  }
  CHECK(ops > 0);
  CHECK(rejected_by_tx_rules > 0);  // the vectors do exercise rejections

  std::printf("test_vectors: ok (%zu validation cases, %zu ops, %zu rejected by tx rules, %zu wire round-trips)\n",
              validation_cases, ops, rejected_by_tx_rules, wire_checked);
  return 0;
}
