# bridge-zig build. Recipes use '>' instead of TAB.
#
# Zig is driven through its compiler commands rather than a build.zig: the
# build graph here is one static library, and the command-line flags used
# (build-lib, test, -static, -fPIC, -O) are far more stable between Zig
# releases than the build-system API. CI pins the exact compiler version.
.RECIPEPREFIX := >
ZIG ?= zig
CXX ?= g++
CARGO ?= cargo
BUILD ?= build
VECTORS ?= ../test-vectors/ledger_vectors.json

FFI_DIR := ../core-rust/ffi
FFI_LIB := $(FFI_DIR)/target/release/libchronoledger_ffi.a
INGEST := ../ingest-cpp
WARN := -Wall -Wextra -Wpedantic -Wconversion -Wshadow -Werror
INCLUDES := -I$(INGEST)/include -I$(INGEST)/tests
HEADERS := $(wildcard $(INGEST)/include/chronoledger/*.hpp) $(wildcard $(INGEST)/tests/*.hpp)

.PHONY: all unit ffi ffi-test e2e e2e-sanitize bench clean

all: unit ffi-test e2e

# Zig unit tests (arena and bridge, with a fake commit callback).
unit:
> $(ZIG) version
> $(ZIG) test src/arena.zig
> $(ZIG) test src/bridge.zig

# Rust C ABI crate: static library plus its own tests.
ffi:
> cd $(FFI_DIR) && $(CARGO) build --release

ffi-test:
> cd $(FFI_DIR) && $(CARGO) test

# The Zig bridge as a static library. No compiler-rt: the bridge does no
# 128-bit or floating-point arithmetic, and the Rust library already carries
# its own, so omitting it avoids duplicate symbols at link time. Stack probing
# is disabled because its helper (__zig_probe_stack) lives in compiler-rt; the
# runtime safety checks stay on (ReleaseSafe).
$(BUILD)/libclbridge.a: src/arena.zig src/bridge.zig
> @mkdir -p $(BUILD)
> cd $(BUILD) && $(ZIG) build-lib ../src/bridge.zig -static -fPIC -fno-compiler-rt -fno-stack-check -O ReleaseSafe --name clbridge

$(BUILD)/e2e: e2e/e2e.cpp $(BUILD)/libclbridge.a $(HEADERS)
> $(MAKE) ffi
> $(CXX) -std=c++20 $(WARN) -O2 -pthread $(INCLUDES) e2e/e2e.cpp $(BUILD)/libclbridge.a $(FFI_LIB) -ldl -lm -o $@

# C++ -> Zig -> Rust replay of every oracle vector.
e2e: $(BUILD)/e2e
> $(BUILD)/e2e $(VECTORS)

# The same test with the C++ side under AddressSanitizer and UBSan.
e2e-sanitize: $(BUILD)/libclbridge.a
> $(MAKE) ffi
> $(CXX) -std=c++20 $(WARN) -O1 -g -fsanitize=address,undefined -fno-sanitize-recover=all -pthread $(INCLUDES) e2e/e2e.cpp $(BUILD)/libclbridge.a $(FFI_LIB) -ldl -lm -o $(BUILD)/e2e_asan
> $(BUILD)/e2e_asan $(VECTORS)

# End-to-end throughput benchmark (informational; see bench/bench_pipeline.cpp).
$(BUILD)/bench_pipeline: bench/bench_pipeline.cpp $(BUILD)/libclbridge.a $(HEADERS)
> $(MAKE) ffi
> $(CXX) -std=c++20 $(WARN) -O3 -pthread $(INCLUDES) bench/bench_pipeline.cpp $(BUILD)/libclbridge.a $(FFI_LIB) -ldl -lm -o $@

bench: $(BUILD)/bench_pipeline
> $(BUILD)/bench_pipeline

clean:
> rm -rf $(BUILD)
> cd $(FFI_DIR) && $(CARGO) clean
