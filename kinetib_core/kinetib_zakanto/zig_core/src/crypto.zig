const std = @import("std");
const types = @import("types.zig");

// Cache-line aligned 256-byte (4 cache lines) domain constant table
const DOMAIN_PAD: [256]u8 align(64) = blk: {
    var arr: [256]u8 align(64) = undefined;
    for (&arr, 0..) |*byte, idx| {
        byte.* = @truncate((idx *% 73 +% 29) & 0xFF);
    }
    break :blk arr;
};

comptime {
    if (@sizeOf(@TypeOf(DOMAIN_PAD)) != 256) {
        @compileError("DOMAIN_PAD must be exactly 256 bytes");
    }
    if (192 + 64 > DOMAIN_PAD.len) {
        @compileError("64-byte slice window exceeds DOMAIN_PAD bounds");
    }
    const aligned_ptr: *align(64) const [256]u8 = @alignCast(&DOMAIN_PAD);
    _ = aligned_ptr;
}

fn mixWord(key32: []const u8, slot_index: u64) u64 {
    var hasher = std.crypto.hash.Blake3.init(.{});
    hasher.update("kinetib.zakanto.unmask.v1");
    hasher.update(key32[0..32]);

    var slot_buf: [8]u8 = undefined;
    std.mem.writeInt(u64, &slot_buf, slot_index, .little);
    hasher.update(&slot_buf);

    const offset: usize = @intCast(slot_index % 192);
    hasher.update(DOMAIN_PAD[offset .. offset + 64]);

    var digest: [32]u8 = undefined;
    hasher.final(&digest);

    var w_buf: [8]u8 = undefined;
    @memcpy(&w_buf, digest[0..8]);
    return std.mem.readInt(u64, &w_buf, .little);
}

pub fn deriveKey32(
    signals: *const types.Signals,
    domain_salt: []const u8,
    machine_id: []const u8,
    out_key32: []u8,
) types.Status {
    if (domain_salt.len == 0) return .invalid_arg;
    if (out_key32.len < 32) return .buffer_too_small;

    var hasher = std.crypto.hash.Blake3.init(.{});
    hasher.update("kinetib.zakanto.v3");
    hasher.update(domain_salt);
    hasher.update(machine_id);

    var buf8: [8]u8 = undefined;
    std.mem.writeInt(u64, &buf8, signals.simd_lanes, .little);
    hasher.update(&buf8);

    std.mem.writeInt(u64, &buf8, signals.cpu_count, .little);
    hasher.update(&buf8);

    std.mem.writeInt(u64, &buf8, signals.cpu_features, .little);
    hasher.update(&buf8);

    std.mem.writeInt(u64, &buf8, signals.first_run_unix_secs, .little);
    hasher.update(&buf8);

    var digest: [32]u8 = undefined;
    hasher.final(&digest);
    @memcpy(out_key32[0..32], &digest);

    return .ok;
}

pub fn verifyConstantTime32(expected: []const u8, actual: []const u8) types.Status {
    if (expected.len != 32 or actual.len != 32) return .invalid_arg;

    var diff: u8 = 0;
    for (0..32) |idx| {
        diff |= expected[idx] ^ actual[idx];
    }

    return if (diff == 0) .ok else .mismatch;
}

pub fn unmaskWord(
    key32: []const u8,
    slot_index: u64,
    masked_word: u64,
) u64 {
    const pad = mixWord(key32, slot_index);
    return masked_word ^ pad;
}

test "crypto: deriveKey32 rejects empty salt and small output buffer" {
    const sig = std.mem.zeroes(types.Signals);
    var small_buf: [31]u8 = undefined;
    var ok_buf: [32]u8 = undefined;

    try std.testing.expectEqual(
        types.Status.invalid_arg,
        deriveKey32(&sig, "", "machine-1", &ok_buf),
    );
    try std.testing.expectEqual(
        types.Status.buffer_too_small,
        deriveKey32(&sig, "kinetib.prod", "machine-1", &small_buf),
    );
}

test "crypto: deriveKey32 determinism and input sensitivity" {
    const base_sig = types.Signals{
        .simd_lanes = 8,
        .cpu_count = 16,
        .cpu_features = types.CpuFeatures.avx2 | types.CpuFeatures.aes_ni,
        .machine_id_hash64 = 0x1122334455667788,
        .first_run_unix_secs = 1_700_000_000,
        .current_unix_secs = 1_750_000_000,
        .battery_percent = 85,
        .battery_charging = 1,
        .hw_entropy_seed = 0x9988776655443322,
    };

    var k1: [32]u8 = undefined;
    var k2: [32]u8 = undefined;
    var k_diff_salt: [32]u8 = undefined;
    var k_diff_mid: [32]u8 = undefined;
    var k_diff_first_run: [32]u8 = undefined;
    var k_diff_cpu: [32]u8 = undefined;

    try std.testing.expectEqual(
        types.Status.ok,
        deriveKey32(&base_sig, "kinetib.prod", "machine-a", &k1),
    );
    try std.testing.expectEqual(
        types.Status.ok,
        deriveKey32(&base_sig, "kinetib.prod", "machine-a", &k2),
    );
    try std.testing.expectEqualSlices(u8, &k1, &k2);

    try std.testing.expectEqual(
        types.Status.ok,
        deriveKey32(&base_sig, "kinetib.stage", "machine-a", &k_diff_salt),
    );
    try std.testing.expect(!std.mem.eql(u8, &k1, &k_diff_salt));

    try std.testing.expectEqual(
        types.Status.ok,
        deriveKey32(&base_sig, "kinetib.prod", "machine-b", &k_diff_mid),
    );
    try std.testing.expect(!std.mem.eql(u8, &k1, &k_diff_mid));

    var sig_first_run = base_sig;
    sig_first_run.first_run_unix_secs += 1;
    try std.testing.expectEqual(
        types.Status.ok,
        deriveKey32(&sig_first_run, "kinetib.prod", "machine-a", &k_diff_first_run),
    );
    try std.testing.expect(!std.mem.eql(u8, &k1, &k_diff_first_run));

    var sig_cpu = base_sig;
    sig_cpu.cpu_count += 1;
    try std.testing.expectEqual(
        types.Status.ok,
        deriveKey32(&sig_cpu, "kinetib.prod", "machine-a", &k_diff_cpu),
    );
    try std.testing.expect(!std.mem.eql(u8, &k1, &k_diff_cpu));
}

test "crypto: deriveKey32 handles empty machine_id and oversized buffer" {
    const sig = std.mem.zeroes(types.Signals);
    var exact: [32]u8 = undefined;
    var oversized: [64]u8 = undefined;
    @memset(oversized[32..64], 0xAA);

    try std.testing.expectEqual(
        types.Status.ok,
        deriveKey32(&sig, "kinetib.prod", "", &exact),
    );
    try std.testing.expectEqual(
        types.Status.ok,
        deriveKey32(&sig, "kinetib.prod", "", &oversized),
    );
    try std.testing.expectEqualSlices(u8, &exact, oversized[0..32]);
    for (oversized[32..64]) |b| {
        try std.testing.expectEqual(@as(u8, 0xAA), b);
    }
}

test "crypto: verifyConstantTime32 checks lengths, equality, and bit differences" {
    const a: [32]u8 = @splat(0x3C);
    var same = a;
    var one_bit = a;
    one_bit[0] ^= 0x01;
    var last_bit = a;
    last_bit[31] ^= 0x80;
    const zeros: [32]u8 = @splat(0);

    try std.testing.expectEqual(types.Status.ok, verifyConstantTime32(&a, &same));
    try std.testing.expectEqual(types.Status.mismatch, verifyConstantTime32(&a, &one_bit));
    try std.testing.expectEqual(types.Status.mismatch, verifyConstantTime32(&a, &last_bit));

    try std.testing.expectEqual(types.Status.invalid_arg, verifyConstantTime32(a[0..31], &same));
    try std.testing.expectEqual(types.Status.invalid_arg, verifyConstantTime32(&a, same[0..31]));
    try std.testing.expectEqual(types.Status.invalid_arg, verifyConstantTime32(&.{}, &zeros));
}

test "crypto: unmaskWord is self-inverse and varies by key and slot" {
    const key_a: [32]u8 = @splat(0x42);
    const key_b: [32]u8 = @splat(0x43);
    const original: u64 = 0x0123_4567_89AB_CDEF;

    const masked_once = unmaskWord(&key_a, 0, original);
    const recovered = unmaskWord(&key_a, 0, masked_once);
    try std.testing.expectEqual(original, recovered);

    const slot_191 = unmaskWord(&key_a, 191, original);
    const slot_192 = unmaskWord(&key_a, 192, original);
    const other_key = unmaskWord(&key_b, 0, original);

    try std.testing.expect(masked_once != slot_191);
    try std.testing.expect(slot_191 != slot_192);
    try std.testing.expect(masked_once != other_key);
}
