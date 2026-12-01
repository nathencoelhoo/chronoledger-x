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
> @echo "  make spec-test     Haskell properties, regenerate vectors"
> @echo "  make core-test     Rust unit tests and differential test"
> @echo "  make differential  both, in order"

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
