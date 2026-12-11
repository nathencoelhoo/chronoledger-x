# Security policy

## Status

ChronoLedger-X is pre-1.0 research and engineering software. It has **not been independently audited**, and the zero-knowledge circuits have not been run through a proving backend or reviewed by a cryptographer. Do not use it to hold or account for real funds.

## Reporting a vulnerability

Please report vulnerabilities privately using GitHub's private vulnerability reporting: open the repository's **Security** tab and choose **Report a vulnerability**. Do not file a public issue for anything that could be exploited.

This is a personal project maintained on a best-effort basis. There is no response-time guarantee and no bug bounty.

Helpful reports include the component and commit, a minimal reproduction (a test vector or witness file is ideal), and the impact you expect.

## Scope

In scope: a way to make any engine accept a transaction the oracle rejects (or the reverse); balance or conservation violations; integer overflow or wraparound; WAL recovery that loses committed data or applies corrupt data; memory-safety problems in the C++, Zig or FFI code; a witness that satisfies a circuit it should not; differences between the languages on the wire format or hashing.

Out of scope: denial of service by supplying enormous inputs to test tools, issues that need a modified build or a malicious toolchain, and the documented limitations listed in the README under "What is verified, and what is not".
