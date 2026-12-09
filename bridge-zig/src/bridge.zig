//! ChronoLedger-X bridge: a zero-allocation, C-ABI staging layer between the
//! C++ ingestion layer and the Rust ledger core.
//!
//! The caller hands over one block of memory (64-byte aligned). The bridge
//! places its own state at the start of the block and uses the rest as a
//! deterministic arena. It never calls an allocator, never touches the
//! operating system, and has no global state, so:
//!
//!   * capacity is fixed up front and exhaustion is reported (back-pressure),
//!     never hidden by growing;
//!   * two bridges fed the same submissions commit the same frames in the same
//!     order, regardless of how the caller batches its flushes.
//!
//! Flow: `clb_bridge_submit` copies a frame and its transaction-time stamp
//! into the arena; `clb_bridge_flush` replays the staged frames, in
//! submission order, through a commit callback (normally
//! `clb_ledger_commit_frame` from the Rust crate), then releases the arena.
//! The callback is injected so the bridge has no link-time dependency on Rust
//! and can be unit tested on its own.
//!
//! This file deliberately uses no standard-library functions; it relies only on
//! language builtins, which keeps it stable across Zig releases.

const Arena = @import("arena.zig").Arena;

pub const STATUS_OK: i32 = 0;
/// The arena cannot hold the frame. Flush and retry.
pub const STATUS_ARENA_FULL: i32 = 1;
pub const STATUS_FRAME_TOO_LARGE: i32 = 2;
pub const STATUS_BAD_ARGUMENT: i32 = 3;
/// Called from inside a commit callback.
pub const STATUS_BUSY: i32 = 4;

/// Signature of the commit callback. Returns a status code that is passed
/// through unchanged to the flush results; 0 means committed.
pub const CommitFn = *const fn (ctx: ?*anyopaque, frame: [*]const u8, len: usize, tx_time: u64) callconv(.c) i32;

pub const MAX_FRAME_LEN: usize = 1 << 20;

const ENTRY_HEADER: usize = 16; // len u32 | reserved u32 | tx_time u64
const ENTRY_ALIGN: usize = 8;
const MEM_ALIGN: usize = 64;

/// Counters snapshot. Layout is mirrored by the C++ side (56 bytes).
pub const Stats = extern struct {
    submitted: u64,
    committed: u64,
    rejected: u64,
    arena_full: u64,
    flushes: u64,
    staged_frames: u32,
    last_status: i32,
    staged_bytes: u64,
};

comptime {
    if (@sizeOf(Stats) != 56) @compileError("Stats layout changed; update the C++ mirror");
}

const Bridge = struct {
    arena: Arena,
    first_off: usize,
    staged: u32,
    staged_bytes: u64,
    flushing: bool,
    commit_fn: CommitFn,
    commit_ctx: ?*anyopaque,
    submitted: u64,
    committed: u64,
    rejected: u64,
    arena_full: u64,
    flushes: u64,
    last_status: i32,
};

const bridge_header_bytes: usize = Arena.alignUp(@sizeOf(Bridge), MEM_ALIGN);

fn put32(p: [*]u8, v: u32) void {
    p[0] = @truncate(v);
    p[1] = @truncate(v >> 8);
    p[2] = @truncate(v >> 16);
    p[3] = @truncate(v >> 24);
}

fn put64(p: [*]u8, v: u64) void {
    var i: usize = 0;
    while (i < 8) : (i += 1) {
        p[i] = @truncate(v >> @intCast(i * 8));
    }
}

fn get32(p: [*]const u8) u32 {
    return @as(u32, p[0]) | (@as(u32, p[1]) << 8) | (@as(u32, p[2]) << 16) | (@as(u32, p[3]) << 24);
}

fn get64(p: [*]const u8) u64 {
    var v: u64 = 0;
    var i: usize = 8;
    while (i > 0) {
        i -= 1;
        v = (v << 8) | p[i];
    }
    return v;
}

fn asBridge(handle: ?*anyopaque) ?*Bridge {
    const h = handle orelse return null;
    const b: *Bridge = @ptrCast(@alignCast(h));
    return b;
}

/// Bytes at the start of the block reserved for the bridge's own state.
export fn clb_bridge_header_bytes() usize {
    return bridge_header_bytes;
}

/// Create a bridge inside `mem` (64-byte aligned, `mem_len` bytes). Returns an
/// opaque handle, or null if an argument is invalid or the block is too small.
/// The block must stay valid for the lifetime of the handle; there is nothing
/// to free.
export fn clb_bridge_init(mem: ?[*]u8, mem_len: usize, commit_fn: ?CommitFn, commit_ctx: ?*anyopaque) ?*anyopaque {
    const base = mem orelse return null;
    const f = commit_fn orelse return null;
    if (@intFromPtr(base) % MEM_ALIGN != 0) return null;
    if (mem_len < bridge_header_bytes + ENTRY_HEADER + ENTRY_ALIGN) return null;
    const b: *Bridge = @ptrCast(@alignCast(base));
    b.* = Bridge{
        .arena = Arena.init(base + bridge_header_bytes, mem_len - bridge_header_bytes),
        .first_off = 0,
        .staged = 0,
        .staged_bytes = 0,
        .flushing = false,
        .commit_fn = f,
        .commit_ctx = commit_ctx,
        .submitted = 0,
        .committed = 0,
        .rejected = 0,
        .arena_full = 0,
        .flushes = 0,
        .last_status = 0,
    };
    return b;
}

/// Copy a frame and its transaction-time stamp into the arena. Returns
/// STATUS_OK, or STATUS_ARENA_FULL (flush, then retry), STATUS_FRAME_TOO_LARGE,
/// STATUS_BAD_ARGUMENT or STATUS_BUSY.
export fn clb_bridge_submit(handle: ?*anyopaque, frame: ?[*]const u8, len: usize, tx_time: u64) i32 {
    const b = asBridge(handle) orelse return STATUS_BAD_ARGUMENT;
    if (b.flushing) return STATUS_BUSY;
    const src = frame orelse return STATUS_BAD_ARGUMENT;
    if (len == 0) return STATUS_BAD_ARGUMENT;
    if (len > MAX_FRAME_LEN) return STATUS_FRAME_TOO_LARGE;

    const slot = b.arena.alloc(ENTRY_HEADER + len, ENTRY_ALIGN) orelse {
        b.arena_full += 1;
        return STATUS_ARENA_FULL;
    };
    if (b.staged == 0) b.first_off = @intFromPtr(slot) - @intFromPtr(b.arena.base);
    put32(slot, @intCast(len));
    put32(slot + 4, 0);
    put64(slot + 8, tx_time);
    @memcpy((slot + ENTRY_HEADER)[0..len], src[0..len]);
    b.staged += 1;
    b.staged_bytes += len;
    b.submitted += 1;
    return STATUS_OK;
}

/// Commit every staged frame in submission order, then release the arena.
/// The status of frame i is written to `results[i]` when `results` is non-null
/// and i < `results_cap`. Returns the number of frames processed, or a
/// negative value for a bad handle or a nested call.
export fn clb_bridge_flush(handle: ?*anyopaque, results: ?[*]i32, results_cap: usize) i32 {
    const b = asBridge(handle) orelse return -1;
    if (b.flushing) return -2;
    b.flushing = true;

    var off = b.first_off;
    var i: u32 = 0;
    while (i < b.staged) : (i += 1) {
        const p = b.arena.base + off;
        const len: usize = get32(p);
        const tx_time = get64(p + 8);
        const status = b.commit_fn(b.commit_ctx, p + ENTRY_HEADER, len, tx_time);
        if (results) |r| {
            if (i < results_cap) r[i] = status;
        }
        if (status == 0) {
            b.committed += 1;
        } else {
            b.rejected += 1;
        }
        b.last_status = status;
        off = Arena.alignUp(off + ENTRY_HEADER + len, ENTRY_ALIGN);
    }

    const done = b.staged;
    b.staged = 0;
    b.staged_bytes = 0;
    b.arena.resetTo(0);
    b.flushes += 1;
    b.flushing = false;
    return @intCast(done);
}

/// Copy the counters into `out`.
export fn clb_bridge_stats(handle: ?*anyopaque, out: ?*Stats) i32 {
    const b = asBridge(handle) orelse return STATUS_BAD_ARGUMENT;
    const o = out orelse return STATUS_BAD_ARGUMENT;
    o.* = Stats{
        .submitted = b.submitted,
        .committed = b.committed,
        .rejected = b.rejected,
        .arena_full = b.arena_full,
        .flushes = b.flushes,
        .staged_frames = b.staged,
        .last_status = b.last_status,
        .staged_bytes = b.staged_bytes,
    };
    return STATUS_OK;
}

/// Arena bytes still free (0 for a null handle).
export fn clb_bridge_free_bytes(handle: ?*anyopaque) usize {
    const b = asBridge(handle) orelse return 0;
    return b.arena.remaining();
}

// ---------------------------------------------------------------- tests

fn check(ok: bool) !void {
    if (!ok) return error.TestUnexpectedResult;
}

const Recorder = struct {
    count: usize = 0,
    lens: [64]usize = undefined,
    tts: [64]u64 = undefined,
    first_bytes: [64]u8 = undefined,
    last_bytes: [64]u8 = undefined,
    handle: ?*anyopaque = null,
    reentrant_status: i32 = -99,
};

fn fakeCommit(ctx: ?*anyopaque, frame: [*]const u8, len: usize, tx_time: u64) callconv(.c) i32 {
    const r: *Recorder = @ptrCast(@alignCast(ctx.?));
    r.lens[r.count] = len;
    r.tts[r.count] = tx_time;
    r.first_bytes[r.count] = frame[0];
    r.last_bytes[r.count] = frame[len - 1];
    r.count += 1;
    return if (frame[0] == 0xFF) 7 else 0;
}

// Counts commits without recording them, for tests that push many frames.
fn countingCommit(ctx: ?*anyopaque, frame: [*]const u8, len: usize, tx_time: u64) callconv(.c) i32 {
    _ = frame;
    _ = len;
    _ = tx_time;
    const n: *usize = @ptrCast(@alignCast(ctx.?));
    n.* += 1;
    return 0;
}

fn reentrantCommit(ctx: ?*anyopaque, frame: [*]const u8, len: usize, tx_time: u64) callconv(.c) i32 {
    _ = frame;
    _ = len;
    _ = tx_time;
    const r: *Recorder = @ptrCast(@alignCast(ctx.?));
    const byte = [_]u8{1};
    r.reentrant_status = clb_bridge_submit(r.handle, byte[0..].ptr, 1, 0);
    return 0;
}

test "init rejects bad arguments" {
    var mem: [4096]u8 align(64) = undefined;
    var rec = Recorder{};
    try check(clb_bridge_init(mem[0..].ptr, mem.len, &fakeCommit, &rec) != null);
    try check(clb_bridge_init(null, mem.len, &fakeCommit, &rec) == null);
    try check(clb_bridge_init(mem[0..].ptr, mem.len, null, &rec) == null);
    try check(clb_bridge_init(mem[1..].ptr, mem.len - 1, &fakeCommit, &rec) == null); // misaligned
    try check(clb_bridge_init(mem[0..].ptr, 8, &fakeCommit, &rec) == null); // too small
}

test "frames commit in submission order with their own stamps and intact payloads" {
    var mem: [4096]u8 align(64) = undefined;
    var rec = Recorder{};
    const h = clb_bridge_init(mem[0..].ptr, mem.len, &fakeCommit, &rec);
    const frame_a = [_]u8{ 1, 2, 3 };
    const frame_b = [_]u8{ 0xFF, 9, 9, 9, 9 };
    const frame_c = [_]u8{ 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15 };

    try check(clb_bridge_submit(h, frame_a[0..].ptr, frame_a.len, 100) == STATUS_OK);
    try check(clb_bridge_submit(h, frame_b[0..].ptr, frame_b.len, 0xFFFF_FFFF_FFFF_FFFF) == STATUS_OK);
    try check(clb_bridge_submit(h, frame_c[0..].ptr, frame_c.len, 7) == STATUS_OK);
    try check(rec.count == 0); // nothing commits until flush

    var results: [4]i32 = .{ -1, -1, -1, -1 };
    try check(clb_bridge_flush(h, results[0..].ptr, results.len) == 3);
    try check(rec.count == 3);
    try check(rec.lens[0] == 3 and rec.lens[1] == 5 and rec.lens[2] == 11);
    try check(rec.tts[0] == 100 and rec.tts[1] == 0xFFFF_FFFF_FFFF_FFFF and rec.tts[2] == 7);
    try check(rec.first_bytes[0] == 1 and rec.last_bytes[0] == 3);
    try check(rec.first_bytes[1] == 0xFF and rec.last_bytes[1] == 9);
    try check(rec.first_bytes[2] == 5 and rec.last_bytes[2] == 15);
    try check(results[0] == 0 and results[1] == 7 and results[2] == 0 and results[3] == -1);

    var stats: Stats = undefined;
    try check(clb_bridge_stats(h, &stats) == STATUS_OK);
    try check(stats.submitted == 3 and stats.committed == 2 and stats.rejected == 1);
    try check(stats.flushes == 1 and stats.staged_frames == 0 and stats.last_status == 0);
}

test "a full arena reports back-pressure and recovers after a flush" {
    var mem: [512]u8 align(64) = undefined;
    var rec = Recorder{};
    const h = clb_bridge_init(mem[0..].ptr, mem.len, &fakeCommit, &rec);
    const free_at_start = clb_bridge_free_bytes(h);
    var frame: [100]u8 = undefined;
    for (&frame, 0..) |*byte, i| byte.* = @truncate(i + 1);

    var accepted: usize = 0;
    while (clb_bridge_submit(h, frame[0..].ptr, frame.len, accepted) == STATUS_OK) {
        accepted += 1;
        try check(accepted < 100); // must stop: the arena is finite
    }
    try check(accepted >= 1);
    try check(clb_bridge_submit(h, frame[0..].ptr, frame.len, 0) == STATUS_ARENA_FULL);

    try check(clb_bridge_flush(h, null, 0) == @as(i32, @intCast(accepted)));
    try check(clb_bridge_free_bytes(h) == free_at_start); // arena fully released
    try check(clb_bridge_submit(h, frame[0..].ptr, frame.len, 999) == STATUS_OK);

    var stats: Stats = undefined;
    try check(clb_bridge_stats(h, &stats) == STATUS_OK);
    try check(stats.arena_full >= 2);
    try check(stats.staged_frames == 1);
}

test "batching does not change what is committed or in what order" {
    var mem_a: [4096]u8 align(64) = undefined;
    var mem_b: [4096]u8 align(64) = undefined;
    var rec_a = Recorder{};
    var rec_b = Recorder{};
    const a = clb_bridge_init(mem_a[0..].ptr, mem_a.len, &fakeCommit, &rec_a);
    const b = clb_bridge_init(mem_b[0..].ptr, mem_b.len, &fakeCommit, &rec_b);

    var frame: [64]u8 = undefined;
    var n: usize = 0;
    while (n < 20) : (n += 1) {
        const len = 1 + (n * 7) % 40;
        for (frame[0..len], 0..) |*byte, i| byte.* = @truncate(n * 3 + i);
        const tt: u64 = 1000 + n * 5;
        try check(clb_bridge_submit(a, frame[0..].ptr, len, tt) == STATUS_OK);
        try check(clb_bridge_submit(b, frame[0..].ptr, len, tt) == STATUS_OK);
        if (n % 3 == 2) _ = clb_bridge_flush(a, null, 0); // A flushes every three frames
    }
    _ = clb_bridge_flush(a, null, 0);
    _ = clb_bridge_flush(b, null, 0); // B flushes once at the end

    try check(rec_a.count == 20 and rec_b.count == 20);
    var i: usize = 0;
    while (i < 20) : (i += 1) {
        try check(rec_a.lens[i] == rec_b.lens[i]);
        try check(rec_a.tts[i] == rec_b.tts[i]);
        try check(rec_a.first_bytes[i] == rec_b.first_bytes[i]);
        try check(rec_a.last_bytes[i] == rec_b.last_bytes[i]);
    }
}

test "the bridge never writes outside the block it was given" {
    var big: [64 + 2048 + 64]u8 align(64) = undefined;
    @memset(big[0..], 0xAB);
    var commits: usize = 0;
    const h = clb_bridge_init(big[64..].ptr, 2048, &countingCommit, &commits);
    try check(h != null);

    var frame: [48]u8 = undefined;
    @memset(frame[0..], 0x11);
    var submitted: usize = 0;
    var round: usize = 0;
    while (round < 50) : (round += 1) {
        var k: usize = 0;
        while (k < 8) : (k += 1) {
            var rc = clb_bridge_submit(h, frame[0..].ptr, frame.len - k, round);
            if (rc == STATUS_ARENA_FULL) {
                _ = clb_bridge_flush(h, null, 0);
                rc = clb_bridge_submit(h, frame[0..].ptr, frame.len - k, round);
            }
            try check(rc == STATUS_OK);
            submitted += 1;
        }
        _ = clb_bridge_flush(h, null, 0);
    }
    try check(commits == submitted);
    try check(submitted == 400);

    for (big[0..64]) |byte| try check(byte == 0xAB);
    for (big[64 + 2048 ..]) |byte| try check(byte == 0xAB);
}

test "bad arguments are rejected without side effects" {
    var mem: [1024]u8 align(64) = undefined;
    var rec = Recorder{};
    const h = clb_bridge_init(mem[0..].ptr, mem.len, &fakeCommit, &rec);
    const byte = [_]u8{1};

    try check(clb_bridge_submit(null, byte[0..].ptr, 1, 0) == STATUS_BAD_ARGUMENT);
    try check(clb_bridge_submit(h, null, 1, 0) == STATUS_BAD_ARGUMENT);
    try check(clb_bridge_submit(h, byte[0..].ptr, 0, 0) == STATUS_BAD_ARGUMENT);
    try check(clb_bridge_submit(h, byte[0..].ptr, MAX_FRAME_LEN + 1, 0) == STATUS_FRAME_TOO_LARGE);
    try check(clb_bridge_flush(null, null, 0) == -1);
    try check(clb_bridge_stats(null, null) == STATUS_BAD_ARGUMENT);
    try check(clb_bridge_free_bytes(null) == 0);

    var stats: Stats = undefined;
    try check(clb_bridge_stats(h, &stats) == STATUS_OK);
    try check(stats.submitted == 0 and stats.arena_full == 0);
    try check(clb_bridge_flush(h, null, 0) == 0); // flushing nothing is fine
}

test "a commit callback cannot re-enter the bridge" {
    var mem: [1024]u8 align(64) = undefined;
    var rec = Recorder{};
    const h = clb_bridge_init(mem[0..].ptr, mem.len, &reentrantCommit, &rec);
    rec.handle = h;
    const byte = [_]u8{1};
    try check(clb_bridge_submit(h, byte[0..].ptr, 1, 0) == STATUS_OK);
    try check(clb_bridge_flush(h, null, 0) == 1);
    try check(rec.reentrant_status == STATUS_BUSY);
}
