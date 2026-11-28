const std = @import("std");
const types = @import("types.zig");
const signals_mod = @import("signals.zig");
const crypto_mod = @import("crypto.zig");

pub const Status = types.Status;
pub const Signals = types.Signals;

pub const KEY_LEN_BYTES: usize = 32;

comptime {
    if (KEY_LEN_BYTES != 32) {
        @compileError("KEY_LEN_BYTES must remain 32 bytes");
    }
    if (@sizeOf(@TypeOf(@as([KEY_LEN_BYTES]u8, undefined))) != 32) {
        @compileError("Key buffer size mismatch");
    }
}

pub export fn zakanto_collect_signals(
    first_run_unix_secs: u64,
    current_unix_secs: u64,
    machine_id_hash64: u64,
    battery_percent: c_int,
    battery_charging: u32,
    entropy_seed: u64,
    out_signals: ?*Signals,
) c_int {
    const out_ptr = out_signals orelse return types.statusCode(.invalid_arg);

    out_ptr.* = signals_mod.collect(
        first_run_unix_secs,
        current_unix_secs,
        machine_id_hash64,
        battery_percent,
        battery_charging,
        entropy_seed,
    );

    return types.statusCode(.ok);
}

pub export fn zakanto_derive_key(
    signals_ptr: ?*const Signals,
    domain_salt_ptr: ?[*]const u8,
    domain_salt_len: usize,
    machine_id_ptr: ?[*]const u8,
    machine_id_len: usize,
    out_key32: ?[*]u8,
    out_key32_len: usize,
) c_int {
    const sig = signals_ptr orelse return types.statusCode(.invalid_arg);
    const salt_ptr = domain_salt_ptr orelse return types.statusCode(.invalid_arg);
    const dst_ptr = out_key32 orelse return types.statusCode(.invalid_arg);

    const mid_slice: []const u8 = if (machine_id_len > 0) blk: {
        const m_ptr = machine_id_ptr orelse return types.statusCode(.invalid_arg);
        break :blk m_ptr[0..machine_id_len];
    } else &.{};

    const status = crypto_mod.deriveKey32(
        sig,
        salt_ptr[0..domain_salt_len],
        mid_slice,
        dst_ptr[0..out_key32_len],
    );
    return types.statusCode(status);
}

pub export fn zakanto_verify_key_ct(
    expected_ptr: ?[*]const u8,
    actual_ptr: ?[*]const u8,
    key_len: usize,
) c_int {
    const exp = expected_ptr orelse return types.statusCode(.invalid_arg);
    const act = actual_ptr orelse return types.statusCode(.invalid_arg);
    if (key_len != 32) return types.statusCode(.invalid_arg);

    const status = crypto_mod.verifyConstantTime32(exp[0..KEY_LEN_BYTES], act[0..KEY_LEN_BYTES]);
    return types.statusCode(status);
}

pub export fn zakanto_unmask_word(
    key32_ptr: ?[*]const u8,
    key_len: usize,
    slot_index: u64,
    masked_word: u64,
    out_word: ?*u64,
) c_int {
    const k_ptr = key32_ptr orelse return types.statusCode(.invalid_arg);
    const dst = out_word orelse return types.statusCode(.invalid_arg);
    if (key_len != 32) return types.statusCode(.invalid_arg);

    dst.* = crypto_mod.unmaskWord(k_ptr[0..KEY_LEN_BYTES], slot_index, masked_word);
    return types.statusCode(.ok);
}

// benchmarks
pub fn runBenchmarks(io: std.Io, iterations: usize) void {
    const ClockTs = std.Io.Clock.Timestamp;

    var sig = signals_mod.collect(
        1_700_000_000,
        1_700_000_100,
        0x1234_5678_9abc_def0,
        -1,
        0,
        0x1234_5678_9abc_def0,
    );
    var key_a: [32]u8 align(64) = @splat(0);
    var key_b: [32]u8 align(64) = @splat(0);

    const t0_derive = ClockTs.now(io, .awake);
    var i: usize = 0;
    while (i < iterations) : (i += 1) {
        sig.hw_entropy_seed +%= i;
        _ = crypto_mod.deriveKey32(&sig, "kinetib.prod", "machine-id-sample", &key_a);
    }
    const t1_derive = ClockTs.now(io, .awake);
    const derive_ns: u64 = @intCast(t0_derive.durationTo(t1_derive).raw.toNanoseconds());

    const t0_verify = ClockTs.now(io, .awake);
    i = 0;
    while (i < iterations) : (i += 1) {
        _ = crypto_mod.verifyConstantTime32(&key_a, &key_b);
    }
    const t1_verify = ClockTs.now(io, .awake);
    const verify_ns: u64 = @intCast(t0_verify.durationTo(t1_verify).raw.toNanoseconds());

    var unmasked: u64 = 0;
    const t0_unmask = ClockTs.now(io, .awake);
    i = 0;
    while (i < iterations) : (i += 1) {
        unmasked ^= crypto_mod.unmaskWord(&key_a, i, 0xdead_beef_cafe_babe);
    }
    const t1_unmask = ClockTs.now(io, .awake);
    const unmask_ns: u64 = @intCast(t0_unmask.durationTo(t1_unmask).raw.toNanoseconds());
    std.mem.doNotOptimizeAway(unmasked);

    const denom = @as(f64, @floatFromInt(iterations)) * 1000.0;
    const per_derive_us = @as(f64, @floatFromInt(derive_ns)) / denom;
    const per_verify_us = @as(f64, @floatFromInt(verify_ns)) / denom;
    const per_unmask_us = @as(f64, @floatFromInt(unmask_ns)) / denom;

    std.debug.print(
        "Zig bench ({d} iters): derive={d:.3} us/op | verify_ct={d:.3} us/op | unmask={d:.3} us/op\n",
        .{ iterations, per_derive_us, per_verify_us, per_unmask_us },
    );
}

test "zig core benchmark" {
    runBenchmarks(std.testing.io, 50_000);
    runBenchmarks(std.testing.io, 1_50_000);
    runBenchmarks(std.testing.io, 2_00_000);
}

// tests

test "lib: FFI null pointer and boundary argument validation" {
    var sig: Signals = std.mem.zeroes(Signals);
    var key: [KEY_LEN_BYTES]u8 = @splat(0);
    var small_key: [16]u8 = @splat(0);
    var word_out: u64 = 0;

    const salt = "kinetib.prod";
    const mid = "machine-1";

    // zakanto_collect_signals null out_signals
    try std.testing.expectEqual(@as(c_int, 1), zakanto_collect_signals(100, 200, 1, -1, 0, 7, null));

    // zakanto_derive_key null pointers and buffer length checks
    try std.testing.expectEqual(
        @as(c_int, 1),
        zakanto_derive_key(null, salt.ptr, salt.len, mid.ptr, mid.len, &key, key.len),
    );
    try std.testing.expectEqual(
        @as(c_int, 1),
        zakanto_derive_key(&sig, null, salt.len, mid.ptr, mid.len, &key, key.len),
    );
    try std.testing.expectEqual(
        @as(c_int, 1),
        zakanto_derive_key(&sig, salt.ptr, salt.len, mid.ptr, mid.len, null, key.len),
    );
    // Non-zero machine_id_len with null pointer must fail with invalid_arg (1)
    try std.testing.expectEqual(
        @as(c_int, 1),
        zakanto_derive_key(&sig, salt.ptr, salt.len, null, mid.len, &key, key.len),
    );
    // Buffer too small returns buffer_too_small (2)
    try std.testing.expectEqual(
        @as(c_int, 2),
        zakanto_derive_key(&sig, salt.ptr, salt.len, mid.ptr, mid.len, &small_key, small_key.len),
    );

    // zakanto_verify_key_ct null and length checks
    try std.testing.expectEqual(@as(c_int, 1), zakanto_verify_key_ct(null, &key, 32));
    try std.testing.expectEqual(@as(c_int, 1), zakanto_verify_key_ct(&key, null, 32));
    try std.testing.expectEqual(@as(c_int, 1), zakanto_verify_key_ct(&key, &key, 31));

    // zakanto_unmask_word null and length checks
    try std.testing.expectEqual(@as(c_int, 1), zakanto_unmask_word(null, 32, 0, 1, &word_out));
    try std.testing.expectEqual(@as(c_int, 1), zakanto_unmask_word(&key, 32, 0, 1, null));
    try std.testing.expectEqual(@as(c_int, 1), zakanto_unmask_word(&key, 16, 0, 1, &word_out));
}

test "lib: FFI full workflow with null machine_id on zero length and mismatch check" {
    var sig: Signals = std.mem.zeroes(Signals);
    try std.testing.expectEqual(
        @as(c_int, 0),
        zakanto_collect_signals(1_700_000_000, 1_750_000_000, 0x1122_3344_5566_7788, 90, 1, 0x4242, &sig),
    );
    try std.testing.expect(sig.cpu_count >= 1);

    const salt = "kinetib.prod";
    var derived_a: [KEY_LEN_BYTES]u8 = @splat(0);
    var derived_b: [KEY_LEN_BYTES]u8 = @splat(0);

    // machine_id_ptr == null with machine_id_len == 0 is allowed
    try std.testing.expectEqual(
        @as(c_int, 0),
        zakanto_derive_key(&sig, salt.ptr, salt.len, null, 0, &derived_a, derived_a.len),
    );
    try std.testing.expectEqual(
        @as(c_int, 0),
        zakanto_derive_key(&sig, salt.ptr, salt.len, null, 0, &derived_b, derived_b.len),
    );
    try std.testing.expectEqual(@as(c_int, 0), zakanto_verify_key_ct(&derived_a, &derived_b, 32));

    // Corrupting one byte produces mismatch (4)
    derived_b[15] ^= 0x01;
    try std.testing.expectEqual(@as(c_int, 4), zakanto_verify_key_ct(&derived_a, &derived_b, 32));

    // Unmasking with derived_a is reversible
    const secret: u64 = 0x0FED_CBA9_8765_4321;
    var masked: u64 = 0;
    var restored: u64 = 0;
    try std.testing.expectEqual(
        @as(c_int, 0),
        zakanto_unmask_word(&derived_a, derived_a.len, 9, secret, &masked),
    );
    try std.testing.expect(masked != secret);
    try std.testing.expectEqual(
        @as(c_int, 0),
        zakanto_unmask_word(&derived_a, derived_a.len, 9, masked, &restored),
    );
    try std.testing.expectEqual(secret, restored);
}
