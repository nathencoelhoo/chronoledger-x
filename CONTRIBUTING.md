# Contributing to ChronoLedger-X

Thanks for your interest. This repository is deliberately strict: five languages, one specification, and CI that makes them agree. Please read this before opening a pull request.

## Ground rules

1. **No floating point, anywhere.** Money is `i128` fixed-point (1 unit = 10^-8) or `u128` magnitudes in every language. Timings in benchmarks are integer nanoseconds.
2. **No placeholders or truncated code.** Every file compiles, is tested, and is idiomatic for its language.
3. **The Haskell oracle is the source of truth.** A behaviour change starts in `spec-haskell/`, is expressed as a property or a vector case, and is then implemented in Rust, C++ and the rest. Never "fix" an engine by editing the expected vectors.
4. **Vectors are generated, not hand-edited.** If a change affects `test-vectors/ledger_vectors.json`, run `make spec-test` and commit the regenerated file. CI fails if the committed copy differs from what the oracle produces.
5. **Unsafe code lives in one place.** The Rust core is `#![forbid(unsafe_code)]`. Raw pointers are allowed only in `core-rust/ffi`, with a `// SAFETY:` comment on every block.
6. **Say what you did not verify.** If a change cannot be tested in CI, state that in the pull request and in the README's "What is verified" section.

## Toolchains

| Component | Needs | Command |
|---|---|---|
| `spec-haskell` | Stack (GHC 9.6 via LTS 22.39) | `make spec-test` |
| `core-rust` | Rust stable | `make core-test` |
| `ingest-cpp` | g++ 13, C++20 | `make ingest-test`, `make ingest-sanitize` |
| `zk-noir` | nargo 1.0.0 and Rust | `make zk-test` |
| `bridge-zig` | Zig 0.17.1, Rust, g++ | `make bridge-test`, `make e2e`, `make e2e-sanitize` |

`make help` lists every target. `make differential` runs Haskell, Rust and C++ in order.

## Workflow

1. Fork and create a branch.
2. Make a focused change with its tests.
3. Run the targets for every component you touched, plus `make differential`.
4. Open a pull request. CI must be fully green; the `differential` and `bridge-e2e` jobs are the ones that prove the languages still agree.

## Style

- Follow each language's idioms and keep the existing module structure.
- Comments explain *why*, especially around ordering of checks, overflow reasoning and wire layouts, which must stay byte-for-byte identical across languages.
- Error codes are part of the contract (`err:unbalanced`, `err:gross_overflow`, ...). Do not rename them without updating every language and the vectors together.

## Reporting security issues

Please do not open a public issue. See `SECURITY.md`.
