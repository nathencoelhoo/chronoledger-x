# ChronoLedger-X root build. Recipes use '>' instead of TAB.
.RECIPEPREFIX := >
SHELL := bash
.DEFAULT_GOAL := help

SPEC_DIR := spec-haskell
VECTOR_DIR := test-vectors

.PHONY: help all spec-build spec-test clean

help:
> @echo "ChronoLedger-X"
> @echo "  make spec-build  compile the Haskell oracle and its tests"
> @echo "  make spec-test   run QuickCheck properties and regenerate $(VECTOR_DIR)/ledger_vectors.json"
> @echo "  make all         everything built so far (Phase 1: spec-test)"
> @echo "  make clean       remove build artifacts"

all: spec-test

spec-build:
> cd $(SPEC_DIR) && stack build --test --no-run-tests

spec-test:
> cd $(SPEC_DIR) && CHRONOLEDGER_VECTORS_DIR=$(abspath $(VECTOR_DIR)) stack test
> @test -s $(VECTOR_DIR)/ledger_vectors.json
> @echo "vectors: $(VECTOR_DIR)/ledger_vectors.json"

clean:
> cd $(SPEC_DIR) && stack clean --full
