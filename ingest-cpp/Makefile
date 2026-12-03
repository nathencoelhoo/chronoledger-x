# ingest-cpp build. Recipes use '>' instead of TAB.
.RECIPEPREFIX := >
CXX ?= g++
WARN := -Wall -Wextra -Wpedantic -Wconversion -Wshadow -Werror
STD := -std=c++20 -Iinclude
VECTORS ?= ../test-vectors/ledger_vectors.json
BUILD := build

TESTS := test_ring test_wire test_ingest test_vectors

.PHONY: all test tsan asan bench clean

all: $(addprefix $(BUILD)/,$(TESTS))

$(BUILD)/%: tests/%.cpp $(wildcard include/chronoledger/*.hpp) $(wildcard tests/*.hpp)
> @mkdir -p $(BUILD)
> $(CXX) $(STD) $(WARN) -O2 -pthread $< -o $@

test: all
> $(BUILD)/test_ring
> $(BUILD)/test_wire
> $(BUILD)/test_ingest
> $(BUILD)/test_vectors $(VECTORS)

# Thread sanitizer over everything that uses atomics or threads.
tsan:
> @mkdir -p $(BUILD)
> $(CXX) $(STD) $(WARN) -O1 -g -fsanitize=thread -pthread tests/test_ring.cpp -o $(BUILD)/tsan_ring
> $(CXX) $(STD) $(WARN) -O1 -g -fsanitize=thread -pthread tests/test_ingest.cpp -o $(BUILD)/tsan_ingest
> $(BUILD)/tsan_ring
> $(BUILD)/tsan_ingest

# Address + undefined-behaviour sanitizers over the parsers and validators.
asan:
> @mkdir -p $(BUILD)
> $(CXX) $(STD) $(WARN) -O1 -g -fsanitize=address,undefined -fno-sanitize-recover=all -pthread tests/test_wire.cpp -o $(BUILD)/asan_wire
> $(CXX) $(STD) $(WARN) -O1 -g -fsanitize=address,undefined -fno-sanitize-recover=all -pthread tests/test_ingest.cpp -o $(BUILD)/asan_ingest
> $(CXX) $(STD) $(WARN) -O1 -g -fsanitize=address,undefined -fno-sanitize-recover=all -pthread tests/test_vectors.cpp -o $(BUILD)/asan_vectors
> $(BUILD)/asan_wire
> $(BUILD)/asan_ingest
> $(BUILD)/asan_vectors $(VECTORS)

bench:
> @mkdir -p $(BUILD)
> $(CXX) $(STD) $(WARN) -O3 -pthread bench/bench_ingest.cpp -o $(BUILD)/bench_ingest
> $(BUILD)/bench_ingest

clean:
> rm -rf $(BUILD)
