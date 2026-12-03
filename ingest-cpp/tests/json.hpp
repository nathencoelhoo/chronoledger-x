// Minimal dependency-free JSON reader for the Haskell test vectors. Numbers
// are kept as raw text so nothing is lost; there is no floating point.
#pragma once

#include <charconv>
#include <cstdint>
#include <cstdio>
#include <cstdlib>
#include <string>
#include <string_view>
#include <utility>
#include <vector>

namespace json {

struct Value {
  enum class Type { Null, Bool, Num, Str, Arr, Obj };
  Type type = Type::Null;
  bool boolean = false;
  std::string text;  // Num (raw text) or Str
  std::vector<Value> items;
  std::vector<std::pair<std::string, Value>> members;

  const Value& at(std::string_view key) const {
    for (const auto& [k, v] : members) {
      if (k == key) {
        return v;
      }
    }
    std::fprintf(stderr, "vector file: missing key %.*s\n", static_cast<int>(key.size()), key.data());
    std::abort();
  }

  const std::string& str() const {
    if (type != Type::Str) {
      std::fprintf(stderr, "vector file: expected string\n");
      std::abort();
    }
    return text;
  }

  const std::vector<Value>& arr() const {
    if (type != Type::Arr) {
      std::fprintf(stderr, "vector file: expected array\n");
      std::abort();
    }
    return items;
  }

  std::uint64_t u64() const {
    std::uint64_t out = 0;
    if (type != Type::Num ||
        std::from_chars(text.data(), text.data() + text.size(), out).ec != std::errc{}) {
      std::fprintf(stderr, "vector file: expected u64\n");
      std::abort();
    }
    return out;
  }
};

class Parser {
 public:
  explicit Parser(std::string_view s) : s_(s) {}

  // Returns false on malformed input.
  bool parse(Value& out) {
    if (!value(out)) {
      return false;
    }
    ws();
    return i_ == s_.size();
  }

 private:
  void ws() {
    while (i_ < s_.size() && (s_[i_] == ' ' || s_[i_] == '\n' || s_[i_] == '\r' || s_[i_] == '\t')) {
      ++i_;
    }
  }

  bool literal(std::string_view word) {
    if (s_.substr(i_, word.size()) == word) {
      i_ += word.size();
      return true;
    }
    return false;
  }

  bool value(Value& out) {
    ws();
    if (i_ >= s_.size()) {
      return false;
    }
    const char c = s_[i_];
    if (c == '{') {
      return object(out);
    }
    if (c == '[') {
      return array(out);
    }
    if (c == '"') {
      out.type = Value::Type::Str;
      return string(out.text);
    }
    if (c == 't') {
      out.type = Value::Type::Bool;
      out.boolean = true;
      return literal("true");
    }
    if (c == 'f') {
      out.type = Value::Type::Bool;
      out.boolean = false;
      return literal("false");
    }
    if (c == 'n') {
      out.type = Value::Type::Null;
      return literal("null");
    }
    if (c == '-' || (c >= '0' && c <= '9')) {
      const std::size_t start = i_;
      while (i_ < s_.size() && (s_[i_] == '-' || s_[i_] == '+' || s_[i_] == '.' || s_[i_] == 'e' ||
                                s_[i_] == 'E' || (s_[i_] >= '0' && s_[i_] <= '9'))) {
        ++i_;
      }
      out.type = Value::Type::Num;
      out.text.assign(s_.substr(start, i_ - start));
      return true;
    }
    return false;
  }

  bool string(std::string& out) {
    if (i_ >= s_.size() || s_[i_] != '"') {
      return false;
    }
    ++i_;
    out.clear();
    while (i_ < s_.size()) {
      const char c = s_[i_++];
      if (c == '"') {
        return true;
      }
      if (c != '\\') {
        out.push_back(c);
        continue;
      }
      if (i_ >= s_.size()) {
        return false;
      }
      const char e = s_[i_++];
      switch (e) {
        case '"': out.push_back('"'); break;
        case '\\': out.push_back('\\'); break;
        case '/': out.push_back('/'); break;
        case 'n': out.push_back('\n'); break;
        case 't': out.push_back('\t'); break;
        case 'r': out.push_back('\r'); break;
        case 'b': out.push_back('\b'); break;
        case 'f': out.push_back('\f'); break;
        default: return false;  // the vectors are ASCII; \u escapes are not emitted
      }
    }
    return false;
  }

  bool array(Value& out) {
    out.type = Value::Type::Arr;
    ++i_;  // '['
    ws();
    if (i_ < s_.size() && s_[i_] == ']') {
      ++i_;
      return true;
    }
    for (;;) {
      Value v;
      if (!value(v)) {
        return false;
      }
      out.items.push_back(std::move(v));
      ws();
      if (i_ >= s_.size()) {
        return false;
      }
      if (s_[i_] == ',') {
        ++i_;
      } else if (s_[i_] == ']') {
        ++i_;
        return true;
      } else {
        return false;
      }
    }
  }

  bool object(Value& out) {
    out.type = Value::Type::Obj;
    ++i_;  // '{'
    ws();
    if (i_ < s_.size() && s_[i_] == '}') {
      ++i_;
      return true;
    }
    for (;;) {
      ws();
      std::string key;
      if (!string(key)) {
        return false;
      }
      ws();
      if (i_ >= s_.size() || s_[i_] != ':') {
        return false;
      }
      ++i_;
      Value v;
      if (!value(v)) {
        return false;
      }
      out.members.emplace_back(std::move(key), std::move(v));
      ws();
      if (i_ >= s_.size()) {
        return false;
      }
      if (s_[i_] == ',') {
        ++i_;
      } else if (s_[i_] == '}') {
        ++i_;
        return true;
      } else {
        return false;
      }
    }
  }

  std::string_view s_;
  std::size_t i_ = 0;
};

}  // namespace json
