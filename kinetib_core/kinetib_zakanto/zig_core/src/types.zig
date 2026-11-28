/// Types definition is done here
pub const Status = enum(c_int) {
    ok = 0,
    invalid_arg = 1,
    buffer_too_small = 2,
    io_error = 3,
    mismatch = 4,
};

pub const CpuFeatures = struct {
    pub const sse42: u64 = 1 << 0;
    pub const avx2: u64 = 1 << 1;
    pub const avx512: u64 = 1 << 2;
    pub const neon: u64 = 1 << 3;
    pub const dotprod: u64 = 1 << 4;
    pub const aes_ni: u64 = 1 << 5;
};

pub const Signals = extern struct {
    simd_lanes: u64,
    cpu_count: u64,
    cpu_features: u64,
    machine_id_hash64: u64,
    first_run_unix_secs: u64,
    current_unix_secs: u64,
    battery_percent: c_int,
    battery_charging: u32,
    hw_entropy_seed: u64,
};

comptime {
    if (@alignOf(Signals) < 8) {
        @compileError("Signals alignment unexpectedly small");
    }
    if (@sizeOf(Signals) % 8 != 0) {
        @compileError("Signals size is not 8-byte aligned");
    }
}

pub fn statusCode(s: Status) c_int {
    return @backingInt(s);
}

test "types: Status enum values and statusCode helper" {
    const std = @import("std");

    try std.testing.expectEqual(@as(c_int, 0), @backingInt(Status.ok));
    try std.testing.expectEqual(@as(c_int, 1), @backingInt(Status.invalid_arg));
    try std.testing.expectEqual(@as(c_int, 2), @backingInt(Status.buffer_too_small));
    try std.testing.expectEqual(@as(c_int, 3), @backingInt(Status.io_error));
    try std.testing.expectEqual(@as(c_int, 4), @backingInt(Status.mismatch));

    try std.testing.expectEqual(@as(c_int, 0), statusCode(.ok));
    try std.testing.expectEqual(@as(c_int, 1), statusCode(.invalid_arg));
    try std.testing.expectEqual(@as(c_int, 2), statusCode(.buffer_too_small));
    try std.testing.expectEqual(@as(c_int, 3), statusCode(.io_error));
    try std.testing.expectEqual(@as(c_int, 4), statusCode(.mismatch));
}

test "types: CpuFeatures bitflags are distinct powers of two" {
    const std = @import("std");

    try std.testing.expectEqual(@as(u64, 1), CpuFeatures.sse42);
    try std.testing.expectEqual(@as(u64, 2), CpuFeatures.avx2);
    try std.testing.expectEqual(@as(u64, 4), CpuFeatures.avx512);
    try std.testing.expectEqual(@as(u64, 8), CpuFeatures.neon);
    try std.testing.expectEqual(@as(u64, 16), CpuFeatures.dotprod);
    try std.testing.expectEqual(@as(u64, 32), CpuFeatures.aes_ni);

    const combined = CpuFeatures.avx2 | CpuFeatures.aes_ni;
    try std.testing.expect((combined & CpuFeatures.avx2) != 0);
    try std.testing.expect((combined & CpuFeatures.aes_ni) != 0);
    try std.testing.expect((combined & CpuFeatures.neon) == 0);
}

test "types: Signals layout and zero-initialization" {
    const std = @import("std");

    const sig = std.mem.zeroes(Signals);
    try std.testing.expectEqual(@as(u64, 0), sig.simd_lanes);
    try std.testing.expectEqual(@as(u64, 0), sig.cpu_count);
    try std.testing.expectEqual(@as(u64, 0), sig.cpu_features);
    try std.testing.expectEqual(@as(u64, 0), sig.machine_id_hash64);
    try std.testing.expectEqual(@as(u64, 0), sig.first_run_unix_secs);
    try std.testing.expectEqual(@as(u64, 0), sig.current_unix_secs);
    try std.testing.expectEqual(@as(c_int, 0), sig.battery_percent);
    try std.testing.expectEqual(@as(u32, 0), sig.battery_charging);
    try std.testing.expectEqual(@as(u64, 0), sig.hw_entropy_seed);

    try std.testing.expect(@alignOf(Signals) >= 8);
    try std.testing.expectEqual(@as(usize, 0), @sizeOf(Signals) % 8);
}
