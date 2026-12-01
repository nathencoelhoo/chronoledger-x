# ChronoLedger-X root build. Recipes use '>' instead of TAB.
.RECIPEPREFIX := >
SHELL := bash
.DEFAULT_GOAL := help

SPEC_DIR := spec-haskell
CORE_DIR := core-rust
VECTOR_DIR := test-vectors

.PHONY: help all spec-build spec-test core-build core-test differential clean

help:
> @echo "ChronoLedger-X"
> @echo "  make spec-build    compile the Haskell oracle and its tests"
> @echo "  make spec-test     run QuickCheck properties, regenerate $(VECTOR_DIR)/ledger_vectors.json"
> @echo "  make core-build    compile the Rust core"
> @echo "  make core-test     run Rust unit tests and the differential test against the vectors"
> @echo "  make differential  regenerate vectors from the oracle, then check Rust against them"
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

differential: spec-test core-test

clean:
> cd $(SPEC_DIR) && stack clean --full
> cd $(CORE_DIR) && cargo clean
