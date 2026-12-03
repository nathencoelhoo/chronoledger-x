// Tiny assertion helper that is never compiled out (unlike assert/NDEBUG).
#pragma once

#include <cstdio>
#include <cstdlib>

#define CHECK(cond)                                                              \
  do {                                                                           \
    if (!(cond)) {                                                               \
      std::fprintf(stderr, "CHECK failed: %s\n  at %s:%d\n", #cond, __FILE__, __LINE__); \
      std::abort();                                                              \
    }                                                                            \
  } while (0)

#define CHECK_MSG(cond, msg)                                                     \
  do {                                                                           \
    if (!(cond)) {                                                               \
      std::fprintf(stderr, "CHECK failed: %s\n  %s\n  at %s:%d\n", #cond, (msg), __FILE__, __LINE__); \
      std::abort();                                                              \
    }                                                                            \
  } while (0)
