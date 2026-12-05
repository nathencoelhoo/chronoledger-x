# ChronoLedger-X root build. Recipes use '>' instead of TAB.
.RECIPEPREFIX := >
SHELL := bash
.DEFAULT_GOAL := help

SPEC_DIR := spec-haskell
CORE_DIR := core-rust
INGEST_DIR := ingest-cpp
ZK_DIR := zk-noir
VECTOR_DIR := test-vectors

.PHONY: help all spec-build spec-test core-build core-test ingest-build ingest-test ingest-sanitize ingest-bench zk-inputs zk-test differential clean

help:
> @echo "ChronoLedger-X"
> @echo "  make spec-build    compile the Haskell oracle and its tests"
> @echo "  make spec-test     run QuickCheck properties, regenerate $(VECTOR_DIR)/ledger_vectors.json"
> @echo "  make core-build    compile the Rust core"
> @echo "  make core-test     run Rust unit tests and the differential test against the vectors"
> @echo "  make ingest-build  compile the C++ ingestion layer and its tests"
> @echo "  make ingest-test   run C++ unit tests and the differential test against the vectors"
> @echo "  make ingest-sanitize  run the C++ tests under ThreadSanitizer and ASan/UBSan"
> @echo "  make ingest-bench  informational micro-benchmarks (no pass/fail)"
> @echo "  make zk-inputs     have the Rust core write Prover.toml files for the Noir circuits"
> @echo "  make zk-test       run Noir tests and circuits on those inputs (needs nargo 1.0.0)"
> @echo "  make differential  regenerate vectors from the oracle, then check Rust and C++ against them"
> @echo "  make all           everything built so far"
> @echo "  make clean         remove build artifacts"

all: differential

spec-build:
> cd $(SPEC_DIR) && stack build --test --no-run-tests

spec-test:
> cd $(SPEC_DIR) && CHRONOLEDGER_VECTORS_DIR=$(abspath $(VECTOR_DIR)) stack test
> @test -s $(VECTOR_DIR)/ledger_vectors.json
> @echo "vectors: $(VECTOR_DIR)/ledger_vectors.json"

core-build:
> cd $(CORE_DIR) && cargo build --all-targets

core-test:
> cd $(CORE_DIR) && cargo test

ingest-build:
> $(MAKE) -C $(INGEST_DIR) all

ingest-test:
> $(MAKE) -C $(INGEST_DIR) test VECTORS=$(abspath $(VECTOR_DIR))/ledger_vectors.json

ingest-sanitize:
> $(MAKE) -C $(INGEST_DIR) tsan
> $(MAKE) -C $(INGEST_DIR) asan VECTORS=$(abspath $(VECTOR_DIR))/ledger_vectors.json

ingest-bench:
> $(MAKE) -C $(INGEST_DIR) bench

zk-inputs:
> cd $(CORE_DIR) && cargo run --example gen_zk_inputs -- $(abspath $(ZK_DIR))

zk-test: zk-inputs
> bash $(ZK_DIR)/check.sh

differential: spec-test core-test ingest-test

clean:
> cd $(SPEC_DIR) && stack clean --full
> cd $(CORE_DIR) && cargo clean
> $(MAKE) -C $(INGEST_DIR) clean
> rm -rf $(ZK_DIR)/target
