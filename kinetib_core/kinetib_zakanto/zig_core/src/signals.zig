const std = @import("std");
const builtin = @import("builtin");
const types = @import("types.zig");

pub fn probeSimdChecksum() u64 {
    const Lanes = 8;
    const Vec = @Vector(Lanes, f32);

    comptime {
        if (Lanes == 0 or 64 % Lanes != 0) {
            @compileError("Lanes must be non-zero and evenly divide 64");
        }
        if (@alignOf(Vec) > 64) {
            @compileError("Vec alignment exceeds 64-byte accumulator alignment");
        }
        if (@typeInfo(Vec).vector.len != 8) {
            @compileError("Vec literal expects 8 lanes");
        }
    }

    var acc: Vec align(64) = @splat(0.0);

    var i: usize = 0;
    while (i < 64) : (i += Lanes) {
        const idx_f: f32 = @floatFromInt(i);
        const a: Vec = .{
            idx_f + 1.0,
            idx_f + 2.0,
            idx_f + 3.0,
            idx_f + 4.0,
            idx_f + 5.0,
            idx_f + 6.0,
            idx_f + 7.0,
            idx_f + 8.0,
        };
        const b: Vec = @splat(0.125);
        acc = @mulAdd(Vec, a, b, acc);
    }

    const reduced: f32 = @reduce(.Add, acc);
    const bits: u32 = @bitCast(reduced);
    return (@as(u64, Lanes) << 32) | @as(u64, bits);
}

pub fn probeCpuFeatures() u64 {
    var flags: u64 = 0;
    if (builtin.cpu.arch == .x86_64) {
        if (std.Target.x86.featureSetHas(builtin.cpu.features, .sse4_2)) {
            flags |= types.CpuFeatures.sse42;
        }
        if (std.Target.x86.featureSetHas(builtin.cpu.features, .avx2)) {
            flags |= types.CpuFeatures.avx2;
        }
        if (std.Target.x86.featureSetHas(builtin.cpu.features, .avx512f)) {
            flags |= types.CpuFeatures.avx512;
        }
        if (std.Target.x86.featureSetHas(builtin.cpu.features, .aes)) {
            flags |= types.CpuFeatures.aes_ni;
        }
    } else if (builtin.cpu.arch == .aarch64) {
        if (std.Target.aarch64.featureSetHas(builtin.cpu.features, .neon)) {
            flags |= types.CpuFeatures.neon;
        }
        if (std.Target.aarch64.featureSetHas(builtin.cpu.features, .dotprod)) {
            flags |= types.CpuFeatures.dotprod;
        }
        if (std.Target.aarch64.featureSetHas(builtin.cpu.features, .aes)) {
            flags |= types.CpuFeatures.aes_ni;
        }
    }
    return flags;
}

pub fn cpuCount() u64 {
    return @intCast(std.Thread.getCpuCount() catch 1);
}

pub fn mixEntropy(entropy_seed: u64, simd_sig: u64, cpus: u64, feat: u64) u64 {
    var prng = std.Random.SplitMix64.init(entropy_seed ^ simd_sig ^ cpus ^ feat);
    return prng.next();
}

pub fn collect(
    first_run_unix_secs: u64,
    current_unix_secs: u64,
    machine_id_hash64: u64,
    battery_percent: c_int,
    battery_charging: u32,
    entropy_seed: u64,
) types.Signals {
    const cpus = cpuCount();
    const feats = probeCpuFeatures();
    const simd_sig = probeSimdChecksum();
    const mixed_seed = mixEntropy(entropy_seed, simd_sig, cpus, feats);

    return .{
        .simd_lanes = simd_sig,
        .cpu_count = cpus,
        .cpu_features = feats,
        .machine_id_hash64 = machine_id_hash64,
        .first_run_unix_secs = first_run_unix_secs,
        .current_unix_secs = current_unix_secs,
        .battery_percent = battery_percent,
        .battery_charging = battery_charging,
        .hw_entropy_seed = mixed_seed,
    };
}

test "signals: probeSimdChecksum packs lane count in upper 32 bits and is deterministic" {
    const c1 = probeSimdChecksum();
    const c2 = probeSimdChecksum();

    try std.testing.expectEqual(c1, c2);
    try std.testing.expectEqual(@as(u64, 8), c1 >> 32);
    try std.testing.expect(@as(u32, @truncate(c1)) != 0);
}

test "signals: probeCpuFeatures and cpuCount return valid arch/host values" {
    const count = cpuCount();
    try std.testing.expect(count >= 1);

    const feats = probeCpuFeatures();
    if (builtin.cpu.arch == .x86_64) {
        if (std.Target.x86.featureSetHas(builtin.cpu.features, .sse4_2)) {
            try std.testing.expect((feats & types.CpuFeatures.sse42) != 0);
        }
        if (std.Target.x86.featureSetHas(builtin.cpu.features, .avx2)) {
            try std.testing.expect((feats & types.CpuFeatures.avx2) != 0);
        }
        if (std.Target.x86.featureSetHas(builtin.cpu.features, .avx512f)) {
            try std.testing.expect((feats & types.CpuFeatures.avx512) != 0);
        }
        if (std.Target.x86.featureSetHas(builtin.cpu.features, .aes)) {
            try std.testing.expect((feats & types.CpuFeatures.aes_ni) != 0);
        }
    } else if (builtin.cpu.arch == .aarch64) {
        if (std.Target.aarch64.featureSetHas(builtin.cpu.features, .neon)) {
            try std.testing.expect((feats & types.CpuFeatures.neon) != 0);
        }
        if (std.Target.aarch64.featureSetHas(builtin.cpu.features, .dotprod)) {
            try std.testing.expect((feats & types.CpuFeatures.dotprod) != 0);
        }
        if (std.Target.aarch64.featureSetHas(builtin.cpu.features, .aes)) {
            try std.testing.expect((feats & types.CpuFeatures.aes_ni) != 0);
        }
    } else {
        try std.testing.expectEqual(@as(u64, 0), feats);
    }
}

test "signals: mixEntropy is deterministic and sensitive to inputs" {
    const simd = probeSimdChecksum();
    const cpus = cpuCount();
    const feats = probeCpuFeatures();

    const m1 = mixEntropy(0x1234_5678_9ABC_DEF0, simd, cpus, feats);
    const m2 = mixEntropy(0x1234_5678_9ABC_DEF0, simd, cpus, feats);
    const m_seed_diff = mixEntropy(0x1234_5678_9ABC_DEF1, simd, cpus, feats);
    const m_cpu_diff = mixEntropy(0x1234_5678_9ABC_DEF0, simd, cpus + 1, feats);
    const m_feat_diff = mixEntropy(0x1234_5678_9ABC_DEF0, simd, cpus, feats ^ types.CpuFeatures.avx512);

    try std.testing.expectEqual(m1, m2);
    try std.testing.expect(m1 != m_seed_diff);
    try std.testing.expect(m1 != m_cpu_diff);
    try std.testing.expect(m1 != m_feat_diff);
}

test "signals: collect populates all Signals fields including clock-skew timestamps" {
    const first_run: u64 = 1_750_000_000;
    const now_skewed: u64 = 1_700_000_000; // earlier than first_run
    const mid_hash: u64 = 0xCAFE_BABE_DEAD_BEEF;
    const seed: u64 = 0xA5A5_5A5A_0F0F_F0F0;

    const sig = collect(first_run, now_skewed, mid_hash, -1, 0, seed);

    try std.testing.expectEqual(probeSimdChecksum(), sig.simd_lanes);
    try std.testing.expectEqual(cpuCount(), sig.cpu_count);
    try std.testing.expectEqual(probeCpuFeatures(), sig.cpu_features);
    try std.testing.expectEqual(mid_hash, sig.machine_id_hash64);
    try std.testing.expectEqual(first_run, sig.first_run_unix_secs);
    try std.testing.expectEqual(now_skewed, sig.current_unix_secs);
    try std.testing.expectEqual(@as(c_int, -1), sig.battery_percent);
    try std.testing.expectEqual(@as(u32, 0), sig.battery_charging);
    try std.testing.expectEqual(
        mixEntropy(seed, sig.simd_lanes, sig.cpu_count, sig.cpu_features),
        sig.hw_entropy_seed,
    );
}
