//! Deterministic bump arena over caller-provided memory.
//!
//! The arena never asks the operating system for memory and never grows. It
//! hands out pieces of the buffer it was given and reports exhaustion by
//! returning null. For the same base address and the same sequence of
//! requests it always returns the same offsets, which is what makes the
//! bridge reproducible. It contains no hidden allocation and no global state.

pub const Arena = struct {
    base: [*]u8,
    cap: usize,
    used: usize,

    /// Manage `cap` bytes starting at `base`.
    pub fn init(base: [*]u8, cap: usize) Arena {
        return .{ .base = base, .cap = cap, .used = 0 };
    }

    /// Round `value` up to a multiple of `alignment` (a power of two).
    pub fn alignUp(value: usize, alignment: usize) usize {
        return (value + (alignment - 1)) & ~(alignment - 1);
    }

    /// Reserve `size` bytes aligned to `alignment` (a power of two). Returns
    /// null, leaving the arena unchanged, if the request does not fit or the
    /// alignment is invalid.
    pub fn alloc(self: *Arena, size: usize, alignment: usize) ?[*]u8 {
        if (alignment == 0 or (alignment & (alignment - 1)) != 0) return null;
        const start = @intFromPtr(self.base) + self.used;
        const aligned = alignUp(start, alignment);
        const offset = aligned - @intFromPtr(self.base);
        if (offset > self.cap) return null;
        if (size > self.cap - offset) return null;
        self.used = offset + size;
        return self.base + offset;
    }

    /// Current high-water position; pass to `resetTo` to release everything
    /// allocated after this point.
    pub fn mark(self: *const Arena) usize {
        return self.used;
    }

    /// Release everything allocated after `position` (a value from `mark`).
    /// Positions beyond the current one are ignored.
    pub fn resetTo(self: *Arena, position: usize) void {
        if (position <= self.used) self.used = position;
    }

    /// Bytes still available, ignoring alignment padding.
    pub fn remaining(self: *const Arena) usize {
        return self.cap - self.used;
    }
};

fn check(ok: bool) !void {
    if (!ok) return error.TestUnexpectedResult;
}

test "alignment and offsets" {
    var buf: [256]u8 align(64) = undefined;
    var a = Arena.init(buf[0..].ptr, buf.len);

    const p1 = a.alloc(3, 1).?;
    try check(@intFromPtr(p1) == @intFromPtr(buf[0..].ptr));
    const p2 = a.alloc(8, 8).?;
    try check(@intFromPtr(p2) % 8 == 0);
    try check(@intFromPtr(p2) - @intFromPtr(p1) == 8);
    const p3 = a.alloc(1, 64).?;
    try check(@intFromPtr(p3) % 64 == 0);
    try check(@intFromPtr(p3) - @intFromPtr(p1) == 64);
    try check(a.used == 65);
}

test "exact fit, exhaustion and failed requests leave the arena unchanged" {
    var buf: [64]u8 align(64) = undefined;
    var a = Arena.init(buf[0..].ptr, buf.len);

    try check(a.alloc(65, 1) == null);
    try check(a.used == 0);
    try check(a.alloc(~@as(usize, 0), 1) == null);
    try check(a.used == 0);
    try check(a.alloc(8, 0) == null);
    try check(a.alloc(8, 3) == null);
    try check(a.used == 0);

    try check(a.alloc(64, 1) != null);
    try check(a.remaining() == 0);
    try check(a.alloc(1, 1) == null);
    try check(a.alloc(0, 1) != null); // zero-size requests succeed without moving
    try check(a.used == 64);
}

test "alignment padding counts against the capacity" {
    var buf: [64]u8 align(64) = undefined;
    var a = Arena.init(buf[0..].ptr, buf.len);
    try check(a.alloc(1, 1) != null);
    try check(a.alloc(60, 32) == null); // needs offset 32 + 60 > 64
    try check(a.alloc(32, 32) != null); // offset 32, exactly fits
    try check(a.used == 64);
}

test "mark and reset reproduce the same offsets" {
    var buf: [128]u8 align(64) = undefined;
    var a = Arena.init(buf[0..].ptr, buf.len);
    _ = a.alloc(10, 8).?;
    const m = a.mark();
    const first = a.alloc(20, 8).?;
    const second = a.alloc(5, 1).?;
    a.resetTo(m);
    try check(a.used == m);
    try check(a.alloc(20, 8).? == first);
    try check(a.alloc(5, 1).? == second);
    a.resetTo(m + 1000); // ignored: beyond the current position
    try check(a.used != m + 1000);
}

test "same requests give the same offsets in two independent buffers" {
    var buf_a: [512]u8 align(64) = undefined;
    var buf_b: [512]u8 align(64) = undefined;
    var a = Arena.init(buf_a[0..].ptr, buf_a.len);
    var b = Arena.init(buf_b[0..].ptr, buf_b.len);
    const sizes = [_]usize{ 7, 100, 3, 64, 1, 33 };
    const aligns = [_]usize{ 1, 8, 4, 64, 2, 16 };
    for (sizes, aligns) |size, alignment| {
        const pa = a.alloc(size, alignment).?;
        const pb = b.alloc(size, alignment).?;
        try check(@intFromPtr(pa) - @intFromPtr(buf_a[0..].ptr) == @intFromPtr(pb) - @intFromPtr(buf_b[0..].ptr));
    }
    try check(a.used == b.used);
}
